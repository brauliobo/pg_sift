//! Safe datum type classification, generic-key helpers, and WHERE bound
//! interval logic moved out of `src/agg/datum.c` and `src/agg/bounds.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

pub const OID_BOOL: u32 = 16;
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_DATE: u32 = 1082;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TIMESTAMPTZ: u32 = 1184;
pub const OID_NUMERIC: u32 = 1700;

pub use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
};

pub use sift_abi::agg::{
    SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_STRVIEW,
};

/// `sift_agg_type_native`: native vector class and not `NUMERICOID`.
#[inline]
pub fn agg_type_is_native(base_typid: u32, agg_class: i32) -> bool {
    agg_class != SAGG_C_NONE as i32 && base_typid != OID_NUMERIC
}

/// `sift_agg_type_generic`: grouped via generic interner.
#[inline]
pub fn agg_type_is_generic(base_typid: u32, agg_class: i32) -> bool {
    agg_class == SAGG_C_NONE as i32 || agg_class == SAGG_C_F64 as i32 || base_typid == OID_NUMERIC
}

/// `sift_agg_vec_type_of`: native vector type for `base_typid`, else `SVEC_DATUM`.
#[inline]
pub fn agg_vec_type_of(base_typid: u32, agg_class: i32) -> u32 {
    if !agg_type_is_native(base_typid, agg_class) {
        return SVEC_DATUM;
    }
    match u32::try_from(agg_class) {
        Ok(SAGG_C_I32) => SVEC_I32,
        Ok(SAGG_C_F64) => SVEC_F64,
        Ok(SAGG_C_BOOL) => SVEC_BOOL,
        Ok(SAGG_C_TEXT) => SVEC_STRVIEW,
        _ => SVEC_I64,
    }
}

/// `sift_agg_result_vec_type`: result vector type for a native PG expression.
#[inline]
pub fn agg_result_vec_type(agg_class: i32) -> u32 {
    match u32::try_from(agg_class) {
        Ok(SAGG_C_F64) => SVEC_F64,
        Ok(SAGG_C_TEXT) => SVEC_STRVIEW,
        _ => SVEC_I64,
    }
}

/// Computes next dictionary-code epoch (`key_dict_epoch`). Returns `(new_epoch, need_zero)`.
#[inline]
pub fn next_dict_epoch(cur: u32) -> (u32, bool) {
    let next = cur.wrapping_add(1);
    if next == 0 { (1, true) } else { (next, false) }
}

/// Computes `(has_lo, lo, has_hi, hi)` for a WHERE bound comparison (`bound_of_op`).
/// Returns `None` if the comparison does not produce a finite bound (e.g. `NE`, or `> MAX` / `< MIN`).
#[inline]
pub fn bound_interval_for_cmp(cmp: i32, swapped: bool, v: i64) -> Option<(bool, i64, bool, i64)> {
    let c = if swapped {
        match cmp {
            SCMP_LT => SCMP_GT,
            SCMP_LE => SCMP_GE,
            SCMP_GT => SCMP_LT,
            SCMP_GE => SCMP_LE,
            other => other,
        }
    } else {
        cmp
    };
    if c == SCMP_EQ {
        Some((true, v, true, v))
    } else if c == SCMP_GE {
        Some((true, v, false, 0))
    } else if c == SCMP_GT && v < i64::MAX {
        Some((true, v + 1, false, 0))
    } else if c == SCMP_LE {
        Some((false, 0, true, v))
    } else if c == SCMP_LT && v > i64::MIN {
        Some((false, 0, true, v - 1))
    } else {
        None
    }
}

/// Returns whether `typid` is an integer/date/timestamp type eligible for granule bounds (`bound_type`).
#[inline]
pub fn is_bound_type(typid: u32) -> bool {
    matches!(
        typid,
        OID_INT2 | OID_INT4 | OID_INT8 | OID_DATE | OID_TIMESTAMP | OID_TIMESTAMPTZ
    )
}

/// Returns whether constant type `const_typid` can bound column `var_typid` (`bound_operand`).
#[inline]
pub fn bound_types_compatible(var_typid: u32, const_typid: u32) -> bool {
    if !is_bound_type(var_typid) || !is_bound_type(const_typid) {
        return false;
    }
    if var_typid == const_typid {
        return true;
    }
    matches!(var_typid, OID_INT2 | OID_INT4 | OID_INT8)
        && matches!(const_typid, OID_INT2 | OID_INT4 | OID_INT8)
}
