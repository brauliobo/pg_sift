//! Behavior tests for pure-Rust `agg/join/{shape,empty_reads,asof_run,batch_agg,shared_dim}`
//! modules in `sift-planner`.

use core::cmp::Ordering;
use sift_abi::agg::SAGG_BOOL_OR;
use sift_abi::agg::SAGG_C_BOOL;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::agg::SAGG_GEN_PG;
use sift_abi::agg::SAGG_MIN;
use sift_abi::agg::SVEC_DATUM;
use sift_abi::pg::TIMESTAMPTZOID;

use sift_planner::join_asof_exec::{
    ASOF_ACT_CLOSE_DONE, ASOF_ACT_DONE, ASOF_ACT_PROBE_CUR, ASOF_ACT_PROBE_FIRST,
    ASOF_ACT_PULL_FACT, ASOF_ACT_PULL_FIRST, ASOF_ACT_PULL_PENDING, ASOF_ACT_PULL_SORTED,
    ASOF_ACT_SORT_PUT_CUR, ASOF_ACT_SORT_PUT_FIRST, ASOF_ACT_SORT_START_MERGE, ASOF_QUAL_KEY_EQ,
    ASOF_QUAL_OTHER, ASOF_QUAL_TS_CMP, AsofExecDriver, BT_EQUAL_STRAT, BT_GREATER_STRAT,
    BT_LESS_EQUAL_STRAT, IntColSlice, OID_DATE, OID_INT4, OID_INT8, SAC_GT, SAC_LE,
    asof_classify_strategies, asof_decode_plan_cols, asof_pack_dim_batch, asof_plan_costs,
    asof_scatter_row, asof_type_ok, fact_cmp,
};
use sift_planner::join_batch_agg::{
    OID_BOOL, OID_NUMERIC, SAGG_AVG, SAGG_C_TEXT, SAGG_SUM, SIFT_AGG_SCALE_DATUM, SVEC_I64,
    bagg_classify_agg_packed, bagg_compile_col, bagg_extract_active_rows, bagg_fill_count_filt,
    bagg_mask_direct_valid, bagg_plan_costs, bagg_plan_gate_ok,
};
use sift_planner::join_empty_reads::{
    PKF_ACCEPT, PKF_RECURSE_INNER, PKF_RECURSE_OUTER, PKF_REJECT, SAGG_EMPTY_ALL, SAGG_EMPTY_FIRST,
    SAGG_EMPTY_NONE, SAGG_EMPTY_NULLS, SAGG_EMPTY_UNKNOWN, STEP_GATHER, STEP_JOIN, STEP_SCAN,
    classify_probe_key_first_join, compute_dim_none_mask, compute_dim_null_skip_mask,
    decode_empty_step, dim_null_skip_supported, eval_empty_reads_all, lateral_arm_precheck,
};
use sift_planner::join_exec::CSiftAsofStats;
use sift_planner::join_order_plan::{
    JOIN_KIND_HASH, JOIN_KIND_MERGE, JOIN_KIND_NEST, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_LEFT,
    PG_JOIN_SEMI,
};
use sift_planner::join_shape_cost::{
    chain_pair_eligible_packed, dim_load_cost, dim_lookup_cost, elem_keys_late_demote_mask,
    outer_covered_ok, pick_cheaper_join_path, resolve_fact_probe_atts_flat, rows_shape_ok,
};
use sift_planner::join_shape_plan::{
    BaseRelDesc, MakeDimsInput, RelSet, SAGG_J_ANTI_EQUI, SAGG_J_FULL_EQUI, SAGG_J_INNER_EQUI,
    SAGG_J_LEFT_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_RIGHT_EQUI, SAGG_J_SEMI_EQUI, SpecialJoinDesc,
    make_dims_plan,
};
use sift_planner::join_shared_dim::{
    SharedDimCache, SharedDimOpenResult, SharedDimShape, canon_agg_eligible_packed,
    nestloop_header_ok, nestloop_limit_one_ok, normalize_node_str, rewrite_param_rule,
    rewrite_var_rule,
};

