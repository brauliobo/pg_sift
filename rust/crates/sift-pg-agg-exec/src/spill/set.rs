use crate::c::{sift_host_buffile_close, sift_host_buffile_create_temp};
use crate::consts::SIFT_SPILL_MIN_PARTS;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
const SIFT_SPILL_CHECK_EVERY: u32 = 1024;
const SPILL_LONG: u32 = 127;
const SPILL_HDR_MAX: usize = 1 + 4 + 8;
const SPILL_STAGE_BYTES: usize = 8 * 1024;
const SPILL_STAGE_SLOTS: usize = 4;
use crate::leaf::buffile_read_maybe_eof;
pub use sift_pg_base::abi::consts::SEEK_SET;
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
    file: Vec<*mut HostBufFile>,
    stage: [Option<SpillStage>; SPILL_STAGE_SLOTS],
    nrec: Vec<u64>,
    nbytes: Vec<u64>,
}
impl Drop for RsSpillSet {
    fn drop(&mut self) {
        for p in 0..self.nparts as usize {
            if !self.file[p].is_null() {
                unsafe { sift_host_buffile_close(self.file[p]) };
                self.file[p] = ptr::null_mut();
            }
        }
        for slot in &mut self.stage {
            *slot = None;
        }
    }
}
pub(crate) fn temp_file() -> Result<*mut HostBufFile, sift_host::SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, err| unsafe {
        sift_host_buffile_create_temp(false, output, err)
    })
}
pub(crate) unsafe fn rewind_file(file: *mut HostBufFile) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::c::buffile_seek(file, 0, 0, SEEK_SET) }
}
pub(crate) unsafe fn write_slice<T>(
    file: *mut HostBufFile,
    values: &[T],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::c::buffile_write(file, values.as_ptr().cast(), core::mem::size_of_val(values))
    }
}
pub(crate) unsafe fn read_slice<T>(
    file: *mut HostBufFile,
    values: &mut [T],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::c::buffile_read_exact(
            file,
            values.as_mut_ptr().cast(),
            core::mem::size_of_val(values),
        )
    }
}
unsafe extern "C" {
    fn sift_pg_spill_write(
        file: *mut HostBufFile,
        part: u32,
        nparts: u32,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
impl RsSpillSet {
    fn write_part(
        &mut self,
        part: u32,
        hdr: &[u8],
        body: *const u8,
        body_len: usize,
    ) -> Result<(), sift_host::SiftError> {
        let p = part as usize;
        if self.file[p].is_null() {
            self.file[p] = temp_file()?;
        }
        let write = |data, len| unsafe {
            sift_pg_base::host_result!(sift_pg_spill_write(
                self.file[p],
                part,
                self.nparts,
                data,
                len
            ))
        };
        if !hdr.is_empty() {
            write(hdr.as_ptr(), hdr.len())?;
        }
        if body_len > 0 {
            write(body, body_len)?;
        }
        Ok(())
    }
    fn flush_slot(&mut self, slot_idx: usize) -> Result<(), sift_host::SiftError> {
        if let Some(st_buf) = self.stage[slot_idx].take() {
            let used = st_buf.used;
            let part = st_buf.part;
            let res = if used > 0 {
                self.write_part(part, &st_buf.bytes[..used], ptr::null(), 0)
            } else {
                Ok(())
            };
            self.stage[slot_idx] = Some(SpillStage {
                part,
                used: 0,
                bytes: st_buf.bytes,
            });
            return res;
        }
        Ok(())
    }
}
pub fn sift_spill_nparts(expect_bytes: u64, budget_bytes: u64) -> u32 {
    let want = expect_bytes
        .checked_div(budget_bytes)
        .map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
    let mut n = SIFT_SPILL_MIN_PARTS;
    while n < SIFT_SPILL_MAX_PARTS && u64::from(n) < want.saturating_mul(2) {
        n <<= 1;
    }
    n
}
pub unsafe fn sift_rs_spill_create(cx: *mut HostMemCtx, nparts: u32) -> *mut c_void {
    let np = nparts as usize;
    let s = Box::new(RsSpillSet {
        cx,
        nparts,
        ops: 0,
        file: vec![ptr::null_mut(); np],
        stage: [None, None, None, None],
        nrec: vec![0; np],
        nbytes: vec![0; np],
    });
    Box::into_raw(s).cast()
}
pub unsafe fn sift_rs_spill_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RsSpillSet>()) });
    }
}
pub unsafe fn sift_rs_spill_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        let mut s = unsafe { Box::from_raw(p.cast::<RsSpillSet>()) };
        s.file.fill(ptr::null_mut());
        drop(s);
    }
}
pub unsafe extern "C" fn sift_rs_spill_nparts_of(p: *const c_void) -> u32 {
    unsafe { (*p.cast::<RsSpillSet>()).nparts }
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
    unsafe { crate::common::status(spill_put(p, part, tag, bytes, len, check_int), err) }
}
pub(crate) unsafe fn spill_put(
    p: *mut c_void,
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
            s.stage[slot_idx] = Some(SpillStage {
                part,
                used: 0,
                bytes: Box::new([0u8; SPILL_STAGE_BYTES]),
            });
        }
        let len_u = len as usize;
        let need_flush = match &s.stage[slot_idx] {
            Some(b) => {
                b.part != part
                    || len_u > SPILL_STAGE_BYTES - hn
                    || b.used + hn + len_u > SPILL_STAGE_BYTES
            }
            None => false,
        };
        if need_flush {
            s.flush_slot(slot_idx)?;
        }
        if len_u > SPILL_STAGE_BYTES - hn {
            if let Some(b) = &mut s.stage[slot_idx] {
                b.part = part;
            }
            s.write_part(part, &hdr[..hn], bytes, len_u)?;
        } else if let Some(b) = &mut s.stage[slot_idx] {
            b.part = part;
            b.bytes[b.used..b.used + hn].copy_from_slice(&hdr[..hn]);
            if len_u > 0 {
                let src = core::slice::from_raw_parts(bytes, len_u);
                b.bytes[b.used + hn..b.used + hn + len_u].copy_from_slice(src);
            }
            b.used += hn + len_u;
        }
        s.nrec[part as usize] += 1;
        s.nbytes[part as usize] += (hn + len_u) as u64;
        Ok(())
    }
}
pub(crate) unsafe fn spill_flush(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    for i in 0..SPILL_STAGE_SLOTS {
        if let Some(b) = s.stage[i].take()
            && b.used > 0
        {
            s.write_part(b.part, &b.bytes[..b.used], ptr::null(), 0)?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn spill_rewind(p: *mut c_void, part: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
        if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part)
            && let Some(b) = s.stage[slot_idx].take()
            && b.used > 0
        {
            s.write_part(b.part, &b.bytes[..b.used], ptr::null(), 0)?;
        }
        let bf = s.file[part as usize];
        if !bf.is_null() {
            rewind_file(bf)?;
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
        crate::common::status(
            spill_get(SpillSetGetArgs {
                p,
                part,
                tag_out,
                buf_io,
                cap_io,
                len_out,
                found_out,
                check_int,
            }),
            err,
        )
    }
}
pub(crate) struct SpillSetGetArgs {
    pub(crate) p: *mut c_void,
    pub(crate) part: u32,
    pub(crate) tag_out: *mut u64,
    pub(crate) buf_io: *mut *mut u8,
    pub(crate) cap_io: *mut u32,
    pub(crate) len_out: *mut u32,
    pub(crate) found_out: *mut bool,
    pub(crate) check_int: *mut bool,
}
pub(crate) unsafe fn spill_get(
    SpillSetGetArgs {
        p,
        part,
        tag_out,
        buf_io,
        cap_io,
        len_out,
        found_out,
        check_int,
    }: SpillSetGetArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        s.ops = s.ops.wrapping_add(1);
        *check_int = s.ops.is_multiple_of(SIFT_SPILL_CHECK_EVERY);
        *found_out = false;
        let bf = s.file[part as usize];
        if bf.is_null() {
            return Ok(());
        }
        let (mut first, mut nread) = (0u8, 0usize);
        buffile_read_maybe_eof(bf, &mut first, 1, true, &mut nread)?;
        if nread == 0 {
            return Ok(());
        }
        let mut n = u32::from(first >> 1);
        if n == SPILL_LONG {
            let mut lb = [0u8; 4];
            read_slice(bf, &mut lb)?;
            n = u32::from_ne_bytes(lb);
        }
        let mut tag = 0u64;
        if (first & 1) != 0 {
            let mut tb = [0u8; 8];
            read_slice(bf, &mut tb)?;
            tag = u64::from_ne_bytes(tb);
        }
        *tag_out = tag;
        let cur_cap = *cap_io;
        if n > cur_cap {
            let ncap = u64::from(n)
                .max(u64::from(cur_cap).saturating_mul(2))
                .min(u64::from(u32::MAX)) as usize;
            let old_buf = *buf_io;
            sift_pg_base::guard::free_opt(old_buf);
            *buf_io = ptr::null_mut();
            *cap_io = 0;
            let nb = crate::abi::vec::allocate(s.cx, ncap, 8, false)?.cast::<u8>();
            *buf_io = nb;
            *cap_io = ncap as u32;
        }
        if n > 0 {
            sift_pg_base::c::buffile_read_exact(bf, *buf_io, n as usize)?;
        }
        *len_out = n;
        *found_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_spill_drop_part(p: *mut c_void, part: u32) {
    unsafe {
        let s = &mut *p.cast::<RsSpillSet>();
        let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
        if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part) {
            s.stage[slot_idx] = None;
        }
        let idx = part as usize;
        if !s.file[idx].is_null() {
            sift_host_buffile_close(s.file[idx]);
            s.file[idx] = ptr::null_mut();
        }
    }
}
pub unsafe fn sift_rs_spill_part_records(p: *const c_void, part: u32) -> u64 {
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nrec[part as usize]
}
pub unsafe fn sift_rs_spill_part_bytes(p: *const c_void, part: u32) -> u64 {
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nbytes[part as usize]
}
pub unsafe fn sift_rs_spill_total_records(p: *const c_void) -> u64 {
    unsafe { (*p.cast::<RsSpillSet>()).nrec.iter().sum() }
}
pub unsafe fn sift_rs_spill_total_bytes(p: *const c_void) -> u64 {
    unsafe { (*p.cast::<RsSpillSet>()).nbytes.iter().sum() }
}
pub unsafe fn sift_rs_spill_stage_bytes(p: *const c_void) -> u64 {
    if p.is_null() {
        return 0;
    }
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    let active = s.stage.iter().filter(|st| st.is_some()).count() as u64;
    active * (8 + SPILL_STAGE_BYTES as u64)
}
pub unsafe fn sift_rs_spill_mem_bytes(p: *const c_void) -> u64 {
    unsafe {
        if p.is_null() {
            return 0;
        }
        let s = &*p.cast::<RsSpillSet>();
        let open_files = s.file.iter().filter(|f| !f.is_null()).count() as u64;
        let hdr = 72u64 + u64::from(s.nparts) * (size_of::<usize>() as u64 + 16);
        hdr + open_files * 8192 + sift_rs_spill_stage_bytes(p)
    }
}
