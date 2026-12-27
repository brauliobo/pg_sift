//! Behavioral unit tests for `sift_cost::plan_tail` using a pure-Rust mock
//! [`PlanTailHost`] (zero PG headers, `#![forbid(unsafe_code)]`).

use std::cell::RefCell;
use std::collections::HashMap;

use sift_cost::plan_tail::adaptive_keys::{compute_adaptive_threshold, compute_forced_scan_work};
use sift_cost::plan_tail::date_shift::{union_date_shift_day, union_day_shifts};
use sift_cost::plan_tail::host::*;
use sift_cost::plan_tail::order_plan::ordered_copy_costs;
use sift_cost::plan_tail::path_hooks::{serial_input_path, subpath_has_gather};
use sift_cost::plan_tail::placeholder::{
    below_join_as_null, run_nulled_placeholder, run_placeholder_unwrap,
};
use sift_cost::plan_tail::prednorm::escape_like_infix;
use sift_cost::plan_tail::rows_topn::{
    topn_heap_cost, topn_incremental_sort_first_input, topn_rows_path_prices, topn_rows_sizing,
    window_is_whole_set,
};
use sift_cost::plan_tail::{
    PT_ENTRY_DATE_SHIFT_DAY, PT_ENTRY_PH_NULLED, PT_ENTRY_SUBPATH_HAS_GATHER, run_plan_tail_entry,
};

#[derive(Default)]
struct MockHost {
    tags: HashMap<u64, u64>,
    lists: RefCell<HashMap<u64, Vec<u64>>>,
    node_get: HashMap<(u64, &'static str), [u64; 4]>,
    expr_type: HashMap<u64, (u64, i32, u64)>,
    date_kinds: HashMap<u64, u64>,
    ext_map: HashMap<(u32, u64, u64, i32), [u64; 4]>,
    next_id: RefCell<u64>,
}

impl MockHost {
    fn new() -> Self {
        Self {
            next_id: RefCell::new(1000),
            ..Self::default()
        }
    }

    fn alloc(&self) -> u64 {
        let mut n = self.next_id.borrow_mut();
        let id = *n;
        *n += 1;
        id
    }

    fn add_list(&self, items: Vec<u64>) -> u64 {
        let id = self.alloc();
        self.lists.borrow_mut().insert(id, items);
        id
    }
}

macro_rules! mock_defaults {
 ($( $name:ident($($arg:ident),*) -> $ret:ty; )*) => { $(fn $name(&self,$($arg:u64),*) ->Result<$ret,Self::Error>{Ok(Default::default())})* }
}
impl PlanTailHost for MockHost {
    type Error = &'static str;