#[test]
fn shape_relset_and_make_dims_snowflake_and_closing_right() {
    let a = RelSet::from_slice(&[100, 3, 100, 7]);
    let b = RelSet::from_slice(&[7, 200]);
    assert_eq!(a.as_slice(), &[3, 7, 100]);
    assert_eq!(a.intersect(&b).as_slice(), &[7]);
    assert_eq!(a.difference(&b).as_slice(), &[3, 100]);
    assert!(a.overlaps(&b));

    // Fact = 1, inner snowflake d1 = 3 (joined to 1), d2 = 2 (joined to 3), closing RIGHT dim = 4.
    let sj_right = SpecialJoinDesc {
        jointype: PG_JOIN_LEFT,
        ojrelid: 5,
        min_lefthand: RelSet::singleton(4),
        min_righthand: RelSet::from_slice(&[1, 2, 3]),
        syn_lefthand: RelSet::singleton(4),
        syn_righthand: RelSet::from_slice(&[1, 2, 3]),
        commute_above_l: RelSet::default(),
        commute_above_r: RelSet::default(),
        commute_below_r: RelSet::default(),
    };
    let inp = MakeDimsInput {
        fact_relid: 1,
        elem_relid: 0,
        split_semi: false,
        base: RelSet::from_slice(&[1, 2, 3, 4]),
        outer_join_rels: RelSet::singleton(5),
        sjs: vec![sj_right],
        rels: vec![
            BaseRelDesc {
                relid: 1,
                is_func: false,
                lateral_relids: RelSet::default(),
                joined_to: RelSet::singleton(3),
            },
            BaseRelDesc {
                relid: 2,
                is_func: false,
                lateral_relids: RelSet::default(),
                joined_to: RelSet::singleton(3),
            },
            BaseRelDesc {
                relid: 3,
                is_func: false,
                lateral_relids: RelSet::default(),
                joined_to: RelSet::from_slice(&[1, 2]),
            },
            BaseRelDesc {
                relid: 4,
                is_func: false,
                lateral_relids: RelSet::default(),
                joined_to: RelSet::singleton(1),
            },
        ],
    };
    let out = make_dims_plan(&inp).expect("valid shape");
    assert_eq!(out.dims.len(), 3);
    // Reachability orders d1=3 before d2=2, and closing RIGHT dim=4 is last.
    assert_eq!(out.dims[0].rels, RelSet::singleton(3));
    assert_eq!(out.dims[0].mode, SAGG_J_INNER_EQUI);
    assert_eq!(out.dims[1].rels, RelSet::singleton(2));
    assert_eq!(out.dims[1].mode, SAGG_J_INNER_EQUI);
    assert_eq!(out.dims[2].rels, RelSet::singleton(4));
    assert_eq!(out.dims[2].mode, SAGG_J_RIGHT_EQUI);
    assert!(out.dims[2].closing);
}

