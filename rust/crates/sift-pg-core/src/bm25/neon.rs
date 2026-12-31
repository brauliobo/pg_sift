#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
crate::bm25_grp_table! {
    #[target_feature(enable = "neon")]
    pub const NEON_TABLE;
    popcount = bm25_popcount_neon => sift_simd::bits::bits_count_bytes_neon;
    vop = bm25_vop_neon => [
        sift_simd::bits::bits_and_neon, sift_simd::bits::bits_or_neon, sift_simd::bits::bits_andnot_neon,
        sift_simd::bits::bits_and_assign_neon, sift_simd::bits::bits_or_assign_neon,
        sift_simd::bits::bits_andnot_assign_neon
    ];
    tids_below = bm25_tids_below_neon => sift_simd::bm25::tids_below_neon;
    om_scan = bm25_om_scan_neon => sift_simd::bm25::om_scan_scalar;
    and_wide = crate::bm25::simd::and_wide_gen;
}
