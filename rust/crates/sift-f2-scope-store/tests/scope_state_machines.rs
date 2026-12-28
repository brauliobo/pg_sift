//! Integration tests for `#![forbid(unsafe_code)]` scope state machines moved
//! from `src/col/f2/scope/`, `src/col/scope/`, and `f2b_scope_ffi/` into
//! `sift-f2-scope-store`.

use core::cmp::Ordering;
use core::convert::Infallible;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::shape::{scope_day_start, scope_year_end, scope_year_start};
use sift_f2_scope_store::delta_plan::{
    RangeDayBounds, RangePeriodStep, SpanBounds, build_key_run_index, collect_htab_tids,
    decompose_range_periods, distinct_candidate_months, dv_match_prefix_granule,
    sorted_granules_hit,
};
use sift_f2_scope_store::fuse_plan::fuse_clustering_decide;
use sift_f2_scope_store::lineage::{
    SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_F_GRANULE_MAP,
    SIFT_LINEAGE_F_PURE,
};
use sift_f2_scope_store::lineage_handoff::{
    GranuleRelocTracker, HandoffEventInput, HandoffGranMap, HandoffPartSlot,
    PlanHandoffMapCoreArgs, PlanHandoffV3RunsArgs, V3GenRun, adjust_v3_pdir_offsets,
    coalesce_v3_part_runs, event_pure_for_scope, plan_handoff_map_core, plan_handoff_v3_runs,
};
use sift_f2_scope_store::list_meas::{
    EnumCandSet, check_list_slab_exact, compute_elem_offsets, fold_list_row_range, kahan_list_add,
    kahan_list_avg, list_entry_slot_mask, pack_enum_candidates,
};
use sift_f2_scope_store::over_exec::{
    collect_added_months, compute_live_dv_sig, compute_run_first, count_cached_slab_matches,
    find_member_run, live_granule_rows, overlay_row_cap, permute_column_in_place, rowset_sort_perm,
    select_key_runs, slab_meas_null_code, slab_path_tags_exact, span_meets_scaled,
};
use sift_f2_scope_store::route_reader::{
    ROUTE_PACK_CHUNKED, SafeRouteReader, i64_in_sorted, route_mask_worth, route_time_bounds_safe,
    sort_route_parts,
};
use sift_f2_scope_store::scope_journal::{
    MergeTwoPathChangedArgs, merge_two_path_changed, order_dedup_start_journals,
    scope_floor_lineage_changed,
};
use sift_f2_scope_store::sibling_preagg_exec::{
    PlanMapGranAssemblyArgs, PreaggGroupInput, plan_map_gran_assembly, step_preagg_gran_record,
    validate_preagg_group,
};
use sift_f2_scope_store::sibling_preagg_match::{
    CmpSiblingCandArgs, PCUBE_ELEMENTS, PDIM_DATE_DAY, PDIM_DICT32, PDIM_INT64, PMEAS_F8,
    PMEAS_INT64, PREAGG_PART, PreaggCubeDescInput, SDIM_DICT, SDIM_INT, ScopeMapMeasCheck,
    ScopeMatchTarget, cmp_sibling_cand, match_sibling_preagg_cube, row_group_hash,
};
use sift_f2_scope_store::slot_dims::{
    IntDimCardTracker, compute_exact_mask, gen_map_capacity, gen_map_find, gen_map_put,
    plan_dict_binary_search,
};
use sift_f2_scope_store::spill::JoinStep::{EmitKeys, NextGroup};
use sift_f2_scope_store::spill::{SpoolStream, join_via_spools};

#[test]
fn delta_plan_calendar_key_runs_and_dv_prefix() {
    let y0 = scope_year_start(2024);
    let y1 = scope_year_end(2024);
    let bounds = RangeDayBounds::from_timestamps(y0, y1);
    assert!(bounds.is_whole_days());
    assert_eq!(bounds.leading_edge_slice(y0, y1), None);
    assert_eq!(bounds.trailing_edge_slice(y0, y1), None);

    let with_year = decompose_range_periods(bounds.w_dlo, bounds.w_dhi, true);
    assert_eq!(with_year, vec![RangePeriodStep::Year(2024)]);

    let without_year = decompose_range_periods(bounds.w_dlo, bounds.w_dhi, false);
    assert_eq!(without_year.len(), 12);
    assert!(matches!(without_year[0], RangePeriodStep::Month(_)));

    let partial = RangeDayBounds::from_timestamps(y0 + 123, y0 + 86_400_000_000 * 3 + 456);
    assert!(!partial.is_whole_days());
    assert!(
        partial
            .leading_edge_slice(y0 + 123, y0 + 86_400_000_000 * 3 + 456)
            .is_some()
    );
    assert!(
        partial
            .trailing_edge_slice(y0 + 123, y0 + 86_400_000_000 * 3 + 456)
            .is_some()
    );
    assert_eq!(
        distinct_candidate_months(bounds.w_dlo, bounds.w_dhi).len(),
        12
    );
    assert_eq!(
        distinct_candidate_months(bounds.w_dlo, bounds.w_dhi + 100),
        vec![i32::MIN]
    );

    let s1 = SpanBounds::from_month(0);
    let s2 = SpanBounds::from_month(1);
    let u = s1.union(s2);
    assert!(u.has(scope_day_start(15), false));
    assert!(!u.has(0, true));

    let mut pairs = vec![(20, 1), (10, 0), (20, 3), (10, 2)];
    let idx = build_key_run_index(&mut pairs);
    assert_eq!(idx.key_val, vec![10, 20]);
    assert_eq!(idx.key_off, vec![0, 2, 4]);
    assert_eq!(idx.key_run, vec![0, 2, 1, 3]);

    let key = |g: u32, r: u16, dec: u64| (((u64::from(g) << 16) | u64::from(r)) << 1) | dec;
    let prefix_sel = [key(5, 1, 1), key(5, 3, 0), key(5, 7, 1)];
    let (mut psel, mut pdec) = (0usize, 0u32);
    let (mut matches, mut missing) = (Vec::new(), Vec::new());
    dv_match_prefix_granule(
        5,
        &[1, 2, 3, 7],
        &prefix_sel,
        &mut psel,
        &mut pdec,
        &mut matches,
        &mut missing,
    );
    assert_eq!(matches, vec![0, -1, -2, 1]);
    assert_eq!(missing, vec![2]);

    let mut tids = Vec::new();
    collect_htab_tids(&[0, 11, 0, 22], &mut tids);
    assert_eq!(tids, vec![11, 22]);
    assert!(sorted_granules_hit(&[1, 4, 9], 4));
    assert!(!sorted_granules_hit(&[1, 4, 9], 5));
}

