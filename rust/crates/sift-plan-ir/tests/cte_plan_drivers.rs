//! Behavioral unit tests for the safe CTE planner IR drivers in `sift-plan-ir`.

use std::collections::{BTreeSet, HashMap};

use sift_plan_ir::cte::body_driver::CAL_END_DAY;
use sift_plan_ir::cte::body_driver::CAL_MIN_DAY;
use sift_plan_ir::cte::body_driver::CAL_USECS_PER_DAY;
use sift_plan_ir::cte::body_driver::CalEndpointStep;
use sift_plan_ir::cte::body_driver::CteBodyHost;
use sift_plan_ir::cte::body_driver::EvalColStep;
use sift_plan_ir::cte::body_driver::run_calendar_endpoint;
use sift_plan_ir::cte::body_driver::run_from_covers_uncond;
use sift_plan_ir::cte::body_driver::run_lhs_rels;
use sift_plan_ir::cte::body_driver::run_setop_props;
use sift_plan_ir::cte::join_pin_driver::ORIGIN_PREFIX;
use sift_plan_ir::cte::join_pin_driver::format_scan_origin_tag;
use sift_plan_ir::cte::join_pin_driver::parse_scan_origin_id;
use sift_plan_ir::cte::props_driver::int_series_eval;
use sift_plan_ir::cte::props_driver::interval_max_days;
use sift_plan_ir::cte::props_driver::is_trunc_unit_year_or_finer;
use sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from;
use sift_plan_ir::cte::props_series::CtePropsSeriesHost;
use sift_plan_ir::cte::props_series::DateTruncArg;
use sift_plan_ir::cte::props_series::SeriesConstInfo;
use sift_plan_ir::cte::props_series::SeriesFnArgs;
use sift_plan_ir::cte::props_series::eval_series_fn_driver;
use sift_plan_ir::cte::scan_driver::LateralWorkEvent;
use sift_plan_ir::cte::scan_driver::TuplestoreSubplanCostInput;
use sift_plan_ir::cte::scan_driver::compute_tuplestore_cost;
use sift_plan_ir::cte::scan_driver::eval_repeated_lateral_work;
use sift_plan_ir::pg_ast::{
    PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI,
    PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP, PgAstRead,
    PgCteInfo, PgJoinInfo, PgPtr, PgQueryInfo, PgRteInfo, PgVarInfo, RT_LOCAL_UNCOND_W, RT_UNCOND,
    RT_WHOLE,
};

fn test_node(id: usize) -> PgPtr {
    PgPtr {
        raw: core::ptr::without_provenance_mut(id),
    }
}

#[derive(Default)]
struct MockAst {
    lists: HashMap<PgPtr, Vec<PgPtr>>,
    joins: HashMap<PgPtr, PgJoinInfo>,
    bms: HashMap<PgPtr, BTreeSet<i32>>,
    cal_steps: HashMap<PgPtr, CalEndpointStep>,
}

impl PgAstRead for MockAst {
    type Error = ();

