use super::*;
fn host() -> &'static CompressHost {
    &super::host().compress
}
sift_pg_base::host_table! {
CompressHost;
c_safe fn sift_colz_available(alg: c_int) -> bool;
c_safe fn sift_colz_bound(alg: c_int, n: usize) -> usize;
c_safe fn sift_colz_cctx_release();
c_unsafe fn sift_colz_compress(
    alg: c_int,
    level: c_int,
    src: *const c_void,
    n: usize,
    dst: *mut c_void,
    cap: usize,
) -> usize;
c_unsafe fn sift_colz_compress_zdict(
    cdict: *const c_void,
    src: *const c_void,
    slen: usize,
    dst: *mut c_void,
    dcap: usize,
) -> usize;
c_unsafe fn sift_colz_decompress(
    alg: c_int,
    src: *const c_void,
    clen: usize,
    dst: *mut c_void,
    rawlen: usize,
) -> bool;
rs_unsafe fn sift_colz_decompress_prefix(
    alg: c_int,
    src: *const c_void,
    clen: usize,
    dst: *mut c_void,
    len: usize,
) -> bool;
c_unsafe fn sift_colz_decompress_zdict(
    ddict: *const c_void,
    src: *const c_void,
    slen: usize,
    dst: *mut c_void,
    dlen: usize,
) -> bool;
c_unsafe fn sift_colz_zstd_create_cdict(dict: *const c_void, dict_len: usize) -> *mut c_void;
c_unsafe fn sift_colz_zstd_free_cdict(cdict: *mut c_void);
c_unsafe fn sift_colz_zstd_train_dict(
    dst: *mut c_void,
    cap: usize,
    samples_buf: *const c_void,
    sample_sizes: *const usize,
    nsamples: c_uint,
) -> usize;
}