    fn inspect_tag(&self, n: u64, _: u64) -> Result<(u64, u64), Self::Error> {
        Ok((self.tags.get(&n).copied().unwrap_or(PT_TAG_NULL), n))
    }
    fn walk_children(
        &self,
        _: u64,
        _: i32,
        _: u64,
    ) -> Result<impl ExactSizeIterator<Item = u64>, Self::Error> {
        Ok(std::iter::empty())
    }
    fn read_query(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        Ok([0; 4])
    }
    fn read_rte(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        Ok([0; 4])
    }
    fn build_const_int4(&self, _a: u64) -> Result<u64, Self::Error> {
        Ok(self.alloc())
    }
    fn build_const_null(&self, _a: u64, _b: u64) -> Result<u64, Self::Error> {
        Ok(self.alloc())
    }
    fn bitmap_empty(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(a == 0)
    }
    fn bitmap_membership(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(a != 0))
    }
    fn bitmap_first(&self, a: u64) -> Result<i32, Self::Error> {
        Ok(a as i32)
    }
    fn bitmap_contains(&self, _a: u64, _b: i32) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn bitmap_equal(&self, _a: u64, _b: u64) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn bitmap_subset(&self, _a: u64, _b: u64) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn bitmap_next(&self, _a: u64, _b: i32) -> Result<i32, Self::Error> {
        Ok(0)
    }
    fn bitmap_singleton(&self, _a: u64) -> Result<u64, Self::Error> {
        Ok(0)
    }
    fn bitmap_copy(&self, _a: u64) -> Result<u64, Self::Error> {
        Ok(0)
    }
    fn bitmap_union(&self, _a: u64, _b: u64) -> Result<u64, Self::Error> {
        Ok(0)
    }
    fn expr_date_op_kind(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.date_kinds.get(&a).copied().unwrap_or(PT_DATE_OP_NONE))
    }
    fn expr_equal(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(a == b))
    }
    fn expr_type_info(&self, a: u64) -> Result<(u64, i32, u64), Self::Error> {
        Ok(self.expr_type.get(&a).copied().unwrap_or_default())
    }
    fn pg_list_len(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.lists.borrow().get(&a).map_or(0, Vec::len) as u64)
    }
    fn pg_list_nth(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self
            .lists
            .borrow()
            .get(&a)
            .and_then(|v| v.get(b as usize))
            .copied()
            .unwrap_or(0))
    }
    fn read_const(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(self
            .node_get
            .get(&(a, "read_const"))
            .copied()
            .unwrap_or_default())
    }
    fn read_op(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(self
            .node_get
            .get(&(a, "read_op"))
            .copied()
            .unwrap_or_default())
    }
    fn read_phv(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(self
            .node_get
            .get(&(a, "read_phv"))
            .copied()
            .unwrap_or_default())
    }
    mock_defaults! {build_bool(_a,_b)->u64;
    build_booltest(_a,_b)->u64;
    build_case_when(_a,_b)->u64;
    build_coalesce_zero(_a)->u64;
    build_coerce(_a,_b,_c)->u64;
    build_const_bool(_a)->u64;
    build_func1(_a,_b,_c)->u64;
    build_nulltest(_a,_b)->u64;
    build_opclause(_a,_b,_c)->u64;
    build_simple_agg(_a,_b,_c)->u64;
    build_sublink(_a,_b,_c)->u64;
    build_sum_of_expr(_a,_b,_c)->u64;
    build_tle(_a,_b,_c)->u64;
    build_var(_a,_b,_c)->u64;
    expr_aggs_count_zero(_a)->[u64;4];
    expr_aggs_lvl(_a,_b)->u64;
    expr_ands_explicit(_a)->u64;
    expr_ands_implicit(_a)->u64;
    expr_and_qual(_a,_b)->u64;
    expr_call1_datum(_a,_b)->u64;
    expr_call2_bool(_a,_b,_c)->u64;
    expr_check_int()->();
    expr_coll_det(_a)->u64;
    expr_conjuncts(_a)->u64;
    expr_const_eq(_a,_b)->[u64;4];
    expr_copy(_a)->u64;
    expr_eq_compat(_a,_b)->u64;
    expr_eval_const(_a,_b)->u64;
    expr_fix_opfuncids(_a)->();
    expr_func_name_kind(_a)->[u64;4];
    expr_func_props(_a)->[u64;4];
    expr_has_outer_vars(_a,_b)->u64;
    expr_has_sublink(_a)->u64;
    expr_has_winfunc(_a)->u64;
    expr_inc_varlevels(_a,_b,_c)->();
    expr_is_not(_a)->[u64;4];
    expr_is_pg_count(_a)->u64;
    expr_is_simple_arm(_a,_b,_c)->u64;
    expr_key_equality(_a)->[u64;4];
    expr_may_raise(_a)->u64;
    expr_misc_contains(_a)->[u64;4];
    expr_nonnullable(_a)->u64;
    expr_nonstrict(_a)->u64;
    expr_not_clause(_a)->u64;
    expr_one_table_ties(_a,_b)->[u64;4];
    expr_opfam_member(_a,_b,_c)->[u64;4];
    expr_op_meta(_a)->[u64;4];
    expr_op_props(_a,_b,_c)->[u64;4];
    expr_or_clause(_a)->u64;
    expr_pull_varnos(_a,_b,_c)->u64;
    expr_pull_var_clause(_a,_b)->[u64;4];
    expr_query_raises(_a,_b)->[u64;4];
    expr_rel_props(_a)->[u64;4];
    expr_ret_set(_a)->u64;
    expr_rpg_list_props(_a,_b)->[u64;4];
    expr_sgc_expr(_a,_b)->u64;
    expr_str_eq(_a,_b)->u64;
    expr_tle_by_resno(_a,_b)->u64;
    expr_tlist_member(_a,_b)->u64;
    expr_typecache(_a)->[u64;4];
    expr_type_eq_image(_a,_b)->[u64;4];
    expr_ungroup(_a,_b)->u64;
    expr_vars_lvl(_a,_b)->u64;
    expr_volatile(_a)->u64;
    expr_win_isolates_key(_a,_b,_c)->u64;
    pg_list_append(_a,_b)->u64;
    pg_list_concat(_a,_b)->u64;
    pg_list_copy(_a)->u64;
    pg_list_copy_tail(_a,_b)->u64;
    pg_list_make1(_a)->u64;
    pg_list_make2(_a,_b)->u64;
    pg_list_make3(_a,_b,_c)->u64;
    pg_list_member(_a,_b)->u64;
    pg_list_member_int(_a,_b)->u64;
    pg_list_member_ptr(_a,_b)->u64;
    pg_list_nth_int(_a,_b)->u64;
    pg_list_nth_oid(_a,_b)->u64;
    pg_list_set_nth(_a,_b,_c)->();
    read_aggref(_a)->[u64;4];
    read_aggref2(_a)->[u64;4];
    read_args(_a)->[u64;4];
    read_bool(_a)->[u64;4];
    read_booltest(_a)->[u64;4];
    read_case(_a)->[u64;4];
    read_casewhen(_a)->[u64;4];
    read_cte(_a)->[u64;4];
    read_dist_saop(_a)->[u64;4];
    read_from(_a)->[u64;4];
    read_func(_a)->[u64;4];
    read_interval(_a)->[u64;4];
    read_join(_a)->[u64;4];
    read_nulltest(_a)->[u64;4];
    read_op_flags(_a)->[u64;4];
    read_param(_a)->[u64;4];
    read_relabel(_a)->[u64;4];
    read_rinfo(_a)->[u64;4];
    read_rowcmp(_a)->[u64;4];
    read_rowcmp_coll(_a)->[u64;4];
    read_rtref(_a)->[u64;4];
    read_setop(_a)->[u64;4];
    read_setop2(_a)->[u64;4];
    read_sgc(_a)->[u64;4];
    read_sjinfo(_a)->[u64;4];
    read_sublink(_a)->[u64;4];
    read_subplan(_a)->[u64;4];
    read_subplan_test(_a)->[u64;4];
    read_tle(_a)->[u64;4];
    read_var(_a)->[u64;4];
    read_var2(_a)->[u64;4];
    read_winclause(_a,_b)->[u64;4];
    read_winfunc(_a)->[u64;4];
    set_agg_args(_a,_b,_c)->();
    set_agg_filter(_a,_b,_c)->();
    set_cte_query(_a,_b)->();
    set_join_larg(_a,_b,_c)->();
    set_join_quals(_a,_b,_c)->();
    set_op_args(_a,_b)->();
    set_phv_clear_nulling(_a)->();
    set_q_flags(_a,_b,_c)->();
    set_q_fromlist(_a,_b)->();
    set_q_having(_a,_b)->();
    set_q_quals(_a,_b)->();
    set_q_rtable(_a,_b)->();
    set_q_setop(_a,_b)->();
    set_q_tlist(_a,_b)->();
    set_rte_groupexprs(_a,_b)->();
    set_rte_subq(_a,_b)->();
    set_sl_fields(_a,_b,_c)->();
    set_tle_expr(_a,_b,_c)->();
    set_var_no_att(_a,_b,_c)->();
    set_var_nulling(_a,_b)->();
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        _c: u64,
        d: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
    ) -> Result<[u64; 4], Self::Error> {
        Ok(self.ext_map.get(&(op, a, b, d)).copied().unwrap_or([0; 4]))
    }

    fn mutate_children(&self, node: u64, _new_children: &[u64]) -> Result<u64, Self::Error> {
        Ok(node)
    }
}

