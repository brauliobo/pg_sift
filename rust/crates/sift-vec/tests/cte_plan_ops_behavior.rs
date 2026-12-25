//! Behavior and edge-case tests for `sift_vec::cte_plan_ops` (safe Rust CTE
//! read/left/series engines, lateral inline/mapping/placement logic, and
//! top-level aggregate plan costing/validation).

use core::cell::RefCell;
use std::collections::HashMap;

use sift_vec::cte_plan_ops::lateral::{
    dim_target_member_eval, inner_member_find, is_fromless_row, is_function_rows, is_joined_rows,
    is_one_row_shape, is_plain_rows, is_raising_lookup_shape, mapping_subquery_shape_ok,
    only_dim_and_laterals_eval, place_dim_unnest_check, raising_inline_pre_ok, table_rows_eval,
};
use sift_vec::cte_plan_ops::left_engine::{
    run_from_contains_rti, run_grouped_barrier, run_lat_join_after_uncond, run_quals_ec_safe,
};
use sift_vec::cte_plan_ops::left_spine::{
    EC_ALLOW_EXPR_EQ, EC_ALLOW_IS_NULL, EC_ALLOW_NON_HASH_OP, EC_CONJ_STRIDE, EC_KIND_CONST,
    EC_KIND_NULLTEST, EC_KIND_OPEXPR, EC_LEVEL0_ONLY, ECF_CONST_NULL, ECF_CONST_TRUE,
    ECF_HAS_LEVEL0, ECF_LHS_HAS_VAR, ECF_LHS_IS_VAR, ECF_LHS_PRESENT, ECF_NT_IS_NULL,
    ECF_OP_BUILTIN, ECF_OP_HASHJOINABLE, ECF_OP_NARGS_2, GBAR_FAIL, GBAR_OK, GBAR_PASSTHROUGH,
    GBAR_SETOP, LSPINE_DISTINCT, LSPINE_FAIL, LSPINE_NONEMPTY, SPINE_ACT_CONTINUE,
    SPINE_ACT_SERIES, SPINE_ACT_STOP_FAIL, SPINE_ACT_TARGET_SERIES, SPINE_PROOF_DISTINCT,
    SPINE_PROOF_NONEMPTY, conjunct_tautology_ok, const_pair_matches, ec_conjunct_step,
    from_contains_rti, grouped_barrier_eval, lat_inner_subquery_ok, lat_join_after_uncond_ok,
    lat_outer_query_ok, left_spine_eval_quals, quals_ec_safe_eval, spine_hop_query_step,
    spine_remap_tracked_vars, values_multi_nonempty_ok,
};
use sift_vec::cte_plan_ops::pg_host::{
    EX_ANDS_IMPLICIT, EX_CONTAIN_LVL0, EX_EQUAL, EX_MAY_RAISE, PG_EXPR, PG_FIELDS, PG_LIST,
    PG_QUERY, PG_TAG, PgAstHost, TAG_CONST, TAG_FROM, TAG_JOIN, TAG_NULLTEST, TAG_OP, TAG_REF,
    TAG_VAR,
};
use sift_vec::cte_plan_ops::plan_core::{
    affine_key_prepare, compile_grouping_eval, compile_keys_finish, compile_sets_eval,
    distinct_counts_rows_eval, in_all_group_sets, join_path_finalize_costs, join_path_group_counts,
    key_index_of, native_agg_post_check, scale_preagg_extra_total, should_fuse_plan_paths,
    var_is_map_key_eval, xdim_key_is_map_key,
};
use sift_vec::cte_plan_ops::read_walk::{
    BEGIN_ABORTED, BEGIN_CACHED, BEGIN_RUN, CteReadSession, OWN_BRANCH_BARRIER,
    OWN_BRANCH_ONLY_HOIST, OWN_BRANCH_POSTAGG_MAT, OWN_BRANCH_QUIET_OWN, OWN_BRANCH_UNEXCUSED,
    READER_QUIET, READER_RAISES, READER_RAISES_EXCUSED, RT_LOCAL_UNCOND_W, RT_UNCOND, RT_UNCOND_W,
    RT_WHOLE,
};
use sift_vec::cte_plan_ops::read_walk_from::{
    compute_q_flags, lateral_rarg_subquery_step, post_srf_reader_shape_ok, propagate_from_props,
};
use sift_vec::cte_plan_ops::series::{
    eval_series_cmp_multi, eval_series_int, eval_series_numeric_p1, eval_series_ts_p1,
    series_distinct_vals_ok, series_multi_finish, simple_values_query_ok, values_inspect_finish,
};
use sift_vec::cte_plan_ops::{
    FN_HAS_QUALS, FN_IS_FN_ROWS, FN_IS_LAT_FN, FN_IS_REL, FN_LAT_NONEMPTY, FN_LEFT_SPINE_OK,
    FN_NO_ALIAS_USING, FN_TRUE_QUALS, FROM_KIND_FROM, FROM_KIND_JOIN, FROM_KIND_REF,
    JOIN_KIND_FULL, JOIN_KIND_INNER, JOIN_KIND_LEFT, JOIN_KIND_RIGHT, QF_FROM_EMPTY, QF_FROM_ONE,
    QF_FROM_ONE_FN, QF_FROM_ONE_JOIN, QF_FROM_ONE_REF, QF_GSETS, QF_HAS_AGGS, QF_HAS_JT,
    QF_JT_QUALS, QF_LIMIT, QF_LIMIT_OPT_COUNT, QF_RTABLE_EMPTY, QF_RTABLE_ONE, QF_RTABLE_THREE,
    QF_SELECT, QF_SETOP, QF_TARGET_SRFS,
};

