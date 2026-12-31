pub use sift_cost::GranuleSelComposeArgs as SiftGranuleSelComposeArgs;
use sift_cost::{GranuleSelKind, granule_sel_compose};
pub use sift_pg_agg_abi::plan_hybrid_sel::SiftGranuleSelC;

pub fn sift_granule_sel_compose(args: SiftGranuleSelComposeArgs<'_, '_, '_, '_, '_>) -> SiftGranuleSelC {
    let res = granule_sel_compose(args);
    SiftGranuleSelC {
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
    }
}
