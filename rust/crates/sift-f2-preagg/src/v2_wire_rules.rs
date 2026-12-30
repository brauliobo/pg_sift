//! Pure-Rust pre-aggregate section v2..v5 wire version checks and layout calculations (`#![forbid(unsafe_code)]`).

use crate::wire::{
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_PACKED_VERSION, SIFT_PREAGG_SEEK_VERSION,
    SIFT_PREAGG_SKETCH_VERSION, SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_V2_PACKED_VERSION,
    SIFT_PREAGG_V2_SKETCH_VERSION, SIFT_PREAGG_V2_VERSION, SIFT_PREAGG_VERSION,
};
use core::mem::size_of;
use sift_f2_wire::abi_consts::preagg_scope::SIFT_PAG_WIRE_SOA;

pub const SIFT_PREAGG_V2_MAX_DIMS: u8 = 4;
pub const SIFT_PREAGG_V2_MAX_MEAS: u8 = 8;
pub const SIFT_PREAGG_V2_MAX_SKETCHES: u8 = 8;
pub const OFF_PART_HDR_NCOLS: usize = 30;
pub const SIFT_PAG_WIRE_INVALID: u32 = 0;
pub const SIFT_PAG_WIRE_LEGACY_V2: u32 = 1;
pub const SIFT_PAG_WIRE_LEGACY_RC8: u32 = 2;
pub const SIFT_PAG_WIRE_COMPACT: u32 = 3;

/// Pure mirror of legacy `SiftPreaggCubeDescV2` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCubeDescV2 {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub flags: u8,
    pub gran_dir_off: u32,
    pub cells_off: u64,
    pub dim_leaf: [u16; 4],
    pub dim_kind: [u8; 4],
    pub meas_kind: [u8; 8],
    pub meas_leaf: [u16; 8],
    pub dist_leaf: [u16; 4],
    pub max_groups_per_gran: u32,
    pub bin_meas: u8,
    pub nsketches: u8,
    pub enum_leaf: u16,
    pub pad: [u8; 4],
    pub bin_cut: [f64; 2],
}
const _: () = assert!(size_of::<CCubeDescV2>() == 88);

#[inline]
pub const fn range_within_u64(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
pub const fn sec_within(base: u64, off: u64, len: u64, slen: u64) -> bool {
    base <= slen && range_within_u64(off, len, slen - base)
}

#[inline]
pub const fn version_ok(v: u16) -> bool {
    matches!(
        v,
        SIFT_PREAGG_V2_VERSION
            | SIFT_PREAGG_V2_SKETCH_VERSION
            | SIFT_PREAGG_V2_PACKED_VERSION
            | SIFT_PREAGG_VERSION
            | SIFT_PREAGG_SKETCH_VERSION
            | SIFT_PREAGG_PACKED_VERSION
            | SIFT_PREAGG_SOA_VERSION
            | SIFT_PREAGG_SEEK_VERSION
    )
}

#[inline]
pub const fn version_is_legacy(v: u16) -> bool {
    matches!(
        v,
        SIFT_PREAGG_V2_VERSION | SIFT_PREAGG_V2_SKETCH_VERSION | SIFT_PREAGG_V2_PACKED_VERSION
    )
}

#[inline]
pub const fn version_is_soa(v: u16) -> bool {
    v == SIFT_PREAGG_SOA_VERSION || v == SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub const fn version_has_sketches(v: u16) -> bool {
    v != SIFT_PREAGG_V2_VERSION && v != SIFT_PREAGG_VERSION
}

#[inline]
pub const fn is_byte_dir(layout: u32) -> bool {
    layout == SIFT_PAG_WIRE_COMPACT || layout == SIFT_PAG_WIRE_SOA
}

#[inline]
pub const fn wire_layout_from_fields(
    version: u16,
    ncubes: u16,
    cubes_off: u64,
    first_gran_dir_off: u32,
) -> u32 {
    if !version_ok(version) || ncubes < 1 || (ncubes as usize) > SIFT_PREAGG_MAX_CUBES {
        return SIFT_PAG_WIRE_INVALID;
    }
    if version_is_soa(version) {
        return SIFT_PAG_WIRE_SOA;
    }
    if !version_is_legacy(version) {
        return SIFT_PAG_WIRE_COMPACT;
    }
    if (first_gran_dir_off as u64) == cubes_off + (ncubes as u64) * 88 {
        return SIFT_PAG_WIRE_LEGACY_V2;
    }
    if (first_gran_dir_off as u64) == cubes_off + (ncubes as u64) * 152 {
        return SIFT_PAG_WIRE_LEGACY_RC8;
    }
    SIFT_PAG_WIRE_INVALID
}
