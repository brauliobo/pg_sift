//! Planner expression helpers.

#![cfg(feature = "host-pg")]

use crate::pg::{NodeOpt, opt_abi, p2u, tagged};
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::rewrite::{set, throwing};
use core::ffi::{c_char, c_void};
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::{Node, pg as sys};

use sift_host::SiftError;
use sift_planner::analytical_plan::is_pg_count_agg;

use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::hooks::sift_agg_preagg_has_elem_distinct;
use crate::plan::abi::rewrite::{
    CAggPlan, QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE,
    QTW_IGNORE_RT_SUBQUERIES, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_PHV as TAG_PHV,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RTR as TAG_RTR, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_VAR as TAG_VAR, SAGG_J_LEFT_EQUI, SAGG_SRC_ELEM, SVD_PG_EXPR, TAG_BOOL_EXPR, TAG_GROUPING_FUNC,
    TYPECACHE_EQ_OPR, TYPECACHE_HASH_PROC, TYPECACHE_LT_OPR,
};
use crate::plan::bridge::pg::{
    bms_union, copy_object, expr_type_mod_coll, list_make1, list_make1_oid, list_nth, make_arg_list, make_from_expr,
    make_null_const, make_rtr, rt_fetch, rte_kids, run_pg, tag_of,
};
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_base::pg::pg_try_call;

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

pub fn make_simple_agg(fnoid: u32, argtype: u32, arg: u64, filter: u64, star: bool) -> Result<u64, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())?;
    let rettype = crate::plan::host::rewrite::catalog::function_info(u64::from(fnoid))?.2 as u32;
    let tr_out = crate::plan::host::rewrite::catalog::lookup_aggregate(u64::from(fnoid))?;
    let transtype = if tr_out.0 != 0 { tr_out.1 as u32 } else { 0 };
    let inputcollid = if arg != 0 {
        expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(arg)) })?.2
    } else {
        0
    };
    let argtypes = if star { 0 } else { list_make1_oid(argtype)? };
    let args = if star { core::ptr::null_mut::<c_void>() } else { crate::pg::node_raw(make_arg_list(arg)?).cast() };
    let agg = crate::pg::required_node(&a)?;
    set::agg_function(agg, u64::from(fnoid), u64::from(rettype));
    set::agg_transition(agg, u64::from(transtype), u64::from(star));
    set::agg_collations(agg, 0, u64::from(inputcollid));
    set::agg_types(agg, argtypes, 0);
    set::agg_args(agg, crate::pg::planner_list(&args.cast()));
    set::agg_filter(agg, filter);
    set::agg_location(agg, 0, (-1i64) as u64);
    set::agg_numbers(agg, (-1i64) as u64, (-1i64) as u64);
    Ok(a as usize as u64)
}

pub fn case_when_impl(cond: u64, e: NodeOpt<'_>) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(e)?;
    crate::plan::bridge::pg::make_case_when_node(cond, p2u(e.as_ptr()), make_null_const(typ, tm, coll)?, typ, coll)
}
pub fn make_query_impl<'a>(
    rtable: PgListRef<'a, Node>,
    perminfos: u64,
    from: NodeOpt<'a>,
    quals: u64,
    tlist: PgListRef<'a, Node>,
) -> Result<PgRef<'a, sys::Query>, SiftError> {
    let raw = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())?;
    let q = unsafe { sift_pg_base::pg::planner::live(raw)? };
    set::source(q, 0);
    set::can_set_tag(q, 1);
    set::rtable(q, rtable.as_ptr().cast());
    set::permissions(q, perminfos);
    set::jointree(q, make_from_expr(from, quals)?.as_ptr());
    set::target_list(q, tlist.as_ptr().cast());
    set::command_type(q, 1);
    Ok(q)
}
pub fn single_rel_query_impl<'a>(
    rte: NodeOpt<'a>,
    perminfos: NodeOpt<'a>,
    quals: u64,
    tlist: PgListRef<'a, Node>,
) -> Result<PgRef<'a, sys::Query>, SiftError> {
    let table = unsafe { PgListRef::from_raw(list_make1(rte.as_ptr())?.cast()) };
    let from = unsafe { PgRef::from_raw(list_make1(crate::pg::node_ptr(make_rtr(1)?))?) };
    make_query_impl(table, p2u(perminfos.as_ptr()), from, quals, tlist)
}
pub fn sort_clause_impl<'a>(q: PgRef<'_, sys::Query>, tle: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let expr = read::tle_expr(tagged(tle).and_then(PgRef::cast)).cast::<PgNode>();
    let typ = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(expr) })?.0;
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
        return Ok(None);
    }
    let sgc = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())?;
    let tl = q.target_list().as_ptr().cast();
    let sref = throwing::assign_group_ref(tle.as_ptr(), tl)? as u32;
    set::sort_operators(
        crate::pg::required_node(&sgc)?,
        u64::from(sref),
        u64::from(eq_opr) | (u64::from(lt_opr) << 32),
    );
    set::hashable(crate::pg::required_node(&sgc)?, u64::from(hash_proc != 0));
    Ok(unsafe { PgRef::from_raw(sgc) })
}

