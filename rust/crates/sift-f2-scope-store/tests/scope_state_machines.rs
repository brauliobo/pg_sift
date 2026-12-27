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
use sift_f2_scope_store::fuse_plan::{fuse_clustering_decide, fuse_header_total_bytes};
use sift_f2_scope_store::lineage::{
    SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_F_GRANULE_MAP,
    SIFT_LINEAGE_F_PURE,
};
use sift_f2_scope_store::lineage_handoff::{
    GranuleRelocTracker, HandoffEventInput, HandoffGranMap, HandoffPartSlot, V3GenRun,
    adjust_v3_pdir_offsets, coalesce_v3_part_runs, event_pure_for_scope, plan_handoff_map_core,
    plan_handoff_v3_runs,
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
    merge_two_path_changed, order_dedup_start_journals, scope_floor_lineage_changed,
};
use sift_f2_scope_store::sibling_preagg_exec::{
    PreaggGroupInput, plan_map_gran_assembly, step_preagg_gran_record, validate_preagg_group,
};
use sift_f2_scope_store::sibling_preagg_match::{
    PCUBE_ELEMENTS, PDIM_DATE_DAY, PDIM_DICT32, PDIM_INT64, PMEAS_F8, PMEAS_INT64, PREAGG_PART,
    PreaggCubeDescInput, SDIM_DICT, SDIM_INT, ScopeMapMeasCheck, ScopeMatchTarget,
    cmp_sibling_cand, match_sibling_preagg_cube, row_group_hash,
};
use sift_f2_scope_store::slot_dims::{
    IntDimCardTracker, compute_exact_mask, find_slot_ordered, gen_map_capacity, gen_map_find,
    gen_map_put, plan_dict_binary_search,
};
use sift_f2_scope_store::spill::JoinStep::{EmitKeys, NextGroup};
use sift_f2_scope_store::spill::{SpoolStream, join_via_spools, resolve_transient_code};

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
    let plan = plan_handoff_map_core(
        &old_parts,
        Some(&[7, 7, 7]),
        6,
        3,
        &[1, 3],
        &[10, 99],
        &[ev],
        0,
        true,
    )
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

