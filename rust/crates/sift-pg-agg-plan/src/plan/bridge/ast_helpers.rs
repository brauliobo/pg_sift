//! Planner expression helpers.

#![cfg(feature = "host-pg")]

use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query, walk_tag_and_scopes};
use crate::plan::host::invoke;
use core::ffi::{CStr, c_char, c_int, c_void};

use sift_host::SiftError;
use sift_planner::analytical_plan::is_pg_count_agg;

use crate::guard::opt_slice;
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
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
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
    Ok(pg_try(78, &[0, 0, 0, u64::from(coll), 1])?[2] != 0)
}

pub fn make_simple_agg(
    fnoid: u32,
    argtype: u32,
    arg: u64,
    filter: u64,
    star: bool,
) -> Result<u64, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())? as u64;
    let rettype = pg_try(69, &[u64::from(fnoid)])?[2] as u32;
    let tr_out = pg_try(84, &[0, u64::from(fnoid)])?;
    let transtype = if tr_out[0] != 0 { tr_out[1] as u32 } else { 0 };
    let inputcollid = if arg != 0 {
        expr_type_mod_coll(arg)?.2
    } else {
        0
    };
    let argtypes = if star { 0 } else { list_make1_oid(argtype)? };
    let args = if star { 0 } else { make_arg_list(arg)? };
    set::agg_function(a, u64::from(fnoid), u64::from(rettype));
    set::agg_transition(a, u64::from(transtype), u64::from(star));
    set::agg_collations(a, 0, u64::from(inputcollid));
    set::agg_types(a, argtypes, 0);
    set::agg_args(a, args);
    set::agg_filter(a, filter);
    set::agg_location(a, 0, (-1i64) as u64);
    set::agg_numbers(a, (-1i64) as u64, (-1i64) as u64);
    Ok(a)
}

pub fn case_when_impl(cond: u64, e: u64) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(e)?;
    crate::plan::bridge::pg::make_case_when_node(
        cond,
        e,
        make_null_const(typ, tm, coll)?,
        typ,
        coll,
    )
}

pub fn make_query_impl(
    rtable: u64,
    perminfos: u64,
    from: u64,
    quals: u64,
    tlist: u64,
) -> Result<u64, SiftError> {
    let q = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())? as u64;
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
    rte: u64,
    perminfos: u64,
    quals: u64,
    tlist: u64,
) -> Result<u64, SiftError> {
    make_query_impl(
        list_make1(rte)?,
        perminfos,
        list_make1(make_rtr(1)?)?,
        quals,
        tlist,
    )
}

