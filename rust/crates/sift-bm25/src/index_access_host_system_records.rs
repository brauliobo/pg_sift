//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aScanKey {
    pub attno: i16,
    pub strategy: u16,
    pub is_null: bool,
    pub arg: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aIndexInfo {
    pub relid: u32,
    pub heap_relid: u32,
    pub nkeyatts: c_int,
    pub natts: c_int,
    pub is_unique: bool,
    pub nulls_not_distinct: bool,
    pub is_valid: bool,
    pub is_ready: bool,
    pub has_pred: bool,
    pub is_sift_am: bool,
    pub relkind: u8,
    pub positions: bool,
    pub analyzer_kind: c_int,
    pub build_segments: c_int,
    pub k1: f32,
    pub b: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aDocTextState {
    pub snapshot: bool,
    pub batch_left: u32,
    pub nblocks: u32,
    pub settle: bool,
    pub has_window: bool,
    pub nwin: u32,
    pub wpos: u32,
    pub wmax: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aProbeRowOut {
    pub status: c_int,
    pub xwait: u32,
    pub token: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aDirMeta {
    pub version: u32,
    pub nsegs: c_int,
    pub meta_flags: u32,
    pub layout_differs: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aLexRes {
    pub status: c_int,
    pub len: c_int,
}
