//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const NET_MAGIC: u32 = 0x5445_474E;

pub const NET_TRAILER: u64 = 16;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct NetHeaderC {
    pub magic: u32,
    pub nsb: u32,
    pub ncols: u32,
    pub pad: u32,
    pub units_off: u64,
    pub agg_off: u64,
    pub blob_off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct NetUnitC {
    pub ndead: u32,
    pub len: [u32; 2],
    pub pad: u32,
    pub off: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq)]
pub struct NetAggC {
    pub nvals: u32,
    pub nnull: u32,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub sum: [u64; 2],
    pub sumsq: [u64; 2],
    pub zflags: u32,
    pub flags: u32,
    pub has_sums: u32,
    pub pad: u32,
}
