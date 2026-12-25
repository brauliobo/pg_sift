//! Live C-ABI exports for `src/agg/spill.h`, replacing `src/agg/spill.c` (331 LOC).
//!
//! Pure Rust partitioned spill file engine (`RsSpillSet`) using `sift_host_buffile_*`
//! and a safe `SIFT_HOST_TRY`-wrapped `BufFileReadMaybeEOF` helper so zero `siglongjmp`
//! unwinds ever cross a Rust frame.

use crate::agg2_planner_ffi::host_spill::SIFT_SPILL_MAX_PARTS;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_free,
};

use super::{alloc_pg_bytes, set_err};

const SIFT_SPILL_MIN_PARTS: u32 = 16;
const SIFT_SPILL_CHECK_EVERY: u32 = 1024;
const SPILL_LONG: u32 = 127;
const SPILL_HDR_MAX: usize = 1 + 4 + 8;
const SPILL_STAGE_BYTES: usize = 8 * 1024;
const SPILL_STAGE_SLOTS: usize = 4;
pub(crate) const SEEK_SET: i32 = 0;

use crate::r3_aex_ffi::leaf::sift_agg1_buffile_read_maybe_eof;

#[derive(Debug)]
struct SpillStage {
    part: u32,
    used: usize,
    bytes: Box<[u8; SPILL_STAGE_BYTES]>,
}

/// Pure Rust partitioned spill file manager (`SiftSpillSet`).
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
                // SAFETY: closes owned temporary `HostBufFile`.
                unsafe { sift_host_buffile_close(self.file[p]) };
                self.file[p] = ptr::null_mut();
            }
        }
        for slot in &mut self.stage {
            *slot = None;
        }
    }
}

impl RsSpillSet {
    fn write_part(
        &mut self,
        part: u32,
        hdr: &[u8],
        body: *const u8,
        body_len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let p = part as usize;
        if self.file[p].is_null() {
            let mut bf = ptr::null_mut();
            // SAFETY: creates temp BufFile inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut bf, err) };
            if !st.is_ok() {
                return st;
            }
            self.file[p] = bf;
        }
        if !hdr.is_empty() {
            // SAFETY: writes header bytes inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_write(self.file[p], hdr.as_ptr(), hdr.len(), err) };
            if !st.is_ok() {
                return st;
            }
        }
        if body_len > 0 {
            // SAFETY: writes body bytes inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_write(self.file[p], body, body_len, err) };
            if !st.is_ok() {
                return st;
            }
        }
        SiftStatus::Ok
    }

    fn flush_slot(&mut self, slot_idx: usize, err: *mut SiftErrBuf) -> SiftStatus {
        if let Some(st_buf) = self.stage[slot_idx].take() {
            let used = st_buf.used;
            let part = st_buf.part;
            let res = if used > 0 {
                self.write_part(part, &st_buf.bytes[..used], ptr::null(), 0, err)
            } else {
                SiftStatus::Ok
            };
            self.stage[slot_idx] = Some(SpillStage {
                part,
                used: 0,
                bytes: st_buf.bytes,
            });
            return res;
        }
        SiftStatus::Ok
    }
}

/// Computes power-of-two partition count (`sift_spill_nparts`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_spill_nparts(expect_bytes: u64, budget_bytes: u64) -> u32 {
    let want = expect_bytes
        .checked_div(budget_bytes)
        .map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
    let mut n = SIFT_SPILL_MIN_PARTS;
    while n < SIFT_SPILL_MAX_PARTS && u64::from(n) < want.saturating_mul(2) {
        n <<= 1;
    }
    n
}

/// Creates a `RsSpillSet` handle (`sift_rs_spill_create`).
///
/// # Safety
/// `cx` must be a valid `HostMemCtx` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_create(cx: *mut HostMemCtx, nparts: u32) -> *mut c_void {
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

/// Drops a `RsSpillSet` handle (`sift_rs_spill_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_spill_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsSpillSet>()) });
    }
}

/// Drops a `RsSpillSet` handle's Rust heap memory without calling `BufFileClose`
/// (safe during transaction abort or `proc_exit_inprogress`, when PG owns temp files).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_spill_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`; detach `HostBufFile` pointers before drop.
        let mut s = unsafe { Box::from_raw(p.cast::<RsSpillSet>()) };
        s.file.fill(ptr::null_mut());
        drop(s);
    }
}

/// Returns partition count (`sift_rs_spill_nparts_of`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_nparts_of(p: *const c_void) -> u32 {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsSpillSet>()).nparts }
}

