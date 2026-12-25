//! Direct C-ABI replacement for `src/agg/hybrid/sel.c` backed by `sift_cost::granule_sel`.

use core::slice;

use sift_cost::{GranuleSelKind, SIFT_GSEL_SPARSE_MAX, granule_sel_compose};

/// Layout-compatible `SiftGranuleSel` matching `src/agg/hybrid/sel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranuleSelC {
    pub kind: u32,
    pub nrows: u32,
    pub nselected: u32,
    pub nexcluded: u32,
    pub snapshot_exact: bool,
    pub scope_covered: bool,
    pub pred_covered: bool,
    pub text_covered: bool,
    pub derived_covered: bool,
    pub offsets: [u16; SIFT_GSEL_SPARSE_MAX],
}

/// Direct C-ABI replacement for `sift_granule_sel_compose` (`src/agg/hybrid/sel.c`).
///
/// # Safety
/// `out` must be a valid writable pointer; non-null bitmap pointers must have
/// at least `(nrows + 63) / 64` valid `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_sel_compose(
    out: *mut SiftGranuleSelC,
    nrows: u32,
    live: *const u64,
    maybe: *const u64,
    scope_mask: *const u64,
    text_mask: *const u64,
    snapshot_exact: bool,
    derived_ok: bool,
    out_live: *mut u64,
) {
    // SAFETY: caller passes a valid `SiftGranuleSel` pointer (null-checked).
    let Some(dst) = (unsafe { out.as_mut() }) else {
        return;
    };
    let words = (nrows as usize).div_ceil(64);
    // SAFETY: caller guarantees each non-null bitmap has `words` elements.
    let live_s = (!live.is_null()).then(|| unsafe { slice::from_raw_parts(live, words) });
    // SAFETY: caller guarantees each non-null bitmap has `words` elements.
    let maybe_s = (!maybe.is_null()).then(|| unsafe { slice::from_raw_parts(maybe, words) });
    // SAFETY: caller guarantees each non-null bitmap has `words` elements.
    let scope_s =
        (!scope_mask.is_null()).then(|| unsafe { slice::from_raw_parts(scope_mask, words) });
    // SAFETY: caller guarantees each non-null bitmap has `words` elements.
    let text_s = (!text_mask.is_null()).then(|| unsafe { slice::from_raw_parts(text_mask, words) });
    // SAFETY: caller guarantees `out_live` has `words` writable elements when non-null.
    let out_live_s =
        (!out_live.is_null()).then(|| unsafe { slice::from_raw_parts_mut(out_live, words) });

    let res = granule_sel_compose(
        nrows,
        live_s,
        maybe_s,
        scope_s,
        text_s,
        snapshot_exact,
        derived_ok,
        out_live_s,
    );
    *dst = SiftGranuleSelC {
        kind: match res.kind {
            GranuleSelKind::Empty => 0,
            GranuleSelKind::All => 1,
            GranuleSelKind::SparseSelected => 2,
            GranuleSelKind::SparseExcluded => 3,
            GranuleSelKind::DenseMixed => 4,
        },
        nrows: res.nrows,
        nselected: res.nselected,
        nexcluded: res.nexcluded,
        snapshot_exact: res.snapshot_exact,
        scope_covered: res.scope_covered,
        pred_covered: res.pred_covered,
        text_covered: res.text_covered,
        derived_covered: res.derived_covered,
        offsets: res.offsets,
    };
}
