//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::{c_char, c_int};

pub const SCOPE_LAYOUT_MEAS: usize = 128;

pub const SCOPE_LAYOUT_FLAGS: usize = 3;

pub const SCOPE_LAYOUT_FLAG_LEN: usize = 64;

pub const SCOPE_LAYOUT_LIST_CUBES: usize = 4;

pub const SCOPE_LAYOUT_LC_STR: usize = 3;

pub const SCOPE_LAYOUT_LC_VAL: usize = 2;

pub const SCOPE_MAX_BIN_BANDS_C: usize = 6;

pub const SCOPE_GSET_BAND_ROLLUP: u8 = 1;

pub const SCOPE_GSET_GRAND_TOTAL: u8 = 2;

pub const SCOPE_MAX_LC_FILTERS_C: usize = 16;

pub const SCOPE_MAX_LC_COLS_C: usize = 32;

pub const SCOPE_LOOKUP_MAX_KEYS_C: usize = 8;

/// C-ABI mirror of `SiftScopeLayoutDim` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayoutDim {
    pub col: c_int,
    pub path: c_int,
    pub kind: u8,
    pub nflags: u8,
    pub flags: [[c_char; SCOPE_LAYOUT_FLAG_LEN]; SCOPE_LAYOUT_FLAGS],
}

/// C-ABI mirror of `SiftScopeLayoutRollup` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeLayoutRollup {
    pub nd: u8,
    pub dim: [u8; 3],
}

/// C-ABI mirror of `SiftScopeLayoutListCube` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub str_leaf: [u16; SCOPE_LAYOUT_LC_STR],
    pub val_leaf: [u16; SCOPE_LAYOUT_LC_VAL],
    pub val_is_float: [u8; SCOPE_LAYOUT_LC_VAL],
}

/// C-ABI mirror of `ScopeListCubeFilter` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeListCubeFilter {
    pub str_idx: u8,
    pub op: u8,
    pub is_where: u8,
    pub val_idx: i16,
}

/// C-ABI mirror of `ScopeDimFilter` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeDimFilter {
    pub dim: c_int,
    pub op: u8,
    pub neg: u8,
    pub ival: i64,
    pub str_idx: c_int,
    pub funcid: u32,
    pub collid: u32,
}

/// C-ABI mirror of `ScopeKeyGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeKeyGroup {
    pub r#type: u32,
    pub coll: u32,
}

impl From<&CScopeDimFilter> for crate::dim::DimFilterPack {
    fn from(f: &CScopeDimFilter) -> Self {
        Self {
            dim: f.dim,
            op: f.op,
            neg: f.neg,
            str_idx: f.str_idx,
            ival: f.ival,
            funcid: f.funcid,
            collid: f.collid,
        }
    }
}
