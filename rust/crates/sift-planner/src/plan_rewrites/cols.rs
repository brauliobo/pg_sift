//! Safe-Rust column resolution, derivation eligibility, and refusal-detail engine
//! for `src/agg/plan/cols.c`.

use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID};

/// Virtual attribute and store constants verified against C headers by `rust-abi.py`.

pub const SIFT_AGG_XFLAG_VATT: i32 = 12288;
pub const SIFT_AGG_XTESTS: i32 = sift_abi::agg::MAX_UNNEST_TESTS as i32;
pub const INDEX_MAX_KEYS: i32 = 32;
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;
pub use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_NONE};
pub use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
pub const SAGG_J_LEFT_EQUI: u64 = 2;
pub const SAGG_J_RANGE_LEFT: u64 = 12;

/// Pure check for whether a member type is readable as an unnest map value.
pub fn unnest_member_type_ok(typid: u32) -> bool {
    matches!(typid, FLOAT8OID | FLOAT4OID | INT8OID | INT4OID | INT2OID)
}

/// Pure check for unnest member eligibility rules matching `member_of()` in `cols.c`.
pub fn unnest_member_allowed(
    is_unnest: bool,
    unnest_keys: bool,
    is_length: bool,
    numeric_match: bool,
    jsonb_cast: bool,
    typid: u32,
    leaf_parent: i32,
    leaf_store: u64,
) -> bool {
    if !is_unnest {
        return true;
    }
    if !is_length && leaf_parent >= 0 && leaf_store != u64::from(SIFT_COLS_F8) && leaf_store != u64::from(SIFT_COLS_F4)
    {
        return false;
    }
    if !numeric_match
        && typid != FLOAT8OID
        && !jsonb_cast
        && leaf_parent >= 0
        && (!unnest_keys || leaf_store != u64::from(SIFT_COLS_F8) || !unnest_member_type_ok(typid))
    {
        return false;
    }
    !(!unnest_keys
        && !is_length
        && !jsonb_cast
        && !numeric_match
        && matches!(typid, BOOLOID | INT2OID | INT4OID | INT8OID))
}

/// Pure check for whether a piped join keeps every fact row (`sift_agg_piped_keeps_fact`).
pub fn piped_dims_keep_fact(dims: impl IntoIterator<Item = (u64, bool, bool, bool)>) -> bool {
    dims.into_iter().all(|(mode, has_on, first_row, probed)| {
        (mode == SAGG_J_LEFT_EQUI || mode == SAGG_J_RANGE_LEFT) && !has_on && !first_row && !probed
    })
}
