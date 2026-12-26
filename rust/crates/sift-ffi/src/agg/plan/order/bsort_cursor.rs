//! Cursor, skip, rescan, and mark/restore operations for `SiftBlockSort`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::r3_order::BSORT_LEN_MASK;

use crate::c_host::{
    sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_check_interrupts,
};

use super::bsort::{
    BSORT_PHASE_READ_RANDOM_ROW, BsRandHdr, BsRandPos, CSiftBlockSort, sift_apc_bsort_buffile_tell,
    sift_apc_bsort_clear_slot, sift_apc_bsort_phase_visit, sift_apc_bsort_store_slot,
};
use super::bsort_merge::{
    bsort_heap_free_runs, heap_init_runs, heap_next_row, read_pod, row_buffer, tape_rewind,
};
use crate::r3_core_ffi::st_try;
use crate::r3_f1_ws_ffi::scan::check_status;

use crate::agg::plan::consts::SEEK_SET;

unsafe fn read_random_row(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(*const u8, u32), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_READ_RANDOM_ROW) };
    let (lfn, loff) = (s.rpos.last_fileno, s.rpos.last_offset);
    // SAFETY: seeks random-access file to record start.
    check_status(unsafe { sift_host_buffile_seek(s.rand_file, lfn, loff, SEEK_SET, err) })?;
    let mut hdr = BsRandHdr::default();
    // SAFETY: reads `BsRandHdr` from random-access file.
    unsafe { read_pod(s.rand_file, &mut hdr, err) }?;
    s.rpos.prev_fileno = hdr.prev_fileno;
    s.rpos.prev_offset = hdr.prev_offset;
    let mut out_cap = s.out_cap;
    let old_buf = s.out_buf;
    // SAFETY: ensures aligned output copy buffer.
    let out_buf = unsafe { row_buffer(s, old_buf, &mut out_cap, hdr.len, err) }?;
    s.out_buf = out_buf;
    s.out_cap = out_cap;
    if hdr.len > 0 {
        // SAFETY: reads payload bytes into `out_buf`.
        check_status(unsafe {
            sift_host_buffile_read_exact(s.rand_file, out_buf, hdr.len as usize, err)
        })?;
    }
    s.stats.read += (size_of::<BsRandHdr>() as u64) + u64::from(hdr.len);
    // SAFETY: records next record offset.
    unsafe {
        sift_apc_bsort_buffile_tell(
            s.rand_file,
            &mut s.rpos.next_fileno,
            &mut s.rpos.next_offset,
        );
    }
    Ok((out_buf as *const u8, hdr.len))
}

unsafe fn next_row_dir(
    s: &mut CSiftBlockSort,
    forward: bool,
    err: *mut SiftErrBuf,
) -> Result<Option<(*const u8, u32)>, SiftStatus> {
    if s.bound == 0 || s.total_rows == 0 {
        return Ok(None);
    }
    if s.tape.nruns == 0 {
        if forward {
            if s.rpos.idx >= s.nrows {
                s.rpos.eof = true;
                return Ok(None);
            }
            // SAFETY: `s.rpos.idx < s.nrows`.
            let e = unsafe { *s.entries.add(s.rpos.idx as usize) };
            s.rpos.idx += 1;
            // SAFETY: `e.off` is valid inside `s.arena`.
            return Ok(Some((
                unsafe { s.arena.add(e.off as usize) as *const u8 },
                e.len_flags & BSORT_LEN_MASK,
            )));
        }
        if s.rpos.idx == 0 {
            return Ok(None);
        }
        if s.rpos.eof {
            s.rpos.eof = false;
        } else {
            s.rpos.idx -= 1;
            if s.rpos.idx == 0 {
                return Ok(None);
            }
        }
        // SAFETY: `s.rpos.idx >= 1`.
        let e = unsafe { *s.entries.add((s.rpos.idx - 1) as usize) };
        // SAFETY: `e.off` is valid inside `s.arena`.
        return Ok(Some((
            unsafe { s.arena.add(e.off as usize) as *const u8 },
            e.len_flags & BSORT_LEN_MASK,
        )));
    }
    if !s.rand_file.is_null() {
        if forward {
            if s.rpos.idx >= s.total_rows {
                s.rpos.eof = true;
                return Ok(None);
            }
            s.rpos.last_fileno = s.rpos.next_fileno;
            s.rpos.last_offset = s.rpos.next_offset;
            s.rpos.idx += 1;
        } else if s.rpos.idx == 0 {
            return Ok(None);
        } else if s.rpos.eof {
            s.rpos.eof = false;
        } else {
            s.rpos.idx -= 1;
            if s.rpos.idx == 0 {
                s.rpos.next_fileno = 0;
                s.rpos.next_offset = 0;
                return Ok(None);
            }
            s.rpos.last_fileno = s.rpos.prev_fileno;
            s.rpos.last_offset = s.rpos.prev_offset;
        }
        // SAFETY: reads row from random-access file.
        let row = unsafe { read_random_row(s, err) }?;
        return Ok(Some(row));
    }
    if s.bound > 0 && s.emitted >= (s.bound as u64) {
        return Ok(None);
    }
    // SAFETY: streams next row from k-way merge heap.
    let Some((row, lf, _k0)) = unsafe { heap_next_row(s, err) }? else {
        return Ok(None);
    };
    s.emitted += 1;
    Ok(Some((row, lf & BSORT_LEN_MASK)))
}

