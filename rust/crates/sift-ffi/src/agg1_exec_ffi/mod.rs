//! AGG1 live C-ABI cutover modules (`agg1_exec_ffi`).
//!
//! Replaces C vectorized execution files in `src/agg/{group,ht,distinct,win,sweep,par,two,topn,gpu,vexpr}`
//! with live Rust execution backed by `sift-vec`, `sift-ht`, `sift-agg-vexpr`,
//! `sift-agg-group`, `sift-agg-exec`, `sift-agg-two`, and `sift-gpu`.
//! All PG callbacks and `ereport` paths stay in minimal C shells (`src/agg/exec/agg1_shells.c`)
//! so zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_OR, SAGG_C_BOOL, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_STDDEV_SAMP, SAGG_SUM, SAGG_SUM_DISTINCT,
};
pub use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
pub mod abi;
pub mod batch_source;
pub mod distinct_exact;
pub mod distinct_exact_ffi;
pub mod distinct_fused_spill;
pub mod gpu_dict;
pub mod group_compact;
pub mod group_compact_emit;
pub mod group_dist_dict;
pub mod group_ext;
pub mod group_fast;
pub mod group_filter_derive;
pub mod group_gid_compact;
pub mod group_gid_fold;
pub mod group_out;
pub mod group_rec;
pub mod group_sets;
pub mod group_summary;
pub mod par_derive;
pub mod par_distinct;
pub mod par_distinct_emit;
pub mod par_dsm;
pub mod par_group;
pub mod par_group_dict;
pub mod par_group_p2;
pub mod par_gsink;
pub mod par_rows;
pub mod par_winpart;
pub mod par_wordsink;
pub mod spill_set;
pub mod sweep;
pub mod sweep_exec;
pub mod two_cohort_ffi;
pub mod two_plan_ffi;
pub mod unnest_join_ffi;
pub mod unnest_path_ffi;
pub mod win_carry;
pub mod win_datebin;
pub mod win_dict;
pub mod win_winx;
pub mod win_winx_ffi;

use core::ffi::c_void;
use sift_abi::agg::SAGG_BOOL_AND;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::agg::SAGG_C_NONE;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::agg::SAGG_GEN_PG;
use sift_abi::agg::SAGG_OSA;
use sift_abi::agg::SAGG_STDDEV_POP;
use sift_abi::agg::SAGG_STRING_AGG;
use sift_abi::pg::JSONBOID;
use sift_abi::pg::NUMERICOID;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_BOOL, SVEC_I32};
use crate::flip5_agg_exec::CSiftGranuleDict;

// PostgreSQL type OIDs (`catalog/pg_type_d.h`).

// `SiftAggKind` discriminants (`src/agg/engine.h`).

// `SiftAggClass` discriminants (`src/agg/vclass.h`).

pub const SIFT_AGG_SCALE_DATUM: i32 = -1;
pub const SIFT_AGG_MAX_KEYS: usize = 32;
pub const SIFT_AGG_MAX_DERIVE: usize = 64;
pub const SIFT_AGG_CALL_SIZE: usize = 424;

// Measured byte offsets for `SiftAggCol` (size 44).
pub const COL_OFF_TYPID: usize = 4;
pub const COL_OFF_SCALE: usize = 8;

// Measured byte offsets for `SiftAggCall` (size 424).
pub const CALL_OFF_KIND: usize = 0;
pub const CALL_OFF_ARG: usize = 4;
pub const CALL_OFF_NXCOLS: usize = 92;

// Measured byte offsets for `SiftAggSpec` (size 26552).
pub const SPEC_OFF_NAGGS: usize = 120;
pub const SPEC_OFF_AGG: usize = 128;
pub const SPEC_OFF_NSETS: usize = 136;

// Measured byte offsets for `AggSet` (size 2616).

// Measured byte offsets for `SiftAggGroup` (size 71224).