#[test]
fn shape_make_dims_lateral_func_fold_and_semi_anti() {
    // Fact=1, dim=2, LEFT JOIN LATERAL func=3 reading dim=2, semi filter=4 on fact.
    let sj_func = SpecialJoinDesc {
        jointype: PG_JOIN_LEFT,
        ojrelid: 10,
        min_lefthand: RelSet::from_slice(&[1, 2]),
        min_righthand: RelSet::singleton(3),
        syn_lefthand: RelSet::from_slice(&[1, 2]),
        syn_righthand: RelSet::singleton(3),
        commute_above_l: RelSet::default(),
        commute_above_r: RelSet::default(),
        commute_below_r: RelSet::default(),
    };
    let sj_anti = SpecialJoinDesc {
        jointype: PG_JOIN_ANTI,
        ojrelid: 11,
        min_lefthand: RelSet::singleton(1),
        min_righthand: RelSet::singleton(4),
        syn_lefthand: RelSet::singleton(1),
        syn_righthand: RelSet::singleton(4),
        commute_above_l: RelSet::default(),
        commute_above_r: RelSet::default(),
        commute_below_r: RelSet::default(),
    };
    let inp = MakeDimsInput {
        fact_relid: 1,
        elem_relid: 0,
        split_semi: false,
        base: RelSet::from_slice(&[1, 2, 3, 4]),
        outer_join_rels: RelSet::from_slice(&[10, 11]),
        sjs: vec![sj_func, sj_anti],
        rels: vec![
            BaseRelDesc {
                relid: 2,
                is_func: false,
                lateral_relids: RelSet::default(),
                joined_to: RelSet::singleton(1),
            },
            BaseRelDesc {
                relid: 3,
                is_func: true,
                lateral_relids: RelSet::singleton(2),
                joined_to: RelSet::default(),
            },
        ],
    };
    let out = make_dims_plan(&inp).expect("valid folded func shape");
    assert_eq!(out.left_func_steps.len(), 1);
    assert_eq!(out.left_func_steps[0].sj_idx, 0);
    assert_eq!(out.left_func_steps[0].pre_rels, RelSet::singleton(2));
    assert_eq!(out.dims.len(), 2);
    assert_eq!(out.dims[0].rels, RelSet::from_slice(&[2, 3, 10]));
    assert_eq!(out.dims[1].mode, SAGG_J_ANTI_EQUI);

    // Rejects unsupported special join when FULL cannot close.
    let mut bad = inp;
    bad.sjs[1].jointype = PG_JOIN_FULL;
    assert!(make_dims_plan(&bad).is_none());
    let _ = PG_JOIN_SEMI;
    let _ = SAGG_J_FULL_EQUI;
}

#[test]
fn shape_cost_probe_atts_chaining_and_predicates() {
    // 2-hop snowflake: dim0(rel=2) probes fact(1).att=5, dim1(rel=3) probes dim0(2).att=1 -> resolves to 5!
    let mut atts = [0i16; 3];
    resolve_fact_probe_atts_flat(
        1,
        &[SAGG_J_INNER_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL],
        &[1, 1, 1],
        &[2, 2, 2],
        &[2, 3, 4],
        &[1, 1, 1],
        &[1, 2, 1],
        &[5, 1, 9],
        &[-2, 0, -2],
        true,
        &mut atts,
    );
    assert_eq!(atts, [5, 5, 9]);

    let mut atts_no_range = [0i16; 3];
    resolve_fact_probe_atts_flat(
        1,
        &[SAGG_J_INNER_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL],
        &[1, 1, 1],
        &[2, 2, 2],
        &[2, 3, 4],
        &[1, 1, 1],
        &[1, 2, 1],
        &[5, 1, 9],
        &[-2, 0, -2],
        false,
        &mut atts_no_range,
    );
    assert_eq!(atts_no_range, [5, 5, 0]);

    // Cost checks
    let exist_cost = dim_load_cost(SAGG_J_SEMI_EQUI, 0, false, 1000.0, 50.0, 10.0, 0.0025);
    assert!((exist_cost - 10.005).abs() < 1e-9);
    let cross_cost = dim_load_cost(SAGG_J_INNER_EQUI, 0, false, 100.0, 10.0, 5.0, 0.01);
    assert!(cross_cost > 20.0);
    let lk = dim_lookup_cost(
        SAGG_J_INNER_EQUI,
        1,
        false,
        true,
        false,
        false,
        false,
        1.0,
        500.0,
        1000.0,
        20.0,
        20_000.0,
        0.5,
        12.0,
        0.01,
        0.02,
        0.01,
        0.0025,
    );
    assert!(lk > 40.0);

    // Chaining eligibility & cheaper path picking
    assert!(chain_pair_eligible_packed(
        SAGG_J_INNER_EQUI,
        1,
        0,
        SAGG_J_INNER_EQUI,
        1,
        0,
        false,
        false
    ));
    assert!(!chain_pair_eligible_packed(
        SAGG_J_SEMI_EQUI,
        1,
        0,
        SAGG_J_INNER_EQUI,
        1,
        0,
        true,
        false
    ));
    // External NestPath pricier than pg_best is skipped.
    assert_eq!(
        pick_cheaper_join_path(&[100.0], &[120.0, 90.0], &[true, false], 150.0, true),
        1
    );
    assert_eq!(
        pick_cheaper_join_path(&[100.0], &[120.0], &[true], 150.0, false),
        -1
    );
    assert_eq!(
        elem_keys_late_demote_mask(SAGG_J_INNER_EQUI, false, true, true, 2, 0b10),
        0b10
    );
    assert_eq!(
        elem_keys_late_demote_mask(SAGG_J_INNER_EQUI, false, true, true, 2, 0b11),
        0
    );
    assert!(rows_shape_ok(
        false,
        &[SAGG_J_SEMI_EQUI, SAGG_J_LEFT_EQUI],
        &[false, true],
        &[false, false],
        &[false, true]
    ));
    assert!(!rows_shape_ok(
        true,
        &[SAGG_J_SEMI_EQUI],
        &[false],
        &[false],
        &[false]
    ));
    assert!(outer_covered_ok(true, false, false, false));
    assert!(!outer_covered_ok(true, true, false, false));
}