/// Reads the next raw record from a finished `SiftBlockSort`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
    has_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    // SAFETY: reads next row forward.
    match unsafe { next_row_dir(sr, true, err) } {
        Ok(Some((ptr, len))) => {
            // SAFETY: output pointers are writable.
            unsafe {
                *out = ptr;
                *out_len = len;
                *has_row_out = true;
            }
            SiftStatus::Ok
        }
        Ok(None) => {
            // SAFETY: output pointer is writable.
            unsafe { *has_row_out = false };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Reads the next tuple in `forward` or backward direction into `slot`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut c_void,
    has_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: clears slot before loading.
    unsafe { sift_apc_bsort_clear_slot(slot) };
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    // SAFETY: fetches next row pointer.
    let (mut row, len) = match unsafe { next_row_dir(sr, forward, err) } {
        Ok(Some(v)) => v,
        Ok(None) => {
            // SAFETY: output pointer is writable.
            unsafe { *has_row_out = false };
            return SiftStatus::Ok;
        }
        Err(st) => return st,
    };
    if !ptr::eq(row, sr.out_buf) {
        let mut cap = sr.out_cap;
        let old = sr.out_buf;
        // SAFETY: ensures aligned output copy buffer for MinimalTuple.
        let buf = match unsafe { row_buffer(sr, old, &mut cap, len, err) } {
            Ok(b) => b,
            Err(st) => return st,
        };
        sr.out_buf = buf;
        sr.out_cap = cap;
        if len > 0 {
            // SAFETY: copies tuple bytes into aligned `out_buf`.
            unsafe { ptr::copy_nonoverlapping(row, buf, len as usize) };
        }
        row = buf as *const u8;
    }
    // SAFETY: stores MinimalTuple into `slot`.
    unsafe { sift_apc_bsort_store_slot(slot, row) };
    // SAFETY: output pointer is writable.
    unsafe { *has_row_out = true };
    SiftStatus::Ok
}

/// Skips `n` sorted rows.
///
/// # Safety
/// `s`, `ok_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_skip(
    s: *mut CSiftBlockSort,
    n: i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n <= 0 {
        // SAFETY: output pointer is writable.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    if sr.tape.nruns == 0 {
        if sr.rpos.idx.saturating_add(n as u64) > sr.nrows {
            sr.rpos.idx = sr.nrows;
            sr.rpos.eof = true;
            // SAFETY: output pointer is writable.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
        sr.rpos.idx += n as u64;
        // SAFETY: output pointer is writable.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    for _ in 0..n {
        // SAFETY: checks interrupts.
        st_try!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: advances one row.
        match unsafe { next_row_dir(sr, true, err) } {
            Ok(Some(_)) => {}
            Ok(None) => {
                // SAFETY: output pointer is writable.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }
    // SAFETY: output pointer is writable.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// Rescans a finished `SiftBlockSort` from the beginning.
///
/// # Safety
/// `s` and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_rescan(
    s: *mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.emitted = 0;
    sr.rpos = BsRandPos::default();
    if sr.tape.nruns == 0 || !sr.rand_file.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: resets heap and rewinds merge tape.
    unsafe { bsort_heap_free_runs(sr) };
    // SAFETY: rewinds tape headers.
    if let Err(st) = unsafe { tape_rewind(&sr.tape, err) } {
        return st;
    }
    // SAFETY: re-initializes merge heap.
    match unsafe { heap_init_runs(sr, sr.tape.nruns as u32, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Marks current cursor position.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_mark(s: *mut CSiftBlockSort) {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.rmark = sr.rpos;
}

/// Restores previously marked cursor position.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_restore(s: *mut CSiftBlockSort) {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.rpos = sr.rmark;
}

// ---- Direct C-ABI Public Entrypoints (`agg/order/bsort.h`) ----

/// Begins a raw-byte `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `parent` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_begin_raw(
    parent: *mut c_void,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<super::bsort::SiftBsRawCmp>,
    cmp_arg: *mut c_void,
) -> *mut CSiftBlockSort {
    let mut out: *mut CSiftBlockSort = ptr::null_mut();
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_begin_raw(
                parent,
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                cmp_arg,
                &mut out,
                eb,
            )
        });
    }
    out
}

/// Begins a tuple-mode `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// All pointers must be valid for `nkeys` sort keys.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_bsort_begin_tuple(
    parent: *mut c_void,
    desc: *mut c_void,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
) -> *mut CSiftBlockSort {
    let mut out: *mut CSiftBlockSort = ptr::null_mut();
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_begin_tuple(
                parent,
                desc,
                nkeys,
                attnos,
                sortops,
                collations,
                nulls_first,
                budget,
                bound,
                random_access,
                &mut out,
                eb,
            )
        });
    }
    out
}

/// Appends a raw record to `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` and `data` (if `len > 0`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const c_void,
    len: u32,
) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_put_raw(s, k0, data.cast::<u8>(), len, eb)
        });
    }
}

/// Appends a `TupleTableSlot` to `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut c_void) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_put_slot(s, slot, eb)
        });
    }
}

/// Finishes input and sorts/merges `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_finish(s: *mut CSiftBlockSort) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_finish(s, eb)
        });
    }
}

/// Reads the next raw record from `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s`, `out`, and `out_len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
) -> bool {
    let mut has = false;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_next_raw(s, out, out_len, &mut has, eb)
        });
    }
    has
}

/// Reads the next tuple into `slot` from `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut c_void,
) -> bool {
    let mut has = false;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_get_slot(s, forward, slot, &mut has, eb)
        });
    }
    has
}

/// Skips `n` rows in `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_skip(s: *mut CSiftBlockSort, n: i64) -> bool {
    let mut ok = false;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_skip(s, n, &mut ok, eb)
        });
    }
    ok
}

/// Rescans a finished `SiftBlockSort` (direct C-ABI export).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_rescan(s: *mut CSiftBlockSort) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| sift_rs_bsort_rescan(s, eb));
    }
}
