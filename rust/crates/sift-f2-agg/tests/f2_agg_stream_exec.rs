//! Integration tests for F2 F2 Agg Scan/Preagg/TwoPreagg/Proj/Store safe Rust engines.

use sift_f2_agg::proj::{
    DrainPartCandidate, FirstKeyIntPred, SPO_EQ, SPO_GE, SPO_IN, SPO_LE, first_key_bounds,
    limit_rows, rest_leaves_union, sort_drain_candidates, vet_cache_idx,
};
use sift_f2_agg::scan::{
    FrontierBound, FrontierGran, FrontierPart, PrefetchSpans, RescanBound, attr_num64_scale,
    dyn_int_range, init_live_mask, jtype_name, live_any, live_rows_mask, live_slice_any,
    ord_fan_in_window, ord_heap_heapify, ord_heap_sift_down, poison_parents_from_exc,
    pull_gen_skipped, push_unique_leaf, range_bound_limits, rescan_rows_window, router_is_sparse,
    sort_frontier_grans, sort_frontier_parts, store_attr_leaves, table_dict_leaves_mask,
};
use sift_f2_agg::two_preagg::{
    InjKeyCell, InjKeySet, MvccEntryVerdict, SlabPullColKey, common_grouping_key_mask,
    eval_mvcc_cache_entry, find_slab_pull_col, find_slab_pull_mask, mvcc_from_xid, xid_precedes,
};

#[test]
fn proj_sort_limit_bounds_and_drain_order() {
    assert_eq!(limit_rows(0, 100), 0);
    assert_eq!(limit_rows(10, 5), 15);
    assert_eq!(limit_rows(-1, 0), -1);
    assert_eq!(limit_rows(i64::MAX, 1), -1);
    assert_eq!(limit_rows(i64::from(i32::MAX), 1), -1);
    assert!(vet_cache_idx(0xdead_beef_1234) < 64);

    let vals_in = [30, 10, 20];
    let vals_ge = [15];
    let vals_le = [25];
    let preds = [
        FirstKeyIntPred {
            leaf: 2,
            op: SPO_IN,
            vals: &vals_in,
        },
        FirstKeyIntPred {
            leaf: 2,
            op: SPO_GE,
            vals: &vals_ge,
        },
        FirstKeyIntPred {
            leaf: 2,
            op: SPO_LE,
            vals: &vals_le,
        },
        FirstKeyIntPred {
            leaf: 7,
            op: SPO_EQ,
            vals: &[999],
        },
    ];
    assert_eq!(first_key_bounds(2, &preds), Some((15, 25)));
    assert_eq!(first_key_bounds(9, &preds), None);

    let mut cands = [
        DrainPartCandidate {
            base_idx: 2,
            has_time: true,
            time_min: 100,
            time_max: 200,
        },
        DrainPartCandidate {
            base_idx: 0,
            has_time: false,
            time_min: 0,
            time_max: 0,
        },
        DrainPartCandidate {
            base_idx: 1,
            has_time: true,
            time_min: 50,
            time_max: 300,
        },
    ];
    sort_drain_candidates(&mut cands, true);
    assert_eq!(
        [cands[0].base_idx, cands[1].base_idx, cands[2].base_idx],
        [0, 1, 2]
    );
    sort_drain_candidates(&mut cands, false);
    assert_eq!(
        [cands[0].base_idx, cands[1].base_idx, cands[2].base_idx],
        [0, 1, 2]
    );

    let mut out = [0i32; 8];
    let n = rest_leaves_union(&[3, 1, 3], &[1, 5], 2, &mut out);
    assert_eq!(&out[..n], &[3, 1, 5]);
}

