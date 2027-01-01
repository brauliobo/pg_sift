//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTransformColDigest {
    pub attnum: i16,
    pub _pad: [u8; 6],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

const _: () = assert!(core::mem::size_of::<CTransformColDigest>() == 24);