#[test]
fn list_meas_slot_dims_sibling_preagg_and_journal() {
    let mut c1 = EnumCandSet::new(5, true);
    c1.add(b"b");
    c1.add(b"a");
    c1.add(b"a");
    assert_eq!(c1.vals, vec![b"a".to_vec(), b"b".to_vec()]);
    let mut c2 = EnumCandSet::new(3, false);
    c2.add(b"ok");
    let mut bad = EnumCandSet::new(4, true);
    bad.add(&[0xFF, 0xFE]);
    assert!(bad.bad);

    let mut cands = [c1, c2, bad];
    let (packed, cmask) = pack_enum_candidates(&mut cands, 4, 3);
    assert_eq!(packed.len(), 3);
    assert_eq!(packed[0].leaf, 3);
    assert_eq!(packed[1].leaf, 5);
    assert_eq!(cmask, 0b110);

    let (mut sum, mut comp) = (0.0, 0.0);
    assert!(kahan_list_add(&mut sum, &mut comp, 1e16));
    assert!(kahan_list_add(&mut sum, &mut comp, 1.0));
    assert!(kahan_list_add(&mut sum, &mut comp, -1e16));
    assert_eq!(kahan_list_avg(sum, comp, 1), Some(1.0));
    assert!(!kahan_list_add(&mut sum, &mut comp, f64::NAN));
    assert_eq!(
        compute_elem_offsets(&[2, 5, 3], &[false, true, false]),
        vec![0, 2, 2, 5]
    );
    assert!(list_entry_slot_mask(2, 3, &[4, 5]).test(4));

    let cap = gen_map_capacity(10);
    let mut gens = vec![0u64; cap as usize];
    let mut vals = vec![0u32; cap as usize];
    assert!(gen_map_put(&mut gens, &mut vals, cap - 1, 42, 7) >= 1);
    assert_eq!(gen_map_find(&gens, &vals, cap - 1, 42), Some(7));
    assert_eq!(gen_map_find(&gens, &vals, cap - 1, 99), None);
    assert_eq!(
        find_slot_ordered(&[1, 0], |i| if i == 1 { (0, 5) } else { (5, 5) }, 6),
        Some(0)
    );
    assert_eq!(
        compute_exact_mask(&[2, 5], 5),
        (u64::MAX ^ (1 << 2) ^ (1 << 5), false)
    );

    let mut tracker = IntDimCardTracker::new(true);
    for v in 0..40i64 {
        assert!(tracker.add(v));
    }
    assert_eq!(tracker.finish(true, 40, 1), Some(41));
    let dict = [b"aa".as_slice(), b"bb", b"cc"];
    assert_eq!(plan_dict_binary_search(3, |i| dict[i], b"bb"), Some(1));

    let mut flt = SiftMeasMask::ZERO;
    flt.set(0);
    let mut map_mask = SiftMeasMask::ZERO;
    map_mask.set(0);
    let cd = PreaggCubeDescInput {
        flags: PCUBE_ELEMENTS,
        dim_leaf: &[1, 2, 3, 9],
        dim_kind: &[PDIM_INT64, PDIM_DATE_DAY, PDIM_DICT32, PDIM_DICT32],
        meas_leaf: &[10, 4],
        meas_kind: &[PMEAS_F8, PMEAS_INT64],
        bin_meas: 1,
        bin_cut: [3.0, 4.0],
    };
    let target = ScopeMatchTarget {
        member_leaf: 1,
        time_leaf: 2,
        time_is_date: true,
        dim_leaves: &[3],
        dim_kinds: &[SDIM_DICT],
        dim_is_date: &[false],
        meas_leaves: &[10, 4],
        float_meas: flt,
        has_maps: true,
        map_key_leaf: 9,
        map_val_leaf: 10,
        map_first_slot: 0,
        map_slot_mask: map_mask,
        map_checks: &[ScopeMapMeasCheck {
            has_bins: true,
            bin_cut: [3.0, 4.0],
        }],
    };
    let m = match_sibling_preagg_cube(&cd, &target).expect("covering map cube matches");
    assert_eq!(m.member_dim, 0);
    assert_eq!(m.time_dim, 1);
    assert_eq!(m.key_dim, 3);
    assert_eq!(m.map_meas_idx, 0);
    assert_eq!(m.meas_map, vec![-1, 1]);
    assert_eq!(
        cmp_sibling_cand(PREAGG_PART, 100, 1, 2, 1, 50, 1, 2),
        Ordering::Less
    );
    assert_eq!(row_group_hash(&[1, 2], 0), row_group_hash(&[1, 2], 0));
    assert_eq!(SDIM_INT, 0);

    let merged = merge_two_path_changed(
        &[10, 30],
        &[true, false],
        &[true, false],
        &[20, 30],
        &[true, true],
        &[true, true],
        &[20],
        10,
        true,
    )
    .expect("within cap");
    assert_eq!(merged.keys, vec![10, 20, 30]);
    assert_eq!(merged.added, vec![true, true, true]);
    assert_eq!(merged.kept, vec![true, false, false]);
    assert!(
        merge_two_path_changed(
            &[1, 2, 3],
            &[true; 3],
            &[false; 3],
            &[],
            &[],
            &[],
            &[],
            2,
            false
        )
        .is_none()
    );
    assert_eq!(
        order_dedup_start_journals(&[(20, 200, 0), (10, 100, 1), (10, 100, 2)]),
        vec![1, 0]
    );
    assert!(scope_floor_lineage_changed(&[1, 2], &[1, 3]));
    assert!(!scope_floor_lineage_changed(&[1, 0], &[1]));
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

#[test]
fn over_exec_route_reader_preagg_exec_fuse_and_twohop() {
    let members = [30i64, 10, 20, 10];
    let perm = rowset_sort_perm(&members);
    assert_eq!(perm, vec![1, 3, 2, 0]);
    let mut bytes: Vec<u8> = members.iter().flat_map(|v| v.to_le_bytes()).collect();
    permute_column_in_place(&mut bytes, 8, &perm);
    let sorted: Vec<i64> = bytes
        .chunks_exact(8)
        .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
        .collect();
    assert_eq!(sorted, vec![10, 10, 20, 30]);
    let rf = compute_run_first(&sorted);
    assert_eq!(rf, vec![0, 2, 3, 4]);
    assert_eq!(find_member_run(&sorted, &rf, 20), Some(1));
    assert_eq!(find_member_run(&sorted, &rf, 99), None);

    let runs = select_key_runs::<Infallible>(
        &[100],
        &[0, 2],
        &[0, 1],
        &sorted,
        &rf,
        &[20, 30],
        100,
        |m| Ok(m == 30),
    )
    .unwrap();
    assert_eq!(runs, vec![0, 2]);
    assert_eq!(
        collect_added_months(&[0], &rf, &[scope_day_start(15), 0, 0, 0], &[0, 1, 0, 0]),
        vec![0]
    );
    assert_eq!(overlay_row_cap(0), 16_384);
    assert_eq!(live_granule_rows(6, &[1, 4]), vec![0, 2, 3, 5]);
    assert!(span_meets_scaled(SpanBounds::ALL, 0, 10, 1));
    assert_eq!(slab_meas_null_code(true, Some(5)), 2);
    assert!(slab_path_tags_exact(
        &[0, 7, 9],
        SpanBounds::ALL,
        1,
        None,
        None
    ));
    assert_eq!(
        count_cached_slab_matches(3, SpanBounds::ALL, false, 0, 0, &[], &[]),
        3
    );
    assert_ne!(compute_live_dv_sig(&[(1, 2, 3, 4, 5)]), 0);

    // SafeRouteReader uncompressed single-chunk roundtrip
    let payload = b"hello safe route reader payload!";
    let mut sec = Vec::new();
    sec.push(ROUTE_PACK_CHUNKED);
    sec.push(0);
    sec.extend_from_slice(&[0u8; 2]);
    sec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let data_off = (8 + 12) as u32;
    sec.extend_from_slice(&data_off.to_le_bytes());
    sec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let crc = payload
        .iter()
        .fold(0u32, |a, &b| a.wrapping_add(u32::from(b)));
    sec.extend_from_slice(&crc.to_le_bytes());
    sec.extend_from_slice(payload);

    let mut rdr = SafeRouteReader::open::<Infallible>(sec.len() as u64, |off, dst| {
        dst.copy_from_slice(&sec[off as usize..off as usize + dst.len()]);
        Ok(())
    })
    .unwrap()
    .expect("chunked open");
    let mut got = vec![0u8; payload.len()];
    rdr.read_range::<Infallible>(
        0,
        &mut got,
        |off, dst| {
            dst.copy_from_slice(&sec[off as usize..off as usize + dst.len()]);
            Ok(())
        },
        |_, _| Ok(false),
        |buf| buf.iter().fold(0u32, |a, &b| a.wrapping_add(u32::from(b))),
    )
    .expect("read ok");
    assert_eq!(&got, payload);
    assert!(route_mask_worth(60, 100));
    assert!(!route_mask_worth(61, 100));
    assert!(route_time_bounds_safe(
        86_400_000_000,
        &[true],
        &[0],
        &[1000]
    ));
    assert!(i64_in_sorted(&[1, 5, 9], 5));
    let mut rparts = [(5u64, 2u32), (2, 1), (5, 0)];
    sort_route_parts(&mut rparts, |&x| x);
    assert_eq!(rparts, [(2, 1), (5, 0), (5, 2)]);

    // V3 pure run handoff replay
    let mut v3runs = [
        V3GenRun {
            local_base: 0,
            part_gen: 1,
            physical_first: 0,
            granule_count: 2,
        },
        V3GenRun {
            local_base: 2,
            part_gen: 2,
            physical_first: 0,
            granule_count: 3,
        },
    ];
    let v3ev = HandoffEventInput {
        part_id: 9,
        flags: SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP,
        has_folded_bloom: false,
        folded_att_bloom: 0,
        nnew: 1,
        new_gen: 10,
        new_ngranules: 5,
        old_gens: vec![1, 2],
        gran_maps: vec![
            HandoffGranMap {
                old_gen: 1,
                old_granule: 0,
                ngranules: 2,
                new_granule: 0,
            },
            HandoffGranMap {
                old_gen: 2,
                old_granule: 0,
                ngranules: 3,
                new_granule: 2,
            },
        ],
        maps_hold: true,
    };
    let v3out = plan_handoff_v3_runs(
        &[9],
        &[(0, 2)],
        &mut v3runs,
        2,
        &[1, 2],
        &[10],
        &[v3ev],
        0,
        false,
    )
    .expect("v3 replay ok");
    assert_eq!(v3out.new_max_gen, 10);
    assert_eq!(v3runs[0].part_gen, 10);
    assert_eq!(v3runs[1].physical_first, 2);

    // List row folding & slab exactness
    let folded = fold_list_row_range(
        0,
        2,
        false,
        &[false, false],
        None,
        true,
        &[2.0, 4.0],
        &[],
        |_| false,
        1,
        |_, e| e == 1,
    );
    assert!(!folded.aside);
    assert_eq!(folded.cnt, 2);
    assert_eq!(f64::from_bits(folded.avg_bits as u64), 3.0);
    assert_eq!(folded.ecnt[0], 1);
    assert!(check_list_slab_exact(
        1,
        &[0, 2],
        None,
        None,
        &[false, false],
        true,
        &[1.0, 2.0],
        |_| true,
        |_| false
    ));

    // Sibling preagg map-granule assembly + fuse_plan + twohop join
    let g_sent = PreaggGroupInput {
        row_count: 5,
        dim_null_mask: 0b10,
        keys: vec![10, 0],
        meas_bad: false,
        map_meas_nonnull: 0,
        map_meas_bad: false,
    };
    let g_elem = PreaggGroupInput {
        row_count: 3,
        dim_null_mask: 0b00,
        keys: vec![10, 0],
        meas_bad: false,
        map_meas_nonnull: 3,
        map_meas_bad: false,
    };
    assert!(validate_preagg_group(&g_sent, false, 0, 1, &[], &[], &[]));
    let mplan = plan_map_gran_assembly(&[g_sent, g_elem], 0, 1, false, 0, 1, &[], &[], &[], &[4])
        .expect("map gran assembly ok");
    assert_eq!(mplan.sentinel_cells, vec![0]);
    assert_eq!(mplan.elem_fills, vec![(0, 1, 4)]);
    assert_eq!(
        step_preagg_gran_record(2, 5, 10, 0, 4, 400, 4),
        Some((2, 200))
    );

    assert!(fuse_header_total_bytes(64, 128, 2, 4, &[100, 200], 1 << 20).is_some());
    assert_eq!(
        fuse_clustering_decide::<Infallible>(8, true, 16, 4, 1000, 256, |i| Ok(Some(i / 4)))
            .unwrap(),
        8
    );

    let mut gs = MemSpool {
        rows: vec![(1, 100), (1, 200), (2, 300)],
        at: 0,
    };
    let mut hop = MemSpool {
        rows: vec![(1, 7), (2, 8), (3, 9)],
        at: 0,
    };
    let mut out = MemSpool {
        rows: Vec::new(),
        at: 0,
    };
    let mut steps = Vec::new();
    join_via_spools(&mut gs, &mut hop, &mut out, || Ok(()), |s| steps.push(s)).unwrap();
    assert_eq!(out.rows, vec![(7, 100), (7, 200), (8, 300)]);
    assert_eq!(steps, [NextGroup, EmitKeys, NextGroup, EmitKeys]);
    assert_eq!(resolve_transient_code(Some(&[42, 99]), -2), 99);
}

#[test]
fn dims_ent_slot_build_and_cur_bridge_state_machines() {
    use sift_f2_cube::SiftMeasMask as MeasMask;
    use sift_f2_scope_store::build_scope_alg::{
        DualExclCand, PartRunSlot, apportion_granule_pages, base_bins_match,
        compute_scope_open_masks, count_distinct_i64, select_dual_excl_leaf, select_rollup_mask,
        solve_par_build_budget, sum_part_runs_rows,
    };
    use sift_f2_scope_store::cur_bridge_alg::{
        BridgeHoldStack, PairBtreeCand, PairBtreeChoice, RingMemo, delta_journal_answers,
        diff_superseded_cow_spans, extents_overlap_range, find_duplicate_hop, part_dv_signature,
        propagate_bridge_named, select_pair_btree, snapshot_fields_equal, stored_share_ratio,
    };
    use sift_f2_scope_store::dims_decode::{
        SCOPE_DIM_DICT_NULL, SCOPE_DIM_NULL, decode_arr_flags_coded, decode_dict_dim_coded_rows,
        decode_int_dim_rows, decode_key_exists_rows, match_flag_bits, slab_arr_flags_tags_exact,
        slab_dict_tags_exact, zones_key_exists_selective,
    };
    use sift_f2_scope_store::ent_slot_alg::{
        LeafShapeAcc, TailRow, ZoneStep, bisect_slot_range, dedup_nonnull_i64,
        extract_replaced_granule_rows, mark_dead_flags, match_single_day_measures,
        plan_chunk_project, rewrite_overflow_nulls, select_tail_ring_topk, u16_in_sorted,
    };

    let mut out = [0i64; 2];
    decode_int_dim_rows(
        &[10, 20, 30],
        &[false, true, false],
        Some(&[1, 2]),
        &mut out,
    );
    assert_eq!(out, [SCOPE_DIM_NULL, 30]);
    decode_dict_dim_coded_rows(&[0, 1], &[true, false], &[7, 9], None, &mut out);
    assert_eq!(out, [SCOPE_DIM_DICT_NULL, 9]);
    decode_key_exists_rows(&[true, false], Some(&[true, false]), None, &mut out);
    assert_eq!(out, [SCOPE_DIM_NULL, 0]);
    assert_eq!(match_flag_bits(b"vip", &[Some(b"a"), Some(b"vip")]), 2);
    decode_arr_flags_coded(
        &[0, 2, 2],
        &[0, 1],
        &[false, false],
        &[1, 4],
        None,
        &mut out,
    );
    assert_eq!(out, [5, 0]);
    assert!(slab_dict_tags_exact(&[0, 7, 9]));
    assert!(slab_arr_flags_tags_exact(
        1,
        &[0, 1],
        Some(&[0]),
        Some(&[7])
    ));
    assert!(zones_key_exists_selective(&[10, 10], &[0, 0]));

    let mut top = [TailRow::default(); 2];
    let ntop = select_tail_ring_topk(&[5, 9, 9, 1], &[0, 0, 0, 0], 2, &mut top);
    assert_eq!(ntop, 2);
    assert_eq!(
        top,
        [TailRow { time: 9, row: 2 }, TailRow { time: 9, row: 1 }]
    );
    assert_eq!(dedup_nonnull_i64(&[3, 1, 3, 2], &[0, 0, 0, 1]), vec![1, 3]);
    assert!(u16_in_sorted(&[2, 5, 9], 5));
    let mut fl = [0u8; 4];
    mark_dead_flags(&[1, 3], &mut fl);
    assert_eq!(fl, [0, 1, 0, 1]);
    let mut nl = [0u8; 2];
    rewrite_overflow_nulls(&[1, 0], &[1, 0], None, &mut nl);
    assert_eq!(nl[1], 0);
    let mut acc = LeafShapeAcc::default();
    acc.include(ZoneStep {
        nrows: 10,
        nnull: 1,
        flags: 8,
        min: 1,
        max: 5,
    });
    acc.include(ZoneStep {
        nrows: 10,
        nnull: 0,
        flags: 8,
        min: 6,
        max: 9,
    });
    assert_eq!((acc.nrows, acc.nnull, acc.nzones, acc.nrise), (20, 1, 1, 1));
    assert_eq!(
        bisect_slot_range(2, 5, |i| (i, (i as u32) * 4, 4, 10)),
        Some((1, 11))
    );
    let mut rep = [0u16; 4];
    assert_eq!(
        extract_replaced_granule_rows(&[(1 << 16) | 2, (2 << 16) | 5, (2 << 16) | 9], 2, &mut rep),
        2
    );
    assert_eq!(&rep[..2], &[5, 9]);
    let mut want = [false, true];
    let chunks = [(10, 12, 0, false), (30, 20, 32, false)];
    let (ranges, total) = plan_chunk_project(100, chunks.into_iter(), &mut want);
    assert_eq!(want, [true, true]);
    assert_eq!(
        (ranges[0].chunk_idx, ranges[0].off, ranges[0].dst_off),
        (1, 110, 0)
    );
    assert_eq!(
        (ranges[1].chunk_idx, ranges[1].off, ranges[1].dst_off),
        (2, 130, 16)
    );
    let skips = [(10, 12, 0, true), (30, 0, 0, false)];
    assert_eq!(
        plan_chunk_project(100, skips.into_iter(), &mut want),
        (vec![], 0)
    );
    assert_eq!(ranges.len(), 2);
    assert_eq!(total, 40);
    let mut midx = [0i32; 2];
    assert!(match_single_day_measures(&[3, 1], &[1, 3], &mut midx));
    assert_eq!(midx, [1, 0]);

    assert_eq!(
        select_dual_excl_leaf(&[DualExclCand {
            leaf: 4,
            is_ts: true,
            nrows: 100,
            nnull: 95
        }]),
        4
    );
    assert_eq!(count_distinct_i64(&[5, 2, 5, 1]), 3);
    let rows = sum_part_runs_rows(
        &[PartRunSlot {
            slot_idx: 0,
            part_gen: 1,
            phys_first: 0,
            ng: 2,
        }],
        |_| (2, 100),
        |_, _| 0,
    );
    assert_eq!(rows, 100);
    assert_eq!(apportion_granule_pages(10, 0, 2), 5);
    assert!(
        solve_par_build_budget(
            4,
            64 << 20,
            1 << 20,
            1 << 20,
            0,
            16 << 20,
            100,
            128,
            65536,
            4096,
            24,
            2
        )
        .is_some()
    );
    assert!(base_bins_match(
        false,
        MeasMask::ZERO,
        &[],
        MeasMask::ZERO,
        &[],
        0
    ));
    assert_eq!(select_rollup_mask(true, 0b01, &[&[0, 1]]), 1);
    let om = compute_scope_open_masks(
        true,
        2,
        2,
        MeasMask::low_bits(2),
        MeasMask::ZERO,
        MeasMask::ZERO,
        MeasMask::ZERO,
        MeasMask::ZERO,
        false,
        MeasMask::ZERO,
    );
    assert!(om.valid);

    assert_ne!(part_dv_signature(1, 2, 3, 4, 5), 0);
    assert!(extents_overlap_range(&[(10, 5)], 14, 2));
    let mut named = [true, false];
    propagate_bridge_named(&[&[1], &[2]], &[&[2], &[3]], &mut named, 4);
    assert_eq!(named, [true, true]);
    let mut holds = BridgeHoldStack::new(4);
    holds.push(3);
    holds.defer(3, 99);
    assert_eq!(holds.on_subxact(true, 99, 1), vec![3]);
    assert!((stored_share_ratio(true, 950, 1000) - 0.95).abs() < 1e-9);
    assert_eq!(
        diff_superseded_cow_spans(&[(10, 1), (20, 2), (10, 1)], &[20], u32::MAX),
        vec![(10, 1)]
    );
    let mut memo: RingMemo<u32, u32, 4> = RingMemo::new();
    memo.upsert(1, 42, |&k| k == 1);
    assert_eq!(memo.find(|&k| k == 1), Some(42));
    assert_eq!(
        select_pair_btree(
            &[PairBtreeCand {
                oid: 7,
                ok: true,
                named: false,
                has_pred: false,
                is_unique: true
            }],
            false
        ),
        PairBtreeChoice::Selected(7)
    );
    assert!(snapshot_fields_equal(
        1,
        2,
        3,
        false,
        &[4],
        &[],
        1,
        2,
        3,
        false,
        &[4],
        &[]
    ));
    assert!(delta_journal_answers(true, false, 5, 10, 8));
    assert_eq!(
        find_duplicate_hop([(1, 1, 2), (2, 1, 2), (1, 2, 1)]),
        Some(2)
    );
}