#[test]
fn empty_reads_chain_and_masks_and_probe_key_first() {
    // HashJoin(outer=fact serial seq scan, outer_first=true) -> SAGG_EMPTY_FIRST.
    let fl_hash_outer = (STEP_JOIN as u32)
        | ((JOIN_KIND_HASH as u32) << 2)
        | (1 << 4) // outer
        | (1 << 5) // outer_first
        | (1 << 11) // o_param_null
        | (1 << 12) // s_param_null
        | (1 << 19); // s_fact_serial_seq_scan
    let scan_step = decode_empty_step(STEP_SCAN as u32, RelSet::default());
    let join_step = decode_empty_step(fl_hash_outer, RelSet::singleton(2));
    let spine = [join_step.clone(), scan_step.clone()];
    let st = eval_empty_reads_all(&[&spine], &[], false, false, false, false);
    assert_eq!(st.reads, SAGG_EMPTY_FIRST);

    // Gather above SAGG_EMPTY_FIRST becomes SAGG_EMPTY_UNKNOWN.
    let gather_step = decode_empty_step(STEP_GATHER as u32, RelSet::default());
    let gspine = [gather_step, join_step, scan_step.clone()];
    assert_eq!(
        eval_empty_reads_all(&[&gspine], &[], false, false, false, false).reads,
        SAGG_EMPTY_UNKNOWN
    );

    // Partial path with FIRST becomes UNKNOWN; subquery_may_vary turns FIRST -> UNKNOWN.
    assert_eq!(
        eval_empty_reads_all(&[&spine], &[], false, false, false, true).reads,
        SAGG_EMPTY_UNKNOWN
    );
    assert_eq!(
        eval_empty_reads_all(
            &[std::slice::from_ref(&scan_step)],
            &[&spine],
            false,
            false,
            false,
            false
        )
        .reads,
        SAGG_EMPTY_UNKNOWN
    );

    // Inner-side fact under outer-first HashJoin with track_none records none_rels={2}.
    let fl_hash_inner = (STEP_JOIN as u32)
        | ((JOIN_KIND_HASH as u32) << 2)
        | (1 << 5) // outer_first
        | (1 << 11)
        | (1 << 12);
    let inner_spine = [
        decode_empty_step(fl_hash_inner, RelSet::singleton(2)),
        scan_step.clone(),
    ];
    let st_none = eval_empty_reads_all(&[&inner_spine], &[], false, false, true, false);
    assert_eq!(st_none.reads, SAGG_EMPTY_NONE);
    assert_eq!(st_none.none_rels, RelSet::singleton(2));

    // for_probe + key_raises + keeps_o + !keys_non_null -> SAGG_EMPTY_NULLS.
    let fl_probe = (STEP_JOIN as u32)
        | ((JOIN_KIND_HASH as u32) << 2)
        | (1 << 4)
        | (1 << 5)
        | (1 << 6) // keeps_o
        | (1 << 11)
        | (1 << 12);
    let pspine = [decode_empty_step(fl_probe, RelSet::singleton(2)), scan_step];
    assert_eq!(
        eval_empty_reads_all(&[&pspine], &[], true, true, false, false).reads,
        SAGG_EMPTY_NULLS
    );

    // Dim masks & null-skip
    let drels = [RelSet::singleton(2), RelSet::singleton(3)];
    assert_eq!(
        compute_dim_null_skip_mask(
            &[SAGG_J_RIGHT_EQUI, SAGG_J_INNER_EQUI],
            &drels,
            &RelSet::singleton(2)
        ),
        0b01
    );
    assert!(dim_null_skip_supported(0b01, &[1, 0], &[false, true]));
    assert!(!dim_null_skip_supported(0b10, &[1, 0], &[false, false]));
    assert_eq!(
        compute_dim_none_mask(
            &[SAGG_J_INNER_EQUI, SAGG_J_RIGHT_EQUI],
            &drels,
            &RelSet::from_slice(&[2, 3])
        ),
        Some(0b11)
    );
    assert_eq!(
        compute_dim_none_mask(
            &[SAGG_J_LEFT_EQUI],
            &[RelSet::singleton(2)],
            &RelSet::singleton(2)
        ),
        None
    );

    // probe_key_first + lateral_arm_precheck
    assert_eq!(
        classify_probe_key_first_join(
            JOIN_KIND_HASH,
            true,
            false,
            true,
            true,
            true,
            true,
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false
        ),
        PKF_ACCEPT
    );
    assert_eq!(
        classify_probe_key_first_join(
            JOIN_KIND_NEST,
            false,
            false,
            false,
            true,
            true,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            false,
            false
        ),
        PKF_RECURSE_OUTER
    );
    assert_eq!(
        classify_probe_key_first_join(
            JOIN_KIND_HASH,
            false,
            false,
            false,
            true,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            true,
            false
        ),
        PKF_RECURSE_INNER
    );
    assert_eq!(
        classify_probe_key_first_join(
            JOIN_KIND_MERGE,
            true,
            false,
            false,
            true,
            true,
            false,
            true,
            false,
            true,
            false,
            false,
            false,
            false,
            false
        ),
        PKF_REJECT
    );
    assert!(lateral_arm_precheck(0, &[1, 2], 5, 6));
    assert!(!lateral_arm_precheck(0, &[1, 5], 5, 6));
    assert!(!lateral_arm_precheck(1, &[1, 2], 5, 6));
    let _ = SAGG_EMPTY_ALL;
}