#[test]
fn lineage_handoff_reloc_contiguous_and_v3_coalesce() {
    let mut tracker = GranuleRelocTracker::new(6);
    tracker.apply(2, 3, 10);
    tracker.apply(11, 2, 20);
    assert_eq!(tracker.into_remap(), Some(vec![0, 1, 10, 20, 21, 5]));

    assert!(event_pure_for_scope(
        SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP,
        false,
        0,
        0
    ));
    assert!(event_pure_for_scope(
        SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_GRANULE_MAP,
        true,
        0b100,
        0b011
    ));
    assert!(!event_pure_for_scope(
        SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_GRANULE_MAP,
        true,
        0b100,
        0b011
    ));

    // Non-contiguous relocation + allow_extra
    let old_parts = [
        HandoffPartSlot {
            part_gen: 1,
            base_granule_idx: 0,
            ngranules: 2,
        },
        HandoffPartSlot {
            part_gen: 2,
            base_granule_idx: 2,
            ngranules: 2,
        },
        HandoffPartSlot {
            part_gen: 3,
            base_granule_idx: 4,
            ngranules: 2,
        },
    ];
    let ev = HandoffEventInput {
        part_id: 7,
        flags: SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP,
        has_folded_bloom: false,
        folded_att_bloom: 0,
        nnew: 1,
        new_gen: 10,
        new_ngranules: 4,
        old_gens: vec![1, 3],
        gran_maps: vec![
            HandoffGranMap {
                old_gen: 1,
                old_granule: 0,
                ngranules: 2,
                new_granule: 0,
            },
            HandoffGranMap {
                old_gen: 3,
                old_granule: 0,
                ngranules: 2,
                new_granule: 2,
            },
        ],
        maps_hold: true,
    };
    let plan = plan_handoff_map_core(PlanHandoffMapCoreArgs {
        old_parts: &old_parts,
        old_owners: Some(&[7, 7, 7]),
        orig_total_g: 6,
        orig_max_gen: 3,
        retired: &[1, 3],
        added_gens: &[10, 99],
        events: &[ev],
        read_bloom: 0,
        allow_extra: true,
    })
    .expect("relocated handoff succeeds with allow_extra");
    assert!(plan.any_remapped);
    assert_eq!(plan.new_total_g, 10);
    assert_eq!(plan.new_max_gen, 10);
    assert_eq!(plan.nprod, 1);
    assert_eq!(plan.extra_indices, vec![1]);
    assert_eq!(plan.remap, Some(vec![6, 7, 2, 3, 8, 9]));
    assert_eq!(plan.gen_swaps, vec![(1, 10), (3, 10)]);

    let mut runs = [
        V3GenRun {
            local_base: 0,
            part_gen: 10,
            physical_first: 0,
            granule_count: 2,
        },
        V3GenRun {
            local_base: 2,
            part_gen: 10,
            physical_first: 2,
            granule_count: 3,
        },
        V3GenRun {
            local_base: 5,
            part_gen: 0,
            physical_first: 0,
            granule_count: 1,
        },
    ];
    let (mut out_r, mut live_g) = (0usize, 0u64);
    coalesce_v3_part_runs(&mut runs, 0, 3, &mut out_r, &mut live_g);
    assert_eq!(out_r, 2);
    assert_eq!(live_g, 5);
    assert_eq!(runs[0].granule_count, 5);

    let mut offs = [100u64, 172, 220];
    let mut cnts = [3u64, 2, 4];
    let delta = adjust_v3_pdir_offsets(&mut offs, &mut cnts, &[(0, 3, 2), (2, 4, 1)], 24);
    assert_eq!(delta, -4);
    assert_eq!(offs, [100, 148, 196]);
    assert_eq!(cnts, [2, 2, 1]);
}

struct MemSpool {
    rows: Vec<(i64, i64)>,
    at: usize,
}

impl SpoolStream for MemSpool {
    type Error = Infallible;

    fn sort(&mut self) -> Result<(), Infallible> {
        self.rows.sort_unstable();
        self.at = 0;
        Ok(())
    }

    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, Infallible> {
        if self.at < self.rows.len() {
            let r = self.rows[self.at];
            self.at += 1;
            Ok(Some(r))
        } else {
            Ok(None)
        }
    }

    fn seek(&mut self, pos: u64) -> Result<(), Infallible> {
        self.at = pos as usize;
        Ok(())
    }

    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), Infallible> {
        self.rows.push((a, b));
        Ok(())
    }
}
