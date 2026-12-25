//! Format 1 spilling key-cut sorter (`src/col/f1/order/sort.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLK_GROUP, SIFT_COLS_VAR, SiftColSchema};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::batch_copy::{sift_cbatch_row, sift_cbatch_row_free};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete,
    sift_r3_mcxt_reset, sift_r3_mcxt_switch, sift_r3_si_init,
};
use crate::r3_f1_bm_ffi::order::crun_key;
use crate::r3_f1_bm_ffi::{check_host_st, zero_si};

const RANGE_SAMPLE_KEYS: usize = 65_536;
const RANGE_SLACK: f64 = 2.0;
const RANGE_MAX: f64 = 512.0;
const TUPLE_OVERHEAD: u64 = 64;
const SORT_ENTRY: u64 = 24;
use sift_abi::pg::BLCKSZ;
const SIFT_ROWFILE_BLOCK_MIN: usize = 1024;
const SIFT_ROWFILE_BLOCK_MAX: usize = 32_768;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SortKeysC {
    pub key: [i64; SIFT_COL_CUT_MAX + 1],
    pub isnull: [bool; SIFT_COL_CUT_MAX + 1],
    pub ver: [u32; 2],
}

struct SortRanges {
    bounds: Vec<i64>,
    files: Vec<*mut c_void>,
    rows: Vec<u64>,
    next: usize,
    _scratch: Box<StringInfoDataC>,
}

struct SiftColSorterRust {
    schema: *const SiftColSchema,
    leaf: [c_int; SIFT_COL_CUT_MAX],
    nleaf: usize,
    work_kb: c_int,
    pg_ts: *mut c_void, // Opaque PG tuplesort/slot bundle allocated in `cx`.
    ranges: Option<SortRanges>,
    sample: Vec<i64>,
    sampled: u64,
    sample_bytes: u64,
    row: SiftColRowC,
    in_row: SiftColRowC,
    buf: StringInfoDataC,
    cx: *mut HostMemCtx,
    rcx: *mut HostMemCtx,
    rows: u64,
}

use crate::r3_f1_bm_ffi::root::rowfile_driver_ffi::{
    order_rowfile_create as sift_r3_rowfile_create, order_rowfile_get as sift_r3_rowfile_get,
    order_rowfile_seal as sift_r3_rowfile_seal, sift_rs_rowfile_close as sift_r3_rowfile_close,
    sift_rs_rowfile_put as sift_r3_rowfile_put,
};

