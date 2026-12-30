//! Pure-Rust Format 1 workspace ABI constants (`#![forbid(unsafe_code)]`).

use core::ffi::{c_char, c_int};

pub const SIFT_NIMG_TEXT_MAX: usize = 147_458;
pub const SIFT_COL_W128_TEXT: usize = 48;
pub const SIFT_SRC_DICT_ENTRY: usize = 255;
pub const SIFT_SRC_MAX_BOUNDS: usize = 12;
pub const SIFT_SRC_MAX_SETS: usize = 4;
pub const JSON_LEAF_ATTR_BASE: c_int = 16384;
pub const SIFT_F1_MAX_ELEM_ARRAYS: usize = 4;
pub const SIFT_F1_MAX_TYPE_TESTS: usize = 8;
pub const SCL_ARRAY: c_int = 1;
pub const SCL_OBJECT: c_int = 2;
pub const SIFT_COLW_ALL: c_int = 1;
pub const SIFT_COLW_NONNULL_NONAN: c_int = 3;
pub const SIFT_COLW_NAN: c_int = 4;
pub const SIFT_COLW_PRED: c_int = 5;
pub const SIFT_COLW_IN: c_int = 6;
pub const SIFT_COLW_NOTIN: c_int = 7;
pub const SIFT_COLW_ISNULL: c_int = 8;
pub const SIFT_COLW_NOTNULL: c_int = 9;
pub const SIFT_COLW_SHAPE_FIRST: c_int = 16;
pub const SIFT_SRC_JT_NONE: u32 = 0x20;
pub const SIFT_SRC_JT_ALL: u32 = 0x7F;
pub const SIFT_CAGG_LOOSE: u32 = 4;
pub const JSON_EXTRACT_VALUE: c_int = 1;
pub const JSON_EXTRACT_INEXACT: c_int = 3;
pub const ARRAY_ITER_END: c_int = 0;
pub const ARRAY_ITER_NULL: c_int = 1;
pub const ARRAY_ELEMENT_VALUE: i64 = 1;
pub const SIFT_F1_JSON_VALUE: u8 = 1;
pub const SIFT_F1_JSON_TYPE: u8 = 2;
pub const SIFT_F1_JSON_PRESENT: u8 = 3;
pub const SIFT_F1_JSON_HELD: u8 = 4;
pub const SIFT_F1_JSON_NUM_MATCH: u8 = 5;
pub const PG_ENUM_TYPE_KIND: c_char = b'e' as c_char;
