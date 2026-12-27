pub use sift_pg_agg_exec::abi::agg::{
    CSiftAggCall as ExecCSiftAggCall, CSiftAggSpec as ExecCSiftAggSpec,
};
pub use sift_pg_agg_exec::abi::bridges::CSiftTwoGranCov;
pub use sift_pg_agg_exec::abi::handles::CSiftAggGSink;
pub use sift_pg_agg_exec::abi::spec::{
    CSiftAggBin, CSiftAggCall, CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggScanStats,
    CSiftAggSpec, CSiftAggXDim, CSiftAggXElem, CSiftAggXTest,
};
pub use sift_pg_agg_exec::abi::vec::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec};
pub use sift_pg_agg_exec::abi::win_topn::CSiftSpoolRef;
pub use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
pub use sift_pg_agg_exec::filter::eval::{
    CSiftClause, CSiftInSet, CSiftPred, CSiftPredStr, CSiftPredValue,
};
pub use sift_pg_agg_exec::group::abi::{CSiftAggGroup, CSiftMemTracker};
pub use sift_pg_agg_exec::group::cmp::CSiftArena;
pub use sift_pg_agg_exec::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
pub use sift_pg_agg_exec::par::derive::CSiftStrRef;
pub use sift_pg_agg_exec::par::group::{CSiftParGroupBatch, CSiftParGroupHooks};
pub use sift_pg_agg_exec::par::group_key::{CSiftParGroupRow, CSiftParGroupSpec};
pub use sift_pg_agg_exec::par::pin::CSiftParUnnest;
pub use sift_pg_agg_exec::par::pin_workers::CSiftUnSlot;
pub use sift_pg_agg_exec::par::rows::CSiftParOps;
pub use sift_pg_agg_exec::par::tseries::{
    CSiftErr, CSiftParGroupBatch as SeriesCSiftParGroupBatch,
};
pub use sift_pg_agg_exec::par::wordsink::CSiftParWordShape;
pub use sift_pg_agg_exec::scan::vet::CSiftAggVet;
pub use sift_pg_agg_exec::shared::exec::CSiftAggBudget;
pub use sift_pg_agg_exec::shared::exec_vexpr_expr_str::CSiftAggCol;
pub use sift_pg_agg_exec::shared::f2::preagg::CSiftAggPgItem;
pub use sift_pg_agg_exec::shared::f2::two::CSiftAggPgIn;
pub use sift_pg_agg_exec::shared::plan::abi_star::CSiftStarDim;
pub use sift_pg_agg_exec::shared::plan::consts::SSC_INT;
pub use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseArm;
pub use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
pub use sift_pg_agg_exec::shared::plan::order_bsort::CSiftBlockSort;
pub use sift_pg_agg_exec::shared::plan::order_bsort::SiftBsRawCmp;
pub use sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute;
pub use sift_pg_agg_exec::shared::plan::unnest_cursor::CSiftUnnestIn;
pub use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
pub use sift_pg_agg_exec::two::fold::{TwoDirectInput, TwoFold};
pub use sift_pg_agg_exec::two::hash::CTwoHash;
pub use sift_pg_agg_exec::unnest::plan::{CSiftUnDeriveIns, CSiftUnEmit};
pub use sift_pg_agg_exec::unnest::test::CSiftAggStreamIn;
pub use sift_pg_agg_exec::vexpr::eval::CSiftVexprMaskIn;
pub use sift_pg_agg_exec::vexpr::expr_str::CSiftAggDerive;
pub use sift_pg_col::host::types::part::CPartDict;
pub use sift_pg_col::host::types::{
    CArrayLayout, CCacheKind, CColIn, CColKeys, CColPred, CColPromo, CDictEnc, CDv, CDvGran,
    CGranuleDesc, CGranuleHeader, CGranulePartDict, CGranuleView, CPartAdmission, CPartBuf,
    CPartCodecs, CPartDesc, CPartHeaderData, CR3DictEnc, CSecDirEntry, CSecInput, CSiftPart,
    CSiftVec as GranuleCSiftVec, CVariantExcSummary, CZone, SiftCDictC, SiftColPred, SiftColSchema,
    StringInfoDataC,
};
pub use sift_pg_col::scope::journal::SiftConnKeysC;
pub use sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPrune;
pub use sift_pg_table::types::{
    CChainStamp, CColDef, CColView, CF2KeySet, CF2TimeWin, CPlanSnapshot, CRowBuf,
    CSiftColDeltaChain, CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter,
    CSiftColRemap, CSiftColSchema, CSiftCompactGroup, CSiftCompactResult, CSiftF2Store,
    CSiftManifestEdit, CSiftManifestPublish, CSiftManifestWalk, CSiftPartTailView,
    CSiftPartitionEntry, CSiftPendDelIndex, CSiftPlanSnapshot, CSiftPredSet, CSiftRowBuf,
    CSiftSourceCursor, CSiftSourcePage, CSiftTailShrinkResult, CSiftTransformDraft,
    CSiftTransformPrepared, CSiftXlog, CSiftZone, CXidCache, CXidHorizonCache, SiftCdGroupCellFn,
};

#[inline]
pub fn make_str_view(p: *const u8, len: u32) -> CSiftStrView {
    let mut sv = CSiftStrView::empty();
    sv.len = len;
    if len == 0 || (len <= 12 && p.is_null()) {
        return sv;
    }
    // Derive the destination from the entire view so the 12 inline bytes span both fields.
    unsafe {
        let dst = (&raw mut sv)
            .cast::<u8>()
            .add(core::mem::offset_of!(CSiftStrView, prefix));
        let n = len as usize;
        match n {
            1 => *dst = *p,
            2..=3 => {
                core::ptr::copy_nonoverlapping(p, dst, 2);
                *dst.add(n - 1) = *p.add(n - 1);
            }
            4..=7 => {
                core::ptr::copy_nonoverlapping(p, dst, 4);
                core::ptr::copy_nonoverlapping(p.add(n - 4), dst.add(n - 4), 4);
            }
            8..=12 => {
                core::ptr::copy_nonoverlapping(p, dst, 8);
                core::ptr::copy_nonoverlapping(p.add(n - 4), dst.add(n - 4), 4);
            }
            _ => {
                core::ptr::copy_nonoverlapping(p, dst, 4);
                sv.u.ptr = p.cast();
            }
        }
    }
    sv
}
