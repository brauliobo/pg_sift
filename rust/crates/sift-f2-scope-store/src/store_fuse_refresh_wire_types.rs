//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of [`FuseSpecHoldCheck`] for `holds()` in `build_fused.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bFuseSpecHoldC {
    pub excl: i16,
    pub fs_excl: i16,
    pub spec_flags: u32,
    pub fs_flags: u32,
    pub spec_ntopk_rings: u8,
    pub fs_ntopk_rings: u8,
    pub spec_ndsets: u8,
    pub fs_ndsets: u8,
    pub spec_dset_filter_meas: i16,
    pub fs_dset_filter_meas: i16,
    pub spec_extra_leaf: [i16; 3],
    pub fs_extra_leaf: [i16; 3],
    pub dims_hold: bool,
    pub pad: [u8; 7],
    pub parts_rows: u64,
    pub fs_nrows: u64,
}