/// Appends one record to partition `part` (`sift_rs_spill_put`).
/// Sets `*check_int = true` every `SIFT_SPILL_CHECK_EVERY` operations.
///
/// # Safety
/// `p`, `bytes` (when `len > 0`), `check_int`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_put(
    p: *mut c_void,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    check_int: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    s.ops = s.ops.wrapping_add(1);
    // SAFETY: `check_int` is writable.
    unsafe { *check_int = s.ops.is_multiple_of(SIFT_SPILL_CHECK_EVERY) };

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
        let st = s.flush_slot(slot_idx, err);
        if !st.is_ok() {
            return st;
        }
    }
    if len_u > SPILL_STAGE_BYTES - hn {
        if let Some(b) = &mut s.stage[slot_idx] {
            b.part = part;
        }
        let st = s.write_part(part, &hdr[..hn], bytes, len_u, err);
        if !st.is_ok() {
            return st;
        }
    } else if let Some(b) = &mut s.stage[slot_idx] {
        b.part = part;
        b.bytes[b.used..b.used + hn].copy_from_slice(&hdr[..hn]);
        if len_u > 0 {
            // SAFETY: `bytes` covers `len_u` readable bytes.
            let src = unsafe { core::slice::from_raw_parts(bytes, len_u) };
            b.bytes[b.used + hn..b.used + hn + len_u].copy_from_slice(src);
        }
        b.used += hn + len_u;
    }
    s.nrec[part as usize] += 1;
    s.nbytes[part as usize] += (hn + len_u) as u64;
    SiftStatus::Ok
}

/// Flushes and frees all staging buffers (`sift_rs_spill_flush`).
///
/// # Safety
/// `p` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_spill_flush(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `p` is valid.
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    for i in 0..SPILL_STAGE_SLOTS {
        if let Some(b) = s.stage[i].take()
            && b.used > 0
        {
            let st = s.write_part(b.part, &b.bytes[..b.used], ptr::null(), 0, err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// Flushes and rewinds partition `part` (`sift_rs_spill_rewind`).
///
/// # Safety
/// `p` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_rewind(
    p: *mut c_void,
    part: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
    if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part)
        && let Some(b) = s.stage[slot_idx].take()
        && b.used > 0
    {
        let st = s.write_part(b.part, &b.bytes[..b.used], ptr::null(), 0, err);
        if !st.is_ok() {
            return st;
        }
    }
    let bf = s.file[part as usize];
    if !bf.is_null() {
        // SAFETY: seeks `bf` to start inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_host_buffile_seek(bf, 0, 0, SEEK_SET, err) };
        if !st.is_ok() {
            set_err(
                err,
                st,
                "spill: could not rewind the temporary file of partition",
            );
            return st;
        }
    }
    SiftStatus::Ok
}

/// Reads the next record from partition `part` (`sift_rs_spill_get`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: `p` is valid.
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    s.ops = s.ops.wrapping_add(1);
    // SAFETY: `check_int` and `found_out` are writable.
    unsafe {
        *check_int = s.ops.is_multiple_of(SIFT_SPILL_CHECK_EVERY);
        *found_out = false;
    }
    let bf = s.file[part as usize];
    if bf.is_null() {
        return SiftStatus::Ok;
    }
    let mut first = 0u8;
    let mut nread = 0usize;
    // SAFETY: reads 1 byte with EOF allowed inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_agg1_buffile_read_maybe_eof(bf, &mut first, 1, true, &mut nread, err) };
    if !st.is_ok() {
        return st;
    }
    if nread == 0 {
        return SiftStatus::Ok;
    }
    let mut n = u32::from(first >> 1);
    if n == SPILL_LONG {
        let mut lb = [0u8; 4];
        // SAFETY: reads 4-byte length.
        let st = unsafe { sift_host_buffile_read_exact(bf, lb.as_mut_ptr(), 4, err) };
        if !st.is_ok() {
            return st;
        }
        n = u32::from_ne_bytes(lb);
    }
    let mut tag = 0u64;
    if (first & 1) != 0 {
        let mut tb = [0u8; 8];
        // SAFETY: reads 8-byte tag.
        let st = unsafe { sift_host_buffile_read_exact(bf, tb.as_mut_ptr(), 8, err) };
        if !st.is_ok() {
            return st;
        }
        tag = u64::from_ne_bytes(tb);
    }
    // SAFETY: `tag_out` is writable.
    unsafe { *tag_out = tag };

    // SAFETY: reads `*cap_io` and `*buf_io`.
    let cur_cap = unsafe { *cap_io };
    if n > cur_cap {
        let ncap = u64::from(n)
            .max(u64::from(cur_cap).saturating_mul(2))
            .min(u64::from(u32::MAX)) as usize;
        // SAFETY: frees previous record buffer if any.
        let old_buf = unsafe { *buf_io };
        if !old_buf.is_null() {
            // SAFETY: `old_buf` is a PG allocation owned by caller.
            unsafe { sift_host_free(old_buf.cast()) };
        }
        // SAFETY: resets caller buffer pointers before allocating.
        unsafe {
            *buf_io = ptr::null_mut();
            *cap_io = 0;
        }
        // SAFETY: allocates huge buffer inside `s.cx`.
        let nb = unsafe { alloc_pg_bytes(s.cx, ncap, 8, false, err) }.cast::<u8>();
        if nb.is_null() {
            return SiftStatus::ErrOom;
        }
        // SAFETY: stores new buffer and capacity.
        unsafe {
            *buf_io = nb;
            *cap_io = ncap as u32;
        }
    }
    if n > 0 {
        // SAFETY: reads `n` bytes into `*buf_io`.
        let st = unsafe { sift_host_buffile_read_exact(bf, *buf_io, n as usize, err) };
        if !st.is_ok() {
            return st;
        }
    }
    // SAFETY: writes `len_out` and `found_out`.
    unsafe {
        *len_out = n;
        *found_out = true;
    }
    SiftStatus::Ok
}

