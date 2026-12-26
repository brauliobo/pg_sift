//! Live Rust shape/type/period normalization helpers for `src/agg/star/row.h`,
//! replacing the core logic of `src/agg/star/row.c` (224 LOC).

use core::ffi::c_int;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::TIMESTAMPOID;

use crate::plan::abi::star::{
    SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR, star_period,
};
use crate::plan::consts::SSC_INT;
use sift_pg_agg_abi::plan_star::CSiftStarShape;

/// Returns byte width of an `SSC_INT` payload column in dense form (`sift_star_int_width`).
pub fn sift_star_int_width(typid: u32) -> u8 {
    match typid {
        BOOLOID => 1,
        INT2OID => 2,
        INT4OID | DATEOID => 4,
        _ => 8,
    }
}

/// Maps PG type classification flags to `SiftStarCls` (`SSC_INT`, `SSC_F64`, `SSC_STR`).
pub fn sift_rs_star_cls_from_flags(native: bool, typbyval: bool, agg_cls: u32) -> u32 {
    if !native {
        return if typbyval { SSC_INT } else { SSC_STR };
    }
    // SAGG_C_F64 = 3, SAGG_C_TEXT = 5 (from src/agg/vclass.h)
    match agg_cls {
        3 => SSC_F64,
        5 => SSC_STR,
        _ => SSC_INT,
    }
}

/// Builds a `SiftStarShape` from extracted `SiftAggXDim` fields.
///
/// # Safety
/// `kcls`, `pcls`, `ftype`, `ktype`, `ptype`, and `sh_out` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_star_shape_build(
    mode: u32,
    nkeys: c_int,
    null_safe: u32,
    npay: c_int,
    budget: u64,
    has_on: bool,
    sparse: bool,
    span: f64,
    plan_rows: f64,
    ftype: *const u32,
    ktype: *const u32,
    kcls: *const u32,
    ptype: *const u32,
    pcls: *const u32,
    sh_out: *mut CSiftStarShape,
) {
    let mut sh = CSiftStarShape {
        mode,
        nkeys,
        null_safe,
        date_to_ts_mask: 0,
        dim_date_to_ts_mask: 0,
        kcls: [0; SIFT_STAR_MAX_KEYS],
        npay,
        pcls: [0; SIFT_STAR_MAX_PAY],
        pwidth: [0; SIFT_STAR_MAX_PAY],
        on: has_on,
        lo_inc: true,
        hi_inc: true,
        sparse,
        dense_span: 0,
        est_rows: 0,
        budget,
    };
    if !sparse && span > 0.0 && span <= f64::from(u32::MAX / 2) {
        sh.dense_span = span as u32;
    }
    if plan_rows > 0.0 {
        sh.est_rows = plan_rows.min(f64::from(u32::MAX)) as u32;
    }
    let is_per = star_period(mode);
    for k in 0..(nkeys as usize) {
        // SAFETY: `kcls`, `ftype`, and `ktype` have `nkeys` elements.
        unsafe {
            let ft = *ftype.add(k);
            let kt = *ktype.add(k);
            sh.kcls[k] = if is_per { SSC_INT } else { *kcls.add(k) };
            if !is_per && ft == DATEOID && kt == TIMESTAMPOID {
                sh.date_to_ts_mask |= 1u32 << k;
            }
            if !is_per && ft == TIMESTAMPOID && kt == DATEOID {
                sh.dim_date_to_ts_mask |= 1u32 << k;
            }
        }
    }
    for c in 0..(npay as usize) {
        // SAFETY: `pcls` and `ptype` have `npay` elements.
        unsafe {
            sh.pcls[c] = *pcls.add(c);
            sh.pwidth[c] = sift_star_int_width(*ptype.add(c));
        }
    }
    // SAFETY: `sh_out` is writable.
    unsafe {
        *sh_out = sh;
    }
}

/// Normalizes a deserialized PG range bound pair into closed inclusive `i64` bounds.
///
/// Returns `true` when the period is non-empty and sets `*lo_out`, `*hi_out`.
///
/// # Safety
/// `lo_out` and `hi_out` must be writable.
pub unsafe fn sift_rs_star_norm_period(
    lo_inf: bool,
    lo_inc: bool,
    lo_val: i64,
    hi_inf: bool,
    hi_inc: bool,
    hi_val: i64,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    let mut lo = if lo_inf { i64::MIN } else { lo_val };
    let mut hi = if hi_inf { i64::MAX } else { hi_val };
    if (!lo_inf && !lo_inc && lo == i64::MAX) || (!hi_inf && !hi_inc && hi == i64::MIN) {
        return false;
    }
    if !lo_inf && !lo_inc {
        lo += 1;
    }
    if !hi_inf && !hi_inc {
        hi -= 1;
    }
    // SAFETY: `lo_out` and `hi_out` are writable.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    lo <= hi
}
