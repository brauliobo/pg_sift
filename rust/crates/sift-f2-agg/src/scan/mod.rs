//! Core Format 2 granule scan engine (`src/col/f2/agg/scan*.c`).
//!
//! Coordinates:
//! - Granule zone pruning & `FILTER` proof elision ([`filter_proof`])
//! - Fused multi-arm `arms_sink()` with RAII proof guards ([`arms`])
//! - Map member / JSONB exception decoding with deferred 3VL raise masks ([`member`])
//! - Block-0 cost synopsis, `SEC_AGG_TOTALS` O(1) shortcuts, and Top-N pruning ([`shortcuts`])
//! - `sift_table` morsel planning and execution.

pub mod arms;
pub mod fill_engine;
pub mod fill_vec;
pub mod filter_proof;
pub mod frontier;
pub mod map_match;
pub mod member;
pub mod scan_plan;
pub mod shortcuts;
pub mod sink_pull;
pub mod source_batch;
pub mod source_merge;

pub use arms::{ArmsSinkStats, ScanArm, arms_sink};
pub use filter_proof::{
    ScanColSpec, ZoneProof, build_deferred_scan_batch, eval_pred_zone_proof,
    evaluate_granule_filter_proofs,
};
pub use frontier::{
    FrontierBound, FrontierGran, FrontierPart, OrdWin, PrefetchSpans, RescanBound,
    attr_num64_scale, dyn_int_range, live_rows_mask, ord_cur_granule_lookup, ord_fan_in_window,
    ord_heap_heapify, ord_heap_sift_down, ord_req_keep, ord_row_cmp_keys, range_bound_limits,
    rescan_first_not_before, rescan_rows_window, router_is_sparse, sort_frontier_grans,
    sort_frontier_parts, store_attr_leaves, table_dict_leaves_mask,
};
pub use member::{BatchRaises, JsonbMemberOp, MemberRaiseKind, decode_jsonb_member_batch};
pub use shortcuts::{
    ColPlanSynopsis, ColPlanSynopsisCol, ColPlanSynopsisHdr, SIFT_COL_SYNOPSIS_MAGIC,
    SIFT_COL_SYNOPSIS_MAX_COLS, SIFT_COL_SYNOPSIS_VERSION, SIFT_CSYN_ALL_PARTS,
    SIFT_CSYN_HAS_PREAGG, TopNGranulePruner, TotalsShortcutAcc,
};
pub use sink_pull::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE, SIFT_ELEM_KIND_ABSENT, SIFT_ELEM_KIND_JNULL,
    SIFT_ELEM_KIND_VALUE, elem_kind_val, elem_unheld, fill_jtype_slice, init_live_mask, jtype_name,
    live_any, live_slice_any, poison_parents_from_exc, pull_array_unheld, pull_gen_skipped,
    pull_holds_payload, pull_vec_cell_size, push_unique_leaf,
};

use sift_agg_group::AggGroup;
use sift_f2_part::SiftZone;
use sift_host::{Host, SiftError};
use sift_vec::{BatchSel, BitMask2048, ColVec, FilterClause, VEC_LEN, VecTag};

/// One granule work unit inside a `sift_table` / `sift_col` morsel scan (`scan_table.c`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MorselUnit {
    pub part_gen: u64,
    pub first_granule: u32,
    pub ngranules: u32,
}

/// Splits parts into balanced granule morsels for serial or parallel `sift_table` scans.
pub fn plan_table_morsels(parts: &[(u64, u32)], granules_per_morsel: u32) -> Vec<MorselUnit> {
    let step = granules_per_morsel.max(1);
    let mut out = Vec::new();
    for &(part_gen, ngran) in parts {
        let mut g = 0u32;
        while g < ngran {
            let take = (ngran - g).min(step);
            out.push(MorselUnit {
                part_gen,
                first_granule: g,
                ngranules: take,
            });
            g += take;
        }
    }
    out
}