pub fn sort_clause_impl(q: u64, tle: u64) -> Result<u64, SiftError> {
    let expr = read::tle_expr(tle);
    let typ = expr_type_mod_coll(expr)?.0;
    let tc1 = pg_try(
        83,
        &[
            u64::from(typ),
            (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64,
            1,
        ],
    )?;
    let tc2 = pg_try(
        83,
        &[
            u64::from(typ),
            (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64,
            0,
        ],
    )?;
    let (eq_opr, lt_opr, hash_proc) = (tc1[0] as u32, tc1[1] as u32, tc2[0] as u32);
    if lt_opr == 0 || eq_opr == 0 {
        return Ok(0);
    }
    let sgc = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())? as u64;
    let tl = read::query_target_list(q);
    let sref = pg_try(57, &[tle, tl, 0, 2])?[0] as u32;
    set::sort_operators(
        sgc,
        u64::from(sref),
        u64::from(eq_opr) | (u64::from(lt_opr) << 32),
    );
    set::hashable(sgc, u64::from(hash_proc != 0));
    Ok(sgc)
}

pub fn add_sort_clause_impl(tle: u64, tlist: u64, need_lt: bool) -> Result<u64, SiftError> {
    let expr = read::tle_expr(tle);
    let typ = expr_type_mod_coll(expr)?.0;
    let ops = pg_try(59, &[u64::from(typ), u64::from(need_lt), 1])?;
    let sref = pg_try(57, &[tle, tlist, 0, 2])?[0] as u32;
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}

pub fn plain_var_impl(mut n: u64) -> u64 {
    while n != 0 {
        let t = tag_of(n);
        if t == TAG_RELABEL {
            n = nodes::relabel(n)[0];
        } else if t == TAG_PHV && bms_is_empty(nodes::placeholder(n)[2]) {
            n = nodes::placeholder(n)[0];
        } else {
            break;
        }
    }
    if n != 0 && tag_of(n) == TAG_VAR && (nodes::var(n)[2] as u32) == 0 {
        n
    } else {
        0
    }
}

pub fn has_outer_vars_impl(n: u64, allowed: i32) -> Result<bool, SiftError> {
    fn walk(n: u64, depth: i32, query: bool) -> Result<bool, SiftError> {
        let mut visit = |node| {
            let found = match tag_of(node) {
                TAG_VAR => crate::plan::host::client::read::var_levelsup(node) as i32 > depth,
                TAG_AGGREF => crate::plan::host::client::read::agg_levelsup(node) as i32 > depth,
                TAG_GROUPING_FUNC => nodes::grouping_function(node)[1] as i32 > depth,
                TAG_PHV => nodes::placeholder(node)[3] as i32 > depth,
                TAG_QUERY => {
                    return Ok(if walk(node, depth + 1, true)? {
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
        };
        if query {
            walk_query(n, QTW_IGNORE_JOINALIASES as u64, true, &mut visit)
        } else {
            walk_expr(n, true, &mut visit)
        }
    }
    walk(n, allowed, tag_of(n) == TAG_QUERY)
}

pub fn query_is_simple_arm_impl(q: u64, expect_aggs: bool, allow_sublinks: bool) -> bool {
    if q == 0 {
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

pub fn is_pg_count_agg_impl(a: u64) -> Result<bool, SiftError> {
    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    let fnoid = a0[0] as u32;
    let level = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let variadic = ((a1[3] >> 25) & 1) != 0;
    let has_direct = ((a1[3] >> 26) & 1) != 0;
    let fi = pg_try(69, &[u64::from(fnoid)])?;
    let name_ptr = fi[0];
    let ns = fi[1] as u32;
    let name = if name_ptr == 0 {
        None
    } else {
        // SAFETY: `get_func_name` returns a valid C string.
        unsafe { CStr::from_ptr(u2p::<c_char>(name_ptr)) }
            .to_str()
            .ok()
    };
    Ok(is_pg_count_agg(
        level, is_norm, has_direct, variadic, ns, name,
    ))
}

pub fn collect_union_arms_impl(
    sq: u64,
    node: u64,
    want_all: bool,
    rej_sb: bool,
    max_arms: i32,
    arm_ok_fn: u64,
    arm_ok_arg: u64,
    refs: &mut u64,
) -> Result<bool, SiftError> {
    sift_pg_base::pg::error::check_interrupts()?;
    let t = tag_of(node);
    if t == TAG_RTR {
        if max_arms > 0 && list_len(*refs) >= max_arms {
            return Ok(false);
        }
        let rti = read::range_index(node) as u32;
        let rte = rt_fetch(rti, read::query_rtable(sq))?;
        let r0 = nodes::rte(rte)[0];
        let rkind = r0 & 0xFF;
        let sb = ((r0 >> 18) & 1) != 0;
        let sub = nodes::rte_source(rte)[0];
        if rkind != 2 || (rej_sb && sb) {
            return Ok(false);
        }
        if arm_ok_fn != 0 && invoke::bool_ptr_ptr_ptr(u2p(arm_ok_fn), rte, sub, arm_ok_arg)? == 0 {
            return Ok(false);
        }
        *refs = lappend(*refs, node)?;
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
        && collect_union_arms_impl(
            sq, so[1], want_all, rej_sb, max_arms, arm_ok_fn, arm_ok_arg, refs,
        )?
        && collect_union_arms_impl(
            sq, so[2], want_all, rej_sb, max_arms, arm_ok_fn, arm_ok_arg, refs,
        )?)
}

pub fn ungroup_expr_impl(q: u64, n: u64) -> Result<u64, SiftError> {
    if q == 0 || ((nodes::query(q)[0] >> 23) & 1) == 0 {
        return Ok(n);
    }
    let rtable = read::query_rtable(q);
    let mut rti = 0u32;
    let mut exprs = 0u64;
    for rte in list_to_vec(rtable)? {
        rti += 1;
        if (nodes::rte(rte)[0] & 0xFF) == 7 {
            exprs = nodes::rte_join(rte)[2];
            break;
        }
    }
    if exprs == 0 {
        return Ok(n);
    }
    let mut depth = 0i32;
    mut_tree_with_depth(n, &mut depth, &|nd, d| {
        let v = nodes::var(nd);
        if (v[2] as u32 as i32) == d && (v[0] as u32) == rti {
            let att = v[1] as i64 as i32;
            let r = copy_object(list_nth(exprs, att - 1)?)?;
            let _ = pg_try(47, &[r, d as i64 as u64, 0, 0, 0])?;
            return Ok(Some(r));
        }
        Ok(None)
    })
}

pub fn mut_tree_with_depth<F>(n: u64, depth: &mut i32, on_var: &F) -> Result<u64, SiftError>
where
    F: Fn(u64, i32) -> Result<Option<u64>, SiftError>,
{
    if n == 0 {
        return Ok(0);
    }
    crate::plan::cte::tree::mutate_expr(n, &mut |x| mut_var_or_query_step(x, depth, on_var))
}

fn mut_var_or_query_step<F>(x: u64, depth: &mut i32, on_var: &F) -> Result<Option<u64>, SiftError>
where
    F: Fn(u64, i32) -> Result<Option<u64>, SiftError>,
{
    let t = tag_of(x);
    if t == TAG_VAR {
        return on_var(x, *depth);
    }
    if t == TAG_QUERY {
        *depth += 1;
        let res = crate::plan::cte::tree::mutate_query(x, 0, &mut |c| {
            mut_var_or_query_step(c, depth, on_var)
        });
        *depth -= 1;
        return Ok(Some(res?));
    }
    Ok(None)
}

pub fn tree_any<F>(n: u64, qtw_flags: i32, pred: &F) -> Result<bool, SiftError>
where
    F: Fn(u64, u64) -> bool,
{
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if pred(n, t) {
        return Ok(true);
    }
    let mut visit = |x: u64| -> Result<crate::plan::cte::tree::WalkCtrl, SiftError> {
        let xt = tag_of(x);
        if pred(x, xt) {
            return Ok(crate::plan::cte::tree::WalkCtrl::Stop);
        }
        if xt == TAG_QUERY && x != n {
            if tree_any(x, qtw_flags, pred)? {
                return Ok(crate::plan::cte::tree::WalkCtrl::Stop);
            }
            return Ok(crate::plan::cte::tree::WalkCtrl::Skip);
        }
        Ok(crate::plan::cte::tree::WalkCtrl::Recurse)
    };
    if t == TAG_QUERY {
        crate::plan::cte::tree::walk_query(n, qtw_flags as u64, false, &mut visit)
    } else {
        crate::plan::cte::tree::walk_expr(n, false, &mut visit)
    }
}
pub unsafe fn group_exprs_ptr(q: *const sift_pg_sys::Query) -> *mut *mut sift_pg_sys::List {
    use crate::plan::host::fields::FD_RANGETBLENTRY_GROUPEXPRS;
    use sift_pg_sys as pg;
    unsafe {
        let table = pg::pg_query_rtable(q);
        for index in 0..pg::pg_list_len(table) {
            let rte = pg::pg_list_nth_ptr(table, index)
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

pub fn add_nulling_relids_impl(q: u64, target_rti: u32, added: u64) -> Result<(), SiftError> {
    let mut depth = 0i32;
    let on_var = |n: u64, d: i32| -> Result<Option<u64>, SiftError> {
        let v = copy_object(n)?;
        let v0 = nodes::var(v);
        if (v0[2] as u32 as i32) == d && (v0[0] as u32) == target_rti {
            let nr = read::var_nulling(v);
            set::var_nulling(v, bms_union(nr, added)?);
        }
        Ok(Some(v))
    };
    let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
    let _ = crate::plan::cte::tree::mutate_query(q, flags as u64, &mut |x| {
        mut_var_or_query_step(x, &mut depth, &on_var)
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
    let mut it: CSiftAggPgItem = unsafe { core::mem::MaybeUninit::zeroed().assume_init() };
    let _ = invoke::call!(
        sift_agg_pgexpr_item,
        void_ptr_ptr_ptr,
        p2u(spec),
        p2u(d),
        p2u(&raw mut it)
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
                            return Ok(invoke::call!(
                                sift_agg_preagg_has_elem_distinct,
                                bool_ptr,
                                p2u(ap.rel)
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
        Ok(invoke::call!(sift_agg_preagg_has_elem_distinct, bool_ptr, p2u(ap.rel))? != 0)
    }
}

fn stmt_walk_plan(
    p: u64,
    in_nl_inner: bool,
    visit_fn: u64,
    arg: u64,
    is_pred: bool,
) -> Result<bool, SiftError> {
    if p == 0 {
        return Ok(false);
    }
    sift_pg_base::pg::error::check_interrupts()?;
    let act = if is_pred {
        if invoke::bool_ptr_ptr(u2p(visit_fn), p, arg)? != 0 {
            2
        } else {
            0
        }
    } else {
        invoke::u32_ptr_bool_ptr(u2p(visit_fn), p, u64::from(in_nl_inner), arg)?
    };
    if act != 0 {
        return Ok(act == 2);
    }
    let p1 = nodes::scan(p as *const _);
    for &c in crate::plan::host::client::ptr_list_slice(p1[1] as usize as *const _) {
        if stmt_walk_plan(c, in_nl_inner, visit_fn, arg, is_pred)? {
            return Ok(true);
        }
    }
    if tag_of(p) == TAG_SUBQUERY_SCAN && stmt_walk_plan(p1[2], in_nl_inner, visit_fn, arg, is_pred)?
    {
        return Ok(true);
    }
    let p0 = nodes::plan(p as *const _);
    Ok(stmt_walk_plan(p0[0], in_nl_inner, visit_fn, arg, is_pred)?
        || stmt_walk_plan(
            p0[1],
            in_nl_inner || tag_of(p) == TAG_NESTLOOP,
            visit_fn,
            arg,
            is_pred,
        )?)
}

pub fn stmt_walk_impl(
    stmt: u64,
    visit_fn: u64,
    arg: u64,
    is_pred: bool,
) -> Result<bool, SiftError> {
    let s = nodes::planned_statement(stmt);
    if stmt_walk_plan(s[0], false, visit_fn, arg, is_pred)? {
        return Ok(true);
    }
    for &sp in crate::plan::host::client::ptr_list_slice(s[1] as usize as *const _) {
        if stmt_walk_plan(sp, false, visit_fn, arg, is_pred)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn collect_node_tag(
    n: u64,
    target: u64,
    query_flags: Option<i32>,
    out: &mut u64,
) -> Result<(), SiftError> {
    let mut visit = |node| {
        let tag = tag_of(node);
        if tag == target {
            *out = lappend(*out, node)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(if tag == TAG_QUERY {
            WalkCtrl::Skip
        } else {
            WalkCtrl::Recurse
        })
    };
    walk_tag_and_scopes(n, query_flags, target, &mut visit)?;
    Ok(())
}

pub unsafe extern "C" fn sift_agg_plain_var(n: *const c_void) -> *const c_void {
    u2p(plain_var_impl(p2u(n)))
}

pub unsafe fn sift_agg_has_outer_vars(n: *mut c_void, allowed: c_int) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || has_outer_vars_impl(p2u(n), allowed)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_case_when(cond: *mut c_void, e: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || case_when_impl(p2u(cond), p2u(e))) })
}

pub unsafe extern "C" fn sift_agg_make_query(
    rtable: *mut sift_abi::PgList,
    perminfos: *mut c_void,
    from: *mut c_void,
    quals: *mut c_void,
    tlist: *mut sift_abi::PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            make_query_impl(
                p2u(rtable),
                p2u(perminfos),
                p2u(from),
                p2u(quals),
                p2u(tlist),
            )
        })
    })
}

pub unsafe extern "C" fn sift_agg_single_rel_query(
    rte: *mut c_void,
    perminfos: *mut c_void,
    quals: *mut c_void,
    tlist: *mut sift_abi::PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            single_rel_query_impl(p2u(rte), p2u(perminfos), p2u(quals), p2u(tlist))
        })
    })
}

pub unsafe extern "C" fn sift_agg_sort_clause(q: *mut c_void, tle: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || sort_clause_impl(p2u(q), p2u(tle))) })
}

pub unsafe extern "C" fn sift_agg_add_sort_clause(
    tle: *mut c_void,
    tlist: *mut sift_abi::PgList,
    need_lt: bool,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || add_sort_clause_impl(p2u(tle), p2u(tlist), need_lt)) })
}