fn node4(kind: u32, jk: u32, flags: u32, rti: u32, ca: u32, cb: u32) -> [u32; 4] {
    [kind | (jk << 4) | (flags << 8), rti, ca, cb]
}

#[test]
fn left_spine_hops_barriers_and_ec_quals() {
    assert!(values_multi_nonempty_ok(true, 2, false, &[1, 1]));
    assert!(!values_multi_nonempty_ok(true, 2, false, &[1, 0]));
    assert!(!values_multi_nonempty_ok(true, 1, false, &[1]));

    let base_q = QF_SELECT | QF_HAS_JT | QF_FROM_ONE | QF_FROM_ONE_REF;
    assert_eq!(
        spine_hop_query_step(base_q, SPINE_PROOF_NONEMPTY),
        SPINE_ACT_CONTINUE
    );
    assert_eq!(
        spine_hop_query_step(base_q | QF_TARGET_SRFS, SPINE_PROOF_NONEMPTY),
        SPINE_ACT_TARGET_SERIES
    );
    assert_eq!(
        spine_hop_query_step(base_q | QF_FROM_ONE_FN, SPINE_PROOF_NONEMPTY),
        SPINE_ACT_SERIES
    );
    assert_eq!(
        spine_hop_query_step(base_q | QF_HAS_AGGS, SPINE_PROOF_DISTINCT),
        SPINE_ACT_STOP_FAIL
    );

    let remapped =
        spine_remap_tracked_vars(true, 1, &[1, 1], &[0, 1, 3], &[0, 1, 2, 0, 1, 1, 0, 1, 2]);
    assert_eq!(remapped, Some(vec![1, 2]));
    assert_eq!(
        spine_remap_tracked_vars(true, 1, &[1], &[0, 1], &[1, 1, 2]),
        None
    );

    assert_eq!(
        grouped_barrier_eval(0, QF_SELECT | QF_HAS_AGGS, 0, &[]),
        GBAR_OK
    );
    assert_eq!(
        grouped_barrier_eval(0, QF_SELECT | QF_SETOP, 0, &[]),
        GBAR_SETOP
    );
    assert_eq!(
        grouped_barrier_eval(0, QF_SELECT | QF_SETOP | QF_GSETS, 0, &[]),
        GBAR_FAIL
    );
    assert_eq!(
        grouped_barrier_eval(0, base_q, 1, &[1, 0, 1, 1, 1, 0, 1, 2]),
        GBAR_PASSTHROUGH
    );
    assert_eq!(
        grouped_barrier_eval(0, base_q, 1, &[1, 0, 1, 1, 1, 0, 1, 1]),
        GBAR_FAIL
    );
    assert_eq!(
        grouped_barrier_eval(17, QF_SELECT | QF_HAS_AGGS, 0, &[]),
        GBAR_FAIL
    );

    assert!(const_pair_matches(true, true, 23, true, 23, false));
    assert!(!const_pair_matches(false, true, 23, true, 23, false));
    assert!(conjunct_tautology_ok(
        false, true, true, true, true, false, 23, false, 23, true
    ));

    let (act, tr) = left_spine_eval_quals(1, &[2, 3], &[0, 2, 2], &[0, 1, 4, 0, 2, 1]);
    assert_eq!((act, tr), (LSPINE_DISTINCT, vec![4]));
    assert_eq!(
        left_spine_eval_quals(1, &[3], &[0, 0], &[]),
        (LSPINE_NONEMPTY, vec![])
    );
    assert_eq!(
        left_spine_eval_quals(1, &[0], &[0, 0], &[]),
        (LSPINE_FAIL, vec![])
    );

    assert_eq!(
        ec_conjunct_step(
            EC_ALLOW_IS_NULL,
            EC_KIND_NULLTEST,
            ECF_NT_IS_NULL | ECF_LHS_IS_VAR,
            0,
            1,
            false
        ),
        (true, true)
    );
    assert_eq!(
        ec_conjunct_step(
            EC_ALLOW_IS_NULL,
            EC_KIND_NULLTEST,
            ECF_NT_IS_NULL | ECF_LHS_IS_VAR,
            0,
            1,
            true
        ),
        (false, false)
    );
    let c0 = [
        (EC_KIND_CONST as u32) | (ECF_CONST_TRUE << 8),
        0,
        0,
        0,
        (EC_KIND_OPEXPR as u32)
            | ((ECF_HAS_LEVEL0
                | ECF_OP_NARGS_2
                | ECF_OP_BUILTIN
                | ECF_OP_HASHJOINABLE
                | ECF_LHS_PRESENT
                | ECF_LHS_IS_VAR)
                << 8),
        0,
        3,
        10,
        (EC_KIND_OPEXPR as u32)
            | ((ECF_HAS_LEVEL0
                | ECF_OP_NARGS_2
                | ECF_OP_BUILTIN
                | ECF_LHS_PRESENT
                | ECF_LHS_HAS_VAR)
                << 8),
        0,
        0,
        11,
    ];
    let _ = EC_CONJ_STRIDE;
    let (ok, app) = quals_ec_safe_eval(
        EC_LEVEL0_ONLY | EC_ALLOW_EXPR_EQ | EC_ALLOW_NON_HASH_OP,
        0,
        &c0,
    );
    assert!(ok);
    assert_eq!(app, vec![1, 2]);
    let (ok_null, _) = quals_ec_safe_eval(
        0,
        0,
        &[(EC_KIND_CONST as u32) | (ECF_CONST_NULL << 8), 0, 0, 0],
    );
    assert!(!ok_null);

    assert!(lat_outer_query_ok(QF_SELECT | QF_HAS_JT, true, 2, 3));
    assert!(lat_inner_subquery_ok(QF_SELECT | QF_HAS_JT | QF_FROM_ONE));
}

