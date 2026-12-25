//! Integration tests for `#![forbid(unsafe_code)]` algorithms drained from
//! `f2a_cube_ffi` into `sift-f2-cube`: `heap_alg`, `pairmap`, `read_mask`,
//! and `absorbed_alg`.

use sift_f2_cube::absorbed_alg::{
    AbsorbedCellRec, AbsorbedDelta, AbsorbedEnt, absorbed_cell_digest, absorbed_cells_digest,
    absorbed_granule_cell_range, absorbed_span_rows, ent_lower_bound, merge_sorted_u16_rows,
    validate_absorbed_deltas, validate_absorbed_rows,
};
use sift_f2_cube::heap_alg::{
    MaxHeapView, NOT_IN_HEAP, TOPK_COMPACT_GRANS, TopKNewest, TopKOrderView, newest_cmp,
    topk_encode_wire, topk_excl_mask, topk_insert_sift_up, topk_offer_full, topk_truncated,
    topk_wants,
};
use sift_f2_cube::pairmap::{
    CsrPairMapView, MemberKeyPair, SMETA_CLUSTERED_11, SMETA_CLUSTERED_PP, build_csr,
    cluster_auto_flags, diff_pair_maps, group_pairs_by_key, sort_dedup_keys,
    unique_keys_from_sorted_pairs,
};
use sift_f2_cube::read_mask::{
    DictProbeResult, ScopeTimeSpan, rmask_count_ones, rmask_set_bit, rmask_want_span, rmask_words,
    sdict_probe_slots, sdict_rehash_into, sdict_validate_entry, sorted_members_hit,
};
use sift_f2_cube::shape::{scope_year_end, scope_year_start};

#[test]
fn max_heap_set_update_and_remove() {
    let mut sizes = [10usize, 50, 30, 80, 20];
    let mut ord = [0u32; 5];
    let mut pos = [NOT_IN_HEAP; 5];
    let mut h = MaxHeapView {
        n: 0,
        cmps: 0,
        size: &sizes,
        ord: &mut ord,
        pos: &mut pos,
    };
    for k in 0..5u32 {
        h.set(k);
    }
    assert_eq!(h.top(), 3);
    h.remove(3);
    assert_eq!(h.top(), 1);
    let n_after = h.n;
    let cmps_after = h.cmps;
    let _ = h;

    sizes[4] = 999;
    let mut h2 = MaxHeapView {
        n: n_after,
        cmps: cmps_after,
        size: &sizes,
        ord: &mut ord,
        pos: &mut pos,
    };
    h2.set(4);
    assert_eq!(h2.top(), 4);
    h2.remove(4);
    h2.remove(1);
    h2.remove(2);
    h2.remove(0);
    assert_eq!(h2.top(), u32::MAX);
}