unsafe extern "C" {
    fn sift_r3_sort_pg_begin(
        cx: *mut HostMemCtx,
        nleaf: c_int,
        work_kb: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_pg_ts_begin(pg_ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sort_pg_ts_end(
        pg_ts: *mut c_void,
        count_stats: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_pg_put_tuple(
        pg_ts: *mut c_void,
        schema: *const SiftColSchema,
        row: *const SiftColRowC,
        k: *const SortKeysC,
        buf: *mut StringInfoDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_pg_pack_len(
        schema: *const SiftColSchema,
        row: *const SiftColRowC,
        k: *const SortKeysC,
        buf: *mut StringInfoDataC,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_pg_perform(pg_ts: *mut c_void, rows: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sort_pg_next(
        pg_ts: *mut c_void,
        schema: *const SiftColSchema,
        rcx: *mut HostMemCtx,
        in_row: *mut SiftColRowC,
        b: *mut SiftColBatchC,
        got_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_pg_drop(pg_ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sort_spill_gate(rows: u64, nranges: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sort_read_keys(
        schema: *const SiftColSchema,
        leaf: *const c_int,
        nleaf: c_int,
        row: *const SiftColRowC,
        k: *mut SortKeysC,
    );
    fn sift_r3_sort_row_init(
        cx: *mut HostMemCtx,
        ncols: c_int,
        row: *mut SiftColRowC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sort_row_scope_patch(
        schema: *const SiftColSchema,
        row: *mut SiftColRowC,
        scope_leaf: c_int,
        key: i64,
        kept: *const bool,
    );
}

#[inline]
fn next_pow2_u64(v: u64) -> u64 {
    if v <= 1 { 1 } else { v.next_power_of_two() }
}

fn cut_ranges(sorted: &[i64], nr: usize) -> Vec<i64> {
    let n = sorted.len();
    let share = (n / nr).max(1);
    let mut held = 0usize;
    let mut bounds = Vec::new();
    let mut i = 0usize;
    while i < n {
        let mut j = i;
        while j < n && sorted[j] == sorted[i] {
            j += 1;
        }
        if held > 0 && held + (j - i) > share {
            bounds.push(sorted[i - 1]);
            held = 0;
        }
        held += j - i;
        i = j;
    }
    bounds
}

fn range_of(bounds: &[i64], k: &SortKeysC) -> usize {
    if k.isnull[0] {
        return bounds.len();
    }
    bounds.partition_point(|&b| b < k.key[0])
}

unsafe fn build_row(
    s: &mut SiftColSorterRust,
    b: *const SiftColBatchC,
    r: u32,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
) -> SortKeysC {
    // SAFETY: `b` is valid and properly aligned per caller contract.
    let br = unsafe { &*b };
    let mut k = SortKeysC::default();
    k.ver[0] = if br.hasver {
        // SAFETY: `br.xmin.add` is valid and within bounds per caller contract.
        unsafe { *br.xmin.add(r as usize) }
    } else {
        0
    };
    k.ver[1] = if br.hasver {
        // SAFETY: `br.cmin.add` is valid and within bounds per caller contract.
        unsafe { *br.cmin.add(r as usize) }
    } else {
        0
    };
    for i in 0..s.nleaf {
        let lf = s.leaf[i];
        // SAFETY: `br.col.add` is valid and properly aligned per caller contract.
        let v = unsafe { &*br.col.add(lf as usize) };
        let is_null = if lf == scope_leaf {
            false
        } else {
            // SAFETY: `kept.add` is valid and within bounds per caller contract.
            (!kept.is_null() && !unsafe { *kept.add(lf as usize) })
                || (!v.nulls.is_null()
                    // SAFETY: `v.nulls.add` is valid and within bounds per caller contract.
                    && unsafe { (*v.nulls.add((r / 64) as usize) >> (r % 64)) & 1 } != 0)
        };
        k.isnull[i] = is_null;
        k.key[i] = if is_null {
            0
        } else {
            // SAFETY: `s.schema` is valid and non-null per caller contract.
            let def = unsafe { &*(*s.schema).cols.add(lf as usize) };
            let raw = if lf == scope_leaf {
                key
            } else {
                // SAFETY: `v.key.add` is valid and within bounds per caller contract.
                unsafe { *v.key.add(r as usize) }
            };
            crun_key(def, raw)
        };
    }
    k.isnull[s.nleaf] = false;
    // SAFETY: `br.keys.add` is valid and within bounds per caller contract.
    k.key[s.nleaf] = unsafe { *br.keys.add(r as usize) } as i64;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_row`.
    unsafe { sift_cbatch_row(b, r, &mut s.row) };
    if scope_leaf >= 0 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_row_scope_patch`.
        unsafe { sift_r3_sort_row_scope_patch(s.schema, &mut s.row, scope_leaf, key, kept) };
    }
    let _ = (SIFT_COLK_GROUP, SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN);
    k
}

pub(crate) unsafe fn colsort_begin_impl(
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    work_kb: c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    let cur = unsafe { sift_r3_mcxt_current() };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut rcx: *mut HostMemCtx = ptr::null_mut();
    let mut pg_ts: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates child AllocSet under `cur`.
        unsafe {
            crate::r3_f1_ws_ffi::abi::r3_a_allocset_create(
                cur,
                c"sift_col merge sort".as_ptr(),
                &mut cx,
                eb,
            )
        }
    })?;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    let res = (|| -> Result<*mut c_void, SiftError> {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe {
                sift_r3_mcxt_create(cx, c"sift_col merge sort row".as_ptr(), true, &mut rcx, eb)
            }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_begin`.
            unsafe { sift_r3_sort_pg_begin(cx, nleaf, work_kb, &mut pg_ts, eb) }
        })?;
        let mut buf = zero_si();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_si_init`.
        crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cx, &mut buf, eb) })?;
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut in_row: SiftColRowC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_row_init`.
            unsafe { sift_r3_sort_row_init(cx, (*schema).ncols, &mut in_row, eb) }
        })?;
        let mut leaves = [0; SIFT_COL_CUT_MAX];
        for (i, slot) in leaves.iter_mut().enumerate().take(nleaf as usize) {
            // SAFETY: `leaf.add` is valid and within bounds per caller contract.
            *slot = unsafe { *leaf.add(i) };
        }
        let s = Box::new(SiftColSorterRust {
            schema,
            leaf: leaves,
            nleaf: nleaf as usize,
            work_kb,
            pg_ts,
            ranges: None,
            sample: Vec::new(),
            sampled: 0,
            sample_bytes: 0,
            // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
            row: unsafe { core::mem::zeroed() },
            in_row,
            buf,
            cx,
            rcx,
            rows: 0,
        });
        Ok(Box::into_raw(s).cast())
    })();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
    unsafe { sift_r3_mcxt_switch(old) };
    if res.is_err() {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, ptr::null_mut()) };
    }
    res
}

unsafe fn put_row(
    s: &mut SiftColSorterRust,
    b: *const SiftColBatchC,
    r: u32,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `build_row`.
    let k = unsafe { build_row(s, b, r, scope_leaf, key, kept) };
    let mut eb = SiftErrBuf::zeroed();
    let res = if let Some(ref mut rg) = s.ranges {
        let i = range_of(&rg.bounds, &k);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_put`.
        let st = unsafe { sift_r3_rowfile_put(rg.files[i], &s.row, k.ver[0], k.ver[1], &mut eb) };
        rg.rows[i] += 1;
        check_host_st(st, &eb)
    } else {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_put_tuple`.
            unsafe { sift_r3_sort_pg_put_tuple(s.pg_ts, s.schema, &s.row, &k, &mut s.buf, eb) }
        })
    };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_row_free`.
    unsafe { sift_cbatch_row_free(&mut s.row) };
    res?;
    s.rows += 1;
    Ok(())
}

pub(crate) unsafe fn colsort_put_impl(
    ptr: *mut c_void,
    b: *const SiftColBatchC,
    r: u32,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `put_row`, `null`.
    unsafe {
        put_row(
            &mut *ptr.cast::<SiftColSorterRust>(),
            b,
            r,
            -1,
            0,
            ptr::null(),
        )
    }
}

pub(crate) unsafe fn colsort_done_impl(ptr: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `ptr.cast` is valid and properly aligned per caller contract.
    let s = unsafe { &mut *ptr.cast::<SiftColSorterRust>() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_row_free`.
    unsafe { sift_cbatch_row_free(&mut s.row) };
    if let Some(ref rg) = s.ranges {
        for (i, &rf) in rg.files.iter().enumerate() {
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_seal`.
                unsafe { sift_r3_rowfile_seal(rf, rg.rows[i], eb) }
            })?;
        }
        return crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_spill_gate`.
            unsafe { sift_r3_sort_spill_gate(s.rows, rg.files.len() as c_int, eb) }
        });
    }
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_perform`.
        unsafe { sift_r3_sort_pg_perform(s.pg_ts, s.rows, eb) }
    })
}

unsafe fn load_range(s: &mut SiftColSorterRust) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_ts_begin`.
    crate::guard::host_try(|eb| unsafe { sift_r3_sort_pg_ts_begin(s.pg_ts, eb) })?;
    let (rf, nrows) = {
        let Some(rg) = s.ranges.as_mut() else {
            return Err(SiftError::InvalidParam {
                msg: "sort ranges missing".into(),
            });
        };
        let idx = rg.next;
        (rg.files[idx], rg.rows[idx])
    };
    for _ in 0..nrows {
        let mut more = false;
        let mut k = SortKeysC::default();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_get`.
            unsafe {
                sift_r3_rowfile_get(
                    rf,
                    s.rcx,
                    &mut s.in_row,
                    &mut k.ver[0],
                    &mut k.ver[1],
                    &mut more,
                    eb,
                )
            }
        })?;
        if !more {
            return Err(SiftError::CorruptData {
                msg: "sift_col sort: the file of a key range ends before its rows".to_owned(),
                detail: String::new(),
            });
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_read_keys`.
        unsafe {
            sift_r3_sort_read_keys(
                s.schema,
                s.leaf.as_ptr(),
                s.nleaf as c_int,
                &s.in_row,
                &mut k,
            );
        }
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_put_tuple`.
            unsafe { sift_r3_sort_pg_put_tuple(s.pg_ts, s.schema, &s.in_row, &k, &mut s.buf, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
        crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_reset(s.rcx, eb) })?;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_close`.
    crate::guard::host_try(|eb| unsafe { sift_r3_rowfile_close(rf, eb) })?;
    {
        let Some(rg) = s.ranges.as_mut() else {
            return Err(SiftError::InvalidParam {
                msg: "sort ranges missing".into(),
            });
        };
        rg.files[rg.next] = ptr::null_mut();
        rg.next += 1;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_perform`.
    crate::guard::host_try(|eb| unsafe { sift_r3_sort_pg_perform(s.pg_ts, 0, eb) })
}

