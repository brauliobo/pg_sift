//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTransformColDigest {
    pub attnum: i16,
    pub _pad: [u8; 6],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleState {
    pub slot: u32,
    pub flags: u16,
    pub pad0: u16,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<CTransformColDigest>() == 24);

const _: () = assert!(core::mem::size_of::<CGranuleState>() == 56);
