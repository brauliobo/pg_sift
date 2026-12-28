//! Planner expression helpers.

#![cfg(feature = "host-pg")]

use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::invoke;
use crate::plan::host::rewrite::throwing;
use core::ffi::{CStr, c_char, c_void};
use sift_abi::PgList;
use sift_pg_base::zero::FromZeros;

use sift_host::SiftError;
use sift_planner::analytical_plan::is_pg_count_agg;

use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::hooks::{sift_agg_pgexpr_item, sift_agg_preagg_has_elem_distinct};
use crate::plan::abi::rewrite::{
    CAggPlan, QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE, QTW_IGNORE_RT_SUBQUERIES, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_NESTLOOP as TAG_NESTLOOP, REWRITE_TAG_PHV as TAG_PHV,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_RTR as TAG_RTR,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN,
    REWRITE_TAG_VAR as TAG_VAR, SAGG_J_LEFT_EQUI, SAGG_SRC_ELEM, SVD_PG_EXPR, TAG_BOOL_EXPR,
    TAG_GROUPING_FUNC, TAG_SETOP, TYPECACHE_EQ_OPR, TYPECACHE_HASH_PROC, TYPECACHE_LT_OPR,
};
use crate::plan::bridge::pg::{
    bms_is_empty, bms_union, copy_object, expr_type_mod_coll, lappend, list_len, list_make1,
    list_make1_oid, list_nth, list_to_vec, make_arg_list, make_from_expr, make_null_const,
    make_rtr, rt_fetch, rte_kids, run_pg, tag_of,
};
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

pub fn base_type_oid(oid: u32) -> Result<u32, SiftError> {
    if oid == 0 {
        return Ok(0);
    }
    let bt = crate::plan::host::pg::type_base(oid)? as u32;
    Ok(if bt == 0 { oid } else { bt })
}

pub fn coll_det(coll: u32) -> Result<bool, SiftError> {
    if coll == 0 || coll == 100 || coll == 950 {
        return Ok(true);
    }
    Ok(crate::plan::host::rewrite::catalog::deterministic(u64::from(coll))? != 0)
}

pub fn make_simple_agg(
    fnoid: u32,
    argtype: u32,
    arg: u64,
    filter: u64,
    star: bool,
) -> Result<u64, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())?;
    let rettype = crate::plan::host::rewrite::catalog::function_info(u64::from(fnoid))?.2 as u32;
    let tr_out = crate::plan::host::rewrite::catalog::lookup_aggregate(u64::from(fnoid))?;
    let transtype = if tr_out.0 != 0 { tr_out.1 as u32 } else { 0 };
    let inputcollid = if arg != 0 {
        expr_type_mod_coll(arg as usize as *mut sift_abi::PgNode)?.2
    } else {
        0
    };
    let argtypes = if star { 0 } else { list_make1_oid(argtype)? };
    let args = if star {
        core::ptr::null_mut::<c_void>()
    } else {
        make_arg_list(arg)?.cast()
    };
    set::agg_function(a, u64::from(fnoid), u64::from(rettype));
    set::agg_transition(a, u64::from(transtype), u64::from(star));
    set::agg_collations(a, 0, u64::from(inputcollid));
    set::agg_types(a, argtypes, 0);
    set::agg_args(a, args.cast());
    set::agg_filter(a, filter);
    set::agg_location(a, 0, (-1i64) as u64);
    set::agg_numbers(a, (-1i64) as u64, (-1i64) as u64);
    Ok(a as usize as u64)
}

pub fn case_when_impl(cond: u64, e: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(e)?;
    crate::plan::bridge::pg::make_case_when_node(
        cond,
        e as usize as u64,
        make_null_const(typ, tm, coll)?,
        typ,
        coll,
    )
}