    fn check_stack_and_int(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn node_kind(&self, n: PgPtr) -> u8 {
        self.joins.get(&n).map_or(0, |j| j.kind)
    }
    fn list_len(&self, list: PgPtr) -> usize {
        self.lists.get(&list).map_or(0, Vec::len)
    }
    fn list_nth(&self, list: PgPtr, idx: usize) -> PgPtr {
        self.lists
            .get(&list)
            .and_then(|v| v.get(idx))
            .copied()
            .unwrap_or_default()
    }
    fn list_nth_int(&self, _list: PgPtr, _idx: usize) -> i32 {
        0
    }
    fn list_nth_oid(&self, _list: PgPtr, _idx: usize) -> u32 {
        0
    }
    fn bms_member(&self, bms: PgPtr, x: i32) -> bool {
        self.bms.get(&bms).is_some_and(|s| s.contains(&x))
    }
    fn bms_empty(&self, bms: PgPtr) -> bool {
        self.bms.get(&bms).is_none_or(BTreeSet::is_empty)
    }
    fn bms_members(&self, bms: PgPtr) -> Vec<u32> {
        self.bms
            .get(&bms)
            .map(|s| s.iter().map(|&x| x as u32).collect())
            .unwrap_or_default()
    }
    fn query_info(&self, _q: PgPtr) -> PgQueryInfo {
        PgQueryInfo::default()
    }
    fn rte_info(&self, _rte: PgPtr) -> PgRteInfo {
        PgRteInfo::default()
    }
    fn join_info(&self, n: PgPtr) -> PgJoinInfo {
        self.joins.get(&n).copied().unwrap_or_default()
    }
    fn cte_info(&self, _cte: PgPtr) -> PgCteInfo {
        PgCteInfo::default()
    }
    fn var_info(&self, _var: PgPtr) -> PgVarInfo {
        PgVarInfo::default()
    }
    fn sgc_ref(&self, _sgc: PgPtr) -> u32 {
        0
    }
    fn wc_partition(&self, _wc: PgPtr) -> PgPtr {
        PgPtr::default()
    }
    fn equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, ()> {
        Ok(a == b)
    }
    fn contain_volatile(&mut self, _n: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn list_append(&mut self, list: PgPtr, _elem: PgPtr) -> Result<PgPtr, ()> {
        Ok(list)
    }
    fn list_append_unique_ptr(&mut self, list: PgPtr, _elem: PgPtr) -> Result<PgPtr, ()> {
        Ok(list)
    }
    fn bms_add(&mut self, bms: PgPtr, _x: i32) -> Result<PgPtr, ()> {
        Ok(bms)
    }
    fn collect_sublink_queries(&mut self, _: PgPtr) -> Result<Vec<PgPtr>, ()> {
        Ok(Vec::new())
    }
}

impl CteBodyHost for MockAst {
    fn prepare_check_body(&mut self, _: PgPtr, _: PgPtr, _: PgPtr) -> Result<(PgPtr, PgPtr), ()> {
        Ok((PgPtr::default(), PgPtr::default()))
    }
    fn cte_union_all(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn body_expr_may_raise_stack(
        &mut self,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: bool,
    ) -> Result<bool, ()> {
        Ok(false)
    }
    fn clear_arm_quals(&mut self, _: PgPtr) -> Result<(), ()> {
        Ok(())
    }
    fn query_sorts_raise(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn projects_after_join(&mut self, _: PgPtr, _: PgPtr, _: PgPtr, _: i16) -> Result<bool, ()> {
        Ok(false)
    }
    fn folds_safe_inputs(&mut self, _: PgPtr, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn body_exact_bounded(&mut self, _: PgPtr, _: PgPtr, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn body_only_hoist_where_raises(
        &mut self,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
    ) -> Result<bool, ()> {
        Ok(false)
    }
    fn tle_info(&self, _: PgPtr) -> (i16, bool, u32, PgPtr) {
        (0, false, 0, PgPtr::default())
    }
    fn tle_by_resno(&self, _: PgPtr, _: i16) -> (bool, bool, PgPtr) {
        (false, false, PgPtr::default())
    }
    fn contain_var_clause(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn pull_vars(&mut self, _: PgPtr) -> Result<Vec<PgPtr>, ()> {
        Ok(Vec::new())
    }
    fn pull_varnos(&mut self, _: PgPtr) -> Result<BTreeSet<u32>, ()> {
        Ok(BTreeSet::new())
    }
    fn and_clauses(&mut self, _: PgPtr) -> Result<Vec<PgPtr>, ()> {
        Ok(Vec::new())
    }
    fn exists_same_srf(
        &mut self,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: u32,
        _: PgPtr,
        _: i32,
        _: &[u32],
        _: PgPtr,
    ) -> Result<bool, ()> {
        Ok(false)
    }
    fn cte_inlined(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn fold_spine_expr(&mut self, _: PgPtr) -> Result<Option<PgPtr>, ()> {
        Ok(None)
    }
    fn query_limits(&self, _: PgPtr) -> (PgPtr, PgPtr) {
        (PgPtr::default(), PgPtr::default())
    }
    fn limit_raises(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn const_int8_info(&self, _: PgPtr) -> (bool, bool, i64) {
        (false, false, 0)
    }
    fn reader_conds(&mut self, _: PgPtr) -> Result<PgPtr, ()> {
        Ok(PgPtr::default())
    }
    fn cols_read(
        &mut self,
        _: PgPtr,
        _: u32,
        _: bool,
        _: PgPtr,
    ) -> Result<(bool, BTreeSet<i32>), ()> {
        Ok((false, BTreeSet::new()))
    }
    fn planner_replaces(&mut self, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn conds_on_folded(&mut self, _: PgPtr, _: u32, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn col_evaluated(&mut self, _: PgPtr, _: u32, _: i16, _: bool, _: PgPtr) -> Result<bool, ()> {
        Ok(false)
    }
    fn sgc_expr(&mut self, _: PgPtr, _: PgPtr) -> Result<PgPtr, ()> {
        Ok(PgPtr::default())
    }
    fn eval_col_step(&self, _: PgPtr, _: bool, _: u32, _: i16) -> EvalColStep {
        EvalColStep::default()
    }
    fn cal_endpoint_step(&mut self, n: PgPtr) -> Result<CalEndpointStep, ()> {
        Ok(self.cal_steps.get(&n).copied().unwrap_or_default())
    }
    fn sub_qual_clause_info(&self, _: PgPtr) -> (bool, bool, PgPtr) {
        (false, false, PgPtr::default())
    }
    fn groups_raise_lists(&mut self, _: PgPtr, _: PgPtr) -> Result<(bool, Vec<PgPtr>), ()> {
        Ok((false, Vec::new()))
    }
    fn group_expr_quiet_after_body(
        &mut self,
        _: PgPtr,
        _: PgPtr,
        _: PgPtr,
        _: u32,
    ) -> Result<bool, ()> {
        Ok(false)
    }
    fn strip_pg17_quiet_groups(&mut self, _: PgPtr, _: PgPtr) -> Result<(), ()> {
        Ok(())
    }
}

impl CtePropsSeriesHost for MockAst {
    fn fold_gs_fn_args(&mut self, _: PgPtr) -> Result<Option<SeriesFnArgs>, ()> {
        Ok(Some(SeriesFnArgs {
            fn_kind: 0,
            lo: test_node(1),
            hi: test_node(2),
            step: test_node(3),
        }))
    }
    fn const_series_info(&mut self, n: PgPtr) -> Result<SeriesConstInfo, ()> {
        let val = match n.raw.addr() {
            1 => 10,
            2 => 20,
            _ => 5,
        };
        Ok(SeriesConstInfo {
            kind: 2,
            val,
            ..Default::default()
        })
    }
    fn make_series_const(&mut self, _kind: u8, val: i64) -> Result<PgPtr, ()> {
        Ok(test_node(1000 + val as usize))
    }
    fn ts_pl_interval_safe(&mut self, _: bool, _: PgPtr, _: PgPtr) -> Result<Option<i64>, ()> {
        Ok(None)
    }
    fn unwrap_date_trunc_arg(&mut self, _: PgPtr) -> Result<DateTruncArg, ()> {
        Ok(DateTruncArg::default())
    }
    fn eval_date_trunc_step(
        &mut self,
        _: u8,
        _: PgPtr,
        _: i32,
        _: i32,
        _: PgPtr,
    ) -> Result<(i64, i64, i64), ()> {
        Ok((0, 0, 0))
    }
    fn calendar_endpoint(&mut self, _: PgPtr) -> Result<Option<(i64, i64)>, ()> {
        Ok(None)
    }
}

#[test]
fn scan_origin_tag_roundtrip_and_invalid_inputs() {
    assert!(ORIGIN_PREFIX.len() >= 64);
    for id in [0, 1, 42, 1024] {
        let tag = format_scan_origin_tag(id);
        assert_eq!(parse_scan_origin_id(&tag), id);
    }
    assert_eq!(parse_scan_origin_id(""), -1);
    assert_eq!(parse_scan_origin_id("plain_alias"), -1);
    assert_eq!(
        parse_scan_origin_id(&format!("{ORIGIN_PREFIX}99trailing")),
        99
    );
}

#[test]
fn trunc_unit_and_interval_and_int_series_bounds() {
    for ok in [
        "day",
        "DAYS",
        "Year",
        "microsecond",
        "quarter",
        "week",
        "month",
    ] {
        assert!(is_trunc_unit_year_or_finer(ok), "expected {ok} ok");
    }
    for bad in ["decade", "century", "millennium", "", "day "] {
        assert!(!is_trunc_unit_year_or_finer(bad), "expected {bad} rejected");
    }
    assert_eq!(interval_max_days(1, 2, CAL_USECS_PER_DAY), Some(36));
    assert_eq!(interval_max_days(12_001, 0, 0), None);
    assert_eq!(interval_max_days(0, -400_001, 0), None);

    assert_eq!(int_series_eval(1, 5, 1), (true, true, false));
    assert_eq!(int_series_eval(5, 5, 1), (true, false, false));
    assert_eq!(int_series_eval(6, 5, 1), (false, false, true));
    assert_eq!(int_series_eval(5, 1, -2), (true, true, false));
    assert_eq!(int_series_eval(1, 5, 0), (false, false, false));
}

#[test]
fn repeated_lateral_work_and_tuplestore_cost_behavior() {
    assert!(!eval_repeated_lateral_work(&[
        LateralWorkEvent { kind: 1, relid: 0 },
        LateralWorkEvent { kind: 3, relid: 10 },
    ]));
    assert!(eval_repeated_lateral_work(&[
        LateralWorkEvent { kind: 1, relid: 0 },
        LateralWorkEvent { kind: 3, relid: 10 },
        LateralWorkEvent { kind: 3, relid: 10 },
    ]));
    assert!(eval_repeated_lateral_work(&[
        LateralWorkEvent { kind: 2, relid: 0 },
        LateralWorkEvent { kind: 2, relid: 0 },
    ]));

    let small = compute_tuplestore_cost(
        &[TuplestoreSubplanCostInput {
            plan_rows: 100.0,
            plan_width: 32,
            readers: 2,
        }],
        0.01,
        1.0,
        4096.0,
        8192.0,
    );
    let spilled = compute_tuplestore_cost(
        &[TuplestoreSubplanCostInput {
            plan_rows: 100_000.0,
            plan_width: 64,
            readers: 2,
        }],
        0.01,
        1.0,
        4096.0,
        8192.0,
    );
    assert!(small > 10.0 && spilled > small * 100.0);
}

#[test]
fn from_tree_unnullable_lhs_covers_and_setop_props() {
    let mut ast = MockAst::default();
    let r1 = test_node(1);
    let r2 = test_node(2);
    let j_left = test_node(3);
    let j_inner = test_node(4);
    let j_full = test_node(5);
    let from = test_node(6);
    let flist = test_node(7);
    ast.joins.insert(
        r1,
        PgJoinInfo {
            kind: PG_NODE_RANGE_TBL_REF,
            rti: 1,
            ..Default::default()
        },
    );
    ast.joins.insert(
        r2,
        PgJoinInfo {
            kind: PG_NODE_RANGE_TBL_REF,
            rti: 2,
            ..Default::default()
        },
    );
    ast.joins.insert(
        j_left,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_LEFT,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    ast.joins.insert(
        j_inner,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_INNER,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    ast.joins.insert(
        j_full,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_FULL,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    ast.lists.insert(flist, vec![j_left]);
    ast.joins.insert(
        from,
        PgJoinInfo {
            kind: PG_NODE_FROM_EXPR,
            a: flist,
            ..Default::default()
        },
    );

    assert!(run_rel_unnullable_in_from(&ast, from, 1));
    assert!(!run_rel_unnullable_in_from(&ast, from, 2));
    assert!(run_rel_unnullable_in_from(&ast, j_inner, 2));
    assert!(!run_rel_unnullable_in_from(&ast, j_full, 1));
    assert_eq!(run_lhs_rels(&ast, from), Some(1));

    let bms = test_node(10);
    ast.bms.insert(bms, BTreeSet::from([1]));
    assert!(run_from_covers_uncond(&ast, j_left, bms));
    assert!(!run_from_covers_uncond(&ast, j_inner, bms));
    assert!(run_from_covers_uncond(&ast, j_full, bms));

    // Check RIGHT/SEMI/ANTI branches.
    let j_right = test_node(8);
    let j_semi = test_node(9);
    let j_anti = test_node(11);
    ast.joins.insert(
        j_right,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_RIGHT,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    ast.joins.insert(
        j_semi,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_SEMI,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    ast.joins.insert(
        j_anti,
        PgJoinInfo {
            kind: PG_NODE_JOIN_EXPR,
            jtype: PG_JOIN_ANTI,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    assert_eq!(run_lhs_rels(&ast, j_right), Some(2));
    assert!(run_from_covers_uncond(&ast, j_semi, bms));
    assert!(run_from_covers_uncond(&ast, j_anti, bms));

    // Setop props clears RT_UNCOND|RT_LOCAL_UNCOND_W for non-UNION setops.
    let setop = test_node(12);
    ast.joins.insert(
        setop,
        PgJoinInfo {
            kind: PG_NODE_SETOP,
            a: r1,
            b: r2,
            ..Default::default()
        },
    );
    let mut rt_flags = [0u8; 3];
    let init = RT_WHOLE | RT_UNCOND | RT_LOCAL_UNCOND_W;
    run_setop_props(&ast, setop, init, &mut rt_flags, &|_| false);
    assert_eq!(rt_flags[1], RT_WHOLE);
    assert_eq!(rt_flags[2], RT_WHOLE);
}

#[test]
fn calendar_endpoint_and_series_driver_checks() {
    let mut ast = MockAst::default();
    let d0 = test_node(100);
    let ts0 = test_node(101);
    let trunc = test_node(102);
    let oob = test_node(103);
    ast.cal_steps.insert(
        d0,
        CalEndpointStep {
            kind: 1,
            val: 9000,
            ..Default::default()
        },
    );
    ast.cal_steps.insert(
        ts0,
        CalEndpointStep {
            kind: 2,
            val: -1,
            ..Default::default()
        },
    );
    ast.cal_steps.insert(
        trunc,
        CalEndpointStep {
            kind: 4,
            val: 14,
            child: d0,
            ..Default::default()
        },
    );
    ast.cal_steps.insert(
        oob,
        CalEndpointStep {
            kind: 1,
            val: CAL_END_DAY,
            ..Default::default()
        },
    );
    assert_eq!(run_calendar_endpoint(&mut ast, d0), Ok(Some((9000, 9000))));
    assert_eq!(run_calendar_endpoint(&mut ast, ts0), Ok(Some((-1, 0))));
    assert_eq!(
        run_calendar_endpoint(&mut ast, trunc),
        Ok(Some((9000 - 366 - 14, 9000 + 14)))
    );
    assert_eq!(run_calendar_endpoint(&mut ast, oob), Ok(None));
    const { assert!(CAL_MIN_DAY < 0 && CAL_END_DAY > 0) };
    let res = eval_series_fn_driver(&mut ast, test_node(99), true, true, true).unwrap();
    assert!(res.ok && res.multi && !res.clean_empty);
    assert_eq!(res.c0, test_node(1));
    assert_eq!(res.c1, test_node(1015));
}