#[test]
fn from_tree_propagation_and_lateral_walks() {
    let mut nodes = Vec::new();
    nodes.extend_from_slice(&node4(FROM_KIND_REF, 0, FN_IS_REL, 1, 0, 0)); // 0: rel 1
    nodes.extend_from_slice(&node4(
        FROM_KIND_REF,
        0,
        FN_IS_FN_ROWS | FN_IS_LAT_FN,
        2,
        0,
        0,
    )); // 1: lat fn 2
    nodes.extend_from_slice(&node4(
        FROM_KIND_JOIN,
        JOIN_KIND_LEFT,
        FN_TRUE_QUALS | FN_NO_ALIAS_USING | FN_LEFT_SPINE_OK,
        5,
        0,
        1,
    )); // 2: 1 LEFT JOIN 2
    nodes.extend_from_slice(&node4(FROM_KIND_FROM, 0, 0, 0, 0, 1)); // 3: FromExpr([2])
    let children = [2u32];

    assert!(from_contains_rti(&nodes, &children, 3, 2));
    assert!(!from_contains_rti(&nodes, &children, 3, 9));
    assert!(lat_join_after_uncond_ok(&nodes, &children, 3, 2, false));

    let mut rtf = [0u8; 6];
    propagate_from_props(&nodes, &children, 3, RT_WHOLE | RT_UNCOND, &mut rtf);
    assert_eq!(rtf[1], RT_WHOLE | RT_UNCOND);
    assert_eq!(rtf[2], RT_WHOLE | RT_UNCOND);

    // Inner/Right/Full propagation
    let mut jnodes = Vec::new();
    jnodes.extend_from_slice(&node4(FROM_KIND_REF, 0, FN_IS_REL, 1, 0, 0));
    jnodes.extend_from_slice(&node4(FROM_KIND_REF, 0, FN_IS_REL, 2, 0, 0));
    jnodes.extend_from_slice(&node4(
        FROM_KIND_JOIN,
        JOIN_KIND_INNER,
        FN_TRUE_QUALS | FN_LAT_NONEMPTY | FN_NO_ALIAS_USING,
        0,
        0,
        1,
    ));
    let mut rtf2 = [0u8; 4];
    propagate_from_props(
        &jnodes,
        &[],
        2,
        RT_WHOLE | RT_UNCOND | RT_UNCOND_W | RT_LOCAL_UNCOND_W,
        &mut rtf2,
    );
    assert_eq!(rtf2[1], RT_UNCOND_W | RT_LOCAL_UNCOND_W);
    assert_eq!(rtf2[2], 0);
    assert_eq!(inner_member_find(&jnodes, 2, 2), 1);

    let mut fnodes = Vec::new();
    fnodes.extend_from_slice(&node4(FROM_KIND_REF, 0, FN_IS_REL, 1, 0, 0));
    fnodes.extend_from_slice(&node4(FROM_KIND_REF, 0, FN_IS_REL, 2, 0, 0));
    fnodes.extend_from_slice(&node4(
        FROM_KIND_JOIN,
        JOIN_KIND_FULL,
        FN_HAS_QUALS,
        0,
        0,
        1,
    ));
    fnodes.extend_from_slice(&node4(FROM_KIND_JOIN, JOIN_KIND_RIGHT, 0, 0, 0, 1));
    let mut rtf3 = [0u8; 4];
    propagate_from_props(&fnodes, &[], 2, RT_UNCOND, &mut rtf3);
    assert_eq!((rtf3[1], rtf3[2]), (RT_UNCOND, RT_UNCOND));
    let mut rtf4 = [0u8; 4];
    propagate_from_props(&fnodes, &[], 3, RT_UNCOND, &mut rtf4);
    assert_eq!((rtf4[1], rtf4[2]), (0, RT_UNCOND));

    assert_eq!(
        table_rows_eval(&nodes, 2),
        Some(vec![(1u64 << 2) | (1u64 << 5)])
    );
    assert!(raising_inline_pre_ok(
        QF_HAS_AGGS,
        true,
        false,
        false,
        &nodes,
        2,
        &[1u64 << 1],
        &[],
        3,
        0
    ));
    assert!(!raising_inline_pre_ok(
        QF_HAS_AGGS,
        true,
        false,
        false,
        &nodes,
        2,
        &[1u64 << 2],
        &[],
        3,
        0
    ));
    assert!(!only_dim_and_laterals_eval(&nodes, 2, 2));
    assert!(only_dim_and_laterals_eval(&nodes, 2, 1));
    assert_eq!(dim_target_member_eval(&nodes, 2, 2), (1, vec![1u64 << 5]));
    assert_eq!(
        place_dim_unnest_check(&nodes, 2, 2, &[1u64 << 5]),
        (1, vec![1u64 << 5])
    );
    assert_eq!(
        place_dim_unnest_check(&nodes, 2, 2, &[1u64 << 6]),
        (-1, vec![])
    );

    assert!(is_one_row_shape(
        QF_SELECT | QF_LIMIT_OPT_COUNT | QF_LIMIT,
        false
    ));
    assert!(is_fromless_row(
        true,
        true,
        QF_RTABLE_EMPTY | QF_FROM_EMPTY,
        false
    ));
    assert!(is_function_rows(
        false,
        true,
        QF_RTABLE_ONE | QF_FROM_ONE | QF_FROM_ONE_FN
    ));
    assert!(is_raising_lookup_shape(true, true, QF_FROM_ONE));
    assert!(is_joined_rows(QF_SELECT));
    assert!(is_plain_rows(QF_SELECT));
    assert!(mapping_subquery_shape_ok(
        QF_SELECT | QF_RTABLE_THREE | QF_FROM_ONE | QF_FROM_ONE_JOIN
    ));
}

