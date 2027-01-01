//! Unit tests for Wave-13B safe Rust `xform_wire`, `hybrid_codecs`, and `skip_splice`.

use sift_f2_compact::hybrid_codecs::{UnionDictOutcome, UnsortedInputDict, build_union_str_dict};
use sift_f2_compact::xform_wire::{
    OutIdxEntry, XformEvCache, build_root_part_wire, compact_slice_rows, encode_event_wire_bytes, find_output_entry,
    merge_out_idx_entries, parse_event_bytes_layout, parse_root_bytes_layout,
};
use sift_f2_wire::transform_log::{SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_EXACT_RUNS};
use std::time::Instant;

#[test]
fn xform_wire_encode_parse_root_and_cache() {
    let src_raw = vec![0u8; 48];
    let out_raw = vec![0u8; 48];
    let wire = encode_event_wire_bytes(
        SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE,
        42,
        10,
        11,
        7,
        1,
        1,
        0,
        0,
        0,
        0,
        0,
        1,
        [&src_raw, &out_raw, &[], &[], &[], &[]],
        &[0u8; 24],
    );
    let parsed = parse_event_bytes_layout(&wire).expect("parse v2");
    assert_eq!(parsed.nsrc, 1);
    assert_eq!(parsed.nout, 1);
    assert_eq!(parsed.ncol_digests, 1);

    let prev_out =
        [OutIdxEntry { out_gen: 10, dir_idx: 0, dst_idx: 0 }, OutIdxEntry { out_gen: 30, dir_idx: 1, dst_idx: 0 }];
    let new_out = [OutIdxEntry { out_gen: 20, dir_idx: 2, dst_idx: 0 }];
    let merged = merge_out_idx_entries(&prev_out, &new_out);
    assert_eq!(find_output_entry(&merged, 20), Some((2, 0)));
    assert_eq!(find_output_entry(&merged, 99), None);

    let root_wire = build_root_part_wire(99, 5, 1, &[0u8; 64], 2, &[0u8; 32], 1, &prev_out, &new_out);
    let rlayout = parse_root_bytes_layout(&root_wire).expect("root");
    assert_eq!((rlayout.ndir, rlayout.nout_idx), (3, 3));

    let mut cache = XformEvCache::new();
    cache.put([1, 2, 3], 10, 5, &wire);
    assert_eq!(cache.get([1, 2, 3], 10, 5), Some(wire.as_slice()));
    assert_eq!(cache.get([1, 2, 3], 11, 5), None);
}

