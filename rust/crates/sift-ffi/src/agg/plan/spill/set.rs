//! Live C-ABI exports for `src/agg/ht/spill.h` (core spill set & write path).
//!
//! Paired with `ht_spill_iter.rs` (pull iterator, recursive re-partitioning, and bsort fallback).
//! Replaces `src/agg/ht/spill.c` (876 LOC).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_ht::spill_plan::{
    SPILL_DEPTH_MAX, SPILL_FILE_BYTES, SPILL_PARTS_MAX, spill_part_of, spill_rec_hash,
    spill_rec_len, spill_root_partitions, spill_stage_cap_bytes,
};

use crate::guard::opt_slice;

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_write,
};
#[cfg(not(feature = "host-pg"))]
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftRecMerge};
use crate::flip5_agg_exec::{CSiftRadixShape, CSiftRecBuf, CSiftSaltedHT};
use crate::r3_core_ffi::st_try;

pub(crate) const SIFT_SPILL_PARTS: usize = SPILL_PARTS_MAX;
pub(crate) const SIFT_SPILL_MAX_DEPTH: usize = SPILL_DEPTH_MAX;
pub(crate) use sift_abi::pg::BLCKSZ;
pub(crate) const SIFT_HT_MIN_SLOTS: u32 = 64;

pub(crate) type SiftRecPutFn = unsafe extern "C" fn(*mut c_void, u64, *const u8, u32);
pub(crate) type BsortCmpFn =
    unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> i32;

