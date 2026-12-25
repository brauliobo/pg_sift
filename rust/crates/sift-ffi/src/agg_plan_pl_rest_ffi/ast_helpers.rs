//! Rust implementations of `sift_pt_pg_cb`, `sift_plan_bridge_cb`, and shared
//! PG AST/Query/Plan helpers (replacing `agg_plan_pl_pg_hooks.c`,
//! `agg_plan_pl_path_build.c` builder dispatch, `agg_plan_pl_tail_{b,c}.c`
//! inspection dispatchers, and `agg_plan_pl_rewrite.c` bridge).

#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char, c_int, c_void};

use sift_host::SiftError;
use sift_planner::r3_plan_core::is_pg_count_agg;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use super::abi::{
    CAggPlan, CSiftAggPgItem, QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, QTW_IGNORE_RT_SUBQUERIES, SAGG_E_EACH,
    SAGG_E_EACH_TEXT, SAGG_J_LEFT_EQUI, SAGG_SRC_ELEM, SVD_PG_EXPR, TAG_AGGREF, TAG_BOOL_EXPR,
    TAG_GROUPING_FUNC, TAG_NESTLOOP, TAG_PHV, TAG_QUERY, TAG_RELABEL, TAG_RTR, TAG_SETOP,
    TAG_SUBLINK, TAG_SUBQUERY_SCAN, TAG_VAR, TYPECACHE_EQ_OPR, TYPECACHE_HASH_PROC,
    TYPECACHE_LT_OPR,
};
use super::host::{
    bms_is_empty, bms_union, copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll,
    lappend, list_len, list_make1, list_make1_oid, list_nth, list_to_vec, make_arg_list,
    make_from_expr, make_null_const, make_rtr, node_get, node_set, p2u, pg_try, query_kids,
    query_replace_kids, rt_fetch, rte_kids, run_pg, sift_agg_pgexpr_item,
    sift_agg_preagg_has_elem_distinct, tag_of, try_fn, u2p,
};

pub(crate) fn base_type_oid(oid: u32) -> Result<u32, SiftError> {
    let bt = pg_try(78, &[u64::from(oid), 0, 0, 0, 0])?[0] as u32;
    Ok(if bt == 0 { oid } else { bt })
}

pub(crate) fn coll_det(coll: u32) -> Result<bool, SiftError> {
    if coll == 0 || coll == 100 || coll == 950 {
        return Ok(true);
    }
    Ok(pg_try(78, &[0, 0, 0, u64::from(coll), 1])?[2] != 0)
}

pub(crate) fn make_simple_agg(
    fnoid: u32,
    argtype: u32,
    arg: u64,
    filter: u64,
    star: bool,
) -> Result<u64, SiftError> {
    let a = pg_try(21, &[20, 0])?[0];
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
    node_set(18, a, 3, u64::from(fnoid), u64::from(rettype));
    node_set(18, a, 6, u64::from(transtype), u64::from(star));
    node_set(18, a, 5, 0, u64::from(inputcollid));
    node_set(18, a, 4, argtypes, 0);
    node_set(18, a, 1, args, 0);
    node_set(18, a, 0, filter, 0);
    node_set(18, a, 7, 0, (-1i64) as u64);
    node_set(18, a, 2, (-1i64) as u64, (-1i64) as u64);
    Ok(a)
}

pub(crate) fn case_when_impl(cond: u64, e: u64) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(e)?;
    super::pg_ops::make_case_when_node(cond, e, make_null_const(typ, tm, coll)?, typ, coll)
}

pub(crate) fn make_query_impl(
    rtable: u64,
    perminfos: u64,
    from: u64,
    quals: u64,
    tlist: u64,
) -> Result<u64, SiftError> {
    let q = pg_try(21, &[1, 0])?[0];
    // CMD_SELECT = 1, QSRC_ORIGINAL = 0
    node_set(1, q, 13, 0, 0);
    node_set(1, q, 5, 4, 1);
    node_set(1, q, 4, rtable, 0);
    node_set(1, q, 11, perminfos, 0);
    node_set(1, q, 10, make_from_expr(from, quals)?, 0);
    node_set(1, q, 2, tlist, 0);
    // Query.commandType is already 0 (CMD_UNKNOWN) on palloc0; set CMD_SELECT via helper?
    // Wait: Query.commandType needs CMD_SELECT = 1! Let's check: op 13 sets querySource; let's set commandType=CMD_SELECT via op 5 c=5!
    node_set(1, q, 5, 5, 1);
    Ok(q)
}

