//! Unit tests for `sip`, `distinct::fused_ops`, `distinct::genkey`, and `spill_plan` in `sift-ht`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_ht::distinct::fused_ops::{
    FUSED_BUCKETS, FlatProbe, FusedSlot, du_pack_h32, fused_bucket_hash_dedup, fused_bucket_of,
    fused_bucket_of_h32, fused_bucket_sort_dedup, fused_flat_insert_fresh, fused_flat_probe,
    fused_flat_rehash, fused_plan_bucket_caps,
};
use sift_ht::distinct::genkey::GenKeyTable;
use sift_ht::hash::{du64_pair_hash, hash1};
use sift_ht::sip::{
    SIP_FLAG_EMPTY, SIP_FLAG_HAS_BLOOM, SIP_FLAG_HAS_EXACT, SIP_FLAG_HAS_RANGE, SIP_FLAG_READY,
    exact_keys_insert, sbbf_insert_words, sbbf_measure_fpr, sbbf_probe_words,
    sip_adapt_finish_granule, sip_adapt_update_batch, sip_blocks_for, sip_budget_for_kb,
    sip_finalize_flags, sip_probe_granule_eval, sip_probe_hashes_mask, sip_probe_ints_mask,
};
use sift_ht::spill_plan::{
    prev_power2_u32, spill_ht_peak_bytes, spill_order_key_cmp, spill_part_of, spill_rec_hash,
    spill_rec_len, spill_root_partitions, spill_split_partitions, spill_stage_cap_bytes,
};

#[test]
fn sip_sbbf_exact_granule_and_adaptive_lifecycle() {
    assert!(sip_budget_for_kb(64 * 1024) <= 2 * 1024 * 1024);
    let n_blocks = sip_blocks_for(1_000, 64 * 1024);
    assert!(n_blocks.is_power_of_two() && n_blocks >= 32);

    let mut blocks = vec![0u32; (n_blocks as usize) * 8];
    let mut exact = [0i64; 4];
    let mut n_exact = 0u16;
    for &k in &[10i64, 30, 20, 10] {
        assert!(exact_keys_insert(&mut exact, &mut n_exact, k));
        sbbf_insert_words(&mut blocks, n_blocks, hash1(k as u64));
    }
    assert_eq!(&exact[..n_exact as usize], &[10, 20, 30]);
    assert!(sbbf_probe_words(&blocks, n_blocks, hash1(20)));

    let fpr = sbbf_measure_fpr(&blocks, n_blocks);
    assert!(fpr < 0.05);
    let flags = sip_finalize_flags(3, false, true, fpr);
    assert_eq!(
        flags,
        SIP_FLAG_READY | SIP_FLAG_HAS_RANGE | SIP_FLAG_HAS_EXACT | SIP_FLAG_HAS_BLOOM
    );

    assert_eq!(
        sip_probe_granule_eval(flags, false, 10, 30, &exact[..3], &blocks, n_blocks, 0, 5),
        Some(false)
    );
    assert_eq!(
        sip_probe_granule_eval(flags, false, 10, 30, &exact[..3], &blocks, n_blocks, 12, 18),
        Some(false)
    );
    assert_eq!(
        sip_probe_granule_eval(flags, false, 10, 30, &exact[..3], &blocks, n_blocks, 15, 25),
        Some(true)
    );
    assert_eq!(
        sip_probe_granule_eval(0, false, 10, 30, &exact[..3], &blocks, n_blocks, 0, 5),
        None
    );
    assert_eq!(
        sip_probe_granule_eval(
            SIP_FLAG_READY | SIP_FLAG_EMPTY,
            false,
            0,
            0,
            &[],
            &blocks,
            n_blocks,
            0,
            5
        ),
        Some(false)
    );

    let vals = [10i64, 15, 20, 99];
    let mut mask = [0b1111u64];
    let left = sip_probe_ints_mask(
        flags,
        10,
        30,
        &exact[..3],
        &blocks,
        n_blocks,
        &mut mask,
        4,
        |r| vals[r],
    );
    assert_eq!((left, mask[0]), (2, 0b0101));

    let hashes = [hash1(10), hash1(30)];
    let mut hmask = [0b11u64];
    let hleft = sip_probe_hashes_mask(&blocks, n_blocks, &hashes, &mut hmask, 2);
    assert_eq!(hleft, 2);

    // Adaptive disable + granule reprobe + reenable.
    let (mut ewma, mut batches, mut r_in, mut r_out, mut skipped, mut dis, mut reen) =
        (0.0, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut vec_dis, mut reprobe) = (false, false);
    for _ in 0..8 {
        let _ = sip_adapt_update_batch(
            100,
            99,
            &mut ewma,
            &mut batches,
            reprobe,
            &mut r_in,
            &mut r_out,
            &mut vec_dis,
            &mut skipped,
            &mut dis,
            4,
            0.90,
        );
    }
    assert!(vec_dis && dis >= 1);
    for _ in 0..4 {
        let _ = sip_adapt_finish_granule(
            &mut reprobe,
            &mut r_in,
            &mut r_out,
            &mut vec_dis,
            &mut ewma,
            &mut reen,
            &mut skipped,
            0.70,
            4,
        );
    }
    assert!(reprobe);
    let _ = sip_adapt_update_batch(
        100,
        10,
        &mut ewma,
        &mut batches,
        reprobe,
        &mut r_in,
        &mut r_out,
        &mut vec_dis,
        &mut skipped,
        &mut dis,
        4,
        0.90,
    );
    assert!(sip_adapt_finish_granule(
        &mut reprobe,
        &mut r_in,
        &mut r_out,
        &mut vec_dis,
        &mut ewma,
        &mut reen,
        &mut skipped,
        0.70,
        4,
    ));
    assert!(!vec_dis && reen == 1);
}