#[test]
fn adaptive_threshold_and_forced_scan_work() {
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 50.0),
        None
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 110.0),
        Some(5)
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 60.5),
        Some(1)
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 0.001, 5000.0),
        None
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 0.0, 500.0),
        None
    );

    let inside = compute_forced_scan_work(25.0, 15.0, 10.0, true);
    assert!((inside - (5.0 * 1e6 + 10.0)).abs() < 1e-6);
    let outside = compute_forced_scan_work(30.0, 5.0, 10.0, false);
    assert!((outside - (5.0 * 1e6 + 15.0)).abs() < 1e-6);
}

#[test]
fn like_escape_handles_wildcards_and_backslashes() {
    assert_eq!(escape_like_infix(b"abc"), b"%abc%");
    assert_eq!(escape_like_infix(b"a%b_c\\d"), b"%a\\%b\\_c\\\\d%");
    assert_eq!(escape_like_infix(b""), b"%%");
}

#[test]
fn ordered_copy_costs_respects_force_scale_and_floors_total() {
    let (st, tot) = ordered_copy_costs(100.0, 160.0, 170.0, 1000.0, 10.0, 0.01, 1.0);
    assert!((st - 150.0).abs() < 1e-9);
    assert!((tot - 150.0).abs() < 1e-9);

    let (st_f, tot_f) = ordered_copy_costs(100.0, 150.0, 200.0, 100.0, 0.0, 0.01, 1e-6);
    assert!((st_f - (100.0 + 50.0 * 1e-6)).abs() < 1e-12);
    assert!((tot_f - (100.0 + 99.0 * 1e-6)).abs() < 1e-12);
}

