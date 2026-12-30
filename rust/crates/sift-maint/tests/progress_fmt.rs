#![forbid(unsafe_code)]

use sift_maint::progress_fmt::{
    ProgressNoticeView, apply_cache_delta, clamp_scan_budget, format_progress_notice,
    format_reason_mask, merge_counter, pages_to_bytes, pick_oldest_victim,
};

#[test]
fn format_reason_mask_rebuild_and_defer() {
    assert_eq!(format_reason_mask(0, false), ("none".to_owned(), 0));
    assert_eq!(format_reason_mask(0, true), ("none".to_owned(), 0));
    assert_eq!(
        format_reason_mask(0b0000_0101, false),
        ("new_part+unsettled_dv".to_owned(), 2)
    );
    assert_eq!(
        format_reason_mask(0b1111, true),
        ("budget+lock_waiter+cursor+unsettled_carry".to_owned(), 4)
    );
}

#[test]
fn merge_counter_and_pages_to_bytes_handle_overflow() {
    let mut loss = 0;
    let mut v = 10;
    merge_counter(&mut loss, &mut v, 5, 4);
    assert_eq!((loss, v), (0, 15));

    merge_counter(&mut loss, &mut v, u64::MAX, 4);
    assert_eq!((loss, v), (4, 15));

    assert_eq!(pages_to_bytes(0), Some(0));
    assert_eq!(pages_to_bytes(2), Some(16384));
    assert_eq!(pages_to_bytes(u64::MAX), None);
}

#[test]
fn format_progress_notice_starting_and_completed_phases() {
    let start = ProgressNoticeView {
        name: "idx_events",
        job: "build",
        phase_seq: 0,
        next: Some("scan"),
        ..Default::default()
    };
    assert_eq!(
        format_progress_notice(&start),
        "sift: idx_events build: starting scan"
    );

    let scan_done = ProgressNoticeView {
        name: "idx_events",
        job: "build",
        phase_seq: 1,
        label: "scan",
        next: Some("publish"),
        done: 1200,
        copied: 50,
        carried: 10,
        spills: 2,
        temp_blks_written: 4,
        bytes: 65536,
        elapsed_us: 2_500_000,
        ..Default::default()
    };
    assert_eq!(
        format_progress_notice(&scan_done),
        "sift: idx_events build: scan done (1,200 rows, 50 copied, 10 carried, 2 spills, 32.0 KB temp, 64.0 KB written, 2.50 s); starting publish"
    );

    let finish = ProgressNoticeView {
        name: "idx_events",
        job: "compact",
        phase_seq: 2,
        label: "publish",
        inputs_recorded: true,
        inputs_published: 3,
        inputs_remaining: 1,
        bytes: 1024,
        prior_bytes: 2048,
        step_more: true,
        elapsed_us: 500_000,
        total_us: 3_000_000,
        ..Default::default()
    };
    assert_eq!(
        format_progress_notice(&finish),
        "sift: idx_events compact: publish done (3/4 inputs, 1 remaining, 1.0 KB written, 500 ms); more (3.0 KB written, 3.00 s total)"
    );
}

#[test]
fn cache_delta_scan_clamp_and_victim_selection() {
    let mut tracked = 100;
    let mut unseen = 50;
    apply_cache_delta(&mut tracked, &mut unseen, 100, 130);
    assert_eq!((tracked, unseen), (130, 20));
    apply_cache_delta(&mut tracked, &mut unseen, 130, 90);
    assert_eq!((tracked, unseen), (90, 20));

    assert_eq!(clamp_scan_budget(1000, 200, 0, 2, 1), 1000);
    assert_eq!(clamp_scan_budget(1000, 200, 1, 2, 1), 500);
    assert_eq!(clamp_scan_budget(300, 200, 1, 2, 1), 200);
    assert_eq!(clamp_scan_budget(1000, 200, 2, 2, 1), 200);
    assert_eq!(clamp_scan_budget(100, 200, 2, 2, 1), 100);

    assert_eq!(pick_oldest_victim(&[50, 20, 30], 25), Some(1));
    assert_eq!(pick_oldest_victim(&[50, 20, 30], 20), None);
    assert_eq!(pick_oldest_victim(&[], 100), None);
}