#[test]
fn topk_heap_tie_break_excl_and_wire_encoding() {
    let base = [0u32, 100];
    let rank = [10u32, 5];
    let ord = Some(TopKOrderView {
        base: &base,
        rank: &rank,
    });
    let mut entries = [TopKNewest::default(); 3];
    let mut excl_bits = 0u64;
    let mut dropped = false;

    assert!(topk_wants(false, 0, 3, None, &mut dropped, 10));
    topk_insert_sift_up(
        &mut entries,
        &mut excl_bits,
        ord,
        0,
        TopKNewest {
            time: 100,
            gidx: 10,
            row_ord: 1,
        },
        false,
    );
    topk_insert_sift_up(
        &mut entries,
        &mut excl_bits,
        ord,
        1,
        TopKNewest {
            time: 100,
            gidx: 110,
            row_ord: 2,
        },
        true,
    );
    topk_insert_sift_up(
        &mut entries,
        &mut excl_bits,
        ord,
        2,
        TopKNewest {
            time: 200,
            gidx: 5,
            row_ord: 0,
        },
        false,
    );
    // gidx=110 has rank=5 < rank=10 of gidx=10 at equal time=100, so gidx=110 is min root.
    assert_eq!(entries[0].gidx, 110);
    assert!(!topk_wants(
        false,
        3,
        3,
        Some(entries[0].time),
        &mut dropped,
        50
    ));
    assert!(dropped);
    assert!(topk_truncated(false, dropped, 3));

    // Offer a newer row that evicts root (gidx=110).
    topk_offer_full(
        &mut entries,
        3,
        &mut excl_bits,
        ord,
        TopKNewest {
            time: 250,
            gidx: 2,
            row_ord: 3,
        },
        true,
    );
    // Newest is time=250 (excl=true -> bit 0), then 200 (bit 1=0), then 100 (bit 2=0).
    assert_eq!(topk_excl_mask(&entries, excl_bits, ord), 1u64);

    let mut compact_wire = Vec::new();
    topk_encode_wire(&entries, ord, false, &mut compact_wire).expect("compact encode");
    assert_eq!(compact_wire.len(), 3 * 12);

    let mut wide_wire = Vec::new();
    let big = [TopKNewest {
        time: 500,
        gidx: TOPK_COMPACT_GRANS,
        row_ord: 7,
    }];
    assert!(topk_encode_wire(&big, None, false, &mut Vec::new()).is_err());
    topk_encode_wire(&big, None, true, &mut wide_wire).expect("wide encode");
    assert_eq!(wide_wire.len(), 16);
    assert!(newest_cmp(&big[0], &entries[0]) > 0);
}

#[test]
fn pairmap_build_query_and_diff() {
    let mut a_pairs = [
        MemberKeyPair { member: 10, key: 2 },
        MemberKeyPair { member: 10, key: 1 },
        MemberKeyPair { member: 10, key: 1 },
        MemberKeyPair { member: 20, key: 2 },
        MemberKeyPair { member: 30, key: 3 },
    ];
    let csr_a = build_csr(&mut a_pairs, false);
    assert_eq!(csr_a.scope_keys, vec![1, 2, 3]);
    assert_eq!(csr_a.member_ids, vec![10, 20, 30]);
    assert_eq!(csr_a.offsets, vec![0, 2, 3, 4]);

    let va = CsrPairMapView {
        scope_keys: &csr_a.scope_keys,
        member_ids: &csr_a.member_ids,
        offsets: &csr_a.offsets,
        key_ordinals: &csr_a.key_ordinals,
    };
    assert_eq!(va.first_multi(), Some(10));
    assert_eq!(va.single_pct(), 66);
    assert!(!va.has_repeat());
    assert!(va.range_hits(15, 25));
    assert!(!va.range_hits(21, 29));
    assert_eq!(va.key_ordinal(2), Some(1));
    assert_eq!(cluster_auto_flags(4, 100, false, false), SMETA_CLUSTERED_11);
    assert_eq!(cluster_auto_flags(4, 75, false, true), SMETA_CLUSTERED_PP);
    assert_eq!(cluster_auto_flags(4, 74, false, true), 0);

    let mut b_pairs = [
        MemberKeyPair { member: 10, key: 1 },
        MemberKeyPair { member: 20, key: 2 },
        MemberKeyPair { member: 20, key: 4 },
        MemberKeyPair { member: 40, key: 3 },
    ];
    let csr_b = build_csr(&mut b_pairs, false);
    let vb = CsrPairMapView {
        scope_keys: &csr_b.scope_keys,
        member_ids: &csr_b.member_ids,
        offsets: &csr_b.offsets,
        key_ordinals: &csr_b.key_ordinals,
    };
    let diff = diff_pair_maps(&va, &vb).expect("infallible");
    assert_eq!(unique_keys_from_sorted_pairs(&diff), vec![2, 3, 4]);
    let groups = group_pairs_by_key(&diff);
    assert_eq!(groups, vec![(2, 0, 1), (3, 1, 2), (4, 3, 1)]);

    let mut k = vec![5, 1, 5, 3, 1];
    sort_dedup_keys(&mut k);
    assert_eq!(k, vec![1, 3, 5]);
}

