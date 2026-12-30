//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_CORR_VAL_NULL: u8 = 1;

pub const SIFT_CORR_VAL_GROUP: u8 = 2;

pub const SIFT_CORR_VAL_CHILD: u8 = 4;

pub const SIFT_CORR_ROW_F_HAS_ELEMS: u16 = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTransformCorrection {
    pub consumer_identity: u64,
    pub source_gen: u64,
    pub src_granule: u32,
    pub dst_idx: u16,
    pub _pad0: u16,
    pub dst_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCorrRowHdr {
    pub nvals: u16,
    pub flags: u16,
    pub str_bytes: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCorrVal {
    pub leaf: u16,
    pub kind: u8,
    pub isnull: u8,
    pub str_len: u32,
    pub val: i64,
}
