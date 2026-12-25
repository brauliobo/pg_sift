//! Unit tests for derived scheduling, idle-tail relocation, refresh step
//! orchestration, and storage check planning (`sift-f2-derived`).

use sift_f2_derived::check::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, collect_packed_dv_src_gens,
    dv_base_identity_matches, is_packed_dv_root, missing_base_part_is_corrupt,
    plan_dv_check_extent,
};
use sift_f2_derived::orchestrate::{
    Reclaim, TRIG_BASE_DV, TRIG_BASE_L0, TRIG_MANUAL, TRIG_NONE, derived_needs_refresh_step,
    effective_refresh_trigger, eval_payload_unchanged, eval_step_post_refresh,
    find_source_record_step, should_certify_lookup, should_note_step_ok,
    should_retry_reclaim_unfiltered, should_run_ops_finish,
};
use sift_f2_derived::record::{INVALID_BLOCK_NUMBER, SIFT_DERIVED_CONTRIB_GEN_BASE};
use sift_f2_derived::schedule_exec::{
    IdleTailPartMeta, LiveTailPageAction, SIFT_PART_FLAG_UNFROZEN, SIFT_PT_DATA,
    SIFT_PT_DERIVED_LINK, SIFT_PT_EXTLIST, SIFT_PT_FSM_SLABS, SIFT_PT_PACKED_PART, SIFT_PT_PARTHDR,
    ScheduleVisitAction, ScheduleVisitState, clamp_refresh_telemetry, classify_live_tail_page,
    compute_span_cut, enqueue_claim_slot, filter_tail_parts_plan, live_tail_part_owns_hw,
    part_touches_tail, plan_idle_tail_candidates, plan_schedule_run, precheck_tail_pinned,
    reclaim_pct_due, record_order_cmp, schedule_skip_level0, schedule_visit_part,
    tail_attempt_budget_ok, tail_attempt_write_pages, tail_cut_precheck,
};
use sift_f2_wire::caps::SiftDerivedState;

#[test]
fn schedule_visit_run_plan_claims_and_telemetry() {
    assert_eq!(record_order_cmp(10, 2, 20, 0), -1);
    assert_eq!(record_order_cmp(10, 2, 10, 5), -1);
    assert_eq!(record_order_cmp(10, 5, 10, 5), 0);
    assert_eq!(record_order_cmp(10, 6, 10, 5), 1);

    assert!(schedule_skip_level0(0, 100, 0));
    assert!(schedule_skip_level0(0, 8192, SIFT_PART_FLAG_UNFROZEN));
    assert!(!schedule_skip_level0(0, 8192, 0));
    assert!(!schedule_skip_level0(1, 10, SIFT_PART_FLAG_UNFROZEN));

    let mut st = ScheduleVisitState {
        limit: 1000,
        ..ScheduleVisitState::default()
    };
    let r1 = schedule_visit_part(&mut st, 10, 500, 400, 4, INVALID_BLOCK_NUMBER);
    assert_eq!(r1.action, ScheduleVisitAction::CountSplit);
    assert_eq!(st.split, 4);
    assert!(!st.unordered);

    let r2 = schedule_visit_part(&mut st, 8, 300, 700, 2, 42);
    assert_eq!(r2.action, ScheduleVisitAction::CountWhole);
    assert!(st.unordered);
    assert_eq!(r2.sort_key, (u64::from(u32::MAX - 2) << 32) | 2);

    let r3 = schedule_visit_part(&mut st, 20, 100, 100, 1, INVALID_BLOCK_NUMBER);
    assert_eq!(r3.action, ScheduleVisitAction::StopLimit);

    let rp = plan_schedule_run(2, 4, 3, false, false, false, st.unordered, true);
    assert!(rp.scheduled);
    assert_eq!(rp.derived_state, SiftDerivedState::Ready as u8);
    assert_eq!(rp.workers, 3);
    assert!(rp.use_sort);

    let rp_single = plan_schedule_run(1, 4, 2, false, false, false, false, false);
    assert!(!rp_single.scheduled);
    let rp_locked = plan_schedule_run(4, 8, 2, true, true, false, false, false);
    assert!(rp_locked.scheduled);
    assert_eq!(rp_locked.derived_state, SiftDerivedState::Building as u8);
    assert_eq!(rp_locked.workers, 0);

    let mut heads = [-1; 2];
    let mut tails = [-1; 2];
    let mut nexts = [-1; 4];
    assert!(!enqueue_claim_slot(
        &mut heads, &mut tails, &mut nexts, 0, 0, 3
    ));
    assert!(!enqueue_claim_slot(
        &mut heads, &mut tails, &mut nexts, 0, 1, 3
    ));
    assert!(enqueue_claim_slot(
        &mut heads, &mut tails, &mut nexts, 1, 2, 3
    ));
    assert_eq!(heads, [0, 2]);
    assert_eq!(tails, [1, 2]);
    assert_eq!(nexts[0], 1);
    assert_eq!(nexts[1], -1);

    let tel = clamp_refresh_telemetry(u64::MAX, 42, 0x01, 0x04);
    assert_eq!(tel.candidate_granules, u32::MAX);
    assert_eq!(tel.decoded_granules, 42);
    assert_eq!(tel.defer_reasons, 0x05);
}

