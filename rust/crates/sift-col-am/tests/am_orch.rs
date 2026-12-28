//! Unit tests for `sift-col-am::am_orch`.

use sift_col_am::am_orch::{
    ChainRootMemoHitArgs, RelAttLeafOutcome, SIFT_COL_ARR_LANES, SIFT_COL_ARR_NOIMAGE,
    SIFT_COL_ARRLEN_ON, att_array_lane_mode, bpchar_pad_spaces, bpchar_trimmed_len,
    chain_root_memo_hit, classify_parent_resolve_err, conn_cand_wants_service_major,
    conn_rk_is_auto_or_off, evaluate_rel_att_leaves, expand_key_order_offsets,
    is_scope_journal_opts, key_cut_is_auto, key_order_is_auto, key_order_is_auto_pending,
    make_sqlstate, paths_is_unresolved, rekey_hash_matches_any, resolve_sql_major,
    sqlstate_for_tag, track_ctid_for_row_key, track_is_xact_end_event,
};

#[test]
fn col_am_options_and_sqlstate_helpers() {
    assert_eq!(
        sqlstate_for_tag(1),
        make_sqlstate(b'2', b'2', b'0', b'2', b'3')
    );
    assert_eq!(
        sqlstate_for_tag(9),
        make_sqlstate(b'4', b'0', b'0', b'0', b'1')
    );
    assert_eq!(
        sqlstate_for_tag(99),
        make_sqlstate(b'X', b'X', b'0', b'0', b'0')
    );

    assert!(paths_is_unresolved(""));
    assert!(paths_is_unresolved("auto"));
    assert!(!paths_is_unresolved("a.* int4"));

    assert!(track_ctid_for_row_key(true, "auto"));
    assert!(!track_ctid_for_row_key(true, "off"));
    assert!(track_ctid_for_row_key(false, "ctid"));
    assert!(!track_ctid_for_row_key(false, "auto"));

    assert!(key_order_is_auto("auto:k1"));
    assert!(key_order_is_auto_pending("auto"));
    assert!(is_scope_journal_opts("ctid", "off"));
    assert!(!is_scope_journal_opts("auto", "off"));
    assert!(key_cut_is_auto(0, 0, None));
    assert!(key_cut_is_auto(16, 0, Some("auto:col")));
    assert!(!key_cut_is_auto(16, 0, Some("col")));

    assert_eq!(
        expand_key_order_offsets(&[100, 110], false),
        (100, 110, 100, 0)
    );
    assert_eq!(expand_key_order_offsets(&[100], false), (100, 100, 0, 100));
    assert_eq!(expand_key_order_offsets(&[100], true), (100, 100, 0, 0));
}

#[test]
fn col_am_rel_pred_conn_and_dispatch_helpers() {
    assert_eq!(att_array_lane_mode(0, 1, false), 0);
    assert_eq!(
        att_array_lane_mode(SIFT_COL_ARRLEN_ON, 2, false),
        SIFT_COL_ARR_NOIMAGE
    );
    assert_eq!(
        att_array_lane_mode(SIFT_COL_ARRLEN_ON, 2, true),
        SIFT_COL_ARR_LANES
    );

    assert_eq!(
        evaluate_rel_att_leaves(true, 0, true, true, 0, 32, false),
        RelAttLeafOutcome::Ok {
            final_k: 0,
            paths_pending: true,
            dropped_present: false
        }
    );
    assert_eq!(
        evaluate_rel_att_leaves(true, 0, false, true, 0, 32, false),
        RelAttLeafOutcome::NeedJsonbPaths
    );
    assert_eq!(
        evaluate_rel_att_leaves(false, 4, false, false, 30, 32, false),
        RelAttLeafOutcome::TooManyCols { total: 34 }
    );
    assert_eq!(
        evaluate_rel_att_leaves(false, 3, false, false, 30, 32, true),
        RelAttLeafOutcome::Ok {
            final_k: 2,
            paths_pending: false,
            dropped_present: true
        }
    );

    assert!(rekey_hash_matches_any([1, 2, 3], 2));
    assert!(!rekey_hash_matches_any([1, 2, 3], 9));

    assert_eq!(bpchar_trimmed_len(b"abc   "), 3);
    assert_eq!(bpchar_trimmed_len(b"   "), 0);
    assert_eq!(bpchar_pad_spaces(14, 3), 7);
    assert_eq!(bpchar_pad_spaces(4, 3), 0);

    assert!(conn_rk_is_auto_or_off("auto"));
    assert!(!conn_rk_is_auto_or_off("id"));
    assert!(conn_cand_wants_service_major(
        true, true, "auto", false, false
    ));
    assert!(!conn_cand_wants_service_major(
        true, true, "off", false, false
    ));
    assert!(conn_cand_wants_service_major(
        true, true, "off", true, false
    ));
    assert_eq!(
        classify_parent_resolve_err(true, true, false, true, true),
        0
    );
    assert_eq!(
        classify_parent_resolve_err(false, true, false, true, true),
        1
    );
    assert_eq!(
        classify_parent_resolve_err(true, true, false, false, true),
        4
    );

    assert_eq!(resolve_sql_major(true, 1, 1, 1, 2), 2);
    assert_eq!(resolve_sql_major(false, 0, 2, 1, 2), 2);
    assert_eq!(resolve_sql_major(false, 0, 0, 1, 2), 1);

    assert!(chain_root_memo_hit(ChainRootMemoHitArgs {
        roots_read: true,
        memo_rel: 10,
        rel: 10,
        memo_relnum: 20,
        relnum: 20,
        memo_blk: 3,
        blk: 3,
        memo_cid: 1,
        cid: 1
    }));
    assert!(!chain_root_memo_hit(ChainRootMemoHitArgs {
        roots_read: false,
        memo_rel: 10,
        rel: 10,
        memo_relnum: 20,
        relnum: 20,
        memo_blk: 3,
        blk: 3,
        memo_cid: 1,
        cid: 1
    }));
    assert!(track_is_xact_end_event(0));
    assert!(!track_is_xact_end_event(3));
}
