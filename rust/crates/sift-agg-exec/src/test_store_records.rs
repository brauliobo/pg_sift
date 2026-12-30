//! Pure-Rust data records and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
#[repr(C)]
pub struct CStoreAtt {
    pub attno: i16,
    pub _pad0: i16,
    pub typid: u32,
    pub typmod: i32,
    pub vec_type: u32,
    pub scale: i16,
    pub prec: i16,
    pub is_wide: bool,
    pub _pad1: [u8; 3],
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct CStoreStats {
    pub live_rows: f64,
    pub stored_bytes: u64,
    pub allvis_frac: f64,
    pub _rest: [u8; 16],
}

#[derive(Debug, Copy, Clone, Default)]
pub struct CardResult {
    pub npreds: i32,
    pub nrest: i32,
    pub replaced: bool,
    pub pg_rows: f64,
    pub rows: f64,
    pub calls: i32,
}