#[test]
fn idle_tail_classification_filtering_and_pinning() {
    assert!(part_touches_tail(100, 0, &[], 100));
    assert!(part_touches_tail(50, 2, &[], 100));
    assert!(part_touches_tail(50, 0, &[99, 100], 100));
    assert!(!part_touches_tail(50, 0, &[99], 100));

    let (kept, wd, wm) = filter_tail_parts_plan(&[true, false, true], &[10, 20, 5], &[1, 2, 0], 3);
    assert_eq!(kept, vec![0, 2]);
    assert_eq!(wd, 15);
    assert_eq!(wm, 3 + 2 + 1);

    assert!(tail_cut_precheck(500, 1000, 1000, true, 64, 25, 10));
    assert!(!tail_cut_precheck(50, 1000, 1000, true, 64, 25, 10));
    assert!(!tail_cut_precheck(500, 1001, 1000, true, 64, 25, 10));
    assert_eq!(compute_span_cut(1000, 200, 64, 512), 800);
    assert_eq!(compute_span_cut(1000, 32, 64, 512), 1000);
    assert!(reclaim_pct_due(300, 1000, 64, 25));
    assert!(!reclaim_pct_due(200, 1000, 64, 25));

    // Immovable raises cut; live part alone frees >= min_blocks so fast-path keeps only live part.
    let cands = [
        IdleTailPartMeta {
            part_gen: 1,
            hi_block: 700,
            is_immovable: true,
            is_live_part: false,
        },
        IdleTailPartMeta {
            part_gen: 2,
            hi_block: 800,
            is_immovable: false,
            is_live_part: false,
        },
        IdleTailPartMeta {
            part_gen: 3,
            hi_block: 1000,
            is_immovable: false,
            is_live_part: true,
        },
    ];
    let plan = plan_idle_tail_candidates(&cands, 40, 600, 1000, 64).expect("plan");
    assert_eq!(plan.cut, 700);
    assert_eq!(plan.kept_indices, vec![2]);

    // Immovable too close to hw aborts relocation.
    let blocked = [IdleTailPartMeta {
        part_gen: 1,
        hi_block: 960,
        is_immovable: true,
        is_live_part: false,
    }];
    assert!(plan_idle_tail_candidates(&blocked, 0, 600, 1000, 64).is_none());

    assert!(tail_attempt_budget_ok(10, 64, 1000, 800, 64, 150, 200));
    assert!(!tail_attempt_budget_ok(10, 64, 1000, 800, 64, 250, 300));
    assert_eq!(tail_attempt_write_pages(100, 3, 2), 100 + 3 + 5 + 12);

    assert_eq!(
        classify_live_tail_page(SIFT_PT_DERIVED_LINK, 0, 0, 50, &[10, 49], &[]),
        (LiveTailPageAction::TailDir, 0)
    );
    assert_eq!(
        classify_live_tail_page(SIFT_PT_DATA, 77, 0, 50, &[], &[11, 77]),
        (LiveTailPageAction::CheckRecord, 1)
    );
    assert_eq!(
        classify_live_tail_page(SIFT_PT_DATA, 77, 50, 50, &[], &[77]),
        (LiveTailPageAction::None, 0)
    );
    assert_eq!(
        classify_live_tail_page(SIFT_PT_PACKED_PART, 1, 0, 50, &[], &[]),
        (LiveTailPageAction::None, 0)
    );
    assert_eq!(
        classify_live_tail_page(SIFT_PT_FSM_SLABS, 1, 0, 50, &[], &[]),
        (LiveTailPageAction::None, 0)
    );
    assert_eq!(
        classify_live_tail_page(SIFT_PT_DATA, 99, 0, 50, &[], &[11]),
        (LiveTailPageAction::CheckMetaBlock, 0)
    );

    assert!(live_tail_part_owns_hw(
        SIFT_PT_DATA,
        50,
        false,
        false,
        50,
        10,
        &[]
    ));
    assert!(live_tail_part_owns_hw(
        SIFT_PT_PARTHDR,
        50,
        false,
        false,
        10,
        49,
        &[]
    ));
    assert!(live_tail_part_owns_hw(
        SIFT_PT_EXTLIST,
        50,
        false,
        false,
        10,
        10,
        &[49]
    ));
    assert!(!live_tail_part_owns_hw(
        SIFT_PT_DATA,
        50,
        true,
        false,
        50,
        10,
        &[]
    ));

    let pin = precheck_tail_pinned(
        SiftDerivedState::Ready as u8,
        &[10, 20],
        &[100, 100, 200, 0],
        &[15, 15, 25, 999],
        100,
    );
    assert!(!pin.already_pinned);
    assert_eq!(pin.check_indices, vec![0, 2]);
    let pin_hdr = precheck_tail_pinned(SiftDerivedState::Ready as u8, &[10], &[100], &[100], 100);
    assert!(pin_hdr.already_pinned);
}