pub(crate) fn single_rel_query_impl(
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

pub(crate) fn sort_clause_impl(q: u64, tle: u64) -> Result<u64, SiftError> {
    let expr = node_get(28, tle, 0)[0];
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
    let sgc = pg_try(21, &[7, 0])?[0];
    let tl = node_get(1, q, 0)[3];
    let sref = pg_try(57, &[tle, tl, 0, 2])?[0] as u32;
    node_set(
        22,
        sgc,
        13,
        u64::from(sref),
        u64::from(eq_opr) | (u64::from(lt_opr) << 32),
    );
    node_set(22, sgc, 14, u64::from(hash_proc != 0), 0);
    Ok(sgc)
}

pub(crate) fn add_sort_clause_impl(tle: u64, tlist: u64, need_lt: bool) -> Result<u64, SiftError> {
    let expr = node_get(28, tle, 0)[0];
    let typ = expr_type_mod_coll(expr)?.0;
    let ops = pg_try(59, &[u64::from(typ), u64::from(need_lt), 1])?;
    let sref = pg_try(57, &[tle, tlist, 0, 2])?[0] as u32;
    super::pg_ops::make_sgc_node(sref, ops)
}

pub(crate) fn plain_var_impl(mut n: u64) -> u64 {
    while n != 0 {
        let t = tag_of(n);
        if t == TAG_RELABEL {
            n = node_get(32, n, 0)[0];
        } else if t == TAG_PHV && bms_is_empty(node_get(38, n, 0)[2]) {
            n = node_get(38, n, 0)[0];
        } else {
            break;
        }
    }
    if n != 0 && tag_of(n) == TAG_VAR && (node_get(11, n, 0)[2] as u32) == 0 {
        n
    } else {
        0
    }
}

pub(crate) fn has_outer_vars_impl(n: u64, allowed: i32) -> Result<bool, SiftError> {
    fn walk(n: u64, depth: &mut i32) -> Result<bool, SiftError> {
        if n == 0 {
            return Ok(false);
        }
        let _ = pg_try(96, &[])?;
        if pg_try(55, &[n, 10, 0])?[0] != 0 {
            return Ok(false);
        }
        let t = tag_of(n);
        if t == TAG_VAR {
            return Ok((node_get(11, n, 0)[2] as u32 as i32) > *depth);
        }
        if t == TAG_AGGREF {
            if (node_get(20, n, 1)[3] as u16 as i32) > *depth {
                return Ok(true);
            }
        } else if t == TAG_GROUPING_FUNC {
            if (node_get(45, n, 0)[1] as u32 as i32) > *depth {
                return Ok(true);
            }
        } else if t == TAG_PHV {
            if (node_get(38, n, 0)[3] as u32 as i32) > *depth {
                return Ok(true);
            }
        } else if t == TAG_QUERY {
            *depth += 1;
            let kids = query_kids(n, false, QTW_IGNORE_JOINALIASES)?;
            let mut found = false;
            for k in kids {
                if walk(k, depth)? {
                    found = true;
                    break;
                }
            }
            *depth -= 1;
            return Ok(found);
        }
        for k in expr_kids(n, false)? {
            if walk(k, depth)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    if n == 0 {
        return Ok(false);
    }
    let mut depth = allowed;
    if tag_of(n) == TAG_QUERY {
        for k in query_kids(n, false, QTW_IGNORE_JOINALIASES)? {
            if walk(k, &mut depth)? {
                return Ok(true);
            }
        }
        Ok(false)
    } else {
        walk(n, &mut depth)
    }
}

pub(crate) fn query_is_simple_arm_impl(q: u64, expect_aggs: bool, allow_sublinks: bool) -> bool {
    if q == 0 {
        return false;
    }
    let f = node_get(1, q, 0)[0];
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

pub(crate) fn is_pg_count_agg_impl(a: u64) -> Result<bool, SiftError> {
    let a0 = node_get(20, a, 0);
    let a1 = node_get(20, a, 1);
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

pub(crate) fn collect_union_arms_impl(
    sq: u64,
    node: u64,
    want_all: bool,
    rej_sb: bool,
    max_arms: i32,
    arm_ok_fn: u64,
    arm_ok_arg: u64,
    refs: &mut u64,
) -> Result<bool, SiftError> {
    let _ = pg_try(96, &[])?;
    let t = tag_of(node);
    if t == TAG_RTR {
        if max_arms > 0 && list_len(*refs) >= max_arms {
            return Ok(false);
        }
        let rti = node_get(25, node, 0)[0] as u32;
        let rte = rt_fetch(rti, node_get(1, sq, 0)[1])?;
        let r0 = node_get(2, rte, 0)[0];
        let rkind = r0 & 0xFF;
        let sb = ((r0 >> 18) & 1) != 0;
        let sub = node_get(2, rte, 1)[0];
        if rkind != 2 || (rej_sb && sb) {
            return Ok(false);
        }
        if arm_ok_fn != 0 && try_fn(3, u2p(arm_ok_fn), &[rte, sub, arm_ok_arg])?[0] == 0 {
            return Ok(false);
        }
        *refs = lappend(*refs, node)?;
        return Ok(true);
    }
    if t != TAG_SETOP {
        return Ok(false);
    }
    let so = node_get(26, node, 0);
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

pub(crate) fn ungroup_expr_impl(q: u64, n: u64) -> Result<u64, SiftError> {
    if q == 0 || ((node_get(1, q, 0)[0] >> 23) & 1) == 0 {
        return Ok(n);
    }
    let rtable = node_get(1, q, 0)[1];
    let mut rti = 0u32;
    let mut exprs = 0u64;
    for rte in list_to_vec(rtable)? {
        rti += 1;
        if (node_get(2, rte, 0)[0] & 0xFF) == 7 {
            exprs = node_get(2, rte, 2)[2];
            break;
        }
    }
    if exprs == 0 {
        return Ok(n);
    }
    let mut depth = 0i32;
    mut_tree_with_depth(n, &mut depth, &|nd, d| {
        let v = node_get(11, nd, 0);
        if (v[2] as u32 as i32) == d && (v[0] as u32) == rti {
            let att = v[1] as i64 as i32;
            let r = copy_object(list_nth(exprs, att - 1)?)?;
            let _ = pg_try(47, &[r, d as i64 as u64, 0, 0, 0])?;
            return Ok(Some(r));
        }
        Ok(None)
    })
}

pub(crate) fn mut_tree_with_depth<F>(n: u64, depth: &mut i32, on_var: &F) -> Result<u64, SiftError>
where
    F: Fn(u64, i32) -> Result<Option<u64>, SiftError>,
{
    if n == 0 {
        return Ok(0);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        if let Some(repl) = on_var(n, *depth)? {
            return Ok(repl);
        }
    }
    if t != TAG_QUERY {
        let kids = expr_kids(n, true)?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids.push(mut_tree_with_depth(k, depth, on_var)?);
        }
        return expr_replace_kids(n, &nkids);
    }
    *depth += 1;
    let kids = query_kids(n, true, 0)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(mut_tree_with_depth(k, depth, on_var)?);
    }
    *depth -= 1;
    query_replace_kids(n, &nkids, 0)
}

pub(crate) fn tree_any<F>(n: u64, qtw_flags: i32, pred: &F) -> Result<bool, SiftError>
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
    let kids = if t == TAG_QUERY {
        query_kids(n, false, qtw_flags)?
    } else {
        expr_kids(n, false)?
    };
    for k in kids {
        if tree_any(k, qtw_flags, pred)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn group_exprs_ptr(q: u64) -> Result<u64, SiftError> {
    if q == 0 {
        return Ok(0);
    }
    let rtable = node_get(1, q, 0)[1];
    for rte in list_to_vec(rtable)? {
        if (node_get(2, rte, 0)[0] & 0xFF) == 7 {
            return Ok(node_get(2, rte, 5)[3]);
        }
    }
    Ok(0)
}

pub(crate) fn add_nulling_relids_impl(
    q: u64,
    target_rti: u32,
    added: u64,
) -> Result<(), SiftError> {
    let mut depth = 0i32;
    let on_var = |n: u64, d: i32| -> Result<Option<u64>, SiftError> {
        let v = copy_object(n)?;
        let v0 = node_get(11, v, 0);
        if (v0[2] as u32 as i32) == d && (v0[0] as u32) == target_rti {
            let nr = node_get(11, v, 1)[1];
            node_set(19, v, 0, bms_union(nr, added)?, 0);
        }
        Ok(Some(v))
    };
    let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
    let kids = query_kids(q, true, flags)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(mut_tree_with_depth(k, &mut depth, &on_var)?);
    }
    let _ = query_replace_kids(q, &nkids, flags)?;
    Ok(())
}

pub(crate) fn col_only_elem_slot0_impl(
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
    let _ = try_fn(
        33,
        sift_agg_pgexpr_item as *mut c_void,
        &[p2u(spec), p2u(d), p2u(&raw mut it)],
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

pub(crate) fn mapped_distinct_cells_impl(p: *const CAggPlan) -> Result<bool, SiftError> {
    // SAFETY: `p` is a valid `AggPlan`.
    let ap = unsafe { &*p };
    if !ap.xseed.is_null() {
        // SAFETY: `xseed` is non-null.
        let x = unsafe { &*ap.xseed };
        for d in 0..x.ndims as usize {
            for k in 0..x.dim[d].nkeys as usize {
                if x.dim[d].fsrc[k] == SAGG_SRC_ELEM {
                    if (x.elem.r#fn == SAGG_E_EACH || x.elem.r#fn == SAGG_E_EACH_TEXT)
                        && x.dim[d].mode == SAGG_J_LEFT_EQUI
                    {
                        return Ok(try_fn(
                            0,
                            sift_agg_preagg_has_elem_distinct as *mut c_void,
                            &[p2u(ap.rel)],
                        )?[0]
                            != 0);
                    }
                    return Ok(true);
                }
            }
        }
    }
    for i in 0..ap.spec.nkeys as usize {
        // SAFETY: `spec.key` has `nkeys` entries.
        let key_p = unsafe { ap.spec.key.add(i) };
        if col_only_elem_slot0_impl(&raw const ap.spec, key_p, true)? {
            return Ok(false);
        }
    }
    Ok(try_fn(
        0,
        sift_agg_preagg_has_elem_distinct as *mut c_void,
        &[p2u(ap.rel)],
    )?[0]
        != 0)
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
    let _ = pg_try(96, &[])?;
    let act = if is_pred {
        if try_fn(1, u2p(visit_fn), &[p, arg])?[0] != 0 {
            2
        } else {
            0
        }
    } else {
        try_fn(65, u2p(visit_fn), &[p, u64::from(in_nl_inner), arg])?[0]
    };
    if act != 0 {
        return Ok(act == 2);
    }
    let p1 = node_get(52, p, 1);
    for c in list_to_vec(p1[1])? {
        if stmt_walk_plan(c, in_nl_inner, visit_fn, arg, is_pred)? {
            return Ok(true);
        }
    }
    if tag_of(p) == TAG_SUBQUERY_SCAN && stmt_walk_plan(p1[2], in_nl_inner, visit_fn, arg, is_pred)?
    {
        return Ok(true);
    }
    let p0 = node_get(52, p, 0);
    Ok(stmt_walk_plan(p0[0], in_nl_inner, visit_fn, arg, is_pred)?
        || stmt_walk_plan(
            p0[1],
            in_nl_inner || tag_of(p) == TAG_NESTLOOP,
            visit_fn,
            arg,
            is_pred,
        )?)
}

pub(crate) fn stmt_walk_impl(
    stmt: u64,
    visit_fn: u64,
    arg: u64,
    is_pred: bool,
) -> Result<bool, SiftError> {
    let s = node_get(52, stmt, 2);
    if stmt_walk_plan(s[0], false, visit_fn, arg, is_pred)? {
        return Ok(true);
    }
    for sp in list_to_vec(s[1])? {
        if stmt_walk_plan(sp, false, visit_fn, arg, is_pred)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn collect_node_tag_walker(
    n: u64,
    target_tag: u64,
    stop_on_query: bool,
    out: &mut u64,
) -> Result<(), SiftError> {
    if n == 0 {
        return Ok(());
    }
    if !stop_on_query {
        let _ = pg_try(96, &[])?;
    }
    if pg_try(55, &[n, 10, 0])?[0] != 0 {
        return Ok(());
    }
    let t = tag_of(n);
    if t == target_tag {
        *out = lappend(*out, n)?;
        return Ok(());
    }
    if stop_on_query && t == TAG_QUERY {
        return Ok(());
    }
    for k in expr_kids(n, false)? {
        collect_node_tag_walker(k, target_tag, stop_on_query, out)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plain_var(n: *const c_void) -> *const c_void {
    u2p(plain_var_impl(p2u(n)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_has_outer_vars(n: *mut c_void, allowed: c_int) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || has_outer_vars_impl(p2u(n), allowed)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_case_when(cond: *mut c_void, e: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || case_when_impl(p2u(cond), p2u(e))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_make_query(
    rtable: *mut c_void,
    perminfos: *mut c_void,
    from: *mut c_void,
    quals: *mut c_void,
    tlist: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_single_rel_query(
    rte: *mut c_void,
    perminfos: *mut c_void,
    quals: *mut c_void,
    tlist: *mut c_void,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            single_rel_query_impl(p2u(rte), p2u(perminfos), p2u(quals), p2u(tlist))
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_clause(q: *mut c_void, tle: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || sort_clause_impl(p2u(q), p2u(tle))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_add_sort_clause(
    tle: *mut c_void,
    tlist: *mut c_void,
    need_lt: bool,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || add_sort_clause_impl(p2u(tle), p2u(tlist), need_lt)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_stmt_walk(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_stmt_has_node(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_query_is_simple_arm(
    q: *const c_void,
    expect_aggs: bool,
    allow_sublinks: bool,
) -> bool {
    query_is_simple_arm_impl(p2u(q), expect_aggs, allow_sublinks)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_collect_union_arms(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_is_pg_count_agg(a: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || is_pg_count_agg_impl(p2u(a))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_collect_sublink_walker(
    n: *mut c_void,
    out: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut l = p2u(*out);
            collect_node_tag_walker(p2u(n), TAG_SUBLINK, true, &mut l)?;
            *out = u2p(l);
            Ok(false)
        })
    }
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
            collect_node_tag_walker(p2u(n), TAG_QUERY, false, &mut l)?;
            *out = u2p(l);
            Ok(false)
        })
    }
}

pub(crate) fn collect_sublinks_impl(n: u64, mode: i32) -> Result<u64, SiftError> {
    let mut out = 0u64;
    if mode == 1 {
        for k in query_kids(n, false, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES)? {
            collect_node_tag_walker(k, TAG_SUBLINK, true, &mut out)?;
        }
    } else if mode == 2 {
        for k in rte_kids(n, QTW_IGNORE_RT_SUBQUERIES)? {
            collect_node_tag_walker(k, TAG_SUBLINK, true, &mut out)?;
        }
    } else {
        collect_node_tag_walker(n, TAG_SUBLINK, true, &mut out)?;
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_collect_sublinks(node: *mut c_void, mode: c_int) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || collect_sublinks_impl(p2u(node), mode)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_ptrs_to_list(ptrs: *const *const c_void, n: u32) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let slice = opt_slice(ptrs, n as usize);
            let mut l = 0u64;
            for &p in slice {
                l = lappend(l, p2u(p))?;
            }
            Ok(l)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_ungroup_expr(q: *mut c_void, n: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(p2u(n), || ungroup_expr_impl(p2u(q), p2u(n))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_exprs(q: *const c_void) -> *mut *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || group_exprs_ptr(p2u(q))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_add_nulling_relids(
    q: *mut c_void,
    target_rti: u32,
    added: *mut c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            add_nulling_relids_impl(p2u(q), target_rti, p2u(added))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_query_has_or(q: *const c_void) -> bool {
    if q.is_null() {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            tree_any(p2u(q), 0, &|n, t| {
                t == TAG_BOOL_EXPR && node_get(16, n, 0)[0] == 1
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_col_only_elem_slot0(
    spec: *const CSiftAggSpec,
    c: *const CSiftAggCol,
    reject_empty: bool,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || col_only_elem_slot0_impl(spec, c, reject_empty)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_mapped_distinct_cells(p: *const CAggPlan) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || mapped_distinct_cells_impl(p)) }
}
