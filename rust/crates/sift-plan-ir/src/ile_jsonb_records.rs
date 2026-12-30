//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const JPI_NULL: u64 = 0;

pub const JPI_STRING: u64 = 1;

pub const JPI_NUMERIC: u64 = 2;

pub const JPI_BOOL: u64 = 3;

pub const JPI_AND: u64 = 4;

pub const JPI_OR: u64 = 5;

pub const JPI_NOT: u64 = 6;

pub const JPI_IS_UNKNOWN: u64 = 7;

pub const JPI_EQUAL: u64 = 8;

pub const JPI_NOT_EQUAL: u64 = 9;

pub const JPI_LESS: u64 = 10;

pub const JPI_GREATER: u64 = 11;

pub const JPI_LE: u64 = 12;

pub const JPI_GE: u64 = 13;

pub const JPI_ANY_ARRAY: u64 = 21;

pub const JPI_ANY_KEY: u64 = 22;

pub const JPI_ANY: u64 = 24;

pub const JPI_KEY: u64 = 25;

pub const JPI_CURRENT: u64 = 26;

pub const JPI_ROOT: u64 = 27;

pub const JPI_FILTER: u64 = 29;

pub const JPI_EXISTS: u64 = 30;

pub const JPI_TYPE: u64 = 31;

pub const JPI_STARTS_WITH: u64 = 41;

pub const JSONPATH_OID: u32 = 4072;
