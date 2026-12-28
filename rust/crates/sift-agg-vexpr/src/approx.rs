//! Safe approximate distinct count (`sift.approx_count_distinct`) hash-kind
//! classification and sketch/vector eligibility moved out of `src/agg/approx.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_INT8: u32 = 20;
pub const OID_TEXT: u32 = 25;
pub(crate) const OID_VARCHAR: u32 = 1043;
pub const OID_DATE: u32 = 1082;
pub(crate) const OID_TIMESTAMP: u32 = 1114;
pub(crate) const OID_TIMESTAMPTZ: u32 = 1184;
pub const OID_UUID: u32 = 2950;

pub const APPROX_HASH_GENERIC: i32 = 0;
pub const APPROX_HASH_I16: i32 = 1;
pub const APPROX_HASH_I32: i32 = 2;
pub const APPROX_HASH_I64: i32 = 3;
pub const APPROX_HASH_TEXT: i32 = 4;
pub const APPROX_HASH_UUID: i32 = 5;

pub use sift_abi::agg::SAGG_GEN_PG;

pub(crate) const SAGG_SRC_ATTR: u32 = 0;

/// Classifies `approx_hash_kind(typid, collid)`.
#[inline]
pub fn classify_approx_hash_kind(typid: u32, coll_is_det_or_invalid: bool) -> i32 {
    match typid {
        OID_INT2 => APPROX_HASH_I16,
        OID_INT4 | OID_DATE => APPROX_HASH_I32,
        OID_INT8 | OID_TIMESTAMP | OID_TIMESTAMPTZ => APPROX_HASH_I64,
        OID_TEXT | OID_VARCHAR => {
            if coll_is_det_or_invalid {
                APPROX_HASH_TEXT
            } else {
                APPROX_HASH_GENERIC
            }
        }
        OID_UUID => APPROX_HASH_UUID,
        _ => APPROX_HASH_GENERIC,
    }
}

/// Returns whether a 64-bit vector cell should be hashed as `i32` (for int2/int4/date).
#[inline]
pub fn approx_i64_uses_i32_hash(typid: u32) -> bool {
    matches!(typid, OID_INT2 | OID_INT4 | OID_DATE)
}

#[derive(Debug)]
pub struct ApproxSketchEligibleArgs {
    pub kind: u32,
    pub fclause: i32,
    pub nxcols: i32,
    pub arg_src: u32,
    pub arg_jleaf: i32,
    pub arg_derive: i32,
    pub nargs: i32,
    pub has_distinct: bool,
    pub has_order: bool,
    pub arg0_is_var: bool,
    pub coll_det_or_invalid: bool,
    pub is_approx_fn: bool,
}
/// Checks `sift_agg_agg_sketch` eligibility.
#[inline]
pub fn approx_sketch_eligible(
    ApproxSketchEligibleArgs {
        kind,
        fclause,
        nxcols,
        arg_src,
        arg_jleaf,
        arg_derive,
        nargs,
        has_distinct,
        has_order,
        arg0_is_var,
        coll_det_or_invalid,
        is_approx_fn,
    }: ApproxSketchEligibleArgs,
) -> bool {
    kind == SAGG_GEN_PG
        && fclause == 0
        && nxcols == 0
        && arg_src == SAGG_SRC_ATTR
        && arg_jleaf <= 0
        && arg_derive <= 0
        && nargs == 1
        && !has_distinct
        && !has_order
        && arg0_is_var
        && coll_det_or_invalid
        && is_approx_fn
}

/// Checks `sift_approx_vec_ok` eligibility.
#[inline]
pub fn approx_vec_eligible(
    is_approx_trans: bool,
    sorted: bool,
    nargs: i32,
    arg0_varies: bool,
    arg0_has_expr: bool,
    typid: u32,
    coll_det_or_invalid: bool,
) -> bool {
    is_approx_trans
        && !sorted
        && nargs == 1
        && arg0_varies
        && !arg0_has_expr
        && classify_approx_hash_kind(typid, coll_det_or_invalid) != APPROX_HASH_GENERIC
}