#[test]
fn asof_planner_packing_and_driver_state_machine() {
    assert!(asof_type_ok(OID_INT4));
    assert!(asof_type_ok(OID_INT8));
    assert!(asof_type_ok(OID_DATE));
    assert!(asof_type_ok(TIMESTAMPTZOID));
    assert!(!asof_type_ok(25));

    assert_eq!(
        asof_classify_strategies(&[BT_EQUAL_STRAT]),
        (ASOF_QUAL_KEY_EQ, 0)
    );
    assert_eq!(
        asof_classify_strategies(&[BT_LESS_EQUAL_STRAT]),
        (ASOF_QUAL_TS_CMP, SAC_LE)
    );
    assert_eq!(
        asof_classify_strategies(&[BT_GREATER_STRAT]),
        (ASOF_QUAL_TS_CMP, SAC_GT)
    );
    assert_eq!(asof_classify_strategies(&[99]), (ASOF_QUAL_OTHER, 0));

    let (st, tot) = asof_plan_costs(100.0, 50.0, 200.0, 100.0, 0.0025, 0.01, 0.005);
    assert!(st > 50.0 && tot > st);

    // Plan decode + dedup: 3 output cols: fact col 1, dim col 4, dim col 4 (dup), lookahead=1
    let mut ints = vec![0i32; 13];
    ints.extend_from_slice(&[0, 1, 1, 4, 1, 4, 1]);
    let (mut dim, mut col, mut fetch, mut fat) = ([false; 3], [0i16; 3], [0i16; 3], [0i32; 3]);
    let (la, nf) = asof_decode_plan_cols(&ints, 3, &mut dim, &mut col, &mut fetch, &mut fat);
    assert!(la && nf == 1);
    assert_eq!(fat, [-1, 0, 0]);
    assert_eq!(fetch[0], 4);

    // Batch packing with mask & NULL valid bit
    let kvals = [10i32, 20, 30, 40];
    let tvals = [100i64, 200, 300, 400];
    let mask = [0b1011u64]; // rows 0, 1, 3 active
    let kv = [0b1101u64]; // row 1 null
    let (mut ok, mut ot, mut otag) = ([0i64; 4], [0i64; 4], [0u64; 4]);
    let (mut okv, mut otv) = ([0u64; 1], [0u64; 1]);
    let packed = asof_pack_dim_batch(
        4,
        Some(&mask),
        IntColSlice::I32(&kvals),
        Some(&kv),
        IntColSlice::I64(&tvals),
        None,
        7,
        &mut ok,
        &mut ot,
        &mut otag,
        &mut okv,
        &mut otv,
    );
    assert_eq!(packed, 3);
    assert_eq!(&ok[..3], &[10, 20, 40]);
    assert_eq!(&otag[..3], &[(7 << 32), (7 << 32) | 1, (7 << 32) | 3]);
    assert_eq!(okv[0], 0b101);
    assert_eq!(otv[0], 0b111);

    // fact_cmp NULLs last + scatter_row
    let (mut ov, mut onl) = ([0u64; 3], [false; 3]);
    asof_scatter_row(
        &[false, true, true],
        &[1, 4, 4],
        &[-1, 0, 0],
        true,
        &[77],
        &[false],
        &[99],
        &[false],
        &mut ov,
        &mut onl,
    );
    assert_eq!(ov, [77, 99, 99]);
    assert_eq!(onl, [false, false, false]);
    asof_scatter_row(
        &[false, true, true],
        &[1, 4, 4],
        &[-1, 0, 0],
        false,
        &[77],
        &[false],
        &[99],
        &[false],
        &mut ov,
        &mut onl,
    );
    assert_eq!(onl, [false, true, true]);
    assert_eq!(
        fact_cmp(1, false, 5, false, 1, true, 0, false),
        Ordering::Less
    );
    assert_eq!(
        fact_cmp(1, false, 0, true, 1, false, 5, false),
        Ordering::Greater
    );

    // Driver with lookahead=true and out-of-order second row -> spills first + pending to sort!
    let mut drv = AsofExecDriver::new(true);
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_FIRST);
    assert_eq!(
        drv.on_event(0, false, 5, false, 10, false),
        ASOF_ACT_PULL_PENDING
    );
    assert_eq!(
        drv.on_event(1, false, 2, false, 10, false),
        ASOF_ACT_SORT_PUT_FIRST
    );
    assert_eq!(drv.next_action(), ASOF_ACT_SORT_PUT_CUR);
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_FACT);
    assert_eq!(
        drv.on_event(2, true, 0, false, 0, false),
        ASOF_ACT_SORT_START_MERGE
    );
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_SORTED);
    assert_eq!(
        drv.on_event(3, true, 0, false, 0, false),
        ASOF_ACT_CLOSE_DONE
    );
    assert_eq!(drv.next_action(), ASOF_ACT_DONE);

    // In-order stream without lookahead
    drv = AsofExecDriver::new(false);
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_FIRST);
    assert_eq!(
        drv.on_event(0, false, 1, false, 10, false),
        ASOF_ACT_PROBE_FIRST
    );
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_FACT);
    assert_eq!(
        drv.on_event(2, false, 2, false, 20, false),
        ASOF_ACT_PROBE_CUR
    );
    assert_eq!(drv.next_action(), ASOF_ACT_PULL_FACT);
    assert_eq!(
        drv.on_event(2, true, 0, false, 0, false),
        ASOF_ACT_CLOSE_DONE
    );

    drv.add_stats(CSiftAsofStats {
        fact_rows: 10,
        dim_rows: 20,
        dim_null_rows: 1,
        matched: 8,
    });
    let (merged, show) = drv.explain_stats(Some(CSiftAsofStats {
        fact_rows: 2,
        dim_rows: 3,
        dim_null_rows: 0,
        matched: 1,
    }));
    assert!(show && merged.fact_rows == 12 && merged.dim_rows == 23 && merged.matched == 9);
}

