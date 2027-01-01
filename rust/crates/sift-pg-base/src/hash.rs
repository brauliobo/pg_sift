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

/// PostgreSQL hashes three native-endian OIDs in locator order.
#[inline]
pub fn locator_hash(spc: u32, db: u32, rel: u32) -> u32 {
    hash_bytes([spc.to_ne_bytes(), db.to_ne_bytes(), rel.to_ne_bytes()].as_flattened())
}

/// The native anchor stamp shared by the primary and standby.
#[macro_export]
macro_rules! delta_anchor_stamp {
    ($anchor:expr) => {{
        let a = $anchor;
        let mut bytes = [0u8; 32];
        bytes[..4].copy_from_slice(&a.magic.to_ne_bytes());
        bytes[4..6].copy_from_slice(&a.version.to_ne_bytes());
        bytes[6..8].copy_from_slice(&a.npages.to_ne_bytes());
        bytes[8..12].copy_from_slice(&a.delta_head_blkno.to_ne_bytes());
        bytes[12..14].copy_from_slice(&a.flags.to_ne_bytes());
        bytes[14..16].copy_from_slice(&a.pad.to_ne_bytes());
        bytes[16..24].copy_from_slice(&a.min_xid.to_ne_bytes());
        bytes[24..].copy_from_slice(&a.max_xid.to_ne_bytes());
        $crate::hash::hash_bytes_seeded(&bytes, 0)
    }};
}