/// Drops partition `part` (`sift_rs_spill_drop_part`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_drop_part(p: *mut c_void, part: u32) {
    // SAFETY: `p` is valid.
    let s = unsafe { &mut *p.cast::<RsSpillSet>() };
    let slot_idx = (part as usize) % SPILL_STAGE_SLOTS;
    if s.stage[slot_idx].as_ref().is_some_and(|b| b.part == part) {
        s.stage[slot_idx] = None;
    }
    let idx = part as usize;
    if !s.file[idx].is_null() {
        // SAFETY: closes owned temporary `HostBufFile`.
        unsafe { sift_host_buffile_close(s.file[idx]) };
        s.file[idx] = ptr::null_mut();
    }
}

/// Returns records in partition `part` (`sift_rs_spill_part_records`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_part_records(p: *const c_void, part: u32) -> u64 {
    // SAFETY: `p` is valid.
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nrec[part as usize]
}

/// Returns bytes in partition `part` (`sift_rs_spill_part_bytes`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_part_bytes(p: *const c_void, part: u32) -> u64 {
    // SAFETY: `p` is valid.
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    s.nbytes[part as usize]
}

/// Returns total records across all partitions (`sift_rs_spill_total_records`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
pub unsafe extern "C" fn sift_rs_spill_total_records(p: *const c_void) -> u64 {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsSpillSet>()).nrec.iter().sum() }
}

/// Returns total bytes across all partitions (`sift_rs_spill_total_bytes`).
///
/// # Safety
/// `p` must be a valid `RsSpillSet` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_spill_total_bytes(p: *const c_void) -> u64 {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsSpillSet>()).nbytes.iter().sum() }
}

/// Returns bytes held by active staging buffers (`sift_rs_spill_stage_bytes`).
///
/// # Safety
/// `p` must be null or a valid `RsSpillSet` handle.
pub unsafe extern "C" fn sift_rs_spill_stage_bytes(p: *const c_void) -> u64 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: `p` is valid.
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    let active = s.stage.iter().filter(|st| st.is_some()).count() as u64;
    active * (8 + SPILL_STAGE_BYTES as u64)
}

/// Returns estimated memory footprint (`sift_rs_spill_mem_bytes`).
///
/// # Safety
/// `p` must be null or a valid `RsSpillSet` handle.
pub unsafe extern "C" fn sift_rs_spill_mem_bytes(p: *const c_void) -> u64 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: `p` is valid.
    let s = unsafe { &*p.cast::<RsSpillSet>() };
    let open_files = s.file.iter().filter(|f| !f.is_null()).count() as u64;
    // Matches C `sizeof(SiftSpillSet) + nparts * 24 + open_files * 8192 + stage_bytes`.
    let hdr = 72u64 + u64::from(s.nparts) * (size_of::<usize>() as u64 + 16);
    // SAFETY: `p` is valid.
    hdr + open_files * 8192 + unsafe { sift_rs_spill_stage_bytes(p) }
}
