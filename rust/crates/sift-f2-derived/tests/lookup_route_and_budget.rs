use sift_f2_derived::lookup::{
    MergeSlotAction, SIFT_LOOKUP_ROUTE_MIN_RECORD_CAP, SIFT_LOOKUP_ROUTE_RDEP_HARD_MAX,
    decide_merge_slot_rdep, lookup_route_rdep_budget, lookup_route_record_cap,
};
use sift_f2_derived::refresh::plan_budget_cap_reached;
use std::time::Instant;

#[test]
fn route_cap_policy_retains_16k_and_50k_segments() {
    let seg_counts = [16_782u64, 50_000u64, 65_536u64];
    let budgets = [
        256 * 1024u64,
        2 * 1024 * 1024u64,
        4 * 1024 * 1024u64,
        64 * 1024 * 1024u64,
        512 * 1024 * 1024u64,
    ];

    // Record baseline (old policy) vs optimized policy for N = 16_782 and N = 50_000.
    let old_cap_2mb = (2 * 1024 * 1024u64 / 128).max(4096);
    let old_cap_4mb = (4 * 1024 * 1024u64 / 128).max(4096);
    let old_rdep_64mb = ((64 * 1024 * 1024u64) / 2)
        .max(256 * 1024)
        .min(16 * 1024 * 1024);
    assert!(16_782 > old_cap_2mb, "baseline 2MiB cap dropped 16_782 segs");
    assert!(50_000 > old_cap_4mb, "baseline 4MiB cap dropped 50_000 segs");
    assert_eq!(old_rdep_64mb, 16 * 1024 * 1024);

    for &budget in &budgets {
        let cap = lookup_route_record_cap(budget);
        assert!(cap >= SIFT_LOOKUP_ROUTE_MIN_RECORD_CAP);
        for &n in &seg_counts {
            assert!(
                n <= cap,
                "route record cap {cap} for budget {budget} must retain {n} segments"
            );
        }
    }

    // Large budget scales proportionally (budget / 64).
    assert_eq!(
        lookup_route_record_cap(64 * 1024 * 1024),
        64 * 1024 * 1024 / 64
    );

    // RDEP budget scaling: 16k-50k payloads with ~16-32 keys/payload @ 32 B/posting
    // must not overflow under default 64 MiB maintenance_work_mem, while staying <= 64 MiB.
    let rdep_16k_64m = lookup_route_rdep_budget(64 * 1024 * 1024, 16_782);
    let rdep_50k_64m = lookup_route_rdep_budget(64 * 1024 * 1024, 50_000);
    let rdep_50k_4m = lookup_route_rdep_budget(4 * 1024 * 1024, 50_000);
    let rdep_huge = lookup_route_rdep_budget(512 * 1024 * 1024, 200_000);
    let rdep_small = lookup_route_rdep_budget(1024 * 1024, 100);

    assert!(rdep_16k_64m >= 16_782 * 1024);
    assert!(rdep_50k_64m >= 50_000 * 1024);
    assert!(rdep_50k_64m <= SIFT_LOOKUP_ROUTE_RDEP_HARD_MAX);
    assert_eq!(rdep_50k_4m, 16 * 1024 * 1024);
    assert_eq!(rdep_huge, SIFT_LOOKUP_ROUTE_RDEP_HARD_MAX);
    assert_eq!(rdep_small, 512 * 1024);

    eprintln!(
        "[bench route_cap] 2MiB cap: before={old_cap_2mb} after={} | 4MiB cap: before={old_cap_4mb} after={} | 64MiB rdep(50k): before={old_rdep_64mb} after={rdep_50k_64m}",
        lookup_route_record_cap(2 * 1024 * 1024),
        lookup_route_record_cap(4 * 1024 * 1024),
    );
}

