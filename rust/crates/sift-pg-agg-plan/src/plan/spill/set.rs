use crate::c::sift_host_buffile_close;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostBufFile, HostMemCtx};
use sift_host::SiftError;
use sift_ht::spill_plan::{
    SPILL_DEPTH_MAX, SPILL_FILE_BYTES, SPILL_PARTS_MAX, spill_part_of, spill_rec_hash,
    spill_rec_len, spill_root_partitions, spill_stage_cap_bytes,
};
use sift_pg_agg_abi::vector::{CSiftRadixShape, CSiftRecBuf, CSiftSaltedHT};
use sift_pg_base::pg::{pg_try_call, server};
pub const SIFT_SPILL_PARTS: usize = SPILL_PARTS_MAX;
pub const SIFT_SPILL_MAX_DEPTH: usize = SPILL_DEPTH_MAX;
pub use sift_abi::pg::BLCKSZ;
pub use sift_pg_agg_exec::consts::SIFT_HT_MIN_SLOTS;
pub type SiftRecPutFn = unsafe extern "C" fn(*mut c_void, u64, *const u8, u32);
pub type BsortCmpFn =
    unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> i32;
pub use crate::plan::order::bsort::sift_bsort_end as sift_r3_bsort_end;
pub use crate::plan::spill::ht::{
    bsort_begin_raw as sift_r3_bsort_begin_raw, bsort_finish as sift_r3_bsort_finish,
    bsort_next_raw as sift_r3_bsort_next_raw, bsort_put_raw as sift_r3_bsort_put_raw,
    buffile_read_maybe_eof as sift_r3_buffile_read_maybe_eof,
    buffile_seek_block as sift_r3_buffile_seek_block, buffile_tell as sift_r3_buffile_tell,
    rec_distinct_count as sift_r3_rec_distinct_count, rec_flush_ht as sift_r3_rec_flush_ht,
    rec_merge as sift_r3_rec_merge, rec_merge_state as sift_r3_rec_merge_state,
    rec_table_init as sift_r3_rec_table_init, shape_held as sift_r3_shape_held,
    shape_part_begin as sift_r3_shape_part_begin, spill_phase_visit as sift_r3_spill_phase_visit,
};
#[inline]
pub(super) fn bf_write(f: *mut HostBufFile, ptr: *const u8, len: usize) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| server::BufFileWrite(f, ptr, len)) }
}
#[inline]
const fn spill_partitions(budget: u64) -> u32 {
    spill_root_partitions(budget)
}
#[inline]
const fn spill_stage_cap(budget: u64, nparts: u32) -> u32 {
    spill_stage_cap_bytes(budget, nparts)
}
use self::spill_part_of as part_of;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SpillChunk {
    pub fn_: i32,
    pub len: u32,
    pub off: i64,
}
#[derive(Debug)]
pub struct SpillSet {
    pub depth: u8,
    pub nparts: u32,
    pub stage_cap: usize,
    pub parent_records: u64,
    pub per_part: bool,
    pub file: *mut HostBufFile,
    pub files: Vec<*mut HostBufFile>,
    pub records: [u64; SIFT_SPILL_PARTS],
    pub tail_fn: [i32; SIFT_SPILL_PARTS],
    pub tail_off: [i64; SIFT_SPILL_PARTS],
    pub stage: Vec<Vec<u8>>,
    pub sealed: bool,
}
impl SpillSet {
    pub fn new(depth: u32, nparts: u32, stage_cap: u32) -> Self {
        let per_part = nparts <= 32;
        Self {
            depth: depth as u8,
            nparts,
            stage_cap: stage_cap as usize,
            parent_records: 0,
            per_part,
            file: ptr::null_mut(),
            files: if per_part {
                vec![ptr::null_mut(); nparts as usize]
            } else {
                Vec::new()
            },
            records: [0u64; SIFT_SPILL_PARTS],
            tail_fn: [-1i32; SIFT_SPILL_PARTS],
            tail_off: [0i64; SIFT_SPILL_PARTS],
            stage: if per_part {
                Vec::new()
            } else {
                (0..nparts as usize).map(|_| Vec::new()).collect()
            },
            sealed: false,
        }
    }
    pub fn write_chunk(
        &mut self,
        p: usize,
        data: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        if self.file.is_null() {
            self.file = bf_create_temp()?;
            *open_files += 1;
        }
        let (mut fn_, mut off) = (0i32, 0i64);
        unsafe { sift_r3_buffile_tell(self.file, &mut fn_, &mut off) };
        let prev = SpillChunk {
            fn_: self.tail_fn[p],
            len: data.len() as u32,
            off: self.tail_off[p],
        };
        bf_write(
            self.file,
            (&raw const prev).cast::<u8>(),
            size_of::<SpillChunk>(),
        )?;
        bf_write(self.file, data.as_ptr(), data.len())?;
        self.tail_fn[p] = fn_;
        self.tail_off[p] = off;
        *bytes += size_of::<SpillChunk>() as u64 + data.len() as u64;
        Ok(())
    }
    pub fn stage_flush(
        &mut self,
        p: usize,
        open_files: &mut u32,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        if self.per_part || self.stage[p].is_empty() {
            return Ok(());
        }
        let mut buf = core::mem::take(&mut self.stage[p]);
        let res = self.write_chunk(p, &buf, open_files, bytes);
        buf.clear();
        self.stage[p] = buf;
        res
    }
    pub fn put_part(
        &mut self,
        p: usize,
        rec: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        self.records[p] += 1;
        if self.per_part {
            if self.files[p].is_null() {
                self.files[p] = bf_create_temp()?;
                *open_files += 1;
            }
            bf_write(self.files[p], rec.as_ptr(), rec.len())?;
            *bytes += rec.len() as u64;
            return Ok(());
        }
        if rec.len() > self.stage_cap {
            self.stage_flush(p, open_files, bytes)?;
            return self.write_chunk(p, rec, open_files, bytes);
        }
        if self.stage[p].len() + rec.len() > self.stage_cap {
            self.stage_flush(p, open_files, bytes)?;
        }
        if self.stage[p].capacity() < self.stage_cap {
            let need = self.stage_cap - self.stage[p].len();
            self.stage[p].reserve_exact(need);
        }
        self.stage[p].extend_from_slice(rec);
        Ok(())
    }
    pub fn put(
        &mut self,
        hash: u64,
        rec: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        let p = part_of(hash, self.depth, self.nparts);
        self.put_part(p, rec, open_files, bytes)
    }
    pub fn flush(&mut self, open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        for p in 0..self.nparts as usize {
            self.stage_flush(p, open_files, bytes)?;
            if !self.per_part {
                self.stage[p] = Vec::new();
            }
        }
        Ok(())
    }
    pub fn seal(&mut self, open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        self.flush(open_files, bytes)?;
        self.sealed = true;
        Ok(())
    }
    pub fn close_files(&mut self, open_files: &mut u32) {
        if self.per_part {
            for f in &mut self.files {
                if !f.is_null() {
                    unsafe { sift_host_buffile_close(*f) };
                    *f = ptr::null_mut();
                    *open_files = open_files.saturating_sub(1);
                }
            }
            self.files.clear();
        }
        self.stage.clear();
        if !self.file.is_null() {
            unsafe { sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
            *open_files = open_files.saturating_sub(1);
        }
    }
}
#[derive(Debug)]
pub struct SortRun {
    pub sort: *mut sift_abi::PgNode,
    pub shape: *const CSiftRadixShape,
    pub dist: bool,
    pub pending: bool,
}
#[derive(Debug)]
pub struct RsGroupSpill {
    pub shape: *const CSiftRadixShape,
    pub cxt: *mut HostMemCtx,
    pub owned_slot: *mut sift_abi::PgNode,
    pub top: Box<SpillSet>,
    pub open: [Option<Box<SpillSet>>; SIFT_SPILL_MAX_DEPTH + 1],
    pub run: Option<Box<SortRun>>,
    pub rec: CSiftRecBuf,
    pub bytes: u64,
    pub puts: u32,
    pub open_files: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct PutArg {
    pub ss: *mut SpillSet,
    pub open_files: *mut u32,
    pub bytes: *mut u64,
    pub fixed_part: i32,
    pub err: *mut Option<SiftError>,
}
pub unsafe extern "C" fn put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    unsafe {
        let a = &mut *arg.cast::<PutArg>();
        if (*a.err).is_some() {
            return;
        }
        let slice = slice::from_raw_parts(rec, len as usize);
        let (ss, open_files, bytes) = (&mut *a.ss, &mut *a.open_files, &mut *a.bytes);
        let res = if a.fixed_part >= 0 {
            ss.put_part(a.fixed_part as usize, slice, open_files, bytes)
        } else {
            ss.put(hash, slice, open_files, bytes)
        };
        if let Err(e) = res {
            *a.err = Some(e);
        }
    }
}
pub fn sift_gspill_buffer_bytes(budget: u64) -> u64 {
    let nparts = spill_partitions(budget);
    if nparts <= 32 {
        u64::from(nparts) * SPILL_FILE_BYTES
    } else {
        u64::from(nparts) * u64::from(spill_stage_cap(budget, nparts)) + SPILL_FILE_BYTES
    }
}
pub unsafe fn gspill_new_inner(
    shape: *const CSiftRadixShape,
    cxt: *mut HostMemCtx,
    buffer_budget: u64,
) -> *mut sift_abi::PgNode {
    let nparts = spill_partitions(buffer_budget);
    let stage_cap = spill_stage_cap(buffer_budget, nparts);
    let sp = Box::new(RsGroupSpill {
        shape,
        cxt,
        owned_slot: ptr::null_mut(),
        top: Box::new(SpillSet::new(0, nparts, stage_cap)),
        open: [const { None }; SIFT_SPILL_MAX_DEPTH + 1],
        run: None,
        rec: CSiftRecBuf {
            p: ptr::null_mut(),
            cap: 0,
        },
        bytes: 0,
        puts: 0,
        open_files: 0,
    });
    Box::into_raw(sp).cast()
}
pub unsafe fn gspill_set_owned_inner(sp: *mut RsGroupSpill, slot: *mut sift_abi::HostSlot) {
    unsafe { (*sp).owned_slot = slot.cast() };
}
pub unsafe fn gspill_drop_mem_inner(p: *mut RsGroupSpill) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}
pub unsafe fn gspill_close_inner(sp: *mut RsGroupSpill) {
    unsafe {
        let s = &mut *sp;
        if let Some(run) = s.run.take()
            && !run.sort.is_null()
        {
            sift_r3_bsort_end(run.sort.cast());
        }
        for sub in &mut s.open {
            if let Some(ss) = sub.as_mut() {
                ss.close_files(&mut s.open_files);
            }
            *sub = None;
        }
        s.top.close_files(&mut s.open_files);
    }
}
unsafe fn flush_ht_into_spill(
    s: &mut RsGroupSpill,
    ht: *const CSiftSaltedHT,
    fixed_part: i32,
) -> Result<(), SiftError> {
    let mut cb_err = None;
    let mut pa = PutArg {
        ss: &mut *s.top,
        open_files: &mut s.open_files,
        bytes: &mut s.bytes,
        fixed_part,
        err: &raw mut cb_err,
    };
    unsafe { sift_r3_rec_flush_ht(ht, s.shape, &mut s.rec, put_cb, (&raw mut pa).cast()) }?;
    if let Some(e) = cb_err {
        return Err(e);
    }
    Ok(())
}
pub unsafe fn gspill_put_ht_inner(
    sp: *mut RsGroupSpill,
    ht: *const CSiftSaltedHT,
) -> Result<(), SiftError> {
    let s = unsafe { &mut *sp };
    unsafe { flush_ht_into_spill(s, ht, -1) }?;
    s.puts += 1;
    Ok(())
}
pub unsafe fn gspill_put_bucket_ht_inner(
    sp: *mut RsGroupSpill,
    bucket: u32,
    ht: *const CSiftSaltedHT,
) -> Result<(), SiftError> {
    let s = unsafe { &mut *sp };
    let part = (bucket & (s.top.nparts - 1)) as usize;
    unsafe { flush_ht_into_spill(s, ht, part as i32) }?;
    s.top.stage_flush(part, &mut s.open_files, &mut s.bytes)?;
    if !s.top.per_part {
        s.top.stage[part] = Vec::new();
    }
    s.puts += 1;
    Ok(())
}
pub unsafe fn gspill_flush_inner(sp: *mut RsGroupSpill) -> Result<(), SiftError> {
    let s = unsafe { &mut *sp };
    s.top.flush(&mut s.open_files, &mut s.bytes)
}
pub unsafe extern "C" fn sift_gspill_nparts(sp: *const sift_abi::handles::SiftGroupSpill) -> u32 {
    unsafe { (*sp.cast::<RsGroupSpill>()).top.nparts }
}
pub(super) fn bf_create_temp() -> Result<*mut HostBufFile, SiftError> {
    unsafe { pg_try_call(|| server::BufFileCreateTemp(false)) }
}
pub fn rec_hash(rec: &[u8]) -> u64 {
    spill_rec_hash(rec)
}
pub fn rec_len(rec: &[u8]) -> u32 {
    spill_rec_len(rec)
}
pub unsafe fn gspill_cxt_inner(sp: *const RsGroupSpill) -> *mut HostMemCtx {
    unsafe { (*sp).cxt }
}
pub unsafe fn gspill_owned_inner(sp: *const RsGroupSpill) -> *mut sift_abi::PgNode {
    unsafe { (*sp).owned_slot }
}
pub unsafe fn sift_gspill_bytes(sp: *const sift_abi::handles::SiftGroupSpill) -> u64 {
    unsafe { (*sp.cast::<RsGroupSpill>()).bytes }
}
pub unsafe fn sift_gspill_puts(sp: *const sift_abi::handles::SiftGroupSpill) -> u32 {
    unsafe { (*sp.cast::<RsGroupSpill>()).puts }
}
