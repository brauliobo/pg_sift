//! PostgreSQL OIDs, planner node tags and limits shared by the `sift_col` compilers.

pub use sift_abi::pg::BOOLOID;

pub(crate) const BT_EQ: i32 = 3;
pub(crate) const BT_GE: i32 = 4;
pub(crate) const BT_GT: i32 = 5;
pub(crate) const BT_LE: i32 = 2;
pub(crate) const BT_LT: i32 = 1;
pub use sift_abi::pg::DATEOID;

pub(crate) const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
pub use sift_abi::pg::{FIRST_NORMAL_OID, FLOAT8OID};

pub(crate) const F_DATE_TIMESTAMP: u32 = 2029;
pub(crate) const F_DATE_TIMESTAMPTZ: u32 = 1178;
pub(crate) const F_INT4_INT2: u32 = 313;
pub use sift_abi::pg::{INT2OID, INT4OID, INT8OID, INTERVALOID};

pub(crate) const MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
pub use sift_abi::pg::NUMERICOID;

pub(crate) const OR_EXPR: u64 = 1;
pub const SIFT_CUT_DENSE: i32 = 3;
pub const SIFT_CUT_NONE: i32 = 0;
pub const SIFT_CUT_RANK: i32 = 2;
pub const SIFT_CUT_ROWS: i32 = 1;
pub(crate) const TAG_BOOLEXPR: u64 = 6;
pub const TAG_CASEEXPR: u64 = 10;
pub(crate) const TAG_COALESCE: u64 = 11;
pub const TAG_CONST: u64 = 2;
pub(crate) const TAG_FUNCEXPR: u64 = 5;
pub(crate) const TAG_NULLTEST: u64 = 7;
pub const TAG_OPEXPR: u64 = 4;
pub const TAG_PARAM: u64 = 3;
pub(crate) const TAG_SAOP: u64 = 9;
pub(crate) const TAG_SUBLINK: u64 = 14;
pub const TAG_VAR: u64 = 1;
pub use sift_abi::pg::{TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID, VARHDRSZ};