#[test]
fn batch_agg_classify_compile_and_vector_eval() {
    // COUNT(*) FILTER -> SAGG_COUNT over INT8
    let flags_cf = (1 << 0) | (1 << 4) | (1 << 5) | (1 << 6);
    let res = bagg_classify_agg_packed(flags_cf, 0, SAGG_COUNT_STAR, 0, 0, 0);
    assert!(res.ok && res.kind == SAGG_COUNT && res.arg_typid == OID_INT8 && !res.is_gen);

    // SUM(numeric) -> SAGG_GEN_PG with is_gen=true
    let flags_num = (1 << 0) | (1 << 5) | (1 << 6) | (1 << 7);
    let res_num = bagg_classify_agg_packed(flags_num, 0, SAGG_SUM, 1, OID_NUMERIC, 0);
    assert!(res_num.ok && res_num.kind == SAGG_GEN_PG && res_num.is_gen);

    // AVG(bool) rejected, MIN(text) without bytes_eq rejected, BOOL_OR(bool) accepted
    let flags_nat = (1 << 0) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8);
    assert!(!bagg_classify_agg_packed(flags_nat, 0, SAGG_AVG, 1, OID_BOOL, SAGG_C_BOOL).ok);
    assert!(!bagg_classify_agg_packed(flags_nat, 0, SAGG_MIN, 1, 25, SAGG_C_TEXT).ok);
    assert!(bagg_classify_agg_packed(flags_nat | (1 << 12), 0, SAGG_MIN, 1, 25, SAGG_C_TEXT).ok);
    assert!(bagg_classify_agg_packed(flags_nat, 0, SAGG_BOOL_OR, 1, OID_BOOL, SAGG_C_BOOL).ok);
    assert!(
        bagg_classify_agg_packed(
            flags_nat | (1 << 9) | (1 << 10),
            0,
            SAGG_COUNT_DISTINCT,
            1,
            OID_INT4,
            1
        )
        .ok
    );

    assert!(bagg_plan_gate_ok(0, 10, 64, 2, 16));
    assert!(!bagg_plan_gate_ok(1, 10, 64, 2, 16));
    let (s, t) = bagg_plan_costs(100.0, 0.0025, 0.01, 2, 3, 5, 1000.0, 800.0, 50.0);
    assert!(s > 100.0 && t > s);

    let col = bagg_compile_col(
        true, 2, SAGG_COUNT, OID_INT8, true, SVEC_I64, 0, false, true, false,
    );
    assert!(col.is_count_filt && col.need_buf && col.vtype == SVEC_I64 && col.attno == 3);
    let col_gen = bagg_compile_col(
        true,
        0,
        SAGG_GEN_PG,
        OID_NUMERIC,
        false,
        0,
        1,
        true,
        false,
        true,
    );
    assert_eq!(col_gen.vtype, SVEC_DATUM);
    assert_eq!(col_gen.scale, SIFT_AGG_SCALE_DATUM);

    let mut dv = [0u64; 1];
    bagg_mask_direct_valid(5, false, &[0b10111], &[0b11010], &mut dv);
    assert_eq!(dv[0], 0b10010);

    let mut d64 = [0i64; 8];
    bagg_fill_count_filt(5, Some(&[0b10101]), &mut d64, &mut dv);
    assert_eq!(dv[0], 0b10101);
    assert_eq!(&d64[..5], &[1, 0, 1, 0, 1]);

    let mut rows = [0u16; 8];
    let nr = bagg_extract_active_rows(5, Some(&[0b10011]), &mut dv, &mut rows);
    assert_eq!(nr, 3);
    assert_eq!(&rows[..3], &[0, 1, 4]);
    assert_eq!(dv[0], 0);
}