#[test]
fn scan_frontier_rescan_window_and_prefetch_spans() {
    let b = FrontierBound {
        active: true,
        desc: true,
        nulls_first: false,
        ties: false,
        worst_null: false,
        value: 50,
    };
    assert!(b.excludes_val(50));
    assert!(b.excludes_val(49));
    assert!(!b.excludes_val(51));

    let mut parts = [
        FrontierPart {
            pi: 0,
            pj: 1,
            known: true,
            best_val: 10,
            rank: b.rank_for(10),
        },
        FrontierPart {
            pi: 0,
            pj: 0,
            known: false,
            best_val: 0,
            rank: i64::MIN,
        },
        FrontierPart {
            pi: 1,
            pj: 0,
            known: true,
            best_val: 90,
            rank: b.rank_for(90),
        },
    ];
    sort_frontier_parts(&mut parts);
    assert_eq!((parts[0].pi, parts[0].pj), (0, 0));
    assert_eq!((parts[1].pi, parts[1].pj), (1, 0));
    assert_eq!((parts[2].pi, parts[2].pj), (0, 1));

    let mut grans = [
        FrontierGran {
            g: 5,
            known: true,
            best_val: 20,
            rank: b.rank_for(20),
        },
        FrontierGran {
            g: 2,
            known: true,
            best_val: 80,
            rank: b.rank_for(80),
        },
    ];
    sort_frontier_grans(&mut grans);
    assert_eq!([grans[0].g, grans[1].g], [2, 5]);

    // Sorted ascending keys with 2 NULLs at the end: [10, 20, 20, 30, 40, NULL, NULL]
    let keys = [10i64, 20, 20, 30, 40, 0, 0];
    let mut first = RescanBound::default();
    first.tighten(true, 20, true);
    let mut last = RescanBound::default();
    last.tighten(false, 30, false);
    assert_eq!(
        rescan_rows_window(7, 2, false, false, false, true, first, last, |i| keys[i]),
        (1, 3)
    );
    assert_eq!(
        rescan_rows_window(7, 2, false, false, true, false, first, last, |i| keys[i]),
        (5, 7)
    );

    let mut spans = PrefetchSpans::<8>::new();
    for g in [2u32, 3, 4, 9, 10, 15] {
        spans.push(g);
    }
    assert_eq!(spans.len, 3);
    assert_eq!(&spans.spans[..3], &[[2, 5], [9, 11], [15, 16]]);
}

#[test]
fn two_preagg_mvcc_xid_wraparound_and_slab_dedup() {
    assert!(xid_precedes(1, 3));
    assert!(xid_precedes(100, 200));
    assert!(!xid_precedes(200, 100));
    assert!(xid_precedes(0xffff_fffe, 10));
    assert_eq!(mvcc_from_xid(100, 150), 100);
    assert_eq!(mvcc_from_xid(150, 100), 100);

    assert_eq!(
        eval_mvcc_cache_entry(true, false, 100, 100, 120, 110),
        MvccEntryVerdict::HitValid
    );
    assert_eq!(
        eval_mvcc_cache_entry(true, false, 100, 100, 80, 110),
        MvccEntryVerdict::UpgradeCandidate
    );
    assert_eq!(
        eval_mvcc_cache_entry(false, false, 100, 100, 100, 100),
        MvccEntryVerdict::HitInvalid
    );

    let k0 = SlabPullColKey {
        leaf: 3,
        vec_type: 1,
        scale: 0,
        kind: false,
        jtype: false,
        jbase: 0,
        int_bits: 0,
        null_raises: false,
        nan: false,
    };
    let k1 = SlabPullColKey { leaf: 4, ..k0 };
    assert_eq!(find_slab_pull_col(&[k0, k1], k1), Some(1));
    assert_eq!(find_slab_pull_mask(&[2, 5], 5), Some(1));
}