#[test]
fn topn_rows_cost_and_sizing_formulas() {
    assert!(window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x100
    ));
    assert!(window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x02 | 0x400
    ));
    assert!(!window_is_whole_set(
        true,
        false,
        false,
        false,
        0x20 | 0x100
    ));
    assert!(!window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x100 | 0x08000
    ));

    let normal = topn_heap_cost(false, 0.0025, 15.0, 1000.0);
    let worst = topn_heap_cost(true, 0.0025, 15.0, 1000.0);
    assert!(worst > normal * 2.0);

    let (b, k, p, t) = topn_rows_sizing(20, 1000.0, 5.0, false, 10.0);
    assert_eq!((b, k, p, t), (20.0, 20.0, 15.0, 0.0));
    let (bt, kt, pt, tt) = topn_rows_sizing(20, 1000.0, 5.0, true, 10.0);
    assert_eq!((bt, kt, pt, tt), (20.0, 120.0, 15.0, 100.0));

    let (scan, st, tot) = topn_rows_path_prices(
        10.0, 4.0, 0.5, true, 5.0, 3.0, 0.1, 20.0, 30.0, 1.0, 0.01, 0.01, 2.0, 4.0, 6.0,
    );
    assert!((scan - 22.0).abs() < 1e-9);
    assert!((st - 26.0).abs() < 1e-9);
    assert!((tot - (22.0 + 0.02 * 30.0 + 2.0 + 6.0)).abs() < 1e-9);

    let (fr, fi) = topn_incremental_sort_first_input(10.0, 110.0, 100.0, 25.0);
    assert!((fr - 25.0).abs() < 1e-9);
    assert!((fi - 35.0).abs() < 1e-9);
}

#[test]
fn date_shift_recognizes_add_sub_and_day_shifts() {
    let mut h = MockHost::new();
    let base = 10u64;
    let delta = 11u64;
    let op_add = 12u64;
    let op_sub = 13u64;
    let args_add = h.add_list(vec![base, delta]);
    let args_sub = h.add_list(vec![base, delta]);
    h.tags.insert(base, PT_TAG_VAR);
    h.tags.insert(delta, PT_TAG_CONST);
    h.tags.insert(op_add, PT_TAG_OP);
    h.tags.insert(op_sub, PT_TAG_OP);
    h.expr_type.insert(base, (PT_OID_DATE, -1, 0));
    h.expr_type.insert(op_add, (PT_OID_DATE, -1, 0));
    h.expr_type.insert(op_sub, (PT_OID_DATE, -1, 0));
    h.node_get
        .insert((delta, "read_const"), [PT_OID_INT4, u64::MAX, 0, 7]);
    h.node_get
        .insert((op_add, "read_op"), [100, 1001, PT_OID_DATE, args_add]);
    h.node_get
        .insert((op_sub, "read_op"), [101, 1002, PT_OID_DATE, args_sub]);
    h.date_kinds.insert(1001, PT_DATE_OP_PLI);
    h.date_kinds.insert(1002, PT_DATE_OP_MII);

    assert_eq!(union_date_shift_day(&h, op_add).unwrap(), Some((base, 7)));
    assert_eq!(union_date_shift_day(&h, op_sub).unwrap(), Some((base, -7)));

    let mut out = [0u64; 4];
    run_plan_tail_entry(PT_ENTRY_DATE_SHIFT_DAY, &h, &[op_add], &mut out).unwrap();
    assert_eq!(out[0], 1);
    assert_eq!(out[1], base);
    assert_eq!(out[2] as i64, 7);

    let (b, shifts) = union_day_shifts(&h, &[base, op_add, op_sub])
        .unwrap()
        .unwrap();
    assert_eq!(b, base);
    assert_eq!(shifts.len(), 3);
}