pub unsafe fn sift_agg_stmt_walk(
    stmt: *const c_void,
    visit: *mut c_void,
    arg: *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            stmt_walk_impl(p2u(stmt), p2u(visit), p2u(arg), false)
        })
    }
}

pub unsafe fn sift_agg_stmt_has_node(
    stmt: *const c_void,
    pred: *mut c_void,
    arg: *const c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            stmt_walk_impl(p2u(stmt), p2u(pred), p2u(arg), true)
        })
    }
}

pub unsafe fn sift_agg_query_is_simple_arm(
    q: *const c_void,
    expect_aggs: bool,
    allow_sublinks: bool,
) -> bool {
    query_is_simple_arm_impl(p2u(q), expect_aggs, allow_sublinks)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_agg_collect_union_arms(
    sq: *const c_void,
    node: *const c_void,
    want_all: bool,
    rej_sb: bool,
    max_arms: c_int,
    arm_ok: *mut c_void,
    arg: *mut c_void,
    refs_out: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut refs = if refs_out.is_null() {
                0
            } else {
                p2u(*refs_out)
            };
            let ok = collect_union_arms_impl(
                p2u(sq),
                p2u(node),
                want_all,
                rej_sb,
                max_arms,
                p2u(arm_ok),
                p2u(arg),
                &mut refs,
            )?;
            if !refs_out.is_null() {
                *refs_out = u2p(refs);
            }
            Ok(ok)
        })
    }
}