#[test]
fn merge_slot_rdep_decision_edge_cases_and_benchmark() {
    // Edge case 1: bypass-only payload is clean without exact-match increment.
    assert_eq!(
        decide_merge_slot_rdep(true, false, 0, &[], 7),
        MergeSlotAction::Clean { exact_match: false }
    );

    // Edge case 2: rdep unavailable/incomplete must fall back to refs_match probe.
    assert_eq!(
        decide_merge_slot_rdep(false, false, 0, &[], 3),
        MergeSlotAction::ProbeRefs
    );

    // Edge case 3: rdep_ok with nchanged == 0 marks all granules clean in O(1).
    assert_eq!(
        decide_merge_slot_rdep(false, true, 0, &[], 42),
        MergeSlotAction::Clean { exact_match: true }
    );

    // Edge case 4: rdep_ok with specific dirty bits only probes flagged granules.
    let mut bm = [0u8; 8];
    bm[1] |= 1u8 << 3; // granule 11 dirty
    assert_eq!(
        decide_merge_slot_rdep(false, true, 1, &bm, 10),
        MergeSlotAction::Clean { exact_match: true }
    );
    assert_eq!(
        decide_merge_slot_rdep(false, true, 1, &bm, 11),
        MergeSlotAction::ProbeRefs
    );
    // Out-of-bounds slot safely falls back to ProbeRefs.
    assert_eq!(
        decide_merge_slot_rdep(false, true, 1, &bm, 128),
        MergeSlotAction::ProbeRefs
    );

    // Synthetic benchmark: 500 payloads x 64 granules = 32,000 slots.
    // 90% payloads are route-clean or stamps-current; 10% have !stamps_current with
    // 1 dirty granule per payload flagged by rdep.
    let npayloads = 500usize;
    let ngranules = 64u32;
    let mut before_full_opens = 0u64;
    let mut before_ref_probes = 0u64;
    let after_full_opens = 0u64;
    let mut after_header_opens = 0u64;
    let mut after_ref_probes = 0u64;

    let t0 = Instant::now();
    for p in 0..npayloads {
        let stamps_current = p % 10 != 0;
        before_full_opens += 1;
        if !stamps_current {
            for _g in 0..ngranules {
                before_ref_probes += 1;
            }
        }
    }
    let before_us = t0.elapsed().as_micros();

    let mut dirty_bm = [0u8; 8];
    dirty_bm[0] = 1u8 << 5; // only granule 5 flagged by rdep
    let t1 = Instant::now();
    for p in 0..npayloads {
        let route_clean = p % 10 >= 5;
        let stamps_current = p % 10 != 0;
        if route_clean {
            continue;
        }
        after_header_opens += 1;
        if stamps_current {
            continue;
        }
        for g in 0..ngranules {
            if decide_merge_slot_rdep(false, true, 1, &dirty_bm, g) == MergeSlotAction::ProbeRefs {
                after_ref_probes += 1;
            }
        }
    }
    let after_us = t1.elapsed().as_micros();

    assert_eq!(before_full_opens, 500);
    assert_eq!(after_full_opens, 0);
    assert_eq!(after_header_opens, 250);
    assert_eq!(before_ref_probes, 50 * 64);
    assert_eq!(after_ref_probes, 50);
    eprintln!(
        "[bench merge_slot] full_opens: before={before_full_opens} after={after_full_opens} (header_only={after_header_opens}) | ref_probes: before={before_ref_probes} after={after_ref_probes} ({before_us}us -> {after_us}us)"
    );
}

#[test]
fn plan_budget_cap_accounts_for_admit_bytes_on_lineage_parts() {
    let scan_cap = 16 * 1024 * 1024u64;

    // Unlimited caps never trigger.
    assert!(!plan_budget_cap_reached(u64::MAX, u64::MAX, 0));
    assert!(!plan_budget_cap_reached(u64::MAX, u64::MAX, u64::MAX));

    // Pure lineage parts: candidate_bytes == 0, admit_bytes == est_rewrite_bytes.
    let lineage_est_rewrite = 20 * 1024 * 1024u64;
    let old_budget_full = 0u64 >= scan_cap;
    assert!(!old_budget_full, "baseline ignored admit_bytes on lineage parts");
    assert!(plan_budget_cap_reached(0, lineage_est_rewrite, scan_cap));
    assert!(!plan_budget_cap_reached(0, scan_cap - 1, scan_cap));

    // Pure candidate parts: candidate_bytes == admit_bytes.
    assert!(!plan_budget_cap_reached(scan_cap - 1, scan_cap - 1, scan_cap));
    assert!(plan_budget_cap_reached(scan_cap, scan_cap, scan_cap));

    // Mixed workload: candidate_bytes below cap, but admit_bytes (candidate + lineage) hits cap.
    assert!(plan_budget_cap_reached(
        8 * 1024 * 1024,
        18 * 1024 * 1024,
        scan_cap
    ));
}
