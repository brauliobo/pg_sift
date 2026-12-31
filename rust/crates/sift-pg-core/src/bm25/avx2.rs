#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
crate::bm25_grp_table! {
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    pub const AVX2_TABLE;
    popcount = bm25_popcount_avx2 => sift_simd::bits::bits_count_bytes_avx2;
    vop = bm25_vop_avx2 => [
        sift_simd::bits::bits_and_avx2, sift_simd::bits::bits_or_avx2, sift_simd::bits::bits_andnot_avx2,
        sift_simd::bits::bits_and_assign_avx2, sift_simd::bits::bits_or_assign_avx2,
        sift_simd::bits::bits_andnot_assign_avx2
    ];
    tids_below = bm25_tids_below_avx2 => sift_simd::bm25::tids_below_avx2;
    om_scan = bm25_om_scan_avx2 => sift_simd::bm25::om_scan_avx2;
    and_wide = sift_simd::bm25::and_wide_avx2;
}
