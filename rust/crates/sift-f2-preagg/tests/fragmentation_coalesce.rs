use sift_f2_preagg::merge_plan::{
    COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES, CarriedRunCandidate, CoalesceGroup, LinkedPayload, Repack,
    SIFT_DERIVED_MAX_PAYLOAD_LEVELS, SMALL_PAYLOAD_REPACK_AVG_BYTES, SMALL_PAYLOAD_REPACK_MIN_COUNT,
    carried_run_coalesce_allowed, carried_run_est_bytes, is_small_payload_fragmented, payloads_need_repack,
    payloads_to_repack, plan_carried_run_coalesce,
};
use std::time::Instant;

const PAGE_META_BYTES: u64 = 8192;

#[derive(Clone, Debug)]
struct SyntheticDerivedPart {
    span: u32,
    nbytes: u64,
    base_dict_ref: bool,
}

fn simulate_relink_round(parts: &[SyntheticDerivedPart], target_bytes: u64) -> Vec<SyntheticDerivedPart> {
    let candidates: Vec<CarriedRunCandidate> = parts
        .iter()
        .map(|p| CarriedRunCandidate {
            eligible: true,
            base_dict_ref: p.base_dict_ref,
            span: p.span,
            est_bytes: carried_run_est_bytes(p.nbytes, p.span, p.span),
        })
        .collect();
    let groups = plan_carried_run_coalesce(&candidates, target_bytes, COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES);
    let mut out = Vec::new();
    let mut idx = 0usize;
    for g in groups {
        while idx < g.start {
            out.push(parts[idx].clone());
            idx += 1;
        }
        out.push(SyntheticDerivedPart { span: g.total_span, nbytes: g.est_bytes, base_dict_ref: g.base_dict_ref });
        idx = g.end;
    }
    while idx < parts.len() {
        out.push(parts[idx].clone());
        idx += 1;
    }
    out
}

#[test]
fn relink_coalesce_eliminates_tiny_part_explosion() {
    // Reproduce base compaction merging 256 tiny 1-granule derived parts (4 KiB each).
    // Without coalescing: 256 physical parts -> 2 MiB meta_bytes for 1 MiB of payload.
    let initial: Vec<SyntheticDerivedPart> =
        (0..256).map(|_| SyntheticDerivedPart { span: 1, nbytes: 4096, base_dict_ref: true }).collect();
    let before_parts = initial.len();
    let before_meta_bytes = (before_parts as u64) * PAGE_META_BYTES;

    let target_bytes = 4 * 1024 * 1024; // typical preagg_batch_target
    let after = simulate_relink_round(&initial, target_bytes);
    let after_parts = after.len();
    let after_meta_bytes = (after_parts as u64) * PAGE_META_BYTES;

    assert_eq!(after_parts, 1, "256 x 4 KiB tiny runs should coalesce into 1 part");
    assert_eq!(after[0].span, 256);
    assert_eq!(after[0].nbytes, 256 * 4096);
    assert!(
        after_meta_bytes * 100 <= before_meta_bytes,
        "meta_bytes should drop by >= 99% (before={before_meta_bytes}, after={after_meta_bytes})"
    );
}

#[test]
fn relink_coalesce_preserves_large_parts_and_respects_budget_and_boundaries() {
    let runs = vec![
        // 4 tiny runs -> coalesce into 1 group [0..4)
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        // Large healthy multi-granule part (512 KiB) -> must stay zero-copy carry!
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 64, est_bytes: 512 * 1024 },
        // Lone tiny run sandwiched between large parts -> do NOT rewrite alone!
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 2048 },
        // Another large healthy part (128 KiB) -> zero-copy carry
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 16, est_bytes: 128 * 1024 },
        // 3 tiny runs with base_dict_ref = false -> coalesce into group [7..10)
        CarriedRunCandidate { eligible: true, base_dict_ref: false, span: 1, est_bytes: 8192 },
        CarriedRunCandidate { eligible: true, base_dict_ref: false, span: 2, est_bytes: 8192 },
        CarriedRunCandidate { eligible: true, base_dict_ref: false, span: 1, est_bytes: 8192 },
        // Mode switch back to base_dict_ref = true -> separate group [10..12)
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
        // Ineligible (dirty/rewritten) run breaks coalescing
        CarriedRunCandidate { eligible: false, base_dict_ref: true, span: 1, est_bytes: 4096 },
        CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 4096 },
    ];

    let groups = plan_carried_run_coalesce(&runs, 1024 * 1024, COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES);

    assert_eq!(
        groups,
        vec![
            CoalesceGroup { start: 0, end: 4, total_span: 4, est_bytes: 16_384, base_dict_ref: true },
            CoalesceGroup { start: 7, end: 10, total_span: 4, est_bytes: 24_576, base_dict_ref: false },
            CoalesceGroup { start: 10, end: 12, total_span: 2, est_bytes: 8_192, base_dict_ref: true },
        ]
    );
}

