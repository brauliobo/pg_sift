//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI `SiftTblRec` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblRec {
    pub len: u32,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub inline_len: u16,
    pub aux: u32,
    pub token: u32,
}

/// C-ABI `SiftTblKeyState` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblKeyState {
    pub known: bool,
    pub _pad: [u8; 7],
    pub rows: i64,
    pub units: i64,
    pub units_per_key: f64,
    pub out_of_order_pct: f64,
}

/// C-ABI `SiftTblMaintain` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblMaintain {
    pub busy: bool,
    pub _pad0: [u8; 7],
    pub dead_rows: i64,
    pub promoted: c_int,
    pub merged: c_int,
    pub blocks_before: u32,
    pub blocks_after: u32,
}

/// C-ABI `SiftTblAbortScan` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblAbortScan {
    pub seg: c_int,
    pub unit: u32,
}
