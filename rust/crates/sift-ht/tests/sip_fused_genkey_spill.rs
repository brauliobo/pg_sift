//! Unit tests for `sip`, `distinct::fused_ops`, `distinct::genkey`, and `spill_plan` in `sift-ht`.

use sift_ht::distinct::fused::FUSED_BUCKETS;
use sift_ht::distinct::fused::FusedSlot;
use sift_ht::distinct::fused::du_pack_h32;
use sift_ht::distinct::fused::fused_bucket_hash_dedup;
use sift_ht::distinct::fused::fused_bucket_of;
use sift_ht::distinct::fused::fused_bucket_of_h32;
use sift_ht::distinct::fused::fused_bucket_sort_dedup;
use sift_ht::distinct::fused::fused_flat_insert_fresh;
use sift_ht::distinct::fused::fused_flat_rehash;
use sift_ht::distinct::fused::fused_plan_bucket_caps;
use sift_ht::distinct::genkey::GenKeyTable;
use sift_ht::hash::{du64_pair_hash, hash1};
use sift_ht::sip::{
    SIP_FLAG_EMPTY, SIP_FLAG_HAS_BLOOM, SIP_FLAG_HAS_EXACT, SIP_FLAG_HAS_RANGE, SIP_FLAG_READY,
    SipAdaptFinishGranuleArgs, SipAdaptUpdateBatchArgs, SipProbeGranuleEvalArgs, exact_keys_insert,
    sbbf_insert_words, sbbf_measure_fpr, sbbf_probe_words, sip_adapt_finish_granule,
    sip_adapt_update_batch, sip_blocks_for, sip_budget_for_kb, sip_finalize_flags,
    sip_probe_granule_eval, sip_probe_ints_mask,
};
use sift_ht::spill_plan::{
    SpillHtPeakBytesArgs, SpillOrderKeyCmpArgs, prev_power2_u32, spill_ht_peak_bytes,
    spill_order_key_cmp, spill_part_of, spill_rec_hash, spill_rec_len, spill_root_partitions,
    spill_split_partitions, spill_stage_cap_bytes,
};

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

    let peak = spill_ht_peak_bytes(SpillHtPeakBytesArgs {
        slot_size: 64,
        capacity: 1024,
        count: 1000,
        grow_at: 900,
        ext_cap: 1024,
        ext_stride: 32,
        arena_cap: 4096,
        inline_ext: false,
    });
    assert!(peak > 1024 * 65);
    assert_eq!(
        spill_order_key_cmp(SpillOrderKeyCmpArgs {
            a_nulls: 0,
            a_key: b"a",
            a_kind: 1,
            a_val: b"x",
            b_nulls: 0,
            b_key: b"b",
            b_kind: 1,
            b_val: b"x"
        }),
        -1
    );
    assert_eq!(
        spill_order_key_cmp(SpillOrderKeyCmpArgs {
            a_nulls: 0,
            a_key: b"a",
            a_kind: 1,
            a_val: b"x",
            b_nulls: 0,
            b_key: b"a",
            b_kind: 1,
            b_val: b"x"
        }),
        0
    );
}
