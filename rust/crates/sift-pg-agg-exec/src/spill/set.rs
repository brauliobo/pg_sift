use crate::consts::SIFT_SPILL_MIN_PARTS;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SqlState};
use sift_pg_base::pg::{PgError, SpillFile};
const SIFT_SPILL_CHECK_EVERY: u32 = 1024;
const SPILL_LONG: u32 = 127;
const SPILL_HDR_MAX: usize = 1 + 4 + 8;
const SPILL_STAGE_BYTES: usize = 8 * 1024;
const SPILL_STAGE_SLOTS: usize = 4;
#[derive(Debug)]
struct SpillStage {
    part: u32,
    used: usize,
    bytes: Box<[u8; SPILL_STAGE_BYTES]>,
}
#[derive(Debug)]
pub struct RsSpillSet {
    cx: *mut HostMemCtx,
    nparts: u32,
    ops: u32,
    file: Vec<Option<SpillFile>>,
    stage: [Option<SpillStage>; SPILL_STAGE_SLOTS],
    nrec: Vec<u64>,
    nbytes: Vec<u64>,
}
/// Says which partition ran out of disk space.
#[cold]
fn of_part(error: SiftError, part: u32, nparts: u32) -> SiftError {
    let full = [SqlState::new(b"53400"), SqlState::new(b"58030"), SqlState::new(b"53100")];
    if !full.contains(&error.sqlstate()) {
        return error;
    }
    let place =
        format!("partition {part} of {nparts} of the spill files of an aggregate scan; more work_mem spills less");
    PgError::from(error).inner_context(place).into()
}
impl RsSpillSet {
    fn write_part(&mut self, part: u32, hdr: &[u8], body: &[u8]) -> Result<(), SiftError> {
        let nparts = self.nparts;
        let file = match &mut self.file[part as usize] {
            Some(file) => file,
            none => none.insert(SpillFile::for_query()?),
        };
        [hdr, body]
            .into_iter()
            .filter(|bytes| !bytes.is_empty())
            .try_for_each(|bytes| file.write(bytes))
            .map_err(|error| of_part(error, part, nparts))
    }
    fn flush_slot(&mut self, slot_idx: usize) -> Result<(), sift_host::SiftError> {
        if let Some(st_buf) = self.stage[slot_idx].take() {
            let used = st_buf.used;
            let part = st_buf.part;
            let res = if used > 0 { self.write_part(part, &st_buf.bytes[..used], &[]) } else { Ok(()) };
            self.stage[slot_idx] = Some(SpillStage { part, used: 0, bytes: st_buf.bytes });
            return res;
        }
        Ok(())
    }
}
pub fn sift_spill_nparts(expect_bytes: u64, budget_bytes: u64) -> u32 {
    let want = expect_bytes.checked_div(budget_bytes).map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
    let mut n = SIFT_SPILL_MIN_PARTS;
    for _ in 0..32 {
        if n >= SIFT_SPILL_MAX_PARTS || u64::from(n) >= want.saturating_mul(2) {
            break;
        }
        n <<= 1;
    }
    n
}
pub unsafe fn sift_rs_spill_create(cx: *mut HostMemCtx, nparts: u32) -> *mut RsSpillSet {
    let np = nparts as usize;
    let s = Box::new(RsSpillSet {
        cx,
        nparts,
        ops: 0,
        file: core::iter::repeat_with(|| None).take(np).collect(),
        stage: [None, None, None, None],
        nrec: vec![0; np],
        nbytes: vec![0; np],
    });
    Box::into_raw(s)
}
pub unsafe fn sift_rs_spill_drop(p: *mut RsSpillSet) {
    unsafe { sift_pg_base::guard::drop_raw_box(p) };
}
pub unsafe extern "C" fn sift_rs_spill_nparts_of(p: *const RsSpillSet) -> u32 {
    unsafe { (*p).nparts }
}
pub unsafe extern "C" fn sift_rs_spill_put(
    p: *mut c_void,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    check_int: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(spill_put(p.cast(), part, tag, bytes, len, check_int), err) }
}
pub(crate) unsafe fn spill_put(
    p: *mut RsSpillSet,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    check_int: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        s.ops = s.ops.wrapping_add(1);
        *check_int = s.ops.is_multiple_of(SIFT_SPILL_CHECK_EVERY);
        let mut hdr = [0u8; SPILL_HDR_MAX];
        let mut hn = 1usize;
        hdr[0] = (u8::from(tag != 0)) | ((len.min(SPILL_LONG) as u8) << 1);
        if len >= SPILL_LONG {
            hdr[hn..hn + 4].copy_from_slice(&len.to_ne_bytes());
            hn += 4;
        }
        if tag != 0 {
            hdr[hn..hn + 8].copy_from_slice(&tag.to_ne_bytes());
            hn += 8;
        }
        let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
        if s.stage[slot_idx].is_none() {
            s.stage[slot_idx] = Some(SpillStage { part, used: 0, bytes: Box::new([0u8; SPILL_STAGE_BYTES]) });
        }
        let len_u = len as usize;
        let need_flush = match &s.stage[slot_idx] {
            Some(b) => b.part != part || len_u > SPILL_STAGE_BYTES - hn || b.used + hn + len_u > SPILL_STAGE_BYTES,
            None => false,
        };
        if need_flush {
            s.flush_slot(slot_idx)?;
        }
        if len_u > SPILL_STAGE_BYTES - hn {
            if let Some(b) = &mut s.stage[slot_idx] {
                b.part = part;
            }
            s.write_part(part, &hdr[..hn], crate::guard::opt_slice(bytes, len_u))?;
        } else if let Some(b) = &mut s.stage[slot_idx] {
            b.part = part;
            b.bytes[b.used..b.used + hn].copy_from_slice(&hdr[..hn]);
            if len_u > 0 {
                let src = crate::guard::opt_slice(bytes, len_u);
                b.bytes[b.used + hn..b.used + hn + len_u].copy_from_slice(src);
            }
            b.used += hn + len_u;
        }
        s.nrec[part as usize] += 1;
        s.nbytes[part as usize] += (hn + len_u) as u64;
        Ok(())
    }
}
pub(crate) unsafe fn spill_flush(p: *mut RsSpillSet) -> Result<(), sift_host::SiftError> {
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    for i in 0..SPILL_STAGE_SLOTS {
        if let Some(b) = s.stage[i].take()
            && b.used > 0
        {
            s.write_part(b.part, &b.bytes[..b.used], &[])?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn spill_rewind(p: *mut RsSpillSet, part: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
        if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part)
            && let Some(b) = s.stage[slot_idx].take()
            && b.used > 0
        {
            s.write_part(b.part, &b.bytes[..b.used], &[])?;
        }
        if let Some(file) = &s.file[part as usize] {
            file.rewind().map_err(|error| of_part(error, part, s.nparts))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_spill_get(
    p: *mut c_void,
    part: u32,
    tag_out: *mut u64,
    buf_io: *mut *mut u8,
    cap_io: *mut u32,
    len_out: *mut u32,
    found_out: *mut bool,
    check_int: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(spill_get(p.cast(), part, tag_out, buf_io, cap_io, len_out, found_out, check_int), err)
    }
}
pub(crate) unsafe fn spill_get(
    p: *mut RsSpillSet,
    part: u32,
    tag_out: *mut u64,
    buf_io: *mut *mut u8,
    cap_io: *mut u32,
    len_out: *mut u32,
    found_out: *mut bool,
    check_int: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        s.ops = s.ops.wrapping_add(1);
        *check_int = s.ops.is_multiple_of(SIFT_SPILL_CHECK_EVERY);
        *found_out = false;
        let Some(file) = &s.file[part as usize] else { return Ok(()) };
        let mut first = [0u8];
        if !file.read_unless_end(&mut first)? {
            return Ok(());
        }
        let first = first[0];
        let mut n = u32::from(first >> 1);
        if n == SPILL_LONG {
            n = file.read_one()?;
        }
        let mut tag = 0u64;
        if (first & 1) != 0 {
            tag = file.read_one()?;
        }
        *tag_out = tag;
        let cur_cap = *cap_io;
        if n > cur_cap {
            let ncap = u64::from(n).max(u64::from(cur_cap).saturating_mul(2)).min(u64::from(u32::MAX)) as usize;
            let old_buf = *buf_io;
            sift_pg_base::guard::free_opt(old_buf);
            *buf_io = ptr::null_mut();
            *cap_io = 0;
            let nb = crate::abi::vec::allocate(s.cx, ncap, 8, false)?.cast::<u8>();
            *buf_io = nb;
            *cap_io = ncap as u32;
        }
        if n > 0 {
            file.read(crate::guard::opt_slice_mut(*buf_io, n as usize))?;
        }
        *len_out = n;
        *found_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_spill_drop_part(p: *mut RsSpillSet, part: u32) {
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
    if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part) {
        s.stage[slot_idx] = None;
    }
    s.file[part as usize] = None;
}
pub unsafe fn sift_rs_spill_part_records(p: *const RsSpillSet, part: u32) -> u64 {
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nrec[part as usize]
}
pub unsafe fn sift_rs_spill_part_bytes(p: *const RsSpillSet, part: u32) -> u64 {
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nbytes[part as usize]
}
pub unsafe fn sift_rs_spill_total_records(p: *const RsSpillSet) -> u64 {
    unsafe { (*p).nrec.iter().sum() }
}
pub unsafe fn sift_rs_spill_total_bytes(p: *const RsSpillSet) -> u64 {
    unsafe { (*p.cast::<RsSpillSet>()).nbytes.iter().sum() }
}
pub unsafe fn sift_rs_spill_stage_bytes(p: *const RsSpillSet) -> u64 {
    if p.is_null() {
        return 0;
    }
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    let active = s.stage.iter().filter(|st| st.is_some()).count() as u64;
    active * (8 + SPILL_STAGE_BYTES as u64)
}
pub unsafe fn sift_rs_spill_mem_bytes(p: *const RsSpillSet) -> u64 {
    if p.is_null() {
        return 0;
    }
    let s = unsafe { &*p };
    let open_files = s.file.iter().flatten().count() as u64;
    let hdr = 72u64 + u64::from(s.nparts) * (size_of::<usize>() as u64 + 16);
    hdr + open_files * 8192 + unsafe { sift_rs_spill_stage_bytes(p.cast()) }
}