#[test]
fn build_union_str_dict_parity_and_bench() {
    let pool: Vec<String> = (0..256).map(|i| format!("val_{i:05}")).collect();
    let pool_b: Vec<&[u8]> = pool.iter().map(|s| s.as_bytes()).collect();

    // 1. Low-card D=64: 100 sorted input dicts + 100,000 duplicated rew_strings.
    let part_dicts_low: Vec<Option<Vec<&[u8]>>> = (0..100)
        .map(|p| {
            let start = (p % 4) * 8;
            let end = start + 32;
            Some(pool_b[start..end].to_vec())
        })
        .collect();
    let part_has_pass: Vec<bool> = (0..100).map(|p| p % 2 == 0).collect();
    let rew_low: Vec<&[u8]> = (0..100_000).map(|r| pool_b[r % 64]).collect();

    let t0 = Instant::now();
    let out_low =
        build_union_str_dict(&part_dicts_low, &rew_low, &part_has_pass, 1024, true, true).expect("low-card union");
    let low_us = t0.elapsed().as_micros();

    match out_low {
        UnionDictOutcome::Built { arena, offsets, lens, part_maps } => {
            assert_eq!(offsets.len(), 64);
            assert_eq!(lens.len(), 64);
            assert_eq!(part_maps.len(), 100);
            for (i, (&off, &len)) in offsets.iter().zip(lens.iter()).enumerate() {
                assert_eq!(&arena[off as usize..(off + len) as usize], pool_b[i]);
            }
            for (p, pm) in part_maps.iter().enumerate() {
                if part_has_pass[p] {
                    let (map, ident) = pm.as_ref().expect("pass part map");
                    let start = (p % 4) * 8;
                    assert_eq!(map.len(), 32);
                    assert_eq!(*ident, start == 0);
                    for (i, &code) in map.iter().enumerate() {
                        assert_eq!(code as usize, start + i);
                    }
                } else {
                    assert!(pm.is_none());
                }
            }
        }
        other => panic!("expected Built for D=64, got {other:?}"),
    }

    // 2. Near-cap D=dmax (128).
    let dmax = 128usize;
    let rew_near: Vec<&[u8]> = (0..100_000).map(|r| pool_b[r % dmax]).collect();
    let out_near =
        build_union_str_dict(&part_dicts_low, &rew_near, &part_has_pass, dmax, true, true).expect("near-cap union");
    match out_near {
        UnionDictOutcome::Built { offsets, .. } => assert_eq!(offsets.len(), dmax),
        other => panic!("expected Built for D=dmax, got {other:?}"),
    }

    // 3. Over-cap D=dmax+1 (129) across all (need_pass_dict, need_codes) combinations.
    let rew_over: Vec<&[u8]> = (0..100_000).map(|r| pool_b[r % (dmax + 1)]).collect();
    let t1 = Instant::now();
    let o_ff = build_union_str_dict(&part_dicts_low, &rew_over, &part_has_pass, dmax, false, false).expect("over ff");
    let over_us = t1.elapsed().as_micros();
    assert_eq!(o_ff, UnionDictOutcome::Skip);

    let o_ft = build_union_str_dict(&part_dicts_low, &rew_over, &part_has_pass, dmax, false, true).expect("over ft");
    assert_eq!(o_ft, UnionDictOutcome::Skip);

    let o_tt = build_union_str_dict(&part_dicts_low, &rew_over, &part_has_pass, dmax, true, true).expect("over tt");
    assert_eq!(o_tt, UnionDictOutcome::Reject);

    // need_pass_dict=true, need_codes=false: fallback to pass-part dicts only (union has 48 <= 128).
    let o_tf =
        build_union_str_dict(&part_dicts_low, &rew_over, &part_has_pass, dmax, true, false).expect("over tf fallback");
    match o_tf {
        UnionDictOutcome::Built { offsets, .. } => assert_eq!(offsets.len(), 48),
        other => panic!("expected Built fallback for (true,false), got {other:?}"),
    }

    // need_pass_dict=true, need_codes=false when pass-part union itself exceeds dmax -> Reject.
    let o_tf_rej =
        build_union_str_dict(&part_dicts_low, &rew_over, &part_has_pass, 32, true, false).expect("over tf reject");
    assert_eq!(o_tf_rej, UnionDictOutcome::Reject);

    // 4. Empty & unsorted input dict edge cases.
    assert_eq!(build_union_str_dict(&[], &[], &[], 64, true, false).expect("empty"), UnionDictOutcome::Skip);
    let unsorted = vec![Some(vec![pool_b[2], pool_b[1]])];
    assert_eq!(build_union_str_dict(&unsorted, &[], &[true], 64, true, false), Err(UnsortedInputDict { part_idx: 0 }));

    eprintln!("build_union_str_dict_bench: low_d64_100k_us={low_us} over_d129_100k_us={over_us}");
}

#[test]
fn a_slice_near_the_budget_takes_all_that_is_left() {
    let (budget, flush, row_bytes, held) = (1 << 20, 1 << 19, 300, 600_000);
    for deferred in [false, true] {
        let (mut used, mut slices) = (budget - 40_000, 0);
        while used < budget {
            let rows =
                compact_slice_rows(4096, 4096, true, deferred, row_bytes, flush, budget, used, held, 65536, 0, 0);
            used += rows as usize * row_bytes;
            slices += 1;
        }
        assert_eq!(
            slices, 1,
            "deferred={deferred}: the sink flushes at the budget, and each slice decodes the granule again"
        );
    }
}

#[test]
fn a_granule_takes_few_slices_while_memory_does_not_grow() {
    let (budget, flush, row_bytes, held) = (1 << 20, 1 << 19, 300, 600_000);
    for deferred in [false, true] {
        let (mut left, mut slices) = (4096, 0);
        while left > 0 {
            let used = budget - 4_000;
            left -= compact_slice_rows(4096, left, true, deferred, row_bytes, flush, budget, used, held, 65536, 0, 0);
            slices += 1;
        }
        assert!(slices <= 19, "deferred={deferred}: {slices} slices, each decoding the granule again");
    }
}