// `SiftAggMemComp` discriminants (`src/agg/budget.h`).
pub const SIFT_AMEM_GROUP: usize = 0;
pub const SIFT_AMEM_DIST: usize = 1;
pub const SIFT_AMEM_COUNT: usize = 6;

/// C-ABI mirror of `AggAcc` (`src/agg/acc_type.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CAggAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

/// C-ABI mirror of `SiftKeyDict` (`src/agg/group/fast.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyDict {
    pub d: CSiftGranuleDict,
    pub gen_id: u64,
}

/// C-ABI mirror of `SiftHugeBytes` (`src/agg/bytes.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHugeBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: usize,
    pub cap: usize,
}

/// C-ABI mirror of `SiftAggBudget` (`src/agg/budget.h`, size 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBudget {
    pub total: u64,
    pub reserved: u64,
    pub peak_total: u64,
    pub comp_cur: [u64; SIFT_AMEM_COUNT],
    pub comp_peak: [u64; SIFT_AMEM_COUNT],
}

/// C-ABI mirror of `SiftDistinctStats` (`src/agg/distinct/distinct.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistinctStats {
    pub in_mem_entries: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub _pad: u32,
    pub peak_bytes: u64,
}

#[inline]
pub const fn agg_class_of_oid(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

#[inline]
pub const fn agg_col_class(typid: u32, scale: i32) -> u32 {
    if scale == SIFT_AGG_SCALE_DATUM || typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        agg_class_of_oid(typid)
    }
}

#[inline]
pub const fn agg_kind_distinct(kind: u32) -> bool {
    kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}

#[inline]
pub const fn agg_is_gen(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}

#[inline]
pub const fn agg_is_text_mm(kind: u32, typid: u32) -> bool {
    (kind == SAGG_MIN || kind == SAGG_MAX) && agg_class_of_oid(typid) == SAGG_C_TEXT
}

#[inline]
pub const fn agg_is_ext(kind: u32, typid: u32) -> bool {
    (kind >= SAGG_STDDEV_POP && kind <= SAGG_BOOL_AND)
        || kind == SAGG_COUNT_ROWS
        || kind == SAGG_STRING_AGG
        || agg_is_text_mm(kind, typid)
}

#[inline]
pub const fn int_width_of_oid(typid: u32) -> u8 {
    match typid {
        BOOLOID => 1,
        INT2OID => 2,
        INT4OID | DATEOID => 4,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => 8,
        _ => 0,
    }
}

/// Mirrors `sift_f8_cmp` / `sift_f8_takes` (`src/core/cmp.h`).
#[inline]
pub fn f8_takes(x: f64, cur: f64, is_min: bool) -> bool {
    let an = x.is_nan();
    let bn = cur.is_nan();
    let c = if an || bn {
        i32::from(an) - i32::from(bn)
    } else {
        i32::from(x > cur) - i32::from(x < cur)
    };
    if is_min { c <= 0 } else { c >= 0 }
}

/// Reads row `r` from an integer `CSiftVec` (`sift_vec_int`).
///
/// # Safety
/// `v` and `v.data` must be valid for index `r`.
#[inline]
pub unsafe fn vec_int_at(v: &CSiftVec, r: usize) -> i64 {
    match v.r#type {
        SVEC_I32 => {
            // SAFETY: `v.data` holds `i32` elements covering `r`.
            i64::from(unsafe { *v.data.cast::<i32>().add(r) })
        }
        SVEC_BOOL => {
            // SAFETY: `v.data` holds `u8` elements covering `r`.
            i64::from(unsafe { *v.data.cast::<u8>().add(r) })
        }
        _ => {
            // SAFETY: `v.data` holds `i64` elements covering `r`.
            unsafe { *v.data.cast::<i64>().add(r) }
        }
    }
}