#[test]
fn cte_read_session_memo_frames_and_verdict() {
    let mut sess = CteReadSession::new(4, 2, 1, &[2], 8 | 32); // where_raises + only_hoist_where
    let (st, _) = sess.begin_level(100, &[1], true, &[], true, &[], true, true);
    assert_eq!(st, BEGIN_RUN);
    let qf = sess.init_frame(QF_SELECT | QF_HAS_AGGS, true, true, false, false);
    assert_eq!(qf, RT_WHOLE | RT_UNCOND | RT_UNCOND_W | RT_LOCAL_UNCOND_W);
    assert_eq!(
        compute_q_flags(true, true, true, false, false, false, false, false),
        qf
    );

    let (is_new, uncov, readers) = sess.note_direct_cte(1, 9001, qf, true, true, &[2]);
    assert_eq!((is_new, uncov, readers), (true, false, 1));

    let (br, ef, pm, nu) =
        sess.eval_frame_own_raises(false, true, false, false, false, true, false);
    assert_eq!(br, OWN_BRANCH_ONLY_HOIST);
    assert!(!ef && !pm && !nu);
    let _ = (
        OWN_BRANCH_QUIET_OWN,
        OWN_BRANCH_BARRIER,
        OWN_BRANCH_POSTAGG_MAT,
        OWN_BRANCH_UNEXCUSED,
    );

    let (out, deps) = sess.finish_frame(false, &[], false);
    assert_eq!(out.raises, READER_RAISES_EXCUSED);
    assert!(out.reads && out.bar && !out.uncovered);
    assert!(deps.is_empty());

    // Memo hit on identical key
    let (st2, cached) = sess.begin_level(100, &[1], true, &[], true, &[], true, true);
    assert_eq!(st2, BEGIN_CACHED);
    assert_eq!(cached.raises, READER_RAISES_EXCUSED);
    assert_eq!(sess.copies, 2);

    let (ok, copies, serial, fjo, keep_mat) = sess.finalize(true, true);
    assert!(ok);
    assert_eq!((copies, serial, fjo, keep_mat), (2, false, false, true));

    // Step cap abort
    let mut s_abort = CteReadSession::new(0, 1, 1, &[], 0);
    let (sab, _) = s_abort.begin_level(1, &[], true, &[], true, &[], true, true);
    assert_eq!(sab, BEGIN_ABORTED);
    assert!(s_abort.aborted);

    assert_eq!(
        lateral_rarg_subquery_step(0, QF_SELECT | QF_HAS_JT | QF_FROM_EMPTY, false, true),
        1
    );
    assert_eq!(
        lateral_rarg_subquery_step(0, QF_SELECT | QF_HAS_JT | QF_FROM_ONE_REF, false, true),
        2
    );
    assert!(post_srf_reader_shape_ok(
        true,
        true,
        false,
        false,
        true,
        false,
        true,
        QF_SELECT,
        QF_HAS_JT | QF_FROM_ONE_REF,
        3,
        3,
        QF_SELECT
    ));
    let _ = (READER_QUIET, READER_RAISES);
}