pub unsafe fn sift_agg_is_pg_count_agg(a: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || is_pg_count_agg_impl(p2u(a))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_collect_queries_walker(
    n: *mut c_void,
    out: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut l = p2u(*out);
            collect_node_tag(p2u(n), TAG_QUERY, None, &mut l)?;
            *out = u2p(l);
            Ok(false)
        })
    }
}

pub fn collect_sublinks_impl(n: u64, mode: i32) -> Result<u64, SiftError> {
    let mut out = 0u64;
    if mode == 1 {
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

pub unsafe fn sift_agg_collect_sublinks(node: *mut c_void, mode: c_int) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || collect_sublinks_impl(p2u(node), mode)) })
}

pub fn ptrs_to_list_impl(ptrs: *const *const c_void, n: u32) -> Result<u64, SiftError> {
    // SAFETY: caller guarantees `ptrs` has `n` readable elements when `n > 0`.
    let slice = unsafe { opt_slice(ptrs, n as usize) };
    let mut l = 0u64;
    for &p in slice {
        l = lappend(l, p2u(p))?;
    }
    Ok(l)
}

pub unsafe fn sift_agg_ptrs_to_list(ptrs: *const *const c_void, n: u32) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || ptrs_to_list_impl(ptrs, n)) })
}

pub unsafe fn sift_agg_ungroup_expr(q: *mut c_void, n: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(p2u(n), || ungroup_expr_impl(p2u(q), p2u(n))) })
}

pub unsafe fn sift_agg_add_nulling_relids(q: *mut c_void, target_rti: u32, added: *mut c_void) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            add_nulling_relids_impl(p2u(q), target_rti, p2u(added))
        });
    }
}

pub unsafe fn sift_agg_query_has_or(q: *const c_void) -> bool {
    if q.is_null() {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            tree_any(p2u(q), 0, &|n, t| {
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

pub unsafe fn sift_agg_mapped_distinct_cells(p: *const CAggPlan) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || mapped_distinct_cells_impl(p)) }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_bridge_ast_helpers: sift_pg_base::FnTable<6> =
    sift_pg_base::FnTable([
        sift_agg_add_sort_clause as *const ::core::ffi::c_void,
        sift_agg_case_when as *const ::core::ffi::c_void,
        sift_agg_make_query as *const ::core::ffi::c_void,
        sift_agg_plain_var as *const ::core::ffi::c_void,
        sift_agg_single_rel_query as *const ::core::ffi::c_void,
        sift_agg_sort_clause as *const ::core::ffi::c_void,
    ]);