#[test]
fn relink_coalesce_splits_at_target_bytes() {
    // 10 x 16 KiB runs with target_bytes = 64 KiB -> [0..4) (64K), [4..8) (64K), [8..10) (32K)
    let runs = vec![CarriedRunCandidate { eligible: true, base_dict_ref: true, span: 1, est_bytes: 16 * 1024 }; 10];
    let groups = plan_carried_run_coalesce(&runs, 64 * 1024, COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES);
    assert_eq!(groups.len(), 3);
    assert_eq!((groups[0].start, groups[0].end, groups[0].est_bytes), (0, 4, 64 * 1024));
    assert_eq!((groups[1].start, groups[1].end, groups[1].est_bytes), (4, 8, 64 * 1024));
    assert_eq!((groups[2].start, groups[2].end, groups[2].est_bytes), (8, 10, 32 * 1024));
}

#[test]
fn small_payload_fragmentation_repack_policy() {
    // 12 x 4 KiB fragmented payloads -> MUST trigger repack
    assert!(is_small_payload_fragmented(12, 12 * 4096));
    // Boundary: 8 x 31 KiB -> MUST trigger
    assert!(is_small_payload_fragmented(
        SMALL_PAYLOAD_REPACK_MIN_COUNT,
        (SMALL_PAYLOAD_REPACK_MIN_COUNT as u64) * (SMALL_PAYLOAD_REPACK_AVG_BYTES - 1024)
    ));
    // Boundary: 8 x 32 KiB -> healthy, must NOT trigger
    assert!(!is_small_payload_fragmented(
        SMALL_PAYLOAD_REPACK_MIN_COUNT,
        (SMALL_PAYLOAD_REPACK_MIN_COUNT as u64) * SMALL_PAYLOAD_REPACK_AVG_BYTES
    ));
    // 12 x 512 KiB healthy payloads -> must NOT trigger
    assert!(!is_small_payload_fragmented(12, 12 * 512 * 1024));
    // 1 freshly packed payload (even if tiny) -> must NOT trigger (prevents thrashing)
    assert!(!is_small_payload_fragmented(1, 4096));
    // 7 x 4 KiB payloads -> below min count, must NOT trigger
    assert!(!is_small_payload_fragmented(SMALL_PAYLOAD_REPACK_MIN_COUNT - 1, 7 * 4096));
}

#[test]
fn relink_coalesce_linear_time_benchmark_10k_runs() {
    let runs: Vec<CarriedRunCandidate> = (0..10_000)
        .map(|i| CarriedRunCandidate {
            eligible: i % 101 != 0,
            base_dict_ref: true,
            span: 1,
            est_bytes: if i % 50 == 0 { 128 * 1024 } else { 4096 },
        })
        .collect();
    let t0 = Instant::now();
    let groups = plan_carried_run_coalesce(&runs, 4 * 1024 * 1024, COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES);
    let elapsed = t0.elapsed();
    assert!(!groups.is_empty());
    let coalesced_runs: usize = groups.iter().map(|g| g.end - g.start).sum();
    assert!(coalesced_runs > 9_500);
    assert!(elapsed.as_millis() < 50, "10k-run coalesce planning should be O(N) and < 50ms, took {:?}", elapsed);
}

