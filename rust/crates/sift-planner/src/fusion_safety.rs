//! Pure-Rust raising-safety, cast-safety, overflow, path-flag, and fixed-point
//! constant-parameter proofs for `agg/fuse/safety*` and `agg/jsonb_*`.

use sift_abi::pg::{FIRST_NORMAL_OID, FLOAT4OID};
pub const OID_BOOL: u32 = 16;
pub const OID_TEXT: u32 = 25;
pub const OID_FLOAT8: u32 = 701;
pub const OID_NUMERIC: u32 = 1700;
pub const OID_JSONB: u32 = 3802;

pub use sift_abi::agg::{SAGG_AVG, SAGG_STDDEV_POP, SAGG_SUM};

pub const SAGG_E_UNNEST: u32 = 0;
pub const SAGG_E_RECORDSET: u32 = 1;
pub const SAGG_E_MEMBERS: u32 = 6;
pub const SAGG_E_EACH: u32 = 7;

pub const SAGG_V_TEXT: u32 = 1;
pub const SAGG_V_CAST: u32 = 3;

pub const SIFT_FUSE_PATHS_DONE: u8 = 0x01;

/// Checks whether an ordering operator and type are built-in and non-user-compared.
#[inline]
pub const fn fuse_sort_op_safe(op: u32, fn_oid: u32, typid: u32, user_compared: bool) -> bool {
    op != 0 && op < FIRST_NORMAL_OID && fn_oid != 0 && fn_oid < FIRST_NORMAL_OID && typid != 0 && !user_compared
}

/// Classifies a `SiftAggCol` read for `jsonb_order`: returns leaf index (`>= 0`),
/// member read index, or `-1` if the read cannot raise.
#[inline]
pub const fn jsonb_col_raising_read(
    jmember: i32,
    jleaf: i32,
    jtype: bool,
    jint: bool,
    jsonb_cast: bool,
    typid: u32,
    member_read_id: i32,
) -> i32 {
    if jmember > 0 {
        if typid != OID_TEXT && typid != OID_JSONB && (typid != OID_BOOL || jsonb_cast) { member_read_id } else { -1 }
    } else if jleaf > 0 && !jtype && (typid == OID_FLOAT8 || typid == FLOAT4OID || typid == OID_BOOL || jint) {
        jleaf - 1
    } else {
        -1
    }
}
