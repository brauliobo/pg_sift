//! Shared C-ABI constants for `agg_core::exec`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGGGEN_INIT;
pub(crate) const AGGGEN_NULL: i64 = 2;
pub(crate) const CMP_NO_ID: u32 = u32::MAX;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_ARENA_ALIGN;
pub(crate) const SIFT_KEYTAB_NONE: u32 = u32::MAX;
pub const SIFT_VK_AK_COUNT_STAR: u8 = 0;
pub const SIFT_VK_AK_MAX: u8 = 5;
pub const SIFT_VK_AK_MAX_F: u8 = 7;
pub const SIFT_VK_AK_MIN: u8 = 4;
pub const SIFT_VK_AK_MIN_F: u8 = 6;
pub const SIFT_VK_AK_SUM_F: u8 = 3;
pub const SIFT_VK_GRANULE_ROWS: u32 = 8192;
pub const SIFT_VK_MAXAGGS: usize = 16;
pub const SIFT_VK_MAXCOLS: usize = 16;
pub const SIFT_VK_MAXKEYS: usize = 8;
pub const SIFT_VK_NONE8: u8 = 255;
pub const SIFT_VK_OP_LOAD_COL: u32 = 0;
pub const SIFT_VK_OP_MASK_AND: u32 = 12;
pub const SIFT_VK_T_F64: u32 = 3;
pub const SIFT_VK_T_I32: u32 = 0;
pub const SIFT_VK_T_I64: u32 = 1;
pub(crate) const SVF_EPOCH: i32 = 9;
pub(crate) const SVX_ABS: u32 = 10;
pub(crate) const SVX_ADD: u32 = 4;
pub(crate) const SVX_AND: u32 = 13;
pub(crate) const SVX_BOOL_CONST: u32 = 19;
pub(crate) const SVX_CASE: u32 = 21;
pub(crate) const SVX_CAST: u32 = 3;
pub(crate) const SVX_CMP: u32 = 11;
pub(crate) const SVX_COALESCE: u32 = 20;
pub(crate) const SVX_COL: u32 = 0;
pub(crate) const SVX_CONST: u32 = 1;
pub(crate) const SVX_DATE_TRUNC: u32 = 22;
pub(crate) const SVX_DIV: u32 = 7;
pub(crate) const SVX_EXTRACT: u32 = 23;
pub(crate) const SVX_IS_NOT_NULL: u32 = 17;
pub(crate) const SVX_IS_NULL: u32 = 16;
pub(crate) const SVX_MASK_IN: u32 = 18;
pub(crate) const SVX_MOD: u32 = 8;
pub(crate) const SVX_MUL: u32 = 6;
pub(crate) const SVX_NEG: u32 = 9;
pub(crate) const SVX_NOT: u32 = 15;
pub(crate) const SVX_NULL: u32 = 2;
pub(crate) const SVX_OR: u32 = 14;
pub(crate) const SVX_SUB: u32 = 5;
pub(crate) const SWIN_ROW_NUMBER: u32 = 0;
