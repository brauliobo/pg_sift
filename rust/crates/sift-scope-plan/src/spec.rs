//! Slot encoding of scope target columns (`SCOPE_COL_*`).

pub const SCOPE_COL_KEY: i32 = -1;
pub const SCOPE_COL_MONTH: i32 = -2;
pub const SCOPE_COL_KEYS: i32 = -3;
pub const SCOPE_TOPK_MAX: i32 = 1000;
/// The filter of an aggregate that counts the values of a dimension, or the members with a measure.
pub const FCLAUSE_DIST_DIM: i32 = 0x0400;
pub const FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
