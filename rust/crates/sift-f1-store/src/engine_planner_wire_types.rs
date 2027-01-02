//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const ELEM_UNNEST: u32 = 0;

pub const ELEM_PATH: u32 = 2;

pub const ELEM_INT_ARRAY: u32 = 5;

pub const ELEM_MEMBERS: u32 = 6;

pub const ELEM_EACH: u32 = 7;

pub const ELEM_EACH_TEXT: u32 = 8;

pub const UNNEST_JOIN: u32 = 0;

pub const UNNEST_EXISTS: u32 = 1;

pub const UNNEST_GROUPS: u32 = 2;

pub const DEFAULT_COLLATION: u32 = 100;

pub use sift_abi::ffi::CSiftAggPathBound as PathBound;

#[repr(C)]
#[derive(Debug)]
pub struct UnnestColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
}
