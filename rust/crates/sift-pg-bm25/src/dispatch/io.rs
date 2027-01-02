use crate::dispatch::bm25_leaf_run;
use core::ffi::c_int;
#[inline]
pub(crate) fn pg_lz4_supported() -> bool {
    bm25_leaf_run!(crate::dispatch::Bm25Lz4; i0: 0).b0
}
#[inline]
pub(crate) fn pg_lz4_bound(n: c_int) -> c_int {
    bm25_leaf_run!(crate::dispatch::Bm25Lz4; i0: 1, i1: i64::from(n)).i1 as i32
}
/// Compresses `src` into `dst` and returns the compressed length, or 0 when it does not fit.
#[inline]
pub(crate) fn pg_lz4_compress(src: &[u8], dst: &mut [u8]) -> c_int {
    let (from, to, n, cap) = (src.as_ptr().cast_mut(), dst.as_mut_ptr(), src.len() as i64, dst.len() as i64);
    bm25_leaf_run!(crate::dispatch::Bm25Lz4; i0: 2, p0: from, p1: to, i1: n, i2: cap).i3 as i32
}
/// Decompresses `src` into `dst` and returns the number of bytes, or a negative number on damaged input.
#[inline]
pub(crate) fn pg_lz4_decompress(src: &[u8], dst: &mut [u8]) -> c_int {
    let (from, to, n, raw) = (src.as_ptr().cast_mut(), dst.as_mut_ptr(), src.len() as i64, dst.len() as i64);
    bm25_leaf_run!(crate::dispatch::Bm25Lz4; i0: 3, p0: from, p1: to, i1: n, i2: raw).i3 as i32
}
/* ---- Knobs & phase visits (op 23) ---- */
#[inline]
pub(crate) fn pg_dict_max(fmt64: bool) -> u64 {
    bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).u0
}
#[inline]
pub(crate) fn pg_blob_max(fmt64: bool) -> u64 {
    bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).u1
}
macro_rules! io_limits {
    ($($name:ident => ($sub:expr, $field:ident, $ty:ty)),* $(,)?) => {
        $(#[inline] pub(crate) fn $name() -> $ty {
            bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: $sub).$field as $ty
        })*
    };
}
#[cfg(feature = "host-pg")]
io_limits! {
    pg_inv_run_docs_limit => (0, u2, u32),
    pg_inv_pool_max => (1, i1, u32),
}
io_limits! {
    seg_maint_budget => (0, u5, usize),
    pg_seg_postings_knob => (1, i2, c_int),
    seg_test_segfmt => (1, i3, c_int),
    pg_block_tf_check_on => (1, b0, bool),
}
#[inline]
pub(crate) fn seg_bump_dead_windows() {
    bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: 2, i1: 2);
}
#[inline]
pub(crate) fn seg_note_docdir_read(bytes: usize) {
    bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: 2, i1: 3, u0: bytes as u64);
}
#[inline]
pub(crate) fn host_phase_visit(idx: u64) {
    bm25_leaf_run!(crate::dispatch::Bm25Limits; i0: 2, i1: 4, u0: idx);
}
#[inline]
pub(crate) fn pg_post_phase(code: c_int) {
    if (0..=6).contains(&code) {
        host_phase_visit(code as u64);
    }
}
#[inline]
pub(crate) fn pg_merge_phase(kind: c_int) {
    let idx = match kind {
        0 => 10,
        1 => 11,
        _ => 12,
    };
    host_phase_visit(idx);
}
pub(crate) use crate::dispatch::live::*;
pub(crate) use crate::dispatch::seg::*;
