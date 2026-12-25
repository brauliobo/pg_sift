//! Batch selection, raise ordering, and granule-stats deltas backing `src/col/source_fold.c`.

/// Intersects `mask[0..words]` with `allowed[0..words]` in place, returning active row count.
///
/// # Safety
/// `mask` and `allowed` must each hold `words` valid `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_and_gate(
    mask: *mut u64,
    allowed: *const u64,
    words: usize,
) -> u16 {
    if mask.is_null() || allowed.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `mask` and `allowed` have `words` elements.
    let dst = unsafe { core::slice::from_raw_parts_mut(mask, words) };
    // SAFETY: `allowed` has `words` readable elements.
    let src = unsafe { core::slice::from_raw_parts(allowed, words) };
    let mut active = 0u32;
    for (d, &a) in dst.iter_mut().zip(src.iter()) {
        *d &= a;
        active += d.count_ones();
    }
    active as u16
}
