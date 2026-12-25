//! Format 1 connection fill, staleness check, and aggregate found-proof
//! (`src/col/f1/conn/{fill,found,journal_ops}.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_IMMUTABLE, SiftConnStampC, sift_r3_mcxt_current};
use crate::r3_f1_bm_ffi::conn::{
    SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnKeysC, conn_changed_impl, sift_conn_keys_free,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl, sift_r3_dir_segs};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read;

const FILL_SCAN_NS_PER_PARENT_ROW: f64 = 130.0;
const FILL_PROBE_NS_PER_KEY: f64 = 3500.0;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_conn_fill: c_int;
    static sift_col_connect_refresh_pct: c_int;

    fn sift_r3_scope_maint_work_mem_kb() -> usize;
    fn sift_r3_conn_wbuf_rows(
        index: *mut c_void,
        e: *const crate::flip1_bm25::SiftSegEntry,
        is_wbuf_out: *mut bool,
        rows_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_stamp_inserted_since(
        st: *const SiftConnStampC,
        horizon: u32,
        inserted_out: *mut u64,
    ) -> bool;
}

/// Pure C-ABI export for `sift_fill_list_limit`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_fill_list_limit() -> usize {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_maint_work_mem_kb`.
    (unsafe { sift_r3_scope_maint_work_mem_kb() }) * 1024 / 8
}

/// Pure C-ABI export for `sift_conn_probe_cheaper_than`.
pub extern "C" fn sift_conn_probe_cheaper_than(rows: u64, read_ns: f64) -> bool {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `sift_test_conn_fill` is a single-threaded PostgreSQL backend global.
        let mode = unsafe { sift_test_conn_fill };
        if mode != 0 {
            return mode == 2;
        }
    }
    (rows as f64) * FILL_PROBE_NS_PER_KEY < read_ns
}

/// Pure C-ABI export for `sift_conn_probe_cheaper`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_conn_probe_cheaper(rows: u64, parent_rows: f64) -> bool {
    sift_conn_probe_cheaper_than(rows, parent_rows * FILL_SCAN_NS_PER_PARENT_ROW)
}

/// FFI entrypoint for `sift_conn_stale` inner check on one connection.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_conn_stale_one(
    heap: *mut c_void,
    pindex: *mut c_void,
    snap: *mut c_void,
    now_lineage: u64,
    horizon: u32,
    rows: f64,
    st: *const SiftConnStampC,
    stale_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `st` is valid and within bounds per caller contract.
        let sr = unsafe { *st };
        if sr.lineage != now_lineage {
            // SAFETY: `stale_out` is valid and within bounds per caller contract.
            unsafe { *stale_out = true };
            return Ok(());
        }
        // SAFETY: `sift_col_connect_refresh_pct` is a single-threaded PostgreSQL backend global.
        let pct = unsafe { sift_col_connect_refresh_pct };
        let limit = rows * f64::from(pct) / 100.0;
        let mut keys = SiftConnKeysC::default();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `conn_changed_impl`, `null_mut`.
        let why = unsafe {
            conn_changed_impl(
                heap,
                pindex,
                &sr,
                snap,
                limit.max(1.0) as u32,
                false,
                2,
                ptr::null_mut(),
                &mut keys,
            )?
        };
        if why != SIFT_CONN_OK {
            // SAFETY: `stale_out` is valid and within bounds per caller contract.
            unsafe { *stale_out = true };
            return Ok(());
        }
        let mut inserted = 0u64;
        let ins = if (sr.reserved & SIFT_CONN_STAMP_CLEAN) == 0
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_stamp_inserted_since`.
            && unsafe { sift_r3_conn_stamp_inserted_since(&sr, horizon, &mut inserted) }
        {
            inserted.saturating_sub(keys.nkept)
        } else {
            0
        };
        let changed = u64::from(keys.n) + ins;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_keys_free`.
        unsafe { sift_conn_keys_free(&mut keys) };
        // SAFETY: `stale_out` is valid and within bounds per caller contract.
        unsafe { *stale_out = (changed as f64) >= limit };
        Ok(())
    })
}

/// FFI entrypoint for `found_proof` (`src/col/f1/conn/found.c`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_found_proof(
    index: *mut c_void,
    c: c_int,
    oldest: *mut SiftConnStampC,
    clean: *mut bool,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut dir: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_col_dir_read`, `null`.
            unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut dir, eb) }
        })?;
        // SAFETY: `oldest` is valid and within bounds per caller contract.
        unsafe {
            *oldest = SiftConnStampC::default();
            *clean = true;
        }
        let mut nsegs: c_int = 0;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs`.
        let segs = unsafe { sift_r3_dir_segs(dir, &mut nsegs) };
        let n = nsegs.max(0) as usize;
        for i in 0..n {
            let mut is_wbuf = false;
            let mut rows = 0u64;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_wbuf_rows`.
                unsafe { sift_r3_conn_wbuf_rows(index, segs.add(i), &mut is_wbuf, &mut rows, eb) }
            })?;
            if is_wbuf && rows > 0 {
                // SAFETY: `why_out` is valid and within bounds per caller contract.
                unsafe { *why_out = c"write buffer".as_ptr() };
                return Ok(());
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut old_st = SiftConnStampC::default();
        let mut all_clean = true;
        let mut why: *const c_char = ptr::null();
        for i in 0..n {
            // SAFETY: `segs.add` is valid and properly aligned per caller contract.
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
            let seg: *mut SiftColSegmentC = unsafe { cseg_open_impl(index, e, cur)? };
            // SAFETY: `seg` is valid and non-null per caller contract.
            let st = if c < unsafe { (*seg).nconn } {
                // SAFETY: `seg` is valid and non-null per caller contract.
                unsafe { (*seg).conn[c as usize] }
            } else {
                SiftConnStampC::default()
            };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
            unsafe { cseg_close_impl(seg)? };
            all_clean &= (st.reserved & SIFT_CONN_STAMP_CLEAN) != 0;
            if st.lineage == 0 {
                why = c"segment without stamp".as_ptr();
                break;
            } else if old_st.lineage != 0 && old_st.lineage != st.lineage {
                why = c"stamps of two journals".as_ptr();
                break;
            } else if old_st.lineage == 0 || (st.xmin.wrapping_sub(old_st.xmin) as i32) < 0 {
                old_st = st;
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `null`.
        unsafe {
            *oldest = old_st;
            *clean = all_clean;
            *why_out = if !why.is_null() {
                why
            } else if old_st.lineage == 0 {
                c"no segment".as_ptr()
            } else {
                ptr::null()
            };
        }
        Ok(())
    })
}