#[test]
fn path_hooks_gather_detection_and_serial_input_selection() {
    let mut h = MockHost::new();
    let gather = 10u64;
    let sort_over_gather = 11u64;
    let plain_scan = 12u64;
    let slow_serial = 13u64;

    h.tags.insert(gather, PT_TAG_GATHER_PATH);
    h.tags.insert(sort_over_gather, PT_TAG_SORT_PATH);
    h.tags.insert(plain_scan, PT_TAG_OTHER);
    h.tags.insert(slow_serial, PT_TAG_OTHER);

    h.ext_map
        .insert((1, sort_over_gather, 0, 1), [gather, 0, 0, 0]);
    h.ext_map.insert((1, sort_over_gather, 1, 1), [7, 0, 0, 0]);
    h.ext_map.insert((1, plain_scan, 1, 1), [7, 0, 0, 0]);
    h.ext_map.insert((1, slow_serial, 1, 1), [7, 0, 0, 0]);
    h.ext_map
        .insert((1, plain_scan, slow_serial, 2), [(-1i64) as u64, 0, 0, 0]);
    h.ext_map
        .insert((1, slow_serial, plain_scan, 2), [1, 0, 0, 0]);

    assert!(subpath_has_gather(&h, sort_over_gather).unwrap());
    assert!(!subpath_has_gather(&h, plain_scan).unwrap());

    let mut out = [0u64; 2];
    run_plan_tail_entry(
        PT_ENTRY_SUBPATH_HAS_GATHER,
        &h,
        &[sort_over_gather],
        &mut out,
    )
    .unwrap();
    assert_eq!(out[0], 1);

    let pl = h.add_list(vec![sort_over_gather, slow_serial, plain_scan]);
    assert_eq!(
        serial_input_path(&h, sort_over_gather, pl).unwrap(),
        plain_scan
    );
}

#[test]
fn placeholder_unwrap_and_nulled_detection() {
    let mut h = MockHost::new();
    let root = 1u64;
    let inner_var = 20u64;
    let phv_clean = 21u64;
    let phv_nulled = 22u64;

    h.tags.insert(inner_var, PT_TAG_VAR);
    h.tags.insert(phv_clean, PT_TAG_PHV);
    h.tags.insert(phv_nulled, PT_TAG_PHV);
    h.node_get
        .insert((phv_clean, "read_phv"), [inner_var, 1, 0, 0]);
    h.node_get
        .insert((phv_nulled, "read_phv"), [inner_var, 1, 5, 0]);
    h.expr_type.insert(phv_clean, (PT_OID_INT4, -1, 0));

    h.ext_map.insert((1, root, phv_clean, 1), [0, 0, 0, 0]);
    h.ext_map.insert((1, root, phv_nulled, 1), [5, 0, 0, 0]);
    h.ext_map
        .insert((1, root, 0, 3), [h.add_list(Vec::new()), 0, 0, 0]);

    assert_eq!(
        run_placeholder_unwrap(&h, root, phv_clean).unwrap(),
        inner_var
    );
    assert_eq!(
        run_placeholder_unwrap(&h, root, phv_nulled).unwrap(),
        phv_nulled
    );
    assert!(!run_nulled_placeholder(&h, phv_clean, root).unwrap());
    assert!(run_nulled_placeholder(&h, phv_nulled, root).unwrap());

    let mut out = [0u64; 2];
    run_plan_tail_entry(PT_ENTRY_PH_NULLED, &h, &[phv_nulled, root], &mut out).unwrap();
    assert_eq!(out[0], 1);

    let replaced = below_join_as_null(&h, phv_clean).unwrap();
    assert_ne!(replaced, phv_clean);
}
