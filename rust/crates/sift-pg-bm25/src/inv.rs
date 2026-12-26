//! FFI entrypoint for BM25 inverted-index build space sizing (`sift-bm25::inv_buf`).

use core::ffi::c_int;

use sift_bm25::inv_buf::build_space;

/// Returns per-term build memory estimate for `fields` and `nattr_cols`.
pub extern "C" fn sift_rs_inv_build_space(fields: c_int, nattr_cols: c_int) -> usize {
    build_space(fields, nattr_cols)
}
