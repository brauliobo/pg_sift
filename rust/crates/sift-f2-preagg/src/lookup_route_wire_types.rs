//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftLookupRouteHdr` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupRouteHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub npayloads: u32,
    pub payloads_off: u32,
    pub rdep_off: u32,
    pub rdep_len: u32,
    pub spec64: u64,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub locs: [u32; 12],
    pub view_hash: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<SiftLookupRouteHdr>() == 104);