#[test]
fn series_and_plan_core_decisions() {
    assert_eq!(eval_series_int(1, 5, 2), (true, true, true, 3));
    assert_eq!(eval_series_int(5, 1, -2), (true, true, true, 3));
    assert_eq!(eval_series_int(5, 5, 1), (true, true, false, 0));
    assert_eq!(eval_series_int(1, 5, 0), (false, false, false, 0));
    assert_eq!(
        eval_series_int(i64::MIN, i64::MAX, i64::MAX),
        (true, true, true, -1)
    );

    assert_eq!(eval_series_numeric_p1(false, 1, -1), (true, true));
    assert_eq!(eval_series_numeric_p1(true, 1, -1), (false, false));
    assert_eq!(eval_series_ts_p1(false, 1, -1, 0, 1, 0, 10), (false, false));
    assert_eq!(eval_series_ts_p1(false, 0, 1, 0, 1, 0, 10), (true, true));
    assert!(eval_series_cmp_multi(1, 0));
    assert!(!eval_series_cmp_multi(-1, -1));

    assert!(simple_values_query_ok(
        QF_SELECT | QF_HAS_JT | QF_FROM_ONE_REF,
        false,
        false
    ));
    assert!(!simple_values_query_ok(
        QF_SELECT | QF_HAS_JT | QF_FROM_ONE_REF | QF_JT_QUALS,
        false,
        false
    ));
    assert!(series_distinct_vals_ok(&[2, 1], &[0, 1], &[0, 0]));
    assert!(!series_distinct_vals_ok(&[1, 1], &[0, 1], &[0, 0]));
    assert_eq!(
        values_inspect_finish(true, true, true, true, false, 2, &[2], &[0]),
        (true, true, true)
    );
    assert!(series_multi_finish(true, 2, &[2], &[0], &[0]));

    assert!(in_all_group_sets(&[0, 2, 4], &[1, 2, 2, 3], 2));
    assert!(!in_all_group_sets(&[0, 2, 4], &[1, 2, 2, 3], 1));
    assert!(var_is_map_key_eval(0, true, 7, 1, 7, &[]));
    assert!(xdim_key_is_map_key(
        true, true, 0, 0, 0, 0, 25, 25, 2, 2, 0, 5
    ));
    assert!(distinct_counts_rows_eval(
        false,
        false,
        true,
        1,
        true,
        true,
        true,
        false,
        false,
        false,
        &[0],
        &[],
        &[]
    ));
    assert_eq!(key_index_of(&[10, 20], &[0, 1], 20), 1);
    assert_eq!(
        compile_grouping_eval(0, 8, &[10, 20], &[0, 1], &[20, 10]),
        Some(vec![1, 0])
    );
    assert_eq!(
        compile_sets_eval(&[10, 20], &[0, 1], &[0, 1, 3], &[10, 10, 20]),
        Some(vec![1, 3])
    );
    assert_eq!(
        compile_keys_finish(0, 0, true, false, true, 32),
        (true, true)
    );
    assert_eq!(
        affine_key_prepare(true, 1, false, true, 2, 2, 0, 23, 23, true, false, 0, 0),
        (true, i32::MIN as i64, i32::MAX as i64)
    );
    assert_eq!(
        native_agg_post_check(
            true, true, false, false, false, true, false, true, false, true
        ),
        (true, true)
    );
    assert_eq!(
        native_agg_post_check(
            true, false, true, false, true, false, false, true, false, true
        ),
        (false, false)
    );
    assert_eq!(
        join_path_group_counts(1, 2, 10.0, 50.0, 15.0, false, 0, false),
        (true, 20.0, 15.0)
    );
    let (st, tot, gest, tpar, psafe) = join_path_finalize_costs(
        10.0, 20.0, 0.5, 100.0, 5.0, 15.0, 2.0, 3.0, 40.0, false, false, 0, false, 2, true,
    );
    assert!((st - 20.0).abs() < 1e-9);
    assert!((tot - 90.0).abs() < 1e-9);
    assert_eq!((gest, tpar, psafe), (40, true, true));
    assert!((scale_preagg_extra_total(true, true, 10.0, 50.0, 0.25) - 20.0).abs() < 1e-9);
    assert!(should_fuse_plan_paths(
        false, false, true, false, false, false
    ));
}

