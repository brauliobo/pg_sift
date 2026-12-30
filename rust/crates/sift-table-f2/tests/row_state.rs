use sift_table_f2::row::state::{
    PG_TM_BEING_MODIFIED, PG_TM_DELETED, PG_TM_INVISIBLE, PG_TM_OK, PG_TM_SELF_MODIFIED,
    PG_TM_UPDATED, SIFT_MOVED_PARTITIONS_TID, SiftRowStateC, SiftRsRowStateJudgeArgs,
    SiftRsRowSysattrFinalizeArgs, sift_rs_row_state_judge, sift_rs_row_succ_followable,
    sift_rs_row_sysattr_finalize, sift_rs_row_version_apply,
};

#[test]
fn judge_covers_all_visibility_outcomes() {
    let base = SiftRowStateC {
        found: true,
        xmin: 100,
        cmin: 2,
        xmax: 0,
        cmax: 0,
        has_succ: false,
        succ: 0,
        part_id: 1,
    };

    let (mut xmax, mut cmax, mut ctid) = (0, 0, 0);

    // Missing row -> deleted
    let missing = SiftRowStateC {
        found: false,
        ..base
    };
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &missing,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: true,
            xmax_is_cur: false,
            xmax_in_prog: false,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_DELETED
    );

    // Uncommitted xmin -> invisible
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &base,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: false,
            xmax_is_cur: false,
            xmax_in_prog: false,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_INVISIBLE
    );

    // Committed xmin, no xmax -> ok
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &base,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: true,
            xmax_is_cur: false,
            xmax_in_prog: false,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_OK
    );

    // Self-modified when xmax_is_cur and cmax >= cid
    let self_mod = SiftRowStateC {
        xmax: 200,
        cmax: 5,
        ..base
    };
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &self_mod,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: true,
            xmax_is_cur: true,
            xmax_in_prog: false,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_SELF_MODIFIED
    );
    assert_eq!((xmax, cmax), (200, 5));

    // In-progress xmax -> being modified
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &self_mod,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: true,
            xmax_is_cur: false,
            xmax_in_prog: true,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_BEING_MODIFIED
    );

    // Committed xmax with successor -> updated with succ tid
    let updated = SiftRowStateC {
        has_succ: true,
        succ: 999,
        ..self_mod
    };
    assert_eq!(
        sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
            rs: &updated,
            cid: 5,
            tid: 77,
            xmin_is_cur: false,
            xmin_in_prog: false,
            xmin_committed: true,
            xmax_is_cur: false,
            xmax_in_prog: false,
            out_xmax: &mut xmax,
            out_cmax: &mut cmax,
            out_ctid: &mut ctid,
        }),
        PG_TM_UPDATED
    );
    assert_eq!(ctid, 999);
}

#[test]
fn sysattr_finalize_version_apply_and_succ_followable() {
    let mut s = SiftRowStateC::default();
    sift_rs_row_version_apply(&mut s, false, 10, 1);
    assert_eq!((s.xmin, s.cmin), (0, 0));
    sift_rs_row_version_apply(&mut s, true, 10, 1);
    assert_eq!((s.xmin, s.cmin), (10, 1));

    sift_rs_row_sysattr_finalize(SiftRsRowSysattrFinalizeArgs {
        s: &mut s,
        held_locker: 55,
        seen_found: true,
        seen_xid: 10,
        seen_cid: 1,
        newest_found: true,
        newest_xid: 11,
        newest_cid: 2,
    });
    assert_eq!((s.xmax, s.cmax), (11, 2));

    let mut s2 = SiftRowStateC::default();
    sift_rs_row_sysattr_finalize(SiftRsRowSysattrFinalizeArgs {
        s: &mut s2,
        held_locker: 55,
        seen_found: false,
        seen_xid: 0,
        seen_cid: 0,
        newest_found: false,
        newest_xid: 0,
        newest_cid: 0,
    });
    assert_eq!(s2.xmax, 55);

    assert!(sift_rs_row_succ_followable(true, 123));
    assert!(!sift_rs_row_succ_followable(false, 123));
    assert!(!sift_rs_row_succ_followable(
        true,
        SIFT_MOVED_PARTITIONS_TID
    ));
}