pub(crate) unsafe fn colsort_next_impl(
    ptr: *mut c_void,
    b: *mut SiftColBatchC,
) -> Result<bool, SiftError> {
    // SAFETY: `ptr.cast` is valid and properly aligned per caller contract.
    let s = unsafe { &mut *ptr.cast::<SiftColSorterRust>() };
    loop {
        let mut got = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_next`.
            unsafe {
                sift_r3_sort_pg_next(s.pg_ts, s.schema, s.rcx, &mut s.in_row, b, &mut got, eb)
            }
        })?;
        if got {
            return Ok(true);
        }
        let has_next = s.ranges.as_ref().is_some_and(|rg| rg.next < rg.files.len());
        if !has_next {
            return Ok(false);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_ts_end`.
            unsafe { sift_r3_sort_pg_ts_end(s.pg_ts, true, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `load_range`.
        unsafe { load_range(s)? };
    }
}

pub(crate) unsafe fn colsort_end_impl(ptr: *mut c_void) -> Result<(), SiftError> {
    if ptr.is_null() {
        return Ok(());
    }
    // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
    let mut s = unsafe { Box::from_raw(ptr.cast::<SiftColSorterRust>()) };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_ts_end`.
    let _ = unsafe { sift_r3_sort_pg_ts_end(s.pg_ts, false, &mut eb) };
    if let Some(ref mut rg) = s.ranges {
        for rf in &mut rg.files {
            if !rf.is_null() {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_close`.
                let _ = unsafe { sift_r3_rowfile_close(*rf, &mut eb) };
                *rf = ptr::null_mut();
            }
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_drop`.
    let _ = unsafe { sift_r3_sort_pg_drop(s.pg_ts, &mut eb) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
    crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_delete(s.cx, eb) })
}

/* ---------- FFI entrypoints ---------- */

/// Pure C-ABI export for `sift_colsort_may_range`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_colsort_may_range(rows: u64, work_kb: c_int) -> bool {
    let per = (next_pow2_u64(TUPLE_OVERHEAD + 1) + SORT_ENTRY) as f64;
    (rows as f64) * per * RANGE_SLACK > f64::from(work_kb) * 1024.0
}

/// FFI entrypoint for `sift_colsort_begin`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_begin(
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    work_kb: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_begin_impl`.
        let p = unsafe { colsort_begin_impl(schema, leaf, nleaf, work_kb)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_colsort_put` / `_put_scoped`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_put_scoped(
    s: *mut c_void,
    b: *const SiftColBatchC,
    r: u32,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `put_row`.
        unsafe {
            put_row(
                &mut *s.cast::<SiftColSorterRust>(),
                b,
                r,
                scope_leaf,
                key,
                kept,
            )
        }
    })
}

/// FFI entrypoint for `sift_colsort_sample_put_scoped`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_sample_put_scoped(
    ptr: *mut c_void,
    b: *const SiftColBatchC,
    r: u32,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `ptr.cast` is valid and properly aligned per caller contract.
        let s = unsafe { &mut *ptr.cast::<SiftColSorterRust>() };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `build_row`.
        let k = unsafe { build_row(s, b, r, scope_leaf, key, kept) };
        let mut blen = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_pack_len`.
        let st = unsafe {
            sift_r3_sort_pg_pack_len(s.schema, &s.row, &k, &mut s.buf, &mut blen, &mut eb)
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_row_free`.
        unsafe { sift_cbatch_row_free(&mut s.row) };
        check_host_st(st, &eb)?;
        s.sample_bytes += next_pow2_u64(u64::from(blen) + TUPLE_OVERHEAD) + SORT_ENTRY;
        if s.sample.len() < RANGE_SAMPLE_KEYS && !k.isnull[0] {
            s.sample.push(k.key[0]);
        }
        s.sampled += 1;
        Ok(())
    })
}

/// FFI entrypoint for `sift_colsort_sample_end`.
///
/// # Safety
/// `ptr` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_sample_end(
    ptr: *mut c_void,
    entries: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `ptr.cast` is valid and properly aligned per caller contract.
        let s = unsafe { &mut *ptr.cast::<SiftColSorterRust>() };
        if s.sampled > 0 {
            let work = f64::from(s.work_kb) * 1024.0;
            let need = (entries as f64) * ((s.sample_bytes as f64) / (s.sampled as f64));
            if need * RANGE_SLACK > work {
                let cap_nr = RANGE_MAX
                    .min(work / ((BLCKSZ as f64) + 2.0 * (SIFT_ROWFILE_BLOCK_MIN as f64)))
                    / 2.0;
                let nr = (RANGE_SLACK * need / work).ceil().min(cap_nr.max(2.0)) as usize;
                if s.sample.len() >= nr * 8 {
                    s.sample.sort_unstable();
                    let bounds = cut_ranges(&s.sample, nr);
                    let n_ranges = bounds.len() + 1;
                    if n_ranges >= 2 {
                        let block = ((work as usize) / (n_ranges * 2))
                            .clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
                        let old = unsafe { sift_r3_mcxt_switch(s.cx) };
                        let mut scratch = Box::new(zero_si());
                        let mut files = Vec::with_capacity(n_ranges);
                        let mk_res = (|| -> Result<(), SiftError> {
                            crate::guard::host_try(|eb| {
                                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_si_init`, `as_mut`.
                                unsafe { sift_r3_si_init(s.cx, scratch.as_mut(), eb) }
                            })?;
                            for _ in 0..n_ranges {
                                let mut rf: *mut c_void = ptr::null_mut();
                                crate::guard::host_try(|eb| {
                                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rowfile_create`, `as_mut`.
                                    unsafe {
                                        sift_r3_rowfile_create(
                                            s.cx,
                                            s.schema,
                                            scratch.as_mut(),
                                            block,
                                            &mut rf,
                                            eb,
                                        )
                                    }
                                })?;
                                files.push(rf);
                            }
                            Ok(())
                        })();
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
                        unsafe { sift_r3_mcxt_switch(old) };
                        mk_res?;
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_sort_pg_ts_end`.
                            unsafe { sift_r3_sort_pg_ts_end(s.pg_ts, false, eb) }
                        })?;
                        s.ranges = Some(SortRanges {
                            bounds,
                            files,
                            rows: vec![0u64; n_ranges],
                            next: 0,
                            _scratch: scratch,
                        });
                    }
                }
            }
        }
        s.sample.clear();
        s.sample.shrink_to_fit();
        Ok(())
    })
}

/// FFI entrypoint for `sift_colsort_done`.
///
/// # Safety
/// `ptr` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_done(
    ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_done_impl`.
    crate::ffi_guard!(err, { unsafe { colsort_done_impl(ptr) } })
}

/// FFI entrypoint for `sift_colsort_end`.
///
/// # Safety
/// `ptr` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colsort_end(ptr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_end_impl`.
    crate::ffi_guard!(err, { unsafe { colsort_end_impl(ptr) } })
}