/// Pure-Rust mock [`PgAstHost`] exercising `left_engine` graph walkers end-to-end.
struct MockPgHost {
    tags: HashMap<u64, u64>,
    lists: RefCell<HashMap<u64, Vec<u64>>>,
    queries: HashMap<u64, [u64; 4]>,
    fields: HashMap<(u64, i32), [u64; 4]>,
    next_id: RefCell<u64>,
}

impl MockPgHost {
    fn new() -> Self {
        Self {
            tags: HashMap::new(),
            lists: RefCell::new(HashMap::new()),
            queries: HashMap::new(),
            fields: HashMap::new(),
            next_id: RefCell::new(1000),
        }
    }
}

impl PgAstHost for MockPgHost {
    type Error = ();

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], ()> {
        match op {
            PG_TAG => Ok([self.tags.get(&a).copied().unwrap_or(0), a, 0, 0]),
            PG_LIST => match c {
                -1 => Ok([
                    self.lists.borrow().get(&a).map_or(0, |v| v.len() as u64),
                    0,
                    0,
                    0,
                ]),
                -2 => {
                    let id = if a == 0 {
                        let mut n = self.next_id.borrow_mut();
                        *n += 1;
                        *n
                    } else {
                        a
                    };
                    self.lists.borrow_mut().entry(id).or_default().push(b);
                    Ok([id, 0, 0, 0])
                }
                i if i >= 0 => Ok([
                    self.lists
                        .borrow()
                        .get(&a)
                        .and_then(|v| v.get(i as usize))
                        .copied()
                        .unwrap_or(0),
                    0,
                    0,
                    0,
                ]),
                _ => Ok([0; 4]),
            },
            PG_QUERY => Ok(self.queries.get(&a).copied().unwrap_or([0; 4])),
            PG_FIELDS => Ok(self.fields.get(&(a, c)).copied().unwrap_or([0; 4])),
            PG_EXPR => match c {
                EX_ANDS_IMPLICIT => Ok([a, 0, 0, 0]),
                EX_CONTAIN_LVL0 => Ok([1, 0, 0, 0]),
                EX_MAY_RAISE => Ok([0, 0, 0, 0]),
                EX_EQUAL => Ok([u64::from(a == b), 0, 0, 0]),
                _ => Ok([0; 4]),
            },
            _ => Ok([0; 4]),
        }
    }

    fn ext(
        &self,
        _op: u32,
        _a: u64,
        _b: u64,
        _c: i32,
        _u: &[u64],
        _i: &[i32],
        _io: &mut [u8],
    ) -> Result<[u64; 4], ()> {
        Ok([0; 4])
    }
}

