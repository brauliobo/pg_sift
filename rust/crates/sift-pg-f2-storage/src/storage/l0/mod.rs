pub mod del;
pub mod delvec;
pub mod delvec_wire;
pub mod gbuf;
pub mod gc_retire;
pub mod ops;
pub mod rdep;
pub mod rowbuf;
pub mod rowbuf_reorder;
pub mod rowbuf_sort;
pub mod rows;
pub mod uniq;
pub mod vers_codec;
pub mod zone_verdict;

/// The current PostgreSQL memory context as a borrowed reference.
#[inline]
pub(super) fn current_mcxt<'a>() -> sift_pg_base::pg::McxtRef<'a> {
    use sift_pg_base::pg::McxtOps as _;
    // SAFETY: null instructs PostgreSQL context helpers to use `CurrentMemoryContext`.
    unsafe { sift_pg_base::pg::McxtRef::from_raw(core::ptr::null_mut()) }
}

#[inline]
pub(super) fn spec_sort_cols(spec: &sift_pg_base::abi::CSiftPartSpec) -> &[u16] {
    unsafe { sift_pg_base::guard::opt_slice(spec.sort_cols, spec.nsort.max(0) as usize) }
}
#[inline]
pub(super) fn spec_hints(spec: &sift_pg_base::abi::CSiftPartSpec) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(spec.hints, spec.ncols.max(0) as usize) }
}
#[inline]
pub(super) fn spec_key_leaf(spec: &sift_pg_base::abi::CSiftPartSpec) -> &[bool] {
    unsafe { sift_pg_base::guard::opt_slice(spec.key_leaf, spec.ncols.max(0) as usize) }
}
#[inline]
pub(super) fn spec_scales(spec: &sift_pg_base::abi::CSiftPartSpec) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(spec.scales, spec.ncols.max(0) as usize) }
}
