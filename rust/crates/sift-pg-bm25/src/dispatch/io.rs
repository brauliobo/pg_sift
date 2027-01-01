use crate::host::unwrap_or_raise;
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostRel;
use sift_pg_base::pg_leaf;
#[inline]
pub(crate) fn pg_lz4_supported() -> bool {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Lz4; i0: 0).try_run()) }.b0
}
#[inline]
pub(crate) fn pg_lz4_bound(n: c_int) -> c_int {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Lz4; i0: 1, i1: i64::from(n)).try_run()) }.i1 as i32
}
/// Compresses `src` into `dst` and returns the compressed length, or 0 when it does not fit.
#[inline]
pub(crate) fn pg_lz4_compress(src: &[u8], dst: &mut [u8]) -> c_int {
    let (from, to, n, cap) = (src.as_ptr().cast_mut(), dst.as_mut_ptr(), src.len() as i64, dst.len() as i64);
    // SAFETY: the host reads `n` bytes and writes at most `cap`.
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Lz4; i0: 2, p0: from, p1: to, i1: n, i2: cap).try_run()) }.i3
        as i32
}
/// Decompresses `src` into `dst` and returns the number of bytes, or a negative number on damaged input.
#[inline]
pub(crate) fn pg_lz4_decompress(src: &[u8], dst: &mut [u8]) -> c_int {
    let (from, to, n, raw) = (src.as_ptr().cast_mut(), dst.as_mut_ptr(), src.len() as i64, dst.len() as i64);
    // SAFETY: the host reads `n` bytes and writes at most `raw`.
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Lz4; i0: 3, p0: from, p1: to, i1: n, i2: raw).try_run()) }.i3
        as i32
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_walk_visit_try(
    cb: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *const SiftTermInfo,
            *const u64,
            *const u8,
            *const u16,
            c_int,
        ),
    >,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    let Some(f) = cb else {
        return Ok(());
    };
    unsafe { crate::dispatch::host_try(|| f(arg, term, len, info, keys, tf, dl, n)) }
}
#[inline]
pub(crate) unsafe fn pg_call_mostly_dead_try(
    cb: unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool,
    index: &HostRel,
    e: *const SiftSegEntry,
) -> Result<bool, sift_host::SiftError> {
    unsafe { crate::dispatch::host_try(|| cb(index.as_ptr().cast(), e)) }
}
/* ---- Knobs & phase visits (op 23) ---- */
#[inline]
pub(crate) fn pg_dict_max(fmt64: bool) -> u64 {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).try_run()) }.u0
}
#[inline]
pub(crate) fn pg_blob_max(fmt64: bool) -> u64 {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).try_run()) }.u1
}
macro_rules! io_limits {
    ($($name:ident => ($sub:expr, $field:ident, $ty:ty)),* $(,)?) => {
        $(#[inline] pub(crate) fn $name() -> $ty {
            unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: $sub).try_run()) }.$field as $ty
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
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 2).try_run()) };
}
#[inline]
pub(crate) fn seg_note_docdir_read(bytes: usize) {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 3, u0: bytes as u64).try_run()) };
}
#[inline]
pub(crate) fn host_phase_visit(idx: u64) {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 4, u0: idx).try_run()) };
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
