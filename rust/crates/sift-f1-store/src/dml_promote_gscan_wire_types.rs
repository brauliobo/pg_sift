//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSegMeta {
    pub gen_id: u64,
    pub flags: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub format: u32,
    pub kind: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1RecMeta {
    pub off: u16,
    pub flags: u16,
    pub xmin: u32,
    pub cmin: u32,
}
