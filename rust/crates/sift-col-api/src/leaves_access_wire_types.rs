//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
#[repr(C)]
pub struct CmFormatFlags {
    pub phase: i64,
    pub major: u64,
    pub journal_ready: bool,
    pub tracks_addresses: bool,
    pub infer_paths: bool,
    pub auto_key: bool,
}

#[derive(Debug)]
#[repr(C)]
pub struct CmSnapshot {
    pub invalidation: u64,
    pub command: u64,
    pub xmin: u64,
    pub xmax: u64,
    pub count: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct CmIndexFlags {
    pub live: bool,
    pub unique: bool,
    pub pair: bool,
}
