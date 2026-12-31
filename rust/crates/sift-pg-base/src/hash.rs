//! The hash functions of the server, or of the program that embeds the library.

#[cfg(feature = "host-pg")]
use sift_pg_sys::pg::{
    hash_bytes as bytes, hash_bytes_extended as bytes_seeded, hash_bytes_uint32_extended as u32_seeded,
};

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    #[link_name = "sift_host_hash_bytes"]
    fn bytes(data: *const u8, len: usize) -> u32;
    #[link_name = "sift_host_hash_bytes_ext"]
    fn bytes_seeded(data: *const u8, len: usize, seed: u64) -> u64;
    #[link_name = "sift_host_hash_u32_ext"]
    fn u32_seeded(value: u32, seed: u64) -> u64;
}

#[inline]
pub fn hash_bytes(data: &[u8]) -> u32 {
    // SAFETY: the slice gives readable bytes.
    unsafe { bytes(data.as_ptr(), data.len() as _) }
}

#[inline]
pub fn hash_bytes_seeded(data: &[u8], seed: u64) -> u64 {
    // SAFETY: the slice gives readable bytes.
    unsafe { bytes_seeded(data.as_ptr(), data.len() as _, seed) }
}

#[inline]
pub fn hash_u32_seeded(value: u32, seed: u64) -> u64 {
    // SAFETY: the function only computes.
    unsafe { u32_seeded(value, seed) }
}