#[cfg(feature = "host-pg")]
pub(crate) use crate::agg::plan::spill::ht_pg::{
    r3_bsort_begin_raw as sift_r3_bsort_begin_raw, r3_bsort_end as sift_r3_bsort_end,
    r3_bsort_finish as sift_r3_bsort_finish, r3_bsort_next_raw as sift_r3_bsort_next_raw,
    r3_bsort_put_raw as sift_r3_bsort_put_raw,
    r3_buffile_read_maybe_eof as sift_r3_buffile_read_maybe_eof,
    r3_buffile_seek_block as sift_r3_buffile_seek_block, r3_buffile_tell as sift_r3_buffile_tell,
    r3_rec_distinct_count as sift_r3_rec_distinct_count, r3_rec_flush_ht as sift_r3_rec_flush_ht,
    r3_rec_merge as sift_r3_rec_merge, r3_rec_merge_state as sift_r3_rec_merge_state,
    r3_rec_table_init as sift_r3_rec_table_init, r3_shape_held as sift_r3_shape_held,
    r3_shape_part_begin as sift_r3_shape_part_begin,
    r3_spill_phase_visit as sift_r3_spill_phase_visit,
};

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    pub(crate) fn sift_r3_buffile_tell(f: *mut HostBufFile, fn_out: *mut i32, off_out: *mut i64);
    pub(crate) fn sift_r3_buffile_read_maybe_eof(
        f: *mut HostBufFile,
        dst: *mut u8,
        len: usize,
        eof_ok: bool,
        nread_out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_buffile_seek_block(
        f: *mut HostBufFile,
        blknum: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_rec_flush_ht(
        ht: *const CSiftSaltedHT,
        shape: *const CSiftRadixShape,
        buf: *mut CSiftRecBuf,
        put: SiftRecPutFn,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_rec_table_init(
        ht: *mut CSiftSaltedHT,
        slots: u32,
        shape: *const CSiftRadixShape,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_rec_merge(
        m: *mut CSiftRecMerge,
        rec: *const u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_rec_merge_state(
        m: *mut CSiftRecMerge,
        rec: *const u8,
        slot_out: *mut *mut CSiftAggSlot64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_rec_distinct_count(
        m: *mut CSiftRecMerge,
        slot: *mut CSiftAggSlot64,
        count: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_shape_part_begin(
        sh: *const CSiftRadixShape,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_shape_held(
        sh: *const CSiftRadixShape,
        held_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_bsort_begin_raw(
        cxt: *mut HostMemCtx,
        budget: u64,
        cmp: BsortCmpFn,
        arg: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_bsort_put_raw(
        bs: *mut c_void,
        hash: u64,
        rec: *const u8,
        len: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_bsort_finish(bs: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_r3_bsort_next_raw(
        bs: *mut c_void,
        rec_out: *mut *const u8,
        len_out: *mut u32,
        found_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_bsort_end(bs: *mut c_void);
    pub(crate) fn sift_r3_spill_phase_visit(is_read: bool);
}

#[inline]
const fn spill_partitions(budget: u64) -> u32 {
    spill_root_partitions(budget)
}

#[inline]
const fn spill_stage_cap(budget: u64, nparts: u32) -> u32 {
    spill_stage_cap_bytes(budget, nparts)
}

#[inline]
fn part_of(hash: u64, depth: u8, nparts: u32) -> usize {
    spill_part_of(hash, depth, nparts)
}

#[inline]
pub(crate) unsafe fn rec_hash(rec: *const u8) -> u64 {
    // SAFETY: record header is at least 16 bytes with hash at offset 8.
    spill_rec_hash(unsafe { opt_slice(rec, 16) })
}

#[inline]
pub(crate) unsafe fn rec_len(rec: *const u8) -> u32 {
    // SAFETY: record header starts with 4-byte native-endian length.
    spill_rec_len(unsafe { opt_slice(rec, 4) })
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SpillChunk {
    pub(crate) fn_: i32,
    pub(crate) len: u32,
    pub(crate) off: i64,
}

#[derive(Debug)]
pub(crate) struct SpillSet {
    pub(crate) depth: u8,
    pub(crate) nparts: u32,
    pub(crate) stage_cap: usize,
    pub(crate) parent_records: u64,
    pub(crate) per_part: bool,
    pub(crate) file: *mut HostBufFile,
    pub(crate) files: Vec<*mut HostBufFile>,
    pub(crate) records: [u64; SIFT_SPILL_PARTS],
    pub(crate) tail_fn: [i32; SIFT_SPILL_PARTS],
    pub(crate) tail_off: [i64; SIFT_SPILL_PARTS],
    pub(crate) stage: Vec<Vec<u8>>,
    pub(crate) sealed: bool,
}

impl SpillSet {
    pub(crate) fn new(depth: u32, nparts: u32, stage_cap: u32) -> Self {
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

    pub(crate) fn write_chunk(
        &mut self,
        p: usize,
        data: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if data.is_empty() {
            return SiftStatus::Ok;
        }
        if self.file.is_null() {
            // SAFETY: `sift_host_buffile_create_temp` is `SIFT_HOST_TRY`-wrapped.
            st_try!(unsafe { sift_host_buffile_create_temp(false, &mut self.file, err) });
            *open_files += 1;
        }
        let (mut fn_, mut off) = (0i32, 0i64);
        // SAFETY: `self.file` is valid.
        unsafe { sift_r3_buffile_tell(self.file, &mut fn_, &mut off) };
        let prev = SpillChunk {
            fn_: self.tail_fn[p],
            len: data.len() as u32,
            off: self.tail_off[p],
        };
        // SAFETY: `self.file` and `prev` are valid.
        st_try!(unsafe {
            sift_host_buffile_write(
                self.file,
                (&prev as *const SpillChunk).cast::<u8>(),
                size_of::<SpillChunk>(),
                err,
            )
        });
        // SAFETY: `self.file` and `data` are valid.
        st_try!(unsafe { sift_host_buffile_write(self.file, data.as_ptr(), data.len(), err) });
        self.tail_fn[p] = fn_;
        self.tail_off[p] = off;
        *bytes += size_of::<SpillChunk>() as u64 + data.len() as u64;
        SiftStatus::Ok
    }

    pub(crate) fn stage_flush(
        &mut self,
        p: usize,
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if self.per_part || self.stage[p].is_empty() {
            return SiftStatus::Ok;
        }
        let mut buf = core::mem::take(&mut self.stage[p]);
        let st = self.write_chunk(p, &buf, open_files, bytes, err);
        buf.clear();
        self.stage[p] = buf;
        st
    }

    pub(crate) fn put_part(
        &mut self,
        p: usize,
        rec: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        self.records[p] += 1;
        if self.per_part {
            if self.files[p].is_null() {
                // SAFETY: `sift_host_buffile_create_temp` is `SIFT_HOST_TRY`-wrapped.
                st_try!(unsafe { sift_host_buffile_create_temp(false, &mut self.files[p], err) });
                *open_files += 1;
            }
            // SAFETY: `self.files[p]` and `rec` are valid.
            st_try!(unsafe {
                sift_host_buffile_write(self.files[p], rec.as_ptr(), rec.len(), err)
            });
            *bytes += rec.len() as u64;
            return SiftStatus::Ok;
        }
        if rec.len() > self.stage_cap {
            st_try!(self.stage_flush(p, open_files, bytes, err));
            return self.write_chunk(p, rec, open_files, bytes, err);
        }
        if self.stage[p].len() + rec.len() > self.stage_cap {
            st_try!(self.stage_flush(p, open_files, bytes, err));
        }
        if self.stage[p].capacity() < self.stage_cap {
            let need = self.stage_cap - self.stage[p].len();
            self.stage[p].reserve_exact(need);
        }
        self.stage[p].extend_from_slice(rec);
        SiftStatus::Ok
    }

    pub(crate) fn put(
        &mut self,
        hash: u64,
        rec: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let p = part_of(hash, self.depth, self.nparts);
        self.put_part(p, rec, open_files, bytes, err)
    }

    pub(crate) fn flush(
        &mut self,
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        for p in 0..self.nparts as usize {
            st_try!(self.stage_flush(p, open_files, bytes, err));
            if !self.per_part {
                self.stage[p] = Vec::new();
            }
        }
        SiftStatus::Ok
    }

    pub(crate) fn seal(
        &mut self,
        open_files: &mut u32,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let st = self.flush(open_files, bytes, err);
        if st == SiftStatus::Ok {
            self.sealed = true;
        }
        st
    }

    pub(crate) fn close_files(&mut self, open_files: &mut u32) {
        if self.per_part {
            for f in &mut self.files {
                if !f.is_null() {
                    // SAFETY: closes owned temporary `HostBufFile`.
                    unsafe { sift_host_buffile_close(*f) };
                    *f = ptr::null_mut();
                    *open_files = open_files.saturating_sub(1);
                }
            }
            self.files.clear();
        }
        self.stage.clear();
        if !self.file.is_null() {
            // SAFETY: closes owned temporary `HostBufFile`.
            unsafe { sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
            *open_files = open_files.saturating_sub(1);
        }
    }
}

#[derive(Debug)]
pub(crate) struct SortRun {
    pub(crate) sort: *mut c_void,
    pub(crate) shape: *const CSiftRadixShape,
    pub(crate) dist: bool,
    pub(crate) pending: bool,
}

/// Rust implementation of `struct SiftGroupSpill`.
#[derive(Debug)]
pub struct RsGroupSpill {
    pub(crate) shape: *const CSiftRadixShape,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) owned_slot: *mut c_void,
    pub(crate) top: Box<SpillSet>,
    pub(crate) open: [Option<Box<SpillSet>>; SIFT_SPILL_MAX_DEPTH + 1],
    pub(crate) run: Option<Box<SortRun>>,
    pub(crate) rec: CSiftRecBuf,
    pub(crate) bytes: u64,
    pub(crate) puts: u32,
    pub(crate) open_files: u32,
}

#[repr(C)]
pub(crate) struct PutArg {
    pub(crate) ss: *mut SpillSet,
    pub(crate) open_files: *mut u32,
    pub(crate) bytes: *mut u64,
    pub(crate) fixed_part: i32,
    pub(crate) err: *mut SiftErrBuf,
    pub(crate) status: SiftStatus,
}

pub(crate) unsafe extern "C" fn put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    // SAFETY: `arg` points to stack-allocated `PutArg`.
    let a = unsafe { &mut *arg.cast::<PutArg>() };
    if a.status != SiftStatus::Ok {
        return;
    }
    // SAFETY: `rec` points to `len` readable bytes.
    let slice = unsafe { slice::from_raw_parts(rec, len as usize) };
    // SAFETY: `a.ss`, `a.open_files`, and `a.bytes` are valid disjoint pointers.
    let (ss, open_files, bytes) = unsafe { (&mut *a.ss, &mut *a.open_files, &mut *a.bytes) };
    a.status = if a.fixed_part >= 0 {
        ss.put_part(a.fixed_part as usize, slice, open_files, bytes, a.err)
    } else {
        ss.put(hash, slice, open_files, bytes, a.err)
    };
}

/// Pure buffer-size estimate (`sift_gspill_buffer_bytes`).
pub extern "C" fn sift_gspill_buffer_bytes(budget: u64) -> u64 {
    let nparts = spill_partitions(budget);
    if nparts <= 32 {
        u64::from(nparts) * SPILL_FILE_BYTES
    } else {
        u64::from(nparts) * u64::from(spill_stage_cap(budget, nparts)) + SPILL_FILE_BYTES
    }
}

/// Allocates a new `RsGroupSpill` handle (`sift_rs_gspill_new`).
///
/// # Safety
/// `shape` and `cxt` must be valid pointers.
pub(crate) unsafe fn gspill_new_inner(
    shape: *const CSiftRadixShape,
    cxt: *mut HostMemCtx,
    buffer_budget: u64,
) -> *mut c_void {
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
    Box::into_raw(sp).cast::<c_void>()
}

/// Stores the `SiftRsOwned` slot on `sp`.
///
/// # Safety
/// `sp` must be a valid `RsGroupSpill` pointer.
pub(crate) unsafe fn gspill_set_owned_inner(sp: *mut c_void, slot: *mut c_void) {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).owned_slot = slot };
}

pub(crate) unsafe fn gspill_cxt_inner(sp: *const c_void) -> *mut HostMemCtx {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).cxt }
}

pub(crate) unsafe fn gspill_owned_inner(sp: *const c_void) -> *mut c_void {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).owned_slot }
}

pub(crate) unsafe fn gspill_drop_mem_inner(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsGroupSpill>()) });
    }
}

pub(crate) unsafe fn gspill_close_inner(sp: *mut c_void) {
    // SAFETY: `sp` is valid.
    let s = unsafe { &mut *sp.cast::<RsGroupSpill>() };
    if let Some(run) = s.run.take()
        && !run.sort.is_null()
    {
        // SAFETY: `run.sort` is valid.
        unsafe { sift_r3_bsort_end(run.sort) };
    }
    for sub in &mut s.open {
        if let Some(ss) = sub.as_mut() {
            ss.close_files(&mut s.open_files);
        }
        *sub = None;
    }
    s.top.close_files(&mut s.open_files);
}

unsafe fn flush_ht_into_spill(
    s: &mut RsGroupSpill,
    ht: *const CSiftSaltedHT,
    fixed_part: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pa = PutArg {
        ss: &mut *s.top,
        open_files: &mut s.open_files,
        bytes: &mut s.bytes,
        fixed_part,
        err,
        status: SiftStatus::Ok,
    };
    // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
    st_try!(unsafe {
        sift_r3_rec_flush_ht(
            ht,
            s.shape,
            &mut s.rec,
            put_cb,
            (&mut pa as *mut PutArg).cast(),
            err,
        )
    });
    pa.status
}

/// Flushes every group of `ht` into `sp` (`sift_rs_gspill_put_ht`).
///
/// # Safety
/// `sp`, `ht`, and `err` must be valid pointers.
pub(crate) unsafe fn gspill_put_ht_inner(
    sp: *mut c_void,
    ht: *const CSiftSaltedHT,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sp` is valid.
    let s = unsafe { &mut *sp.cast::<RsGroupSpill>() };
    // SAFETY: `ht` and `err` are valid.
    st_try!(unsafe { flush_ht_into_spill(s, ht, -1, err) });
    s.puts += 1;
    SiftStatus::Ok
}

pub(crate) unsafe fn gspill_put_bucket_ht_inner(
    sp: *mut c_void,
    bucket: u32,
    ht: *const CSiftSaltedHT,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sp` is valid.
    let s = unsafe { &mut *sp.cast::<RsGroupSpill>() };
    let part = (bucket & (s.top.nparts - 1)) as usize;
    // SAFETY: `ht` and `err` are valid.
    st_try!(unsafe { flush_ht_into_spill(s, ht, part as i32, err) });
    st_try!(
        s.top
            .stage_flush(part, &mut s.open_files, &mut s.bytes, err)
    );
    if !s.top.per_part {
        s.top.stage[part] = Vec::new();
    }
    s.puts += 1;
    SiftStatus::Ok
}

pub(crate) unsafe fn gspill_flush_inner(sp: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sp` is valid.
    let s = unsafe { &mut *sp.cast::<RsGroupSpill>() };
    s.top.flush(&mut s.open_files, &mut s.bytes, err)
}

/// Returns partition count (`sift_gspill_nparts`).
///
/// # Safety
/// `sp` must be a valid `RsGroupSpill` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_nparts(sp: *const c_void) -> u32 {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).top.nparts }
}

/// Returns spilled bytes (`sift_gspill_bytes`).
///
/// # Safety
/// `sp` must be a valid `RsGroupSpill` pointer.
pub unsafe extern "C" fn sift_gspill_bytes(sp: *const c_void) -> u64 {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).bytes }
}

/// Returns spill flush count (`sift_gspill_puts`).
///
/// # Safety
/// `sp` must be a valid `RsGroupSpill` pointer.
pub unsafe extern "C" fn sift_gspill_puts(sp: *const c_void) -> u32 {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<RsGroupSpill>()).puts }
}
