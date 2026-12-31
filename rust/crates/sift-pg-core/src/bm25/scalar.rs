crate::bm25_grp_table! {
    pub const SCALAR_TABLE;
    popcount = popcount_sc => sift_simd::bits::bits_count_bytes_scalar;
    vop = vop_sc => [
        sift_simd::bits::bits_and_scalar, sift_simd::bits::bits_or_scalar, sift_simd::bits::bits_andnot_scalar,
        sift_simd::bits::bits_and_assign_scalar, sift_simd::bits::bits_or_assign_scalar,
        sift_simd::bits::bits_andnot_assign_scalar
    ];
    tids_below = tids_below_sc => sift_simd::bm25::tids_below_scalar;
    om_scan = om_scan_sc => sift_simd::bm25::om_scan_scalar;
    and_wide = sift_simd::bm25::and_wide_scalar;
}