#[test]
fn sink_pull_bitmasks_jtype_and_parent_poisoning() {
    assert_eq!(jtype_name(1, true, 1, 2, 3), Some("string"));
    assert_eq!(jtype_name(7, true, 1, 2, 3), Some("null"));
    assert_eq!(jtype_name(0, false, 4, 2, 3), Some("object"));
    assert_eq!(jtype_name(2, false, 1, 2, 3), Some("number"));

    let mut live = [0u64; 3];
    let dead = [0b1010u64, 0u64];
    init_live_mask(Some(&dead), 70, &mut live);
    assert!(live_any(&live, 70));
    assert_eq!(live[0] & 0xf, 0b0101);
    assert_eq!(live[1], 0b11_1111);
    assert!(live_slice_any(&live, 64, 6));

    assert!(pull_gen_skipped(&[10, 20, 30], 20));
    assert!(!pull_gen_skipped(&[10, 20, 30], 25));

    let offsets = [0u32, 2, 5, 6];
    let exc_mask = [1u64 << 3];
    let mut poison = [0u64; 1];
    poison_parents_from_exc(&offsets, 3, &exc_mask, 6, &mut poison);
    assert_eq!(poison[0], 1u64 << 1);

    let mut leaves = [0i32; 4];
    let mut n = 0usize;
    for l in [3, 1, 3, 2] {
        push_unique_leaf(&mut leaves, &mut n, l);
    }
    assert_eq!(&leaves[..n], &[3, 1, 2]);
}

#[test]
fn ord_stream_heap_budget_router_and_injective_set() {
    assert!(ord_fan_in_window(4096, 612, 48, 4).is_some());
    assert_eq!(ord_fan_in_window(64, 612, 48, 100), None);
    assert!(router_is_sparse(100, 1000));
    assert!(router_is_sparse(300, 3000));
    assert!(!router_is_sparse(300, 1000));

    let keys = [40i32, 10, 30, 20, 50];
    let mut heap = [0i32, 1, 2, 3, 4];
    ord_heap_heapify(&mut heap, |a, b| keys[a as usize] < keys[b as usize]);
    let mut popped = Vec::new();
    let mut len = heap.len();
    while len > 0 {
        popped.push(keys[heap[0] as usize]);
        len -= 1;
        heap[0] = heap[len];
        ord_heap_sift_down(&mut heap[..len], 0, |a, b| {
            keys[a as usize] < keys[b as usize]
        });
    }
    assert_eq!(popped, vec![10, 20, 30, 40, 50]);

    assert_eq!(common_grouping_key_mask(&[0b111, 0b101]), 0b101);
    let mut set = InjKeySet::with_capacity(8, 2);
    assert!(set.insert(&[InjKeyCell::Scalar(1), InjKeyCell::Bytes(b"foo".to_vec())]));
    assert!(set.insert(&[InjKeyCell::Scalar(2), InjKeyCell::Null]));
    assert!(!set.insert(&[InjKeyCell::Scalar(1), InjKeyCell::Bytes(b"foo".to_vec())]));
    assert!(!set.insert(&[InjKeyCell::Scalar(2), InjKeyCell::Null]));

    // Store/projection helpers
    let typmod = ((10i32 << 16) | 2i32) + 4;
    assert_eq!(attr_num64_scale(true, typmod, 18), Some(2));
    assert_eq!(attr_num64_scale(false, typmod, 18), None);
    assert_eq!(store_attr_leaves(1, &[1, 2, 2, 3], 2), 2);
    assert_eq!(
        range_bound_limits(10, false, 3),
        Some((20, 21, false, false))
    );
    assert_eq!(
        range_bound_limits(10, true, 5),
        Some((20, i64::MAX, true, false))
    );
    assert_eq!(dyn_int_range(5, 42), Some((false, 43, i64::MAX)));
    assert_eq!(dyn_int_range(3, 42), Some((true, 42, 42)));
    assert_eq!(
        table_dict_leaves_mask(&[0, 1, 1], &[true, true, false], 3),
        vec![true, false, false]
    );
    let mut live = [0u64; 2];
    live_rows_mask(66, Some(&[0b101, 0b10]), &mut live);
    assert_eq!(live[0] & 0b111, 0b010);
    assert_eq!(live[1], 0b01);
}
