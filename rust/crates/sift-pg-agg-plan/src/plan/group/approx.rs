//! Thin C-ABI shim for `src/agg/approx.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_vexpr::approx_ops`.

use core::ffi::c_int;

use sift_agg_vexpr::approx::approx_i64_uses_i32_hash;
use sift_agg_vexpr::approx::approx_sketch_eligible;
use sift_agg_vexpr::approx::approx_vec_eligible;
use sift_agg_vexpr::approx::classify_approx_hash_kind;

/// Classifies `approx_hash_kind` for `src/agg/approx.c`.
pub fn sift_rs_approx_hash_kind(typid: u32, coll_det_or_invalid: bool) -> c_int {
    classify_approx_hash_kind(typid, coll_det_or_invalid)
}

/// Returns whether an `SVEC_I64` cell hashes via `i32` (`INT2`/`INT4`/`DATE`).
pub fn sift_rs_approx_i64_as_i32(typid: u32) -> bool {
    approx_i64_uses_i32_hash(typid)
}

/// Checks `sift_agg_agg_sketch` eligibility.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_approx_sketch_ok(
    kind: u32,
    fclause: c_int,
    nxcols: c_int,
    arg_src: u32,
    arg_jleaf: c_int,
    arg_derive: c_int,
    nargs: c_int,
    has_distinct: bool,
    has_order: bool,
    arg0_is_var: bool,
    coll_det_or_invalid: bool,
    is_approx_fn: bool,
) -> bool {
    approx_sketch_eligible(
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
    )
}

/// Checks `sift_approx_vec_ok` eligibility.
pub fn sift_rs_approx_vec_ok(
    is_approx_trans: bool,
    sorted: bool,
    nargs: c_int,
    arg0_varies: bool,
    arg0_has_expr: bool,
    typid: u32,
    coll_det_or_invalid: bool,
) -> bool {
    approx_vec_eligible(
        is_approx_trans,
        sorted,
        nargs,
        arg0_varies,
        arg0_has_expr,
        typid,
        coll_det_or_invalid,
    )
}