pub fn make_query_impl(
    rtable: *mut sift_abi::PgNode,
    perminfos: u64,
    from: *mut sift_abi::PgNode,
    quals: u64,
    tlist: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let q = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())?;
    // CMD_SELECT = 1, QSRC_ORIGINAL = 0
    set::source(q, 0);
    set::can_set_tag(q, 1);
    set::rtable(q, rtable);
    set::permissions(q, perminfos);
    set::jointree(q, make_from_expr(from, quals)?);
    set::target_list(q, tlist);
    // Query.commandType is already 0 (CMD_UNKNOWN) on palloc0; set CMD_SELECT via helper?
    // Wait: Query.commandType needs CMD_SELECT = 1! Let's check: op 13 sets querySource; let's set commandType=CMD_SELECT via op 5 c=5!
    set::command_type(q, 1);
    Ok(q)
}

pub fn single_rel_query_impl(
    rte: *mut sift_abi::PgNode,
    perminfos: *mut sift_abi::PgNode,
    quals: u64,
    tlist: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    make_query_impl(
        list_make1(rte)?,
        (perminfos) as usize as u64,
        list_make1(make_rtr(1)? as usize as *mut sift_abi::PgNode)?,
        quals,
        tlist,
    )
}

pub fn sort_clause_impl(
    q: *mut sift_abi::PgNode,
    tle: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let expr = read::tle_expr(tle).cast::<sift_abi::PgNode>();
    let typ = expr_type_mod_coll(expr)?.0;
    let tc1 = crate::plan::host::rewrite::catalog::type_cache(
        u64::from(typ),
        (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64,
    )?;
    let tc2 = crate::plan::host::rewrite::catalog::pg_try_cat_type_cache(
        u64::from(typ),
        (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64,
    )?;
    let (eq_opr, lt_opr, hash_proc) = (tc1.0 as u32, tc1.1 as u32, tc2.0 as u32);
    if lt_opr == 0 || eq_opr == 0 {
        return Ok(core::ptr::null_mut());
    }
    let sgc = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())?;
    let tl = read::query_target_list(q).cast::<sift_abi::PgNode>();
    let sref = throwing::assign_group_ref(tle, tl)? as u32;
    set::sort_operators(
        sgc,
        u64::from(sref),
        u64::from(eq_opr) | (u64::from(lt_opr) << 32),
    );
    set::hashable(sgc, u64::from(hash_proc != 0));
    Ok(sgc)
}

pub fn add_sort_clause_impl(
    tle: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgNode,
    need_lt: bool,
) -> Result<u64, SiftError> {
    let expr = read::tle_expr(tle).cast::<sift_abi::PgNode>();
    let typ = expr_type_mod_coll(expr)?.0;
    let ops =
        crate::plan::host::rewrite::catalog::sort_operators(u64::from(typ), u64::from(need_lt))?;
    let sref = throwing::assign_group_ref(tle, tlist)? as u32;
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}

pub fn plain_var_impl(mut n: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    while !n.is_null() {
        let t = tag_of(n);
        if t == TAG_RELABEL {
            n = nodes::relabel(n)[0] as usize as *mut sift_abi::PgNode;
        } else if t == TAG_PHV && bms_is_empty(nodes::placeholder(n)[2]) {
            n = nodes::placeholder(n)[0] as usize as *mut sift_abi::PgNode;
        } else {
            break;
        }
    }
    if !n.is_null() && tag_of(n) == TAG_VAR && (nodes::var(n)[2] as u32) == 0 {
        n
    } else {
        core::ptr::null_mut::<c_void>().cast()
    }
}

pub fn has_outer_vars_impl(n: *mut sift_abi::PgNode, allowed: i32) -> Result<bool, SiftError> {
    struct OuterVarsVisitor {
        depth: i32,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for OuterVarsVisitor {
        #[inline(always)]
        fn visit(&mut self, node: u64) -> Result<WalkCtrl, SiftError> {
            let found = match tag_of(node as usize as *mut sift_abi::PgNode) {
                TAG_VAR => {
                    crate::plan::host::client::read::var_levelsup(
                        node as usize as *const sift_abi::PgNode,
                    ) as i32
                        > self.depth
                }
                TAG_AGGREF => {
                    crate::plan::host::client::read::agg_levelsup(
                        node as usize as *const sift_abi::PgNode,
                    ) as i32
                        > self.depth
                }
                TAG_GROUPING_FUNC => {
                    nodes::grouping_function(node as usize as *mut sift_abi::PgNode)[1] as i32
                        > self.depth
                }
                TAG_PHV => {
                    nodes::placeholder(node as usize as *mut sift_abi::PgNode)[3] as i32
                        > self.depth
                }
                TAG_QUERY => {
                    return Ok(if walk(node, self.depth + 1, true)? {
                        WalkCtrl::Stop
                    } else {
                        WalkCtrl::Skip
                    });
                }
                _ => false,
            };
            Ok(if found {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Recurse
            })
        }
    }
    fn walk(n: u64, depth: i32, query: bool) -> Result<bool, SiftError> {
        let flags = query.then_some(QTW_IGNORE_JOINALIASES);
        crate::plan::cte::tree_walk::deep_walk_with(n, flags, 0, true, OuterVarsVisitor { depth })
    }
    walk(n as usize as u64, allowed, tag_of(n) == TAG_QUERY)
}

pub fn query_is_simple_arm_impl(
    q: *mut sift_abi::PgNode,
    expect_aggs: bool,
    allow_sublinks: bool,
) -> bool {
    if q.is_null() {
        return false;
    }
    let f = nodes::query(q)[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    b(0) && !b(8)
        && b(1) == expect_aggs
        && (allow_sublinks || !b(2))
        && !b(9)
        && !b(10)
        && !b(11)
        && !b(3)
        && !b(4)
        && !b(12)
        && !b(13)
        && !b(14)
        && !b(15)
        && !b(16)
        && !b(17)
        && !b(6)
        && !b(7)
}

pub fn is_pg_count_agg_impl(a: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    let fnoid = a0[0] as u32;
    let level = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let variadic = ((a1[3] >> 25) & 1) != 0;
    let has_direct = ((a1[3] >> 26) & 1) != 0;
    let fi = crate::plan::host::rewrite::catalog::function_info(u64::from(fnoid))?;
    let name_ptr = fi.0 as usize as *mut sift_abi::PgNode;
    let ns = fi.1 as u32;
    let name = if name_ptr.is_null() {
        None
    } else {
        // SAFETY: `get_func_name` returns a valid C string.
        unsafe { CStr::from_ptr(name_ptr.cast::<c_char>()) }
            .to_str()
            .ok()
    };
    Ok(is_pg_count_agg(
        level, is_norm, has_direct, variadic, ns, name,
    ))
}

#[derive(Debug)]
pub struct CollectUnionArmsImplArgs<'a0> {
    pub sq: *mut sift_abi::PgNode,
    pub node: *mut sift_abi::PgNode,
    pub want_all: bool,
    pub rej_sb: bool,
    pub max_arms: i32,
    pub arm_ok_fn: *mut sift_abi::PgNode,
    pub arm_ok_arg: *mut sift_abi::PgNode,
    pub refs: &'a0 mut *mut sift_abi::PgNode,
}
pub fn collect_union_arms_impl(
    CollectUnionArmsImplArgs {
        sq,
        node,
        want_all,
        rej_sb,
        max_arms,
        arm_ok_fn,
        arm_ok_arg,
        refs,
    }: CollectUnionArmsImplArgs<'_>,
) -> Result<bool, SiftError> {
    sift_pg_base::pg::error::check_interrupts()?;
    let t = tag_of(node);
    if t == TAG_RTR {
        if max_arms > 0 && list_len(*refs) >= max_arms {
            return Ok(false);
        }
        let rti = read::range_index(node) as u32;
        let rte = rt_fetch(rti, read::query_rtable(sq).cast())?.cast::<core::ffi::c_void>();
        let r0 = nodes::rte(rte.cast())[0];
        let rkind = r0 & 0xFF;
        let sb = ((r0 >> 18) & 1) != 0;
        let sub = nodes::rte_source(rte.cast())[0] as usize as *mut sift_abi::PgNode;
        if rkind != 2 || (rej_sb && sb) {
            return Ok(false);
        }
        if !arm_ok_fn.is_null()
            && invoke::bool_ptr_ptr_ptr(arm_ok_fn, rte.cast(), sub, arm_ok_arg)? == 0
        {
            return Ok(false);
        }
        *refs = lappend(*refs, (node) as usize as u64)?;
        return Ok(true);
    }
    if t != TAG_SETOP {
        return Ok(false);
    }
    let so = nodes::set_operation(node);
    let is_union = (so[0] & 0xFF) == 1;
    let is_all = ((so[0] >> 8) & 1) != 0;
    Ok(is_union
        && is_all == want_all
        && collect_union_arms_impl(CollectUnionArmsImplArgs {
            sq,
            node: so[1] as usize as *mut sift_abi::PgNode,
            want_all,
            rej_sb,
            max_arms,
            arm_ok_fn,
            arm_ok_arg,
            refs,
        })?
        && collect_union_arms_impl(CollectUnionArmsImplArgs {
            sq,
            node: so[2] as usize as *mut sift_abi::PgNode,
            want_all,
            rej_sb,
            max_arms,
            arm_ok_fn,
            arm_ok_arg,
            refs,
        })?)
}

pub fn ungroup_expr_impl(
    q: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    if q.is_null() || ((nodes::query(q)[0] >> 23) & 1) == 0 {
        return Ok(n as usize as u64);
    }
    let rtable = read::query_rtable(q).cast::<sift_abi::PgNode>();
    let mut rti = 0u32;
    let mut exprs = core::ptr::null_mut::<core::ffi::c_void>();
    for rte in list_to_vec(rtable.cast())? {
        rti += 1;
        if (nodes::rte(rte as usize as *mut sift_abi::PgNode)[0] & 0xFF) == 7 {
            exprs = (nodes::rte_join(rte as usize as *mut sift_abi::PgNode)[2] as usize
                as *mut sift_abi::PgNode)
                .cast();
            break;
        }
    }
    if exprs.is_null() {
        return Ok(n as usize as u64);
    }
    let mut depth = 0i32;
    mut_tree_with_depth(n, &mut depth, &|nd, d| {
        let v = nodes::var(nd as usize as *mut sift_abi::PgNode);
        if (v[2] as u32 as i32) == d && (v[0] as u32) == rti {
            let att = v[1] as i64 as i32;
            let r = copy_object(list_nth(exprs.cast(), att - 1)?.cast())?;
            let _ = throwing::increment_levels(r, d as i64 as u64, 0)?;
            return Ok(Some(r));
        }
        Ok(None)
    })
}

pub fn mut_tree_with_depth<F>(
    n: *mut sift_abi::PgNode,
    depth: &mut i32,
    on_var: &F,
) -> Result<u64, SiftError>
where
    F: Fn(*mut sift_abi::PgNode, i32) -> Result<Option<u64>, SiftError>,
{
    if n.is_null() {
        return Ok(0);
    }
    crate::plan::cte::tree::mutate_expr(n, &mut |x| {
        mut_var_or_query_step(x as usize as *mut sift_abi::PgNode, depth, on_var)
    })
}

fn mut_var_or_query_step<F>(
    x: *mut sift_abi::PgNode,
    depth: &mut i32,
    on_var: &F,
) -> Result<Option<u64>, SiftError>
where
    F: Fn(*mut sift_abi::PgNode, i32) -> Result<Option<u64>, SiftError>,
{
    let t = tag_of(x);
    if t == TAG_VAR {
        return on_var(x, *depth);
    }
    if t == TAG_QUERY {
        *depth += 1;
        let res = crate::plan::cte::tree::mutate_query(x, 0, &mut |c| {
            mut_var_or_query_step(c as usize as *mut sift_abi::PgNode, depth, on_var)
        });
        *depth -= 1;
        return Ok(Some(res?));
    }
    Ok(None)
}

pub fn tree_any<F>(n: *mut sift_abi::PgNode, qtw_flags: i32, pred: &F) -> Result<bool, SiftError>
where
    F: Fn(*mut sift_abi::PgNode, u64) -> bool,
{
    if n.is_null() {
        return Ok(false);
    }
    let t = tag_of(n);
    if pred(n, t) {
        return Ok(true);
    }
    let mut visit = |x: u64| -> Result<crate::plan::cte::tree::WalkCtrl, SiftError> {
        let xt = tag_of(x as usize as *mut sift_abi::PgNode);
        if pred(x as usize as *mut sift_abi::PgNode, xt) {
            return Ok(crate::plan::cte::tree::WalkCtrl::Stop);
        }
        if xt == TAG_QUERY && x as usize as *mut sift_abi::PgNode != n {
            if tree_any(x as usize as *mut sift_abi::PgNode, qtw_flags, pred)? {
                return Ok(crate::plan::cte::tree::WalkCtrl::Stop);
            }
            return Ok(crate::plan::cte::tree::WalkCtrl::Skip);
        }
        Ok(crate::plan::cte::tree::WalkCtrl::Recurse)
    };
    if t == TAG_QUERY {
        crate::plan::cte::tree::walk_query(n, qtw_flags as u64, false, &mut visit)
    } else {
        crate::plan::cte::tree::walk_expr(n as usize as u64, false, &mut visit)
    }
}
pub unsafe fn group_exprs_ptr(q: *const sift_pg_sys::Query) -> *mut *mut sift_pg_sys::List {
    use crate::plan::host::fields::FD_RANGETBLENTRY_GROUPEXPRS;
    use sift_pg_sys as pg;
    unsafe {
        let table = pg::pg_query_rtable(q);
        for index in 0..pg::pg_list_len(table) {
            let rte = pg::pg_list_nth_ptr::<sift_abi::PgNode>(table, index)
                .unwrap()
                .cast::<pg::RangeTblEntry>();
            if pg::pg_rte_kind(rte) == pg::pg_layout().sift_rte_group {
                return pg::pg_ap_field(FD_RANGETBLENTRY_GROUPEXPRS)
                    .addr(rte.cast())
                    .cast();
            }
        }
    }
    core::ptr::null_mut()
}

pub fn add_nulling_relids_impl(
    q: *mut sift_abi::PgNode,
    target_rti: u32,
    added: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut depth = 0i32;
    let on_var = |n: *mut sift_abi::PgNode, d: i32| -> Result<Option<u64>, SiftError> {
        let v = copy_object(n)?;
        let v0 = nodes::var(v as usize as *mut sift_abi::PgNode);
        if (v0[2] as u32 as i32) == d && (v0[0] as u32) == target_rti {
            let nr = read::var_nulling(v as usize as *mut sift_abi::PgNode);
            set::var_nulling(v, bms_union(nr.cast(), added)?);
        }
        Ok(Some(v))
    };
    let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
    let _ = crate::plan::cte::tree::mutate_query(q, flags as u64, &mut |x| {
        mut_var_or_query_step(x as usize as *mut sift_abi::PgNode, &mut depth, &on_var)
    })?;
    Ok(())
}

pub fn col_only_elem_slot0_impl(
    spec: *const CSiftAggSpec,
    c: *const CSiftAggCol,
    reject_empty: bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller passes valid `spec` and `c`.
    let (sp, col) = unsafe { (&*spec, &*c) };
    if col.derive == 0 {
        return Ok(col.src == SAGG_SRC_ELEM && col.slot == 0);
    }
    let d = &sp.derive[(col.derive - 1) as usize];
    if d.kind != SVD_PG_EXPR {
        for i in 0..d.ncond as usize {
            if !col_only_elem_slot0_impl(spec, &raw const d.cond[i], reject_empty)? {
                return Ok(false);
            }
        }
        return col_only_elem_slot0_impl(spec, &raw const d.src, reject_empty);
    }
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    let _ = invoke::void_ptr_ptr_ptr(
        sift_agg_pgexpr_item as *mut sift_abi::PgNode,
        spec.cast_mut().cast(),
        core::ptr::from_ref(d).cast_mut().cast(),
        (&raw mut it).cast(),
    )?;
    if reject_empty && it.nin == 0 {
        return Ok(false);
    }
    for i in 0..it.nin as usize {
        if !col_only_elem_slot0_impl(spec, &raw const it.col[i], reject_empty)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn mapped_distinct_cells_impl(p: *const CAggPlan) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ap = &*p;
        if !ap.xseed.is_null() {
            let x = &*ap.xseed;
            for d in 0..x.ndims as usize {
                for k in 0..x.dim[d].nkeys as usize {
                    if x.dim[d].fsrc[k] == SAGG_SRC_ELEM {
                        if (x.elem.r#fn == SAGG_E_EACH || x.elem.r#fn == SAGG_E_EACH_TEXT)
                            && x.dim[d].mode == SAGG_J_LEFT_EQUI
                        {
                            return Ok(invoke::bool_ptr(
                                sift_agg_preagg_has_elem_distinct as *mut sift_abi::PgNode,
                                ap.rel.cast(),
                            )? != 0);
                        }
                        return Ok(true);
                    }
                }
            }
        }
        for i in 0..ap.spec.nkeys as usize {
            let key_p = ap.spec.key.add(i);
            if col_only_elem_slot0_impl(&raw const ap.spec, key_p, true)? {
                return Ok(false);
            }
        }
        Ok(invoke::bool_ptr(
            sift_agg_preagg_has_elem_distinct as *mut sift_abi::PgNode,
            ap.rel.cast(),
        )? != 0)
    }
}

fn stmt_walk_plan(
    p: *mut sift_abi::PgNode,
    in_nl_inner: bool,
    visit_fn: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    is_pred: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    sift_pg_base::pg::error::check_interrupts()?;
    let act = if is_pred {
        if invoke::bool_ptr_ptr(visit_fn, p, arg)? != 0 {
            2
        } else {
            0
        }
    } else {
        invoke::u32_ptr_bool_ptr(visit_fn, p, u64::from(in_nl_inner), arg)?
    };
    if act != 0 {
        return Ok(act == 2);
    }
    let p1 = nodes::scan(p.cast());
    for &c in crate::plan::host::client::ptr_list_slice(p1[1] as usize as *const _) {
        if stmt_walk_plan(
            c as usize as *mut sift_abi::PgNode,
            in_nl_inner,
            visit_fn,
            arg,
            is_pred,
        )? {
            return Ok(true);
        }
    }
    if tag_of(p) == TAG_SUBQUERY_SCAN
        && stmt_walk_plan(
            p1[2] as usize as *mut sift_abi::PgNode,
            in_nl_inner,
            visit_fn,
            arg,
            is_pred,
        )?
    {
        return Ok(true);
    }
    let p0 = nodes::plan(p.cast());
    Ok(stmt_walk_plan(
        p0[0] as usize as *mut sift_abi::PgNode,
        in_nl_inner,
        visit_fn,
        arg,
        is_pred,
    )? || stmt_walk_plan(
        p0[1] as usize as *mut sift_abi::PgNode,
        in_nl_inner || tag_of(p) == TAG_NESTLOOP,
        visit_fn,
        arg,
        is_pred,
    )?)
}

pub fn stmt_walk_impl(
    stmt: *mut sift_abi::PgNode,
    visit_fn: *mut sift_abi::PgNode,
    arg: u64,
    is_pred: bool,
) -> Result<bool, SiftError> {
    let s = nodes::planned_statement(stmt);
    if stmt_walk_plan(
        s[0].cast(),
        false,
        visit_fn,
        arg as usize as *mut sift_abi::PgNode,
        is_pred,
    )? {
        return Ok(true);
    }
    for &sp in crate::plan::host::client::ptr_list_slice(s[1].cast_const()) {
        if stmt_walk_plan(
            sp as usize as *mut sift_abi::PgNode,
            false,
            visit_fn,
            arg as usize as *mut sift_abi::PgNode,
            is_pred,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn collect_node_tag(
    n: *mut sift_abi::PgNode,
    target: u64,
    query_flags: Option<i32>,
    out: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    struct TagCollector<'a> {
        target: u64,
        out: &'a mut *mut sift_abi::PgNode,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for TagCollector<'_> {
        #[inline(always)]
        fn visit(&mut self, node: u64) -> Result<WalkCtrl, SiftError> {
            let tag = tag_of(node as usize as *mut sift_abi::PgNode);
            if tag == self.target {
                *self.out = lappend(*self.out, node)?;
                return Ok(WalkCtrl::Skip);
            }
            Ok(if tag == TAG_QUERY {
                WalkCtrl::Skip
            } else {
                WalkCtrl::Recurse
            })
        }

        #[inline(always)]
        fn visit_tagged(&mut self, node: u64, ast: u8) -> Result<WalkCtrl, SiftError> {
            let hit = match self.target {
                TAG_QUERY => ast == 1,
                TAG_VAR => ast == 6,
                TAG_SUBLINK => ast == 15,
                TAG_AGGREF => ast == 17,
                _ => tag_of(node as usize as *mut sift_abi::PgNode) == self.target,
            };
            if hit {
                *self.out = lappend(*self.out, node)?;
                return Ok(WalkCtrl::Skip);
            }
            Ok(if ast == 1 {
                WalkCtrl::Skip
            } else {
                WalkCtrl::Recurse
            })
        }
    }
    crate::plan::cte::tree_walk::deep_walk_with(
        n as usize as u64,
        query_flags,
        target,
        true,
        TagCollector { target, out },
    )?;
    Ok(())
}

pub unsafe extern "C" fn sift_agg_plain_var(n: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    plain_var_impl(n.cast_mut())
}

pub unsafe extern "C" fn sift_agg_case_when(
    cond: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(0u64, || case_when_impl((cond) as usize as u64, e)) as usize as *mut sift_abi::PgNode
    }
}

pub unsafe extern "C" fn sift_agg_make_query(
    rtable: *mut PgList,
    perminfos: *mut sift_abi::PgNode,
    from: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    tlist: *mut PgList,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(core::ptr::null_mut::<core::ffi::c_void>().cast(), || {
            make_query_impl(
                rtable.cast(),
                (perminfos) as usize as u64,
                from,
                (quals) as usize as u64,
                tlist.cast(),
            )
        })
    }
}

pub unsafe extern "C" fn sift_agg_single_rel_query(
    rte: *mut sift_abi::PgNode,
    perminfos: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    tlist: *mut PgList,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(core::ptr::null_mut::<core::ffi::c_void>().cast(), || {
            single_rel_query_impl(rte, perminfos, (quals) as usize as u64, tlist.cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_sort_clause(
    q: *mut sift_abi::PgNode,
    tle: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(core::ptr::null_mut::<core::ffi::c_void>().cast(), || {
            sort_clause_impl(q, tle)
        })
    }
}

pub unsafe extern "C" fn sift_agg_add_sort_clause(
    tle: *mut sift_abi::PgNode,
    tlist: *mut PgList,
    need_lt: bool,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(0u64, || add_sort_clause_impl(tle, tlist.cast(), need_lt)) as usize
            as *mut sift_abi::PgNode
    }
}

pub unsafe extern "C" fn sift_agg_collect_queries_walker(
    n: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut l = *out;
            collect_node_tag(n, TAG_QUERY, None, &mut l)?;
            *out = l;
            Ok(false)
        })
    }
}

pub fn collect_sublinks_impl(
    n: *mut sift_abi::PgNode,
    mode: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = core::ptr::null_mut::<sift_abi::PgNode>();
    if mode == 1 {
        if !n.is_null() && read::query_has_sub_links(n) == 0 {
            return Ok(out.cast());
        }
        let flags = QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES;
        collect_node_tag(n, TAG_SUBLINK, Some(flags), &mut out)?;
    } else if mode == 2 {
        for k in rte_kids(n, QTW_IGNORE_RT_SUBQUERIES)? {
            collect_node_tag(
                k as usize as *mut sift_abi::PgNode,
                TAG_SUBLINK,
                None,
                &mut out,
            )?;
        }
    } else {
        collect_node_tag(n, TAG_SUBLINK, None, &mut out)?;
    }
    Ok(out.cast())
}

pub unsafe fn sift_agg_query_has_or(q: *const sift_abi::PgNode) -> bool {
    if q.is_null() {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            tree_any(q.cast_mut(), 0, &|n, t| {
                t == TAG_BOOL_EXPR && nodes::boolean(n)[0] == 1
            })
        })
    }
}

pub unsafe fn sift_agg_col_only_elem_slot0(
    spec: *const CSiftAggSpec,
    c: *const CSiftAggCol,
    reject_empty: bool,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || col_only_elem_slot0_impl(spec, c, reject_empty)) }
}
