//! Unit tests for `sift-maint::tomb_ops` and `sift-maint::orch`.

use sift_maint::tomb::PjdirError;
use sift_maint::tomb::SIFT_PJ_SUM_UNTAGGED;
use sift_maint::tomb::SIFT_PJ_SUM_WIDE_XID;
use sift_maint::tomb::SIFT_PJDIR_MAGIC;
use sift_maint::tomb::SIFT_PJDIR_V2_INIT;
use sift_maint::tomb::SIFT_PJDIR_V2_MAGIC;
use sift_maint::tomb::SIFT_PJDIR_V2_VERSION;
use sift_maint::tomb::SIFT_PJDIR_VERSION;
use sift_maint::tomb::SIFT_TOMB_DVEC;
use sift_maint::tomb::SIFT_TOMB_HOT;
use sift_maint::tomb::SIFT_TOMB_KEYADD;
use sift_maint::tomb::SIFT_TOMB_KEYCHG;
use sift_maint::tomb::SIFT_TOMB_UPDATE;
use sift_maint::tomb::SIFT_WBUFPAGE_PJDIR;
use sift_maint::tomb::TombExtra;
use sift_maint::tomb::build_journal_summary;
use sift_maint::tomb::compute_sync_budget;
use sift_maint::tomb::grow_cap;
use sift_maint::tomb::plan_tomb_merge;
use sift_maint::tomb::scan_tomb_batch;
use sift_maint::tomb::should_skip_journal_page;
use sift_maint::tomb::tomb_chan_same;
use sift_maint::tomb::tomb_followed_dup;
use sift_maint::tomb::validate_pjdir_header;
use sift_maint::tomb_alg::TombRec;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct FakeTomb {
    key: u64,
    xid: u32,
    cid: u32,
    succ: u64,
    kind: u16,
    flags: u16,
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

impl TombExtra for FakeTomb {
    fn tomb_cid(&self) -> u32 {
        self.cid
    }
    fn tomb_succ(&self) -> u64 {
        self.succ
    }
    fn tomb_flags(&self) -> u16 {
        self.flags
    }
}

#[test]
fn tomb_sync_budget_and_merge_plan() {
    let b = compute_sync_budget(64 * 1024 * 1024, 4096, 65536, 0, false, true);
    assert_eq!(b.batch_budget, 2 * 1024 * 1024);
    assert_eq!(b.working, 32768);
    assert_eq!(b.limit, 1024 * 1024);
    assert_eq!(b.chunk, 8192);

    let m = compute_sync_budget(64 * 1024 * 1024, 4096, 65536, 0, true, true);
    assert_eq!(m.batch_budget, 32 * 1024 * 1024);
    assert_eq!(m.limit, m.working);

    let p1 = plan_tomb_merge(0, 0, 600, true, 1000);
    assert!(p1.into_main);
    assert!(!p1.flatten_after);
    assert!(!p1.spill_after);

    let p2 = plan_tomb_merge(100, 500, 100, true, 650);
    assert!(!p2.into_main);
    assert!(p2.flatten_after);
    assert!(p2.spill_after);

    assert_eq!(grow_cap(10, 25, 64), 64);
    assert_eq!(grow_cap(100, 150, 64), 200);
}

#[test]
fn tomb_batch_scan_and_followed_dup() {
    let batch = [
        FakeTomb {
            key: (5u64 << 16) | 1,
            xid: 20,
            kind: SIFT_TOMB_DVEC,
            ..Default::default()
        },
        FakeTomb {
            key: (5u64 << 16) | 2,
            xid: 10,
            kind: SIFT_TOMB_DVEC,
            ..Default::default()
        },
        FakeTomb {
            key: (5u64 << 16) | 3,
            xid: 15,
            succ: (5u64 << 16) | 4,
            kind: SIFT_TOMB_UPDATE,
            flags: SIFT_TOMB_HOT,
            ..Default::default()
        },
    ];
    let mut links = Vec::new();
    let (dvecs, oldest) = scan_tomb_batch(&batch, 0, |succ, pred| links.push((succ, pred)));
    assert_eq!(dvecs, 2);
    assert_eq!(oldest, 10);
    assert_eq!(links, vec![((5u64 << 16) | 4, (5u64 << 16) | 3)]);
    assert!(tomb_followed_dup(&batch, &batch[2]));
    assert!(!tomb_followed_dup(
        &batch,
        &FakeTomb {
            xid: 99,
            ..batch[2]
        }
    ));
}

#[test]
fn journal_summary_pruning_and_pjdir_validation() {
    let entries = [
        FakeTomb {
            xid: 100,
            kind: SIFT_TOMB_KEYCHG,
            flags: 5u16 << 2,
            ..Default::default()
        },
        FakeTomb {
            xid: 120,
            kind: SIFT_TOMB_KEYADD,
            flags: 12u16 << 2,
            ..Default::default()
        },
    ];
    let sum = build_journal_summary(42, 43, &entries);
    assert_eq!(sum.jcount, 2);
    assert_eq!(sum.min_xid, 100);
    assert_eq!(sum.max_xid, 120);
    assert_eq!(sum.flags & (SIFT_PJ_SUM_UNTAGGED | SIFT_PJ_SUM_WIDE_XID), 0);

    // Pruned by xmin > max_xid
    assert!(should_skip_journal_page(150, false, None, &sum));
    // Not pruned when xmin <= max_xid and tag matches
    let tag_hit = [1u64 << 5, 0, 0, 0];
    assert!(!should_skip_journal_page(110, true, Some(&tag_hit), &sum));
    // Pruned when tags do not overlap
    let tag_miss = [1u64 << 9, 0, 0, 0];
    assert!(should_skip_journal_page(110, true, Some(&tag_miss), &sum));

    assert!(tomb_chan_same(1, 50, [2, 3], 1, 50, [2, 3]));
    assert!(tomb_chan_same(1, 50, [2, 3], 1, 2, [2, 3]));
    assert!(!tomb_chan_same(1, 50, [2, 3], 1, 51, [2, 3]));

    assert_eq!(
        validate_pjdir_header(
            SIFT_PJDIR_V2_INIT + 56 * 2,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_V2_MAGIC,
            SIFT_PJDIR_V2_VERSION,
            2,
            true
        ),
        Ok(true)
    );
    assert_eq!(
        validate_pjdir_header(
            SIFT_PJDIR_V2_INIT + 56,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_V2_MAGIC,
            SIFT_PJDIR_V2_VERSION,
            1,
            false
        ),
        Err(PjdirError::BadChecksum)
    );
    assert_eq!(
        validate_pjdir_header(
            16,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_MAGIC,
            SIFT_PJDIR_VERSION,
            0,
            true
        ),
        Ok(false)
    );
    assert_eq!(
        validate_pjdir_header(
            8,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_MAGIC,
            SIFT_PJDIR_VERSION,
            0,
            true
        ),
        Err(PjdirError::Damaged)
    );
}
