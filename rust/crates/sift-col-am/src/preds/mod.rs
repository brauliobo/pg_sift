#![forbid(unsafe_code)]

//! Predicate extraction from PostgreSQL `ScanKey` and planner clause IRs into
//! `sift_col_api::{ColPred, ColGroupPred}` (`src/col/am/{preds.h,preds.c}`).

mod helpers;

pub use helpers::{
    DATEVAL_NOBEGIN, DATEVAL_NOEND, SIFT_LIKE_INFIX_MIN, USECS_PER_DAY, is_int_pair, is_xtime_pair,
    like_escape,
};

/// B-tree and `sift_col` extended scan strategy numbers (`preds.h`).
pub const BT_LT_STRATEGY: u16 = 1;
pub const BT_LE_STRATEGY: u16 = 2;
pub const BT_EQ_STRATEGY: u16 = 3;
pub const BT_GE_STRATEGY: u16 = 4;
pub const BT_GT_STRATEGY: u16 = 5;
pub const COL_STRAT_NE: u16 = 6;
pub const COL_STRAT_LIKE: u16 = 7;
pub const COL_STRAT_STARTS_WITH: u16 = 8;
pub const COL_STRAT_NOT_LIKE: u16 = 9;
pub const COL_STRAT_RANGE_FIRST: u16 = 10;
pub const COL_STRAT_RANGE_LAST: u16 = 18;
pub const COL_STRAT_NET_FIRST: u16 = 21;
pub const COL_STRAT_NET_LAST: u16 = 25;

/// PostgreSQL `ScanKey` flags mirrored for pure-Rust translation (`access/skey.h`).
pub const SK_ISNULL: u32 = 0x0001;
pub const SK_SEARCHARRAY: u32 = 0x0020;
pub const SK_SEARCHNULL: u32 = 0x0040;
pub use sift_abi::pg::SK_SEARCHNOTNULL;
