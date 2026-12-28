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

use sift_planner::join::asof_exec::ASOF_ACT_CLOSE_DONE;
use sift_planner::join::asof_exec::ASOF_ACT_DONE;
use sift_planner::join::asof_exec::ASOF_ACT_PROBE_CUR;
use sift_planner::join::asof_exec::ASOF_ACT_PROBE_FIRST;
use sift_planner::join::asof_exec::ASOF_ACT_PULL_FACT;
use sift_planner::join::asof_exec::ASOF_ACT_PULL_FIRST;
use sift_planner::join::asof_exec::ASOF_ACT_PULL_PENDING;
use sift_planner::join::asof_exec::ASOF_ACT_PULL_SORTED;
use sift_planner::join::asof_exec::ASOF_ACT_SORT_PUT_CUR;
use sift_planner::join::asof_exec::ASOF_ACT_SORT_PUT_FIRST;
use sift_planner::join::asof_exec::ASOF_ACT_SORT_START_MERGE;
use sift_planner::join::asof_exec::ASOF_QUAL_KEY_EQ;
use sift_planner::join::asof_exec::ASOF_QUAL_OTHER;
use sift_planner::join::asof_exec::ASOF_QUAL_TS_CMP;
use sift_planner::join::asof_exec::AsofExecDriver;
use sift_planner::join::asof_exec::BT_EQUAL_STRAT;
use sift_planner::join::asof_exec::BT_GREATER_STRAT;
use sift_planner::join::asof_exec::BT_LESS_EQUAL_STRAT;
use sift_planner::join::asof_exec::IntColSlice;
use sift_planner::join::asof_exec::OID_DATE;
use sift_planner::join::asof_exec::OID_INT4;
use sift_planner::join::asof_exec::OID_INT8;
use sift_planner::join::asof_exec::SAC_GT;
use sift_planner::join::asof_exec::SAC_LE;
use sift_planner::join::asof_exec::asof_classify_strategies;
use sift_planner::join::asof_exec::asof_decode_plan_cols;
use sift_planner::join::asof_exec::asof_plan_costs;
use sift_planner::join::asof_exec::asof_type_ok;
use sift_planner::join::asof_exec::{AsofPackDimBatchArgs, asof_pack_dim_batch};
use sift_planner::join::asof_exec::{AsofScatterRowArgs, asof_scatter_row};
use sift_planner::join::asof_exec::{FactCmpArgs, fact_cmp};
use sift_planner::join::batch_agg::OID_BOOL;
use sift_planner::join::batch_agg::OID_NUMERIC;
use sift_planner::join::batch_agg::SAGG_AVG;
use sift_planner::join::batch_agg::SAGG_C_TEXT;
use sift_planner::join::batch_agg::SAGG_SUM;
use sift_planner::join::batch_agg::SIFT_AGG_SCALE_DATUM;
use sift_planner::join::batch_agg::SVEC_I64;
use sift_planner::join::batch_agg::bagg_classify_agg_packed;
use sift_planner::join::batch_agg::bagg_extract_active_rows;
use sift_planner::join::batch_agg::bagg_fill_count_filt;
use sift_planner::join::batch_agg::bagg_mask_direct_valid;
use sift_planner::join::batch_agg::bagg_plan_gate_ok;
use sift_planner::join::batch_agg::{BaggCompileColArgs, bagg_compile_col};
use sift_planner::join::batch_agg::{BaggPlanCostsArgs, bagg_plan_costs};
use sift_planner::join::empty_reads::PKF_ACCEPT;
use sift_planner::join::empty_reads::PKF_RECURSE_INNER;
use sift_planner::join::empty_reads::PKF_RECURSE_OUTER;
use sift_planner::join::empty_reads::PKF_REJECT;
use sift_planner::join::empty_reads::SAGG_EMPTY_ALL;
use sift_planner::join::empty_reads::SAGG_EMPTY_FIRST;
use sift_planner::join::empty_reads::SAGG_EMPTY_NONE;
use sift_planner::join::empty_reads::SAGG_EMPTY_NULLS;
use sift_planner::join::empty_reads::SAGG_EMPTY_UNKNOWN;
use sift_planner::join::empty_reads::STEP_GATHER;
use sift_planner::join::empty_reads::STEP_JOIN;
use sift_planner::join::empty_reads::STEP_SCAN;
use sift_planner::join::empty_reads::decode_empty_step;
use sift_planner::join::empty_reads::eval_empty_reads_all;
use sift_planner::join::empty_reads::lateral_arm_precheck;
use sift_planner::join::empty_reads::{
    ClassifyProbeKeyFirstJoinArgs, classify_probe_key_first_join,
};
use sift_planner::join::exec::CSiftAsofStats;
use sift_planner::join::order_plan::JOIN_KIND_HASH;
use sift_planner::join::order_plan::JOIN_KIND_MERGE;
use sift_planner::join::order_plan::JOIN_KIND_NEST;
use sift_planner::join::order_plan::PG_JOIN_ANTI;
use sift_planner::join::order_plan::PG_JOIN_FULL;
use sift_planner::join::order_plan::PG_JOIN_LEFT;
use sift_planner::join::order_plan::PG_JOIN_SEMI;
use sift_planner::join::shape_cost::dim_load_cost;
use sift_planner::join::shape_cost::elem_keys_late_demote_mask;
use sift_planner::join::shape_cost::outer_covered_ok;
use sift_planner::join::shape_cost::pick_cheaper_join_path;
use sift_planner::join::shape_cost::rows_shape_ok;
use sift_planner::join::shape_cost::{ChainPairEligiblePackedArgs, chain_pair_eligible_packed};
use sift_planner::join::shape_cost::{DimLookupCostArgs, dim_lookup_cost};
use sift_planner::join::shape_cost::{ResolveFactProbeAttsFlatArgs, resolve_fact_probe_atts_flat};
use sift_planner::join::shape_plan::BaseRelDesc;
use sift_planner::join::shape_plan::MakeDimsInput;
use sift_planner::join::shape_plan::RelSet;
use sift_planner::join::shape_plan::SAGG_J_ANTI_EQUI;
use sift_planner::join::shape_plan::SAGG_J_FULL_EQUI;
use sift_planner::join::shape_plan::SAGG_J_INNER_EQUI;
use sift_planner::join::shape_plan::SAGG_J_LEFT_EQUI;
use sift_planner::join::shape_plan::SAGG_J_RANGE_SMALL;
use sift_planner::join::shape_plan::SAGG_J_RIGHT_EQUI;
use sift_planner::join::shape_plan::SAGG_J_SEMI_EQUI;
use sift_planner::join::shape_plan::SpecialJoinDesc;
use sift_planner::join::shape_plan::make_dims_plan;
use sift_planner::join::shared_dim::SharedDimCache;
use sift_planner::join::shared_dim::SharedDimOpenResult;
use sift_planner::join::shared_dim::SharedDimShape;
use sift_planner::join::shared_dim::canon_agg_eligible_packed;
use sift_planner::join::shared_dim::normalize_node_str;
use sift_planner::join::shared_dim::rewrite_param_rule;
use sift_planner::join::shared_dim::{NestloopHeaderOkArgs, nestloop_header_ok};
use sift_planner::join::shared_dim::{NestloopLimitOneOkArgs, nestloop_limit_one_ok};
use sift_planner::join::shared_dim::{RewriteVarRuleArgs, rewrite_var_rule};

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
    resolve_fact_probe_atts_flat(ResolveFactProbeAttsFlatArgs {
        fact_relid: 1,
        modes: &[SAGG_J_INNER_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL],
        nkeys: &[1, 1, 1],
        flags: &[2, 2, 2],
        key0_varno: &[2, 3, 4],
        key0_attno: &[1, 1, 1],
        probe0_varno: &[1, 2, 1],
        probe0_attno: &[5, 1, 9],
        probe0_role: &[-2, 0, -2],
        allow_range: true,
        atts_out: &mut atts,
    });
    assert_eq!(atts, [5, 5, 9]);

    let mut atts_no_range = [0i16; 3];
    resolve_fact_probe_atts_flat(ResolveFactProbeAttsFlatArgs {
        fact_relid: 1,
        modes: &[SAGG_J_INNER_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL],
        nkeys: &[1, 1, 1],
        flags: &[2, 2, 2],
        key0_varno: &[2, 3, 4],
        key0_attno: &[1, 1, 1],
        probe0_varno: &[1, 2, 1],
        probe0_attno: &[5, 1, 9],
        probe0_role: &[-2, 0, -2],
        allow_range: false,
        atts_out: &mut atts_no_range,
    });
    assert_eq!(atts_no_range, [5, 5, 0]);

    // Cost checks
    let exist_cost = dim_load_cost(SAGG_J_SEMI_EQUI, 0, false, 1000.0, 50.0, 10.0, 0.0025);
    assert!((exist_cost - 10.005).abs() < 1e-9);
    let cross_cost = dim_load_cost(SAGG_J_INNER_EQUI, 0, false, 100.0, 10.0, 5.0, 0.01);
    assert!(cross_cost > 20.0);
    let lk = dim_lookup_cost(DimLookupCostArgs {
        mode: SAGG_J_INNER_EQUI,
        nkeys: 1,
        has_on: false,
        has_resid_or_splits: true,
        only_marks: false,
        has_elem: false,
        semi: false,
        elem_tuples: 1.0,
        input_rows: 500.0,
        fact_rows: 1000.0,
        path_rows: 20.0,
        most_pairs: 20_000.0,
        cond_selectivity: 0.5,
        dim_read_cost: 12.0,
        on_per_tuple: 0.01,
        resid_per_tuple: 0.02,
        cpu_tuple_cost: 0.01,
        cpu_operator_cost: 0.0025,
    });
    assert!(lk > 40.0);

    // Chaining eligibility & cheaper path picking
    assert!(chain_pair_eligible_packed(ChainPairEligiblePackedArgs {
        e_mode: SAGG_J_INNER_EQUI,
        e_nkeys: 1,
        e_flags: 0,
        d_mode: SAGG_J_INNER_EQUI,
        d_nkeys: 1,
        d_flags: 0,
        has_raising: false,
        split_semi: false
    }));
    assert!(!chain_pair_eligible_packed(ChainPairEligiblePackedArgs {
        e_mode: SAGG_J_SEMI_EQUI,
        e_nkeys: 1,
        e_flags: 0,
        d_mode: SAGG_J_INNER_EQUI,
        d_nkeys: 1,
        d_flags: 0,
        has_raising: true,
        split_semi: false
    }));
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
    let packed = asof_pack_dim_batch(AsofPackDimBatchArgs {
        n_raw: 4,
        mask: Some(&mask),
        kv: IntColSlice::I32(&kvals),
        k_valid: Some(&kv),
        tv: IntColSlice::I64(&tvals),
        t_valid: None,
        generation: 7,
        out_key: &mut ok,
        out_ts: &mut ot,
        out_tag: &mut otag,
        out_kvalid: &mut okv,
        out_tvalid: &mut otv,
    });
    assert_eq!(packed, 3);
    assert_eq!(&ok[..3], &[10, 20, 40]);
    assert_eq!(&otag[..3], &[(7 << 32), (7 << 32) | 1, (7 << 32) | 3]);
    assert_eq!(okv[0], 0b101);
    assert_eq!(otv[0], 0b111);

    // fact_cmp NULLs last + scatter_row
    let (mut ov, mut onl) = ([0u64; 3], [false; 3]);
    asof_scatter_row(AsofScatterRowArgs {
        is_dim: &[false, true, true],
        col: &[1, 4, 4],
        fetch_at: &[-1, 0, 0],
        hit_found: true,
        fact_vals: &[77],
        fact_nulls: &[false],
        dim_vals: &[99],
        dim_nulls: &[false],
        out_vals: &mut ov,
        out_nulls: &mut onl,
    });
    assert_eq!(ov, [77, 99, 99]);
    assert_eq!(onl, [false, false, false]);
    asof_scatter_row(AsofScatterRowArgs {
        is_dim: &[false, true, true],
        col: &[1, 4, 4],
        fetch_at: &[-1, 0, 0],
        hit_found: false,
        fact_vals: &[77],
        fact_nulls: &[false],
        dim_vals: &[99],
        dim_nulls: &[false],
        out_vals: &mut ov,
        out_nulls: &mut onl,
    });
    assert_eq!(onl, [false, true, true]);
    assert_eq!(
        fact_cmp(FactCmpArgs {
            ak: 1,
            ak_null: false,
            ats: 5,
            ats_null: false,
            bk: 1,
            bk_null: true,
            bts: 0,
            bts_null: false
        }),
        Ordering::Less
    );
    assert_eq!(
        fact_cmp(FactCmpArgs {
            ak: 1,
            ak_null: false,
            ats: 0,
            ats_null: true,
            bk: 1,
            bk_null: false,
            bts: 5,
            bts_null: false
        }),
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
    let (s, t) = bagg_plan_costs(BaggPlanCostsArgs {
        in_total_cost: 100.0,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        nkeys: 2,
        naggs: 3,
        in_ncols: 5,
        in_rows: 1000.0,
        direct_rows: 800.0,
        groups: 50.0,
    });
    assert!(s > 100.0 && t > s);

    let col = bagg_compile_col(BaggCompileColArgs {
        is_agg: true,
        idx: 2,
        kind: SAGG_COUNT,
        typid: OID_INT8,
        type_native: true,
        native_vtype: SVEC_I64,
        direct_resno: 0,
        has_arg: false,
        has_filt: true,
        is_gen: false,
    });
    assert!(col.is_count_filt && col.need_buf && col.vtype == SVEC_I64 && col.attno == 3);
    let col_gen = bagg_compile_col(BaggCompileColArgs {
        is_agg: true,
        idx: 0,
        kind: SAGG_GEN_PG,
        typid: OID_NUMERIC,
        type_native: false,
        native_vtype: 0,
        direct_resno: 1,
        has_arg: true,
        has_filt: false,
        is_gen: true,
    });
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
    assert!(nestloop_header_ok(NestloopHeaderOkArgs {
        is_inner_join: true,
        has_qual: false,
        has_joinqual: false,
        has_initplan: false,
        has_subplan: false,
        has_leaf: true,
        parallel_aware: false,
        plain_proj: true
    }));
    assert!(nestloop_limit_one_ok(NestloopLimitOneOkArgs {
        leaf_eq_inner: true,
        is_limit_count: true,
        has_offset: false,
        count_is_const: true,
        count_is_null: false,
        count_is_int8: true,
        count_val: 1,
        has_qual: false,
        has_initplan: false,
        has_subplan: false
    }));
    assert_eq!(
        rewrite_var_rule(RewriteVarRuleArgs {
            mode: 0,
            varno: 5,
            rti: 5,
            varlevelsup: 0,
            varattno: 1,
            outer_var: 65001,
            inner_var: 65000,
            index_var: 65002
        }),
        (1, true)
    );
    assert_eq!(
        rewrite_var_rule(RewriteVarRuleArgs {
            mode: 2,
            varno: 65001,
            rti: 5,
            varlevelsup: 0,
            varattno: 0,
            outer_var: 65001,
            inner_var: 65000,
            index_var: 65002
        }),
        (65001, false)
    );
    assert_eq!(rewrite_param_rule(1, false, true, 7, &[3, 7, 9]), Some(1));
    assert_eq!(rewrite_param_rule(2, true, false, 7, &[]), None);
}