#[test]
fn shared_dim_cache_normalize_and_eligibility() {
    let a =
        normalize_node_str("({VAR :varno 1 :varattno 2 :varnosyn 3 :varattnosyn 2 :location 42})");
    let b =
        normalize_node_str("({VAR :varno 1 :varattno 2 :varnosyn 9 :varattnosyn 8 :location 199})");
    assert_eq!(a, b);
    // Preserves quoted strings and byte arrays verbatim
    let c = normalize_node_str(
        "({CONST :constvalue 4 [ :location 7 ] :str \":location 9\" :location 12})",
    );
    assert!(
        c.contains("[ :location 7 ]")
            && c.contains("\":location 9\"")
            && !c.contains(":location 12")
    );

    let mut cache = SharedDimCache::new();
    let mut sh1 = SharedDimShape {
        mode: SAGG_J_INNER_EQUI,
        nkeys: 1,
        npay: 2,
        budget: 1024,
        ..Default::default()
    };
    sh1.kcls[0] = 1;
    sh1.pcls[0] = 2;
    sh1.pcls[1] = 3;
    sh1.pwidth[0] = 4;
    sh1.pwidth[1] = 8;

    let SharedDimOpenResult::Miss { id } = cache.open(
        0x1000,
        42,
        None,
        "({OPEXPR :location 10})",
        "({VAR :varno 1 :location 11})",
        &[
            "({VAR :varattno 2 :location 12})",
            "({VAR :varattno 3 :location 13})",
        ],
        sh1,
    ) else {
        panic!("expected miss");
    };
    assert!(cache.publish(id, 512));

    // Compatible subset of payload in reversed order hits!
    let mut sh2 = sh1;
    sh2.npay = 1;
    sh2.pcls[0] = 3;
    sh2.pwidth[0] = 8;
    let hit = cache.open(
        0x1000,
        42,
        None,
        "({OPEXPR :location 99})",
        "({VAR :varno 1 :location 88})",
        &["({VAR :varattno 3 :location 77})"],
        sh2,
    );
    match hit {
        SharedDimOpenResult::Hit { id: hid, pay_of } => {
            assert_eq!(hid, id);
            assert_eq!(pay_of[0], 1);
        }
        other => panic!("expected hit, got {other:?}"),
    }

    // Budget smaller than dim_bytes misses; preserves_dim is NotShareable
    sh2.budget = 256;
    assert!(matches!(
        cache.open(
            0x1000,
            42,
            None,
            "({OPEXPR :location 99})",
            "({VAR :varno 1 :location 88})",
            &["({VAR :varattno 3 :location 77})"],
            sh2,
        ),
        SharedDimOpenResult::Miss { .. }
    ));
    let mut sh_r = sh1;
    sh_r.mode = SAGG_J_RIGHT_EQUI;
    assert_eq!(
        cache.open(0x1000, 42, None, "", "", &[], sh_r),
        SharedDimOpenResult::NotShareable
    );
    assert!(cache.remove(id));

    assert!(canon_agg_eligible_packed(0, 0, 0, 0, 0, 2, 2));
    assert!(!canon_agg_eligible_packed(1, 0, 0, 0, 0, 2, 2));
    assert!(nestloop_header_ok(
        true, false, false, false, false, true, false, true
    ));
    assert!(nestloop_limit_one_ok(
        true, true, false, true, false, true, 1, false, false, false
    ));
    assert_eq!(
        rewrite_var_rule(0, 5, 5, 0, 1, 65001, 65000, 65002),
        (1, true)
    );
    assert_eq!(
        rewrite_var_rule(2, 65001, 5, 0, 0, 65001, 65000, 65002),
        (65001, false)
    );
    assert_eq!(rewrite_param_rule(1, false, true, 7, &[3, 7, 9]), Some(1));
    assert_eq!(rewrite_param_rule(2, true, false, 7, &[]), None);
}