pub fn add_sort_clause_impl(tle: NodeOpt<'_>, tlist: PgListRef<'_, Node>, need_lt: bool) -> Result<u64, SiftError> {
    let expr = read::tle_expr(tagged(tle).and_then(PgRef::cast)).cast::<PgNode>();
    let typ = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(expr) })?.0;
    let ops = crate::plan::host::rewrite::catalog::sort_operators(u64::from(typ), u64::from(need_lt))?;
    let sref = throwing::assign_group_ref(tle.as_ptr(), tlist.as_ptr().cast())? as u32;
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}

/// The column of this query that `node` only relabels.
pub fn plain_var(mut node: PgRef<'_, Node>) -> Option<PgRef<'_, sys::Var>> {
    loop {
        node = if let Some(relabel) = node.cast::<sys::RelabelType>() {
            relabel.arg()?
        } else if let Some(held) = node.cast::<sys::PlaceHolderVar>()
            && held.phnullingrels().is_empty()
        {
            held.phexpr()?
        } else {
            return node.cast::<sys::Var>().filter(|var| var.varlevelsup() == 0);
        }
    }
}
pub fn plain_var_impl(n: NodeOpt<'_>) -> NodeOpt<'_> {
    opt_abi(tagged(n).and_then(plain_var))
}
pub fn has_outer_vars_impl(n: NodeOpt<'_>, allowed: i32) -> Result<bool, SiftError> {
    struct OuterVarsVisitor {
        depth: i32,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for OuterVarsVisitor {
        #[inline(always)]
        fn visit(&mut self, node: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError> {
            let found = match tag_of(tagged(node)) {
                TAG_VAR => crate::plan::host::client::read::var_levelsup(node.as_ptr()) as i32 > self.depth,
                TAG_AGGREF => {
                    crate::plan::host::client::read::agg_levelsup(tagged(node).and_then(PgRef::cast)) as i32
                        > self.depth
                }
                TAG_GROUPING_FUNC => {
                    nodes::grouping_function(tagged(node).and_then(PgRef::cast))[1] as i32 > self.depth
                }
                TAG_PHV => nodes::placeholder(tagged(node).and_then(PgRef::cast))[3] as i32 > self.depth,
                TAG_QUERY => {
                    return Ok(if walk(node, self.depth + 1, true)? { WalkCtrl::Stop } else { WalkCtrl::Skip });
                }
                _ => false,
            };
            Ok(if found { WalkCtrl::Stop } else { WalkCtrl::Recurse })
        }
    }
    fn walk(n: NodeOpt<'_>, depth: i32, query: bool) -> Result<bool, SiftError> {
        let flags = query.then_some(QTW_IGNORE_JOINALIASES);
        crate::plan::cte::tree_walk::deep_walk_with(n.as_ptr(), flags, 0, true, OuterVarsVisitor { depth })
    }
    walk(n, allowed, tag_of(tagged(n)) == TAG_QUERY)
}

pub(crate) fn simple_select(q: PgRef<'_, sys::Query>) -> bool {
    q.command_type() == sys::CmdType::CMD_SELECT
        && q.set_operations().is_none()
        && q.group_clause().is_empty()
        && q.grouping_sets().is_empty()
        && q.having_qual().is_none()
        && !q.has_window_funcs()
        && !q.has_target_srfs()
        && q.distinct_clause().is_empty()
        && q.limit_count().is_none()
        && q.limit_offset().is_none()
        && q.row_marks().is_empty()
        && !q.has_modifying_cte()
}

pub fn query_is_simple_arm_impl(q: NodeOpt<'_>, expect_aggs: bool, allow_sublinks: bool) -> bool {
    let Some(q) = tagged(q).and_then(PgRef::cast::<sys::Query>) else { return false };
    simple_select(q)
        && q.has_aggs() == expect_aggs
        && (allow_sublinks || !q.has_sub_links())
        && q.sort_clause().is_empty()
        && q.cte_list().is_empty()
        && !q.has_row_security()
}

pub fn is_pg_count_agg_impl(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    let a0 = nodes::aggregate(tagged(a).and_then(PgRef::cast));
    let a1 = nodes::aggregate_options(tagged(a).and_then(PgRef::cast));
    let fnoid = a0[0] as u32;
    let level = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let variadic = ((a1[3] >> 25) & 1) != 0;
    let has_direct = ((a1[3] >> 26) & 1) != 0;
    let fi = crate::plan::host::rewrite::catalog::function_info(u64::from(fnoid))?;
    let name_ptr = crate::pg::node_ptr(fi.0);
    let ns = fi.1 as u32;
    let name = if name_ptr.is_null() {
        None
    } else {
        // SAFETY: `get_func_name` returns a valid C string.
        unsafe { sift_pg_base::guard::opt_cstr(name_ptr.cast::<c_char>()) }
    };
    Ok(is_pg_count_agg(level, is_norm, has_direct, variadic, ns, name))
}

pub fn collect_union_arms_impl<'pg>(
    sq: NodeOpt<'_>,
    node: NodeOpt<'pg>,
    want_all: bool,
    max_arms: i32,
    refs: &mut PgListRef<'pg, Node>,
) -> Result<bool, SiftError> {
    sift_pg_base::pg::error::check_interrupts()?;
    let t = tag_of(tagged(node));
    if t == TAG_RTR {
        if max_arms > 0 && refs.len() >= max_arms as usize {
            return Ok(false);
        }
        let rti = read::range_index(tagged(node).and_then(PgRef::cast)) as u32;
        let table = tagged(sq).and_then(PgRef::cast::<sys::Query>).map(|q| q.rtable()).unwrap_or_default();
        let entry = rt_fetch(rti, table);
        let r0 = nodes::rte(entry)[0];
        let rkind = r0 & 0xFF;
        let sb = ((r0 >> 18) & 1) != 0;
        if rkind != 2 || sb {
            return Ok(false);
        }
        *refs = crate::plan::pb::pg_lappend_ref(*refs, tagged(node))?;
        return Ok(true);
    }
    let Some(op) = tagged(node).and_then(PgRef::cast::<sys::SetOperationStmt>) else { return Ok(false) };
    Ok(op.op() == sys::SetOperation::SETOP_UNION
        && op.all() == want_all
        && collect_union_arms_impl(sq, opt_abi(op.larg()), want_all, max_arms, refs)?
        && collect_union_arms_impl(sq, opt_abi(op.rarg()), want_all, max_arms, refs)?)
}

pub fn ungroup_expr_impl<'pg>(q: NodeOpt<'pg>, n: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let query = tagged(q).and_then(PgRef::cast);
    if ((nodes::query(query)[0] >> 23) & 1) == 0 {
        return Ok(n);
    }
    let Some((rti, _, Some(exprs))) = group_entry(query) else {
        return Ok(n);
    };
    let mut depth = 0i32;
    mut_tree_with_depth(n, &mut depth, &|nd, d| {
        let v = nodes::var(tagged(nd).and_then(PgRef::cast));
        if (v[2] as u32 as i32) == d && (v[0] as u32) == rti {
            let att = v[1] as i64 as i32;
            let r = copy_object(opt_abi(list_nth(exprs.list().unwrap_or_default(), att - 1)))?;
            let _ = crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(r), d as i64, 0)?;
            return Ok(Some(r));
        }
        Ok(None)
    })
}

pub fn mut_tree_with_depth<'pg, F>(n: NodeOpt<'pg>, depth: &mut i32, on_var: &F) -> Result<NodeOpt<'pg>, SiftError>
where
    F: Fn(NodeOpt<'_>, i32) -> Result<Option<u64>, SiftError>,
{
    if n.is_none() {
        return Ok(None);
    }
    crate::plan::cte::tree::mutate(n, None, |x| mut_var_or_query_step(x, depth, on_var))
}
fn mut_var_or_query_step<'a, F>(x: NodeOpt<'a>, depth: &mut i32, on_var: &F) -> Result<Option<NodeOpt<'a>>, SiftError>
where
    F: Fn(NodeOpt<'_>, i32) -> Result<Option<u64>, SiftError>,
{
    let t = tag_of(tagged(x));
    if t == TAG_VAR {
        return Ok(on_var(x, *depth)?.map(pg_ptr));
    }
    if t == TAG_QUERY {
        *depth += 1;
        let res = crate::plan::cte::tree::mutate(x, Some(0), |c| mut_var_or_query_step(c, depth, on_var));
        *depth -= 1;
        return res.map(Some);
    }
    Ok(None)
}
pub fn tree_any<F>(n: NodeOpt<'_>, qtw_flags: i32, pred: &F) -> Result<bool, SiftError>
where
    F: Fn(NodeOpt<'_>, u64) -> bool,
{
    if n.is_none() {
        return Ok(false);
    }
    let t = tag_of(tagged(n));
    if pred(n, t) {
        return Ok(true);
    }
    let flags = (t == TAG_QUERY).then_some(qtw_flags);
    crate::plan::cte::tree_walk::deep_walk(n.as_ptr(), flags, 0, false, &mut |raw| {
        let x = unsafe { PgRef::from_raw(raw) };
        let xt = tag_of(tagged(x));
        if pred(x, xt) {
            return Ok(WalkCtrl::Stop);
        }
        if xt == TAG_QUERY && raw != n.as_ptr() {
            return Ok(if tree_any(x, qtw_flags, pred)? { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        Ok(WalkCtrl::Recurse)
    })
}
pub(crate) fn group_entry(
    q: Option<PgRef<'_, sys::Query>>,
) -> Option<(u32, PgRef<'_, sys::RangeTblEntry>, Option<PgRef<'_, Node>>)> {
    use crate::plan::host::fields::FD_RANGETBLENTRY_GROUPEXPRS;
    let (i, entry) = q?.rtable().iter().enumerate().find_map(|(i, node)| {
        let r = node?.cast::<sys::RangeTblEntry>()?;
        (r.rtekind().0 as i32 == sift_pg_sys::pg_layout().sift_rte_group).then_some((i, r))
    })?;
    let exprs = crate::plan::host::client::fd_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_GROUPEXPRS);
    Some((i as u32 + 1, entry, unsafe { PgRef::from_raw(exprs.cast()) }))
}

pub fn add_nulling_relids_impl(q: NodeOpt<'_>, target_rti: u32, added: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut depth = 0i32;
    let on_var = |n: NodeOpt<'_>, d: i32| -> Result<Option<u64>, SiftError> {
        let v = copy_object(n)?;
        let v0 = nodes::var(crate::pg::planner_node(&crate::pg::node_ptr(v)));
        if (v0[2] as u32 as i32) == d && (v0[0] as u32) == target_rti {
            let nr = read::var_nulling(crate::pg::node_ptr(v));
            set::var_nulling(crate::pg::required_node(&crate::pg::node_ptr(v))?, unsafe {
                crate::pg::borrow_node(bms_union(nr.cast(), added.as_ptr())?)
            });
        }
        Ok(Some(v))
    };
    let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
    let _ = crate::plan::cte::tree::mutate(q, Some(flags as u64), |x| mut_var_or_query_step(x, &mut depth, &on_var))?;
    Ok(())
}

pub fn col_only_elem_slot0_impl(sp: &CSiftAggSpec, col: &CSiftAggCol, reject_empty: bool) -> Result<bool, SiftError> {
    if col.derive == 0 {
        return Ok(col.src == SAGG_SRC_ELEM && col.slot == 0);
    }
    let d = &sp.derive[(col.derive - 1) as usize];
    if d.kind != SVD_PG_EXPR {
        for i in 0..d.ncond as usize {
            if !col_only_elem_slot0_impl(sp, &d.cond[i], reject_empty)? {
                return Ok(false);
            }
        }
        return col_only_elem_slot0_impl(sp, &d.src, reject_empty);
    }
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    crate::plan::expr::compile::pgexpr_item_at(sp, d.aux as core::ffi::c_int, &mut it)?;
    if reject_empty && it.nin == 0 {
        return Ok(false);
    }
    for i in 0..it.nin as usize {
        if !col_only_elem_slot0_impl(sp, &it.col[i], reject_empty)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn mapped_distinct_cells_impl(ap: &CAggPlan) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if !ap.xseed.is_null() {
            let x = &*ap.xseed;
            for d in 0..x.ndims as usize {
                for k in 0..x.dim[d].nkeys as usize {
                    if x.dim[d].fsrc[k] == SAGG_SRC_ELEM {
                        if (x.elem.r#fn == SAGG_E_EACH || x.elem.r#fn == SAGG_E_EACH_TEXT)
                            && x.dim[d].mode == SAGG_J_LEFT_EQUI
                        {
                            return Ok(pg_try_call(|| sift_agg_preagg_has_elem_distinct(ap.rel.cast()))?);
                        }
                        return Ok(true);
                    }
                }
            }
        }
        for key in &*ap.spec.keys {
            if col_only_elem_slot0_impl(&ap.spec, key, true)? {
                return Ok(false);
            }
        }
        Ok(pg_try_call(|| sift_agg_preagg_has_elem_distinct(ap.rel.cast()))?)
    }
}

/// The queries directly under `q`, or only those outside its range table and CTEs.
pub(crate) fn subqueries(q: NodeOpt<'_>, outside_range_table: bool) -> Result<NodeOpt<'_>, SiftError> {
    let flags = if outside_range_table { QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES } else { 0 };
    let mut list = PgListRef::NIL;
    collect_node_tag(q, TAG_QUERY, Some(flags), &mut list)?;
    Ok(unsafe { PgRef::from_raw(list.as_ptr().cast()) })
}
pub(super) fn collect_node_tag(
    n: NodeOpt<'_>,
    target: u64,
    query_flags: Option<i32>,
    out: &mut PgListRef<'_, Node>,
) -> Result<(), SiftError> {
    struct TagCollector<'a, 'pg> {
        target: u64,
        out: &'a mut PgListRef<'pg, Node>,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for TagCollector<'_, '_> {
        #[inline(always)]
        fn visit(&mut self, node: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError> {
            let tag = tag_of(tagged(node));
            if tag == self.target {
                *self.out = unsafe {
                    PgListRef::from_raw(crate::plan::host::pg::append(self.out.as_ptr().cast(), node.as_ptr())?.cast())
                };
                return Ok(WalkCtrl::Skip);
            }
            Ok(if tag == TAG_QUERY { WalkCtrl::Skip } else { WalkCtrl::Recurse })
        }

        #[inline(always)]
        fn visit_tagged(&mut self, node: crate::pg::NodeOpt<'_>, ast: u8) -> Result<WalkCtrl, SiftError> {
            let hit = match self.target {
                TAG_QUERY => ast == 1,
                TAG_VAR => ast == 6,
                TAG_SUBLINK => ast == 15,
                TAG_AGGREF => ast == 17,
                _ => tag_of(tagged(node)) == self.target,
            };
            if hit {
                *self.out = unsafe {
                    PgListRef::from_raw(crate::plan::host::pg::append(self.out.as_ptr().cast(), node.as_ptr())?.cast())
                };
                return Ok(WalkCtrl::Skip);
            }
            Ok(if ast == 1 { WalkCtrl::Skip } else { WalkCtrl::Recurse })
        }
    }
    crate::plan::cte::tree_walk::deep_walk_with(n.as_ptr(), query_flags, target, true, TagCollector { target, out })?;
    Ok(())
}

pub unsafe extern "C" fn sift_agg_case_when(cond: *mut PgNode, e: *mut PgNode) -> *mut PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { crate::pg::node_ptr(run_pg(0u64, || case_when_impl(p2u(cond), PgRef::from_raw(e)))) }
}

pub unsafe extern "C" fn sift_agg_make_query(
    rtable: *mut PgList,
    perminfos: *mut PgNode,
    from: *mut PgNode,
    quals: *mut PgNode,
    tlist: *mut PgList,
) -> *mut PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(core::ptr::null_mut(), || {
            make_query_impl(
                PgListRef::from_raw(rtable.cast()),
                p2u(perminfos),
                PgRef::from_raw(from),
                p2u(quals),
                PgListRef::from_raw(tlist.cast()),
            )
            .map(|q| q.as_ptr().cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_add_sort_clause(tle: *mut PgNode, tlist: *mut PgList, need_lt: bool) -> *mut PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        crate::pg::node_ptr(run_pg(0u64, || {
            add_sort_clause_impl(PgRef::from_raw(tle), PgListRef::from_raw(tlist.cast()), need_lt)
        }))
    }
}

pub fn collect_sublinks_impl(n: NodeOpt<'_>, mode: i32) -> Result<PgListRef<'_, Node>, SiftError> {
    let mut out = PgListRef::NIL;
    if mode == 1 {
        if n.is_some() && read::query_has_sub_links(crate::pg::planner_node(&n.as_ptr().cast())) == 0 {
            return Ok(out);
        }
        let flags = QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES;
        collect_node_tag(n, TAG_SUBLINK, Some(flags), &mut out)?;
    } else if mode == 2 {
        for k in rte_kids(n, QTW_IGNORE_RT_SUBQUERIES)? {
            collect_node_tag(k, TAG_SUBLINK, None, &mut out)?;
        }
    } else {
        collect_node_tag(n, TAG_SUBLINK, None, &mut out)?;
    }
    Ok(out)
}

pub fn sift_agg_query_has_or(q: PgRef<'_, PgNode>) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            tree_any(Some(q), 0, &|n, t| t == TAG_BOOL_EXPR && nodes::boolean(tagged(n).and_then(PgRef::cast))[0] == 1)
        })
    }
}