#[test]
fn left_engine_mock_host_walkers() {
    let mut h = MockPgHost::new();
    // FromExpr(10) -> [JoinExpr(20, LEFT, true_quals, Ref(30, rti=1), Ref(31, rti=2))]
    h.tags.insert(10, TAG_FROM);
    h.tags.insert(20, TAG_JOIN);
    h.tags.insert(30, TAG_REF);
    h.tags.insert(31, TAG_REF);
    h.lists.borrow_mut().insert(11, vec![20]);
    h.fields.insert((10, 1), [11, 0, 0, 0]);
    h.fields
        .insert((20, 2), [u64::from(JOIN_KIND_LEFT), 30, 31, 0]);
    h.fields.insert((30, 0), [1, 0, 0, 0]);
    h.fields.insert((31, 0), [2, 0, 0, 0]);

    assert!(run_from_contains_rti(&mut h, 10, 2).unwrap());
    assert!(!run_from_contains_rti(&mut h, 10, 9).unwrap());
    assert!(run_lat_join_after_uncond(&mut h, 10, 2, false).unwrap());

    // Grouped barrier query with hasAggs
    h.queries.insert(50, [QF_SELECT | QF_HAS_AGGS, 0, 0, 0]);
    assert!(run_grouped_barrier(&mut h, 50, &[], 0).unwrap());

    // EC-safe quals: [Const(true), NullTest(IS_NOT_NULL, Var(1,1)), OpExpr(Var(1,2) = Const(42))]
    h.tags.insert(60, TAG_CONST);
    h.fields.insert((60, 6), [0, 16, 1, 1]);
    h.tags.insert(61, TAG_NULLTEST);
    h.fields.insert((61, 8), [70, 1, 0, 0]);
    h.tags.insert(70, TAG_VAR);
    h.fields.insert((70, 5), [1, 1, 0, 0]);
    h.tags.insert(62, TAG_OP);
    h.lists.borrow_mut().insert(63, vec![71, 72]);
    h.fields.insert((62, 7), [63, 96, 1, 1]);
    h.tags.insert(71, TAG_VAR);
    h.fields.insert((71, 5), [1, 2, 0, 0]);
    h.tags.insert(72, TAG_CONST);
    h.fields.insert((72, 6), [0, 23, 42, 0]);
    h.lists.borrow_mut().insert(80, vec![60, 61, 62]);

    let (ok, seen) = run_quals_ec_safe(&mut h, 80, EC_LEVEL0_ONLY, 0).unwrap();
    assert!(ok);
    assert_eq!(h.lists.borrow().get(&seen).map(Vec::len), Some(1));
}