#[test]
fn relink_coalesce_has_lookup_candidates() {
    // Policy gating: allow has_lookup when lookup_view is present; keep ncond_streams > 0 gated.
    assert!(carried_run_coalesce_allowed(0, false, false));
    assert!(carried_run_coalesce_allowed(0, true, true));
    assert!(!carried_run_coalesce_allowed(0, true, false));
    assert!(!carried_run_coalesce_allowed(1, false, false));
    assert!(!carried_run_coalesce_allowed(1, true, true));

    // Simulate fragmented has_lookup carried runs: 64 tiny base_dict_ref runs + 1 large run + 16 tiny non-base-ref runs.
    let mut parts: Vec<SyntheticDerivedPart> =
        (0..64).map(|_| SyntheticDerivedPart { span: 1, nbytes: 4096, base_dict_ref: true }).collect();
    parts.push(SyntheticDerivedPart { span: 32, nbytes: 128 * 1024, base_dict_ref: true });
    for _ in 0..16 {
        parts.push(SyntheticDerivedPart { span: 1, nbytes: 6144, base_dict_ref: false });
    }

    let tiny_count = parts.iter().filter(|p| p.nbytes < COALESCE_RUN_MAX_BYTES).count();
    let tiny_bytes: u64 = parts.iter().filter(|p| p.nbytes < COALESCE_RUN_MAX_BYTES).map(|p| p.nbytes).sum();
    assert!(is_small_payload_fragmented(tiny_count, tiny_bytes));

    let after = simulate_relink_round(&parts, 4 * 1024 * 1024);
    assert_eq!(after.len(), 3, "64 tiny + 1 large + 16 tiny has_lookup runs should coalesce into 3 parts");
    assert_eq!((after[0].span, after[0].base_dict_ref), (64, true));
    assert_eq!((after[1].span, after[1].nbytes), (32, 128 * 1024));
    assert_eq!((after[2].span, after[2].base_dict_ref), (16, false));
}

fn full_payload(derived_gen: u64) -> LinkedPayload {
    LinkedPayload { derived_gen, granules: 100, live_granules: 100, bytes: 1 << 20 }
}

#[test]
fn a_part_is_repacked_when_it_links_more_payloads_than_the_limit() {
    let at_limit = || (1..=SIFT_DERIVED_MAX_PAYLOAD_LEVELS as u64).map(full_payload);
    let half = |derived_gen| LinkedPayload { live_granules: 50, ..full_payload(derived_gen) };
    let cases = [
        ("no records", vec![], false),
        ("no payload", vec![full_payload(0)], false),
        ("as many as the limit", at_limit().collect(), false),
        ("one more than the limit", at_limit().chain([full_payload(1000)]).collect(), true),
        ("two halves of one payload", vec![half(7), half(7)], false),
        ("half of a payload is dead", vec![half(7)], true),
        ("the limit reached by halves", at_limit().flat_map(|p| [half(p.derived_gen); 2]).collect(), false),
    ];
    for (name, records, expected) in cases {
        assert_eq!(payloads_need_repack(records), expected, "{name}");
    }
}

#[test]
fn a_refresh_repacks_the_payloads_that_dead_granules_pay_for() {
    let payload =
        |derived_gen, live_granules| LinkedPayload { derived_gen, granules: 100, live_granules, bytes: 1 << 20 };
    let tiny = |derived_gen| LinkedPayload { derived_gen, granules: 1, live_granules: 1, bytes: 64 };
    let over_limit = (1..=SIFT_DERIVED_MAX_PAYLOAD_LEVELS as u64 + 1).map(|at| payload(at, 100));
    let cases = [
        ("no records", vec![], None),
        ("nothing is dead", vec![payload(1, 100), payload(2, 100)], None),
        ("nothing is live", vec![payload(1, 0)], None),
        ("little is dead", vec![payload(1, 99), payload(2, 100)], None),
        ("one of two is mostly dead", vec![payload(1, 10), payload(2, 100)], Some(Repack::Some(vec![1]))),
        ("a payload in two pieces", vec![payload(1, 10), payload(1, 10)], Some(Repack::All)),
        ("many records", (1..=5).map(|at| payload(at, 10)).collect(), Some(Repack::All)),
        ("many tiny payloads", (1..=SMALL_PAYLOAD_REPACK_MIN_COUNT as u64).map(tiny).collect(), Some(Repack::All)),
        ("more payloads than the limit", over_limit.collect(), Some(Repack::All)),
    ];
    for (name, records, expected) in cases {
        assert_eq!(payloads_to_repack(records), expected, "{name}");
    }
}