/// Per-granule metadata passed to [`scan_granule_into_arms`].
#[derive(Clone, Debug)]
pub struct GranuleScanInput {
    pub granule_id: u32,
    pub nrows: u32,
    pub zones: Vec<Option<SiftZone>>,
    pub dead_mask: Option<Vec<u64>>,
}

/// Scans one Format 2 granule in `<= 2048`-row batches, proving granule-level `FILTER`
/// elisions per arm and feeding all fused arms via [`arms_sink`].
pub fn scan_granule_into_arms<'a, H, F>(
    host: &H,
    granule: &GranuleScanInput,
    col_specs: &[ScanColSpec],
    arms: &mut [ScanArm<'_>],
    mut decode_slice: F,
) -> Result<ArmsSinkStats, SiftError>
where
    H: Host,
    F: FnMut(u16, VecTag, usize, usize) -> Result<ColVec<'a>, SiftError>,
{
    let mut total = ArmsSinkStats::default();
    if granule.nrows == 0 || arms.is_empty() {
        return Ok(total);
    }

    // Compute per-arm granule FILTER proofs from zones.
    let mut union_all_true = u64::MAX;
    for arm in arms.iter_mut() {
        let clauses: &[FilterClause] = &arm.group.spec().filters;
        let (all_true, _all_false) =
            evaluate_granule_filter_proofs(clauses, &granule.zones, granule.nrows);
        arm.filter_proof = all_true;
        union_all_true &= all_true.0;
    }
    let shared_elide_proof = sift_vec::FilterProofMask(union_all_true);

    let total_rows = granule.nrows as usize;
    let mut off = 0usize;
    while off < total_rows {
        let len = (total_rows - off).min(VEC_LEN);
        let mut sel = BatchSel::all(len as u16);
        if let Some(dead) = &granule.dead_mask {
            let mut dead_batch = BitMask2048::ZERO;
            for r in 0..len {
                let abs_r = off + r;
                if let Some(&w) = dead.get(abs_r >> 6)
                    && ((w >> (abs_r & 63)) & 1) != 0
                {
                    dead_batch.set(r);
                }
            }
            sel.andnot_mask(&dead_batch);
        }
        if sel.is_empty() {
            off += len;
            continue;
        }

        let mut batch =
            build_deferred_scan_batch(sel, col_specs, shared_elide_proof, |cid, tag| {
                decode_slice(cid, tag, off, len)
            })?;

        let s = arms_sink(host, &mut batch, arms, |cid, tag| {
            decode_slice(cid, tag, off, len)
        })?;
        total.arms_fed += s.arms_fed;
        total.arms_skipped_empty += s.arms_skipped_empty;
        total.rows_offered += s.rows_offered;
        total.lazy_loads += s.lazy_loads;
        off += len;
    }
    Ok(total)
}

/// Convenience helper for scanning a single `sift_table` morsel into one [`AggGroup`].
pub fn scan_single_arm_granules<'a, H, F>(
    host: &H,
    granules: &[GranuleScanInput],
    col_specs: &[ScanColSpec],
    group: &mut AggGroup,
    arm_where: Option<FilterClause>,
    mut decode_slice: F,
) -> Result<ArmsSinkStats, SiftError>
where
    H: Host,
    F: FnMut(u32, u16, VecTag, usize, usize) -> Result<ColVec<'a>, SiftError>,
{
    let mut total = ArmsSinkStats::default();
    for g in granules {
        let gid = g.granule_id;
        let mut arm = [ScanArm {
            arm_id: 0,
            group,
            arm_where: arm_where.clone(),
            filter_proof: sift_vec::FilterProofMask::NONE,
        }];
        let s = scan_granule_into_arms(host, g, col_specs, &mut arm, |cid, tag, off, len| {
            decode_slice(gid, cid, tag, off, len)
        })?;
        total.arms_fed += s.arms_fed;
        total.arms_skipped_empty += s.arms_skipped_empty;
        total.rows_offered += s.rows_offered;
        total.lazy_loads += s.lazy_loads;
    }
    Ok(total)
}
