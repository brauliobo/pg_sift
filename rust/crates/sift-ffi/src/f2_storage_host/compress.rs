use sift_pg_f2_storage::host::CompressHost;
pub(super) const COMPRESS_HOST: CompressHost = CompressHost {
    sift_colz_available: crate::col::compress::sift_colz_available,
    sift_colz_bound: crate::col::compress::sift_colz_bound,
    sift_colz_cctx_release: crate::col::compress::sift_colz_cctx_release,
    sift_colz_compress: crate::col::compress::sift_colz_compress,
    sift_colz_compress_zdict: crate::col::compress::sift_colz_compress_zdict,
    sift_colz_decompress: crate::col::compress::sift_colz_decompress,
    sift_colz_decompress_prefix: crate::col::compress::sift_colz_decompress_prefix,
    sift_colz_decompress_zdict: crate::col::compress::sift_colz_decompress_zdict,
    sift_colz_zstd_create_cdict: crate::col::compress::sift_colz_zstd_create_cdict,
    sift_colz_zstd_free_cdict: crate::col::compress::sift_colz_zstd_free_cdict,
    sift_colz_zstd_train_dict: crate::col::compress::sift_colz_zstd_train_dict,
};