#[test]
fn read_mask_sdict_and_year_bounds() {
    let nw = rmask_words(130);
    assert_eq!(nw, 3);
    let mut words = vec![0u64; nw];
    rmask_set_bit(&mut words, 3);
    rmask_set_bit(&mut words, 65);
    rmask_set_bit(&mut words, 129);
    assert_eq!(rmask_count_ones(&words, 130), 3);
    assert!(rmask_want_span(&words, 130, 0, 4));
    assert!(!rmask_want_span(&words, 130, 4, 60));
    assert!(rmask_want_span(&words, 130, 60, 10));
    assert!(rmask_want_span(&words, 130, 128, 10));

    let span = ScopeTimeSpan {
        all: false,
        hi_open: false,
        lo: 100,
        hi: 200,
    };
    assert!(!span.is_empty());
    assert!(span.meets(50, 100));
    assert!(!span.meets(200, 300));
    assert!(sorted_members_hit(&[10, 20, 30], 15, 25));
    assert!(!sorted_members_hit(&[10, 20, 30], 21, 29));

    let items = [b"alpha".as_slice(), b"beta", b"gamma"];
    let mut slots = vec![0u32; 8];
    sdict_rehash_into(&mut slots, 3, |c| c * 3);
    assert_eq!(
        sdict_probe_slots(&slots, 3, |c| items[c as usize] == b"beta"),
        DictProbeResult::Found(1)
    );
    assert!(matches!(
        sdict_probe_slots(&slots, 99, |_| false),
        DictProbeResult::EmptySlot(_)
    ));
    assert_eq!(sdict_validate_entry(100, 2, false, 5, 12), Ok((21, 7)));
    assert!(sdict_validate_entry(100, 2, false, 12, 5).is_err());

    assert!(scope_year_end(2025) > scope_year_start(2025));
    assert_eq!(scope_year_end(2025), scope_year_start(2026));
}

#[test]
fn absorbed_validation_merge_and_lookup() {
    let entries = [
        AbsorbedEnt {
            part_gen: 10,
            granule: 1,
            n: 2,
            off: 0,
        },
        AbsorbedEnt {
            part_gen: 10,
            granule: 4,
            n: 3,
            off: 2,
        },
    ];
    let rows = [1u16, 5, 2, 7, 9];
    assert!(validate_absorbed_rows(&entries, &rows).is_ok());
    assert_eq!(ent_lower_bound(&entries, 10, 4), 1);
    assert_eq!(absorbed_span_rows(&entries, 10, 0, 5), 5);
    assert_eq!(absorbed_span_rows(&entries, 10, 2, 2), 0);
    assert_eq!(
        merge_sorted_u16_rows(&[1, 5, 9], &[2, 7]),
        vec![1, 2, 5, 7, 9]
    );

    let cells = [
        AbsorbedCellRec {
            granule: 2,
            row: 1,
            attnum: 3,
            flags: 0,
            val: 42,
        },
        AbsorbedCellRec {
            granule: 2,
            row: 4,
            attnum: 3,
            flags: 1,
            val: -7,
        },
        AbsorbedCellRec {
            granule: 5,
            row: 0,
            attnum: 1,
            flags: 0,
            val: 99,
        },
    ];
    let d0 = absorbed_cells_digest(&cells);
    assert_eq!(
        d0,
        absorbed_cell_digest(2, 1, 3, 0, 42)
            .wrapping_add(absorbed_cell_digest(2, 4, 3, 1, -7))
            .wrapping_add(absorbed_cell_digest(5, 0, 1, 0, 99))
    );
    let deltas = [AbsorbedDelta {
        part_gen: 77,
        digest: d0,
        off: 0,
        n: 3,
    }];
    let mut checks = 0usize;
    assert!(validate_absorbed_deltas(&deltas, &cells, || checks += 1).is_ok());
    assert_eq!(checks, 1);
    assert_eq!(absorbed_granule_cell_range(&cells, 2), (0, 2));
    assert_eq!(absorbed_granule_cell_range(&cells, 5), (2, 3));
}
