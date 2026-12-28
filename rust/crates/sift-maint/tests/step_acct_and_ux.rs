//! Unit tests for `sift_maint::{step_acct, format_ux, explain, tomb_alg}`.

use sift_abi::pg::FROZEN_XID;
use sift_maint::explain::{
    EXPLAIN_XI_KEEP, EXPLAIN_XI_SUB, FormatExplainRefusalArgs, format_explain_item,
    format_explain_refusal,
};
use sift_maint::format_ux::{
    UxOpView, format_build_line, format_check_line, format_maintain_line, format_upgrade_line,
    format_vacuum_line, should_emit_build, took_long, write_bytes, write_count, write_duration,
    write_ratio, write_size_summary,
};
use sift_maint::step_acct::{
    EvalRequestWorkerArgs, SEG_IMMUTABLE, SEG_SCOPE_FLAG, STEP_RES_BUSY, STEP_RES_FAILED,
    SegEntryMeta, StayLoopPolicy, StepAccountant, classify_unconnected, eval_request_worker,
    f1_in_kind_backoff, f1_retry_at_us, maint_blocker_slug, page_write_cost, switch_segments,
};
use sift_maint::step_policy::pg_sqlstate;
use sift_maint::tomb_alg::{
    TOMB_LOCK_KIND, TombRec, drop_spent_locks, find_tomb_run, merge_tombs_in_place, tomb_gallop,
    tomb_radix_sort, tomb_range_span, tomb_run_in_range,
};
use sift_maint::types::{SkipReason, StepOutcome, UnconnectedReason};

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct FakeSeg {
    generation: u64,
    kind: u8,
    flags: u16,
    ndocs: u64,
    sum_dl: u64,
}

