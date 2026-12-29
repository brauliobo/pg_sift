use sift_cost::{GranuleSelComposeArgs, GranuleSelKind, granule_sel_compose};
pub use sift_pg_agg_abi::plan_hybrid_sel::SiftGranuleSelC;
#[derive(Debug)]
pub struct SiftGranuleSelComposeArgs {
    pub out: *mut SiftGranuleSelC,
    pub nrows: u32,
    pub live: *const u64,
    pub maybe: *const u64,
    pub scope_mask: *const u64,
    pub text_mask: *const u64,
    pub snapshot_exact: bool,
    pub derived_ok: bool,
    pub out_live: *mut u64,
}
pub unsafe fn sift_granule_sel_compose(
    SiftGranuleSelComposeArgs {
        out,
        nrows,
        live,
        maybe,
        scope_mask,
        text_mask,
        snapshot_exact,
        derived_ok,
        out_live,
    }: SiftGranuleSelComposeArgs,
) {
    unsafe {
        let Some(dst) = out.as_mut() else {
            return;
        };
        let words = (nrows as usize).div_ceil(64);
        let live_s = (!live.is_null()).then(|| crate::guard::opt_slice(live, words));
        let maybe_s = (!maybe.is_null()).then(|| crate::guard::opt_slice(maybe, words));
        let scope_s = (!scope_mask.is_null()).then(|| crate::guard::opt_slice(scope_mask, words));
        let text_s = (!text_mask.is_null()).then(|| crate::guard::opt_slice(text_mask, words));
        let out_live_s =
            (!out_live.is_null()).then(|| crate::guard::opt_slice_mut(out_live, words));
        let res = granule_sel_compose(GranuleSelComposeArgs {
            nrows,
            live: live_s,
            maybe: maybe_s,
            scope_mask: scope_s,
            text_mask: text_s,
            snapshot_exact,
            derived_ok,
            out_live: out_live_s,
        });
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
}