/// Tests whether row `r` of `v` is non-NULL (`is_valid`).
///
/// # Safety
/// `v.valid` must be valid for word `r >> 6` when `!v.all_valid`.
#[inline]
pub unsafe fn vec_is_valid(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        true
    } else {
        // SAFETY: `v.valid` covers word `r >> 6`.
        ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

/// Computes `sift_agg_spec_fvec(spec)`.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[inline]
pub unsafe fn spec_fvec(spec: *const u8) -> i32 {
    // SAFETY: caller guarantees `spec` points to a valid `SiftAggSpec`.
    let sp = unsafe { &*spec.cast::<abi::CSiftAggSpec>() };
    let naggs = sp.naggs;
    let mut at = 2 * naggs;
    for i in 0..(naggs as usize) {
        // SAFETY: `sp.agg` covers `sp.naggs` entries.
        at += unsafe { (*sp.agg.add(i)).nxcols };
    }
    at
}

/// Computes `sift_agg_spec_nvec(spec)`.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[inline]
pub unsafe fn spec_nvec(spec: *const u8) -> i32 {
    // SAFETY: `spec` points to a valid `SiftAggSpec`.
    unsafe { spec_fvec(spec) + (*spec.cast::<abi::CSiftAggSpec>()).nfcols }
}

/// Updates a `SiftAggBudget` component (`sift_agg_budget_update`).
///
/// # Safety
/// `budget` (if non-null) and `tracked` must be valid pointers.
#[inline]
pub unsafe fn budget_update(budget: *mut CSiftAggBudget, comp: usize, tracked: *mut u64, cur: u64) {
    // SAFETY: `tracked` is valid.
    let prev = unsafe { *tracked };
    if budget.is_null() {
        // SAFETY: `tracked` is valid.
        unsafe { *tracked = cur };
        return;
    }
    // SAFETY: `budget` is valid.
    let b = unsafe { &mut *budget };
    if cur >= prev {
        let add = cur - prev;
        b.comp_cur[comp] = b.comp_cur[comp].wrapping_add(add);
        b.reserved = b.reserved.wrapping_add(add);
        if b.comp_cur[comp] > b.comp_peak[comp] {
            b.comp_peak[comp] = b.comp_cur[comp];
        }
        if b.reserved > b.peak_total {
            b.peak_total = b.reserved;
        }
    } else {
        let sub = prev - cur;
        b.comp_cur[comp] = b.comp_cur[comp].saturating_sub(sub);
        b.reserved = b.reserved.saturating_sub(sub);
    }
    // SAFETY: `tracked` is valid.
    unsafe { *tracked = cur };
}

/// Allocates `bytes` via `sift_host_alloc_huge` (zero `siglongjmp`).
///
/// # Safety
/// `cx` must be null or valid `HostMemCtx`; `err` must be valid or null.
#[inline]
pub unsafe fn alloc_pg_bytes(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    unsafe { crate::flip5_agg_exec::sift_host_alloc_huge(cx, bytes.max(1), align, zero, err) }
}

/// Reallocates `ptr` via `sift_host_realloc_huge` (zero `siglongjmp`).
///
/// # Safety
/// `ptr` must be a live PG allocation; `err` must be valid or null.
#[inline]
pub unsafe fn realloc_pg_bytes(
    ptr: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `sift_host_realloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    unsafe { crate::flip5_agg_exec::sift_host_realloc_huge(ptr, new_bytes.max(1), err) }
}

/// Mirrors inline `sift_ht_bytes` (`src/agg/ht/ht.h`).
#[inline]
pub const fn ht_bytes(ht: &crate::flip5_agg_exec::CSiftSaltedHT) -> u64 {
    (ht.capacity as u64)
        * (core::mem::size_of::<crate::flip5_agg_exec::CSiftAggSlot64>() as u64 + 1)
        + (ht.ext_cap as u64) * (ht.ext_stride as u64)
        + ht.arena_cap
}

/// Writes an error status and message into `err` when non-null.
#[inline]
pub fn set_err(err: *mut SiftErrBuf, status: sift_abi::SiftStatus, msg: &str) {
    crate::flip5_agg_exec::write_err_buf(err, status, msg, None, None);
}