#[test]
fn fused_ops_sort_hash_and_flat_table() {
    let h = du64_pair_hash(42, 7);
    assert_eq!(fused_bucket_of(h), fused_bucket_of_h32(du_pack_h32(h)));

    let mut entries = [
        FusedSlot {
            val: 20,
            mask: 0b01,
            gid1: 2,
            h32: du_pack_h32(du64_pair_hash(20, 1)),
        },
        FusedSlot {
            val: 10,
            mask: 0b10,
            gid1: 1,
            h32: du_pack_h32(du64_pair_hash(10, 0)),
        },
        FusedSlot {
            val: 20,
            mask: 0b10,
            gid1: 2,
            h32: du_pack_h32(du64_pair_hash(20, 1)),
        },
    ];
    let (n, cmps, bound) = fused_bucket_sort_dedup(&mut entries);
    assert_eq!(n, 2);
    assert!(cmps > 0 && bound > 0);
    assert_eq!(entries[1].mask, 0b11);

    let mut h_entries = [
        FusedSlot {
            val: 5,
            mask: 1,
            gid1: 1,
            h32: du_pack_h32(du64_pair_hash(5, 0)),
        },
        FusedSlot {
            val: 5,
            mask: 4,
            gid1: 1,
            h32: du_pack_h32(du64_pair_hash(5, 0)),
        },
        FusedSlot {
            val: 6,
            mask: 2,
            gid1: 1,
            h32: du_pack_h32(du64_pair_hash(6, 0)),
        },
    ];
    let mut scratch = [0u32; 64];
    let (hn, probes) = fused_bucket_hash_dedup(&mut h_entries, &mut scratch);
    assert_eq!(hn, 2);
    assert!(probes >= 3);
    assert_eq!(h_entries[0].mask, 5);

    let mut tab = vec![FusedSlot::default(); 16];
    let h0 = du64_pair_hash(99, 3);
    let pos = match fused_flat_probe(&mut tab, 0, 3, 99, 0b01, h0) {
        FlatProbe::EmptyAt(p) => p,
        other => panic!("unexpected {other:?}"),
    };
    tab[pos] = FusedSlot {
        val: 99,
        mask: 0b01,
        gid1: 4,
        h32: du_pack_h32(h0),
    };
    assert_eq!(
        fused_flat_probe(&mut tab, 1, 3, 99, 0b10, h0),
        FlatProbe::Merged
    );
    assert_eq!(tab[pos].mask, 0b11);

    let mut grown = vec![FusedSlot::default(); 32];
    fused_flat_rehash(&tab, &mut grown);
    fused_flat_insert_fresh(&mut grown, 4, 100, 1, du64_pair_hash(100, 4));
    let (caps, total) = fused_plan_bucket_caps(&grown, (FUSED_BUCKETS * 16) as u64, 24);
    assert!(caps.iter().any(|&c| c >= 256));
    assert!(total > (FUSED_BUCKETS * 16) as u64);
}

#[test]
fn genkey_and_spill_plan_behaviors() {
    let mut gk = GenKeyTable::new();
    gk.presize(100);
    let mut at = gk.probe_start(0x1234);
    assert_eq!(gk.probe_next(0x1234, &mut at), None);
    let c1 = gk.insert(at, 0x1234, 0xDEAD, 16).unwrap();
    assert_eq!(c1, 1);
    assert_eq!(gk.datum(c1), 0xDEAD);
    assert_eq!(gk.code_hash(c1), 0x1234);

    let mut at2 = gk.probe_start(0x1234);
    assert_eq!(gk.probe_next(0x1234, &mut at2), Some((1, 0xDEAD)));
    assert_eq!(gk.probe_next(0x1234, &mut at2), None);
    let c2 = gk.insert(at2, 0x1234, 0xBEEF, 8).unwrap();
    assert_eq!(c2, 2);
    assert!(gk.bytes() >= 24);
    gk.reset();
    assert_eq!(gk.count(), 0);

    assert_eq!(prev_power2_u32(0), 0);
    assert_eq!(prev_power2_u32(19), 16);
    let np = spill_root_partitions(4 * 1024 * 1024);
    assert!(np.is_power_of_two() && np >= 1);
    assert!(spill_stage_cap_bytes(4 * 1024 * 1024, np) > 0);
    assert_eq!(spill_split_partitions(0, 4 * 1024 * 1024, 0), 16);
    assert!(spill_part_of(0xABCD_1234_5678_9000, 0, np) < np as usize);

    let mut rec = [0u8; 16];
    rec[0..4].copy_from_slice(&48u32.to_ne_bytes());
    rec[8..16].copy_from_slice(&0xCAFE_BABEu64.to_ne_bytes());
    assert_eq!(spill_rec_len(&rec), 48);
    assert_eq!(spill_rec_hash(&rec), 0xCAFE_BABE);

    let peak = spill_ht_peak_bytes(64, 1024, 1000, 900, 1024, 32, 4096, false);
    assert!(peak > 1024 * 65);
    assert_eq!(spill_order_key_cmp(0, b"a", 1, b"x", 0, b"b", 1, b"x"), -1);
    assert_eq!(spill_order_key_cmp(0, b"a", 1, b"x", 0, b"a", 1, b"x"), 0);
}