impl SegEntryMeta for FakeSeg {
    fn seg_gen(&self) -> u64 {
        self.generation
    }
    fn seg_kind(&self) -> u8 {
        self.kind
    }
    fn seg_flags(&self) -> u16 {
        self.flags
    }
    fn seg_ndocs(&self) -> u64 {
        self.ndocs
    }
    fn seg_sum_dl(&self) -> u64 {
        self.sum_dl
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct FakeTomb {
    key: u64,
    xid: u32,
    kind: u16,
    seq: u32,
}

impl TombRec for FakeTomb {
    fn tomb_key(&self) -> u64 {
        self.key
    }
    fn tomb_seq(&self) -> u32 {
        self.seq
    }
    fn tomb_xid(&self) -> u32 {
        self.xid
    }
    fn tomb_kind(&self) -> u16 {
        self.kind
    }
}

#[test]
fn format_ux_and_explain_formatting() {
    let mut s = String::new();
    write_duration(&mut s, 500);
    assert_eq!(s, "1 ms");
    s.clear();
    write_duration(&mut s, 125_500_000);
    assert_eq!(s, "2m 5.5s");
    s.clear();
    write_bytes(&mut s, 2 * 1024 * 1024);
    assert_eq!(s, "2.0 MB");
    s.clear();
    write_count(&mut s, 1_234_567);
    assert_eq!(s, "1,234,567");
    s.clear();
    assert!(write_ratio(&mut s, 256 * 1024, 64 * 1024));
    assert_eq!(s, "4.0x vs heap");
    s.clear();
    write_size_summary(&mut s, 64 * 1024, 1024, 256 * 1024);
    assert_eq!(s, "64.0 KB, 64.0 B/row, 4.0x vs heap");

    assert!(took_long(1_000_000, false));
    assert!(!took_long(1_000_000, true));
    assert!(should_emit_build(100, 10_000, false, false, true));

    let op = UxOpView {
        am: "sift_col",
        name: "idx",
        noun: "rows",
        extra: Some("zstd"),
        format_before: None,
        format_after: "2.0",
        elapsed_us: 2_500_000,
        rows: 1000,
        dead_rows: 250,
        parts_before: 4,
        parts_after: 1,
        granules: 12,
        bytes_before: 1024 * 1024,
        bytes: 512 * 1024,
        heap_bytes: 2 * 1024 * 1024,
        pages_before: 128,
        pages_after: 64,
        shrink_deferred: None,
        free_blocks: 0,
    };
    assert!(format_build_line(&op, false).contains("built 1,000 rows in 2.50 s"));
    assert!(format_vacuum_line(&op, false).contains("reclaimed 512.0 KB, 128->64 pages"));
    assert!(format_maintain_line(&op, false).contains("compacted 4->1 parts (12 granules)"));
    assert!(format_upgrade_line(&op, false).contains("2.0x smaller"));
    assert!(format_check_line(&op, true).contains("1,000 rows verified)"));

    let mut open = false;
    assert_eq!(
        format_explain_item(
            false,
            &mut open,
            "10",
            Some("MB"),
            Some("read"),
            EXPLAIN_XI_KEEP
        ),
        "10 MB read"
    );
    assert_eq!(
        format_explain_item(true, &mut open, "5", None, Some("hits"), EXPLAIN_XI_SUB),
        " (5 hits"
    );
    assert!(open);
    let refusal = format_explain_refusal(FormatExplainRefusalArgs {
        has_oid: true,
        cand: "idx",
        candidate_name: Some("t_idx"),
        candidate_am: Some("sift_col"),
        cube_ordinal: 2,
        coverage: 0.75,
        linked_ratio: 0.5,
        scan_cost: 12.34,
        slug: "unsupported",
        reason: "no cube",
    });
    assert!(refusal.contains(
        "idx t_idx (am=sift_col, cube=2, coverage=75.0%, linked=50.0%, cost=12.34) [unsupported]"
    ));
}

#[test]
fn tomb_alg_radix_sort_merge_and_search() {
    let mut small = [
        FakeTomb {
            key: 50,
            xid: 10,
            kind: TOMB_LOCK_KIND,
            seq: 1,
        },
        FakeTomb {
            key: 50,
            xid: 10,
            kind: 1,
            seq: 2,
        },
        FakeTomb {
            key: 10,
            xid: FROZEN_XID,
            kind: 1,
            seq: 3,
        },
    ];
    tomb_radix_sort(&mut small);
    assert_eq!(small[0].key, 10);
    assert_eq!(small[1].seq, 1);
    assert_eq!(small[2].seq, 2);

    let kept = drop_spent_locks(&mut small);
    assert_eq!(kept, 2);
    assert_eq!(small[1].kind, 1);

    // Exercise radix sort path (>= 256 elements).
    let mut big: Vec<FakeTomb> = (0..400u64)
        .rev()
        .map(|i| FakeTomb {
            key: (i / 2) * 1000,
            xid: 42,
            kind: 1,
            seq: (400 - i) as u32,
        })
        .collect();
    tomb_radix_sort(&mut big);
    for w in big.windows(2) {
        assert!(w[0].key < w[1].key || (w[0].key == w[1].key && w[0].seq <= w[1].seq));
    }

    let mut dst = vec![FakeTomb::default(); 5];
    dst[0] = FakeTomb {
        key: 10,
        xid: FROZEN_XID,
        kind: 1,
        seq: 1,
    };
    dst[1] = FakeTomb {
        key: 30,
        xid: 5,
        kind: 1,
        seq: 1,
    };
    dst[2] = FakeTomb {
        key: 30,
        xid: 5,
        kind: 1,
        seq: 3,
    };
    let b = [
        FakeTomb {
            key: 20,
            xid: 6,
            kind: 1,
            seq: 1,
        },
        FakeTomb {
            key: 30,
            xid: 5,
            kind: 1,
            seq: 2,
        },
    ];
    merge_tombs_in_place(&mut dst, 3, &b);
    assert_eq!(
        dst.iter().map(|e| (e.key, e.seq)).collect::<Vec<_>>(),
        vec![(10, 1), (20, 1), (30, 1), (30, 2), (30, 3)]
    );

    assert_eq!(find_tomb_run(&dst, 30), (2, 3));
    assert!(!tomb_run_in_range(&dst, 10, 15));
    assert!(tomb_run_in_range(&dst, 10, 25));
    assert_eq!(tomb_gallop(&dst, 0, 30), 2);
    assert_eq!(tomb_range_span(&dst, 20, 30), (1, 4));
}