#[test]
fn refresh_orchestration_and_check_helpers() {
    let gens = [
        10u64,
        20,
        20,
        SIFT_DERIVED_CONTRIB_GEN_BASE + 1,
        SIFT_DERIVED_CONTRIB_GEN_BASE + 5,
    ];
    let s1 = find_source_record_step(&gens, 0, 20, 0);
    assert!(s1.matched);
    assert_eq!(s1.next_pos, 1);
    assert!(s1.saw_missing);
    assert_eq!(s1.new_last_gen, 20);

    let s2 = find_source_record_step(&gens, 2, SIFT_DERIVED_CONTRIB_GEN_BASE + 5, 20);
    assert!(s2.matched);
    assert_eq!(s2.next_pos, 4);
    assert!(!s2.saw_missing); // duplicate last_gen and synthetic gen do not trigger missing

    assert!(should_run_ops_finish(true, false, true, true));
    assert!(!should_run_ops_finish(true, true, true, true));
    assert!(should_run_ops_finish(true, true, true, false));
    assert!(should_certify_lookup(true, false, false));
    assert!(should_certify_lookup(true, true, true));
    assert!(!should_certify_lookup(true, true, false));

    assert!(derived_needs_refresh_step(
        false, false, true, true, true, false, false, false, true, false
    ));
    assert!(!derived_needs_refresh_step(
        false, false, true, true, true, true, false, true, true, false
    ));
    assert!(eval_payload_unchanged(true, 0, 0, 5, 5, 1024, 1024));
    assert!(!eval_payload_unchanged(true, 1, 0, 5, 5, 1024, 1024));
    assert_eq!(effective_refresh_trigger(false, TRIG_NONE), TRIG_MANUAL);
    assert_eq!(effective_refresh_trigger(true, TRIG_NONE), TRIG_BASE_L0);
    assert_eq!(effective_refresh_trigger(true, TRIG_BASE_DV), TRIG_BASE_DV);

    let pre = Reclaim {
        clean: true,
        bloated: false,
        quarantined_bloat: false,
    };
    let post = eval_step_post_refresh(true, true, true, true, true, pre, true);
    assert!(post.carry_tail);
    assert!(!post.check_fresh_tail);
    assert!(!post.pass_gen_floor_needed);

    assert!(should_retry_reclaim_unfiltered(
        true, 5, true, false, 100, 100, true
    ));
    assert!(!should_retry_reclaim_unfiltered(
        true, 0, true, false, 100, 100, true
    ));
    assert!(!should_retry_reclaim_unfiltered(
        true, 5, false, false, 100, 100, true
    ));
    assert!(!should_retry_reclaim_unfiltered(
        true, 5, true, false, 80, 100, true
    ));
    assert!(should_note_step_ok(false, false, false, false, false, 2));
    assert!(!should_note_step_ok(false, false, false, true, true, 2));

    assert!(is_packed_dv_root(50, 0, 0));
    assert!(!is_packed_dv_root(50, 0, SIFT_DERIVED_GRANULE_PAYLOAD));
    assert!(!is_packed_dv_root(50, 1, 0));
    assert_eq!(
        collect_packed_dv_src_gens(&[
            (30, 1, 0, 0),
            (10, 2, 0, 0),
            (30, 3, 0, 0),
            (20, 4, 0, SIFT_DERIVED_GRANULE_PAYLOAD),
        ]),
        vec![10, 30]
    );
    assert!(dv_base_identity_matches(true, 123, 1663, 123, 1663));
    assert!(!dv_base_identity_matches(false, 123, 1663, 123, 1663));
    assert!(missing_base_part_is_corrupt(5, 5));
    assert!(!missing_base_part_is_corrupt(6, 5));

    let e_packed = plan_dv_check_extent(false, true, true, 4, 100, 4, 6, 150, 0);
    assert_eq!(e_packed.ngranules, 10);
    assert_eq!(e_packed.nrows, 250);
    assert_eq!(e_packed.base_ng, 10);

    let e_batch = plan_dv_check_extent(
        (SIFT_DERIVED_BATCH_DV) != 0,
        true,
        true,
        4,
        100,
        4,
        0,
        0,
        12,
    );
    assert_eq!(e_batch.ngranules, 4);
    assert_eq!(e_batch.nrows, 100);
    assert_eq!(e_batch.base_ng, 12);
}
