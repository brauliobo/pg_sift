use super::*;
use crate::guard;
use crate::plan::host::client::read;
use crate::plan::pb::cost;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use core::ffi::c_void;
use sift_abi::PgNode;
/* ---- plan_ext (`agg_plan_scope_plan_ext.c`) ---- */
pub fn pext_match_json(
    p: *const CScopePlan,
    arg: *const PgNode,
    col_out: &mut i32,
    path_out: &mut i32,
    typid_out: &mut u32,
    store_out: &mut u32,
    key_out: &mut *const c_char,
) -> Result<bool, SiftError> {
    *key_out = ptr::null();
    let mut report = |found: (u64, u64, u64, u64), typid: u64| {
        *col_out = found.1 as u32 as i32;
        *path_out = (found.1 >> 32) as u32 as i32;
        *typid_out = typid as u32;
        *store_out = (found.2 >> 32) as u32;
        *key_out = u2p(found.3);
        true
    };
    let r = tail::json_measure_leaf(
        p.cast_mut().cast(),
        (arg.cast_mut()) as usize as u64,
        1,
        0,
        0,
    )?;
    if r.0 != 0 {
        return Ok(report(r, r.2));
    }
    let (bt, bare) = strip_relabel((arg.cast_mut()) as usize as u64)?;
    if bt == 12 {
        let ci = nodes::coerce_via_io_fields(bare)?;
        if let Some((alt_ty, _)) = measure_json_retry_cast(true, ci.1 as u32, 0) {
            let r2 = tail::json_measure_leaf(p.cast_mut().cast(), bare, 2, u64::from(alt_ty), 0)?;
            if r2.0 != 0 {
                return Ok(report(r2, ci.1));
            }
        }
    } else if bt == 4 {
        let fe = nodes::func_expr_fields(bare)?;
        if list_len(fe.0)? == 1
            && let Some((alt_ty, alt_fn)) = measure_json_retry_cast(false, 0, fe.1 as u32)
        {
            let r2 = tail::json_measure_leaf(
                p.cast_mut().cast(),
                bare,
                3,
                u64::from(alt_ty),
                u64::from(alt_fn),
            )?;
            if r2.0 != 0 {
                return Ok(report(r2, fe.2));
            }
        }
    }
    Ok(false)
}
pub fn strip_nullingrels(n: u64) -> Result<u64, SiftError> {
    let cp = copy_obj(n)?;
    Ok(cat::cat_ap_var_mut_cb(
        cp,
        0,
        0,
        0,
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
    )?
    .0)
}
pub fn null_expr(_root: *mut PgNode, relid: u32, e: *mut PgNode) -> Result<u64, SiftError> {
    let cp = copy_obj((e) as usize as u64)?;
    let out = cat::cat_ap_var_mut_cb(
        cp,
        1,
        u64::from(relid),
        0,
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
    )?
    .0;
    let _ = nodes::fix_ops(out)?;
    Ok(out)
}
pub fn expr_hashable_det(g: *mut PgNode) -> Result<bool, SiftError> {
    let (bt, bare) = strip_relabel((g) as usize as u64)?;
    let (ty, _, coll) = expr_type_mod_coll((g) as usize as u64)?;
    if nodes::collation_deterministic(u64::from(coll))? == 0 {
        return Ok(false);
    }
    if bt == 1 && nodes::collation_deterministic(scope_pg::variable(bare, 1)?[2])? == 0 {
        return Ok(false);
    }
    let tc = tail::type_operators(u64::from(ty), 0x11)?;
    let eq_opr = tc.1 as u32;
    let hash_proc = (tc.1 >> 32) as u32;
    Ok(eq_opr != 0 && hash_proc != 0)
}
pub unsafe extern "C" fn sift_agg_scope_expr_hashable_det(g: *const c_void) -> bool {
    unsafe { scope_pg_call(false, || expr_hashable_det(g.cast_mut().cast())) }
}
pub fn expr_only_rel(root: *mut PgNode, n: u64, relid: u32) -> Result<bool, SiftError> {
    let vnos = nodes::base_expression_relids(root, n)?;
    let ok = bms_count(vnos)? == 1 && bms_is_member(relid as i32, vnos)?;
    bms_free(vnos)?;
    Ok(ok)
}
pub fn collect_rel_atts_bad(n: u64, relid: u32, grp_atts: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 1 {
        let v0 = scope_pg::variable(n, 0)?;
        let att = v0[1] as i16 as i32;
        return Ok(
            v0[0] as u32 == relid && (v0[2] != 0 || att <= 0 || !bms_is_member(att, grp_atts)?)
        );
    }
    let kids = cat::walk_expr_children(n)?;
    for i in 0..list_len(kids)? {
        if collect_rel_atts_bad(list_nth(kids, i)?, relid, grp_atts)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dim_out_walk(
    root: *mut PgNode,
    relid: u32,
    grp_exprs: u64,
    grp_atts: u64,
    pk_in_group: bool,
    seen: &mut bool,
    n: u64,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 21 {
        let ar = nodes::aggref_args_fields(n as usize as *mut PgNode)?;
        if bms_is_member(relid as i32, nodes::varnos(core::ptr::null_mut(), ar.0)?)? {
            return Ok(true);
        }
        if (ar.3 & 3) != 0 {
            let kids = cat::walk_expr_children(n)?;
            for i in 0..list_len(kids)? {
                let ch = list_nth(kids, i)?;
                if ch != ar.1
                    && bms_is_member(relid as i32, nodes::varnos(core::ptr::null_mut(), ch)?)?
                {
                    return Ok(true);
                }
            }
        }
        if ar.1 != 0
            && bms_is_member(relid as i32, nodes::varnos(core::ptr::null_mut(), ar.1)?)?
            && (!expr_only_rel(root, ar.1, relid)? || nodes::node_quiet(ar.1)? == 0)
        {
            return Ok(true);
        }
        return Ok(false);
    }
    if expr_only_rel(root, n, relid)? && t != 28 && t != 29 && t != 49 {
        if nodes::node_quiet(n)? == 0
            || nodes::collation_deterministic(u64::from(expr_type_mod_coll(n)?.2))? == 0
        {
            return Ok(true);
        }
        *seen = true;
        if list_member(grp_exprs, n)? || pk_in_group {
            return Ok(false);
        }
        return collect_rel_atts_bad(n, relid, grp_atts);
    }
    if t == 1 && scope_pg::variable(n, 0)?[0] as u32 == relid {
        return Ok(true);
    }
    let kids = cat::walk_expr_children(n)?;
    for i in 0..list_len(kids)? {
        if dim_out_walk(
            root,
            relid,
            grp_exprs,
            grp_atts,
            pk_in_group,
            seen,
            list_nth(kids, i)?,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn check_dim_output_usage(
    root: *mut PgNode,
    relid: u32,
    out: *mut PgNode,
    extra: *mut PgNode,
    pk_att: i16,
    used_out: &mut bool,
) -> Result<bool, SiftError> {
    *used_out = false;
    let r6 = scope_pg::planner_query(root)?;
    let tlist = scope_pg::query_shape(r6.0)?[3];
    let gc = (r6.2) as usize as u64;
    let mut grp_exprs = 0u64;
    let mut grp_atts = 0u64;
    let mut pk_in_group = false;
    for i in 0..list_len(gc)? {
        let g = cat::sort_expression(list_nth(gc, i)?, tlist)? as usize as u64;
        let vnos = nodes::base_expression_relids(root, g)?;
        let is_mem = bms_is_member(relid as i32, vnos)?;
        let cnt = bms_count(vnos)?;
        bms_free(vnos)?;
        if !is_mem {
            continue;
        }
        if cnt != 1 || nodes::node_quiet(g)? == 0 || !expr_hashable_det(g as usize as *mut PgNode)?
        {
            return Ok(false);
        }
        grp_exprs = lappend(grp_exprs, g)?;
        let (bt, bare) = strip_relabel(g)?;
        if bt == 1 {
            let v0 = scope_pg::variable(bare, 0)?;
            if v0[2] == 0 {
                let att = v0[1] as i16;
                if att == pk_att {
                    pk_in_group = true;
                }
                if att > 0 {
                    grp_atts = bms_add(grp_atts, i32::from(att))?;
                }
            }
        }
    }
    let mut seen = false;
    let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(out)?.0)?;
    if dim_out_walk(
        root,
        relid,
        grp_exprs,
        grp_atts,
        pk_in_group,
        &mut seen,
        out_exprs,
    )? {
        return Ok(false);
    }
    let hv = if !extra.is_null() {
        nodes::grouppathextradata_havingqual(extra)?
    } else {
        0
    };
    if hv != 0 && dim_out_walk(root, relid, grp_exprs, grp_atts, pk_in_group, &mut seen, hv)? {
        return Ok(false);
    }
    for i in 0..list_len(grp_exprs)? {
        if dim_out_walk(
            root,
            relid,
            grp_exprs,
            grp_atts,
            pk_in_group,
            &mut seen,
            list_nth(grp_exprs, i)?,
        )? {
            return Ok(false);
        }
    }
    if !seen && grp_exprs == 0 {
        return Ok(true);
    }
    *used_out = true;
    Ok(grp_exprs != 0)
}
pub fn union_all_branch_ok(q: *mut PgNode, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 48 {
        let so = nodes::setoperationstmt_op_fields(n as usize as *mut PgNode)?;
        return Ok((so[0] & 3) == 3
            && union_all_branch_ok(q, so[1])?
            && union_all_branch_ok(q, so[2])?);
    }
    if t == 34 {
        let rti = nodes::rangetblref_rtindex(n)? as i32;
        let rte = list_nth(scope_pg::query_shape(q)?[1], rti - 1)? as usize as *mut PgNode;
        let r0 = scope_pg::range_entry(rte)?;
        let sub = if (r0.0 & 0xF) == 2 {
            r0.1 as usize as *mut PgNode
        } else {
            core::ptr::null_mut::<PgNode>().cast()
        };
        if sub.is_null() || (r0.0 & (256 | 32)) != 0 {
            return Ok(false);
        }
        let q0 = scope_pg::query_shape(sub)?;
        let q1 = scope_pg::query_clauses(sub)?;
        let q2 = scope_pg::query_features(sub)?;
        let q3 = scope_pg::query_limits(sub)?;
        if (q0[0] & 1) == 0
            || q3.3 != 0
            || (q2.0 & 64) != 0
            || nodes::query_reads_rls(sub)? != 0
            || nodes::volatile(sub)? != 0
            || nodes::vars_at_level(sub)? != 0
        {
            return Ok(false);
        }
        return Ok(if !q1.0.is_null() {
            union_all_branch_ok(sub, q1.0 as usize as u64)?
        } else {
            nodes::query_raises(sub)? == 0
        });
    }
    Ok(false)
}
pub fn union_all_query_ok(q: *mut PgNode) -> Result<bool, SiftError> {
    if q.is_null() {
        return Ok(false);
    }
    let q0 = scope_pg::query_shape(q)?;
    let q1 = scope_pg::query_clauses(q)?;
    let q2 = scope_pg::query_features(q)?;
    let q3 = scope_pg::query_limits(q)?;
    Ok((q0[0] & 1) != 0
        && q3.3 == 0
        && (q2.0 & (64 | 8 | 1 | 2 | 4)) == 0
        && !q1.0.is_null()
        && q1.3.is_null()
        && q3.0 == 0
        && q3.1 == 0
        && q2.3 == 0
        && nodes::query_reads_rls(q)? == 0
        && nodes::volatile(q)? == 0
        && nodes::vars_at_level(q)? == 0
        && union_all_branch_ok(q, q1.0 as usize as u64)?)
}
pub fn dim_rel_source_ok(
    root: *mut sift_abi::HostPlannerInfo,
    drel: *mut PgNode,
    is_union_all_out: &mut bool,
) -> Result<bool, SiftError> {
    *is_union_all_out = false;
    let dr_id = scope_pg::relation_base(drel)?.0 as u32;
    let rte = rte_fetch(root.cast(), dr_id)?.cast::<PgNode>();
    if plain_table(rte.cast())? {
        return Ok(true);
    }
    let r0 = scope_pg::range_entry(rte.cast())?;
    let r2 = scope_pg::range_details(rte.cast())?;
    if (r0.0 & 0xF) == 2 && r0.1 != 0 && (r0.0 & (256 | 32)) == 0 {
        if !union_all_query_ok(r0.1 as usize as *mut PgNode)? {
            return Ok(false);
        }
        let subroot = scope_pg::relation_size(drel)?[3] as usize as *mut PgNode;
        if !subroot.is_null() {
            let subp = scope_pg::planner_query(subroot)?.0;
            if nodes::planned_query_may_raise(subroot)? != 0 || nodes::volatile(subp)? != 0 {
                return Ok(false);
            }
        } else if (r2.0 & 1) != 0 {
            let r8 = scope_pg::planner_limits(root.cast())?;
            let arr_sz = (r8.0 >> 33) as u32;
            let apps = r8.3;
            for i in 0..list_len(apps)? {
                let app = nodes::appendrelinfo_parent_relid_fields(
                    list_nth(apps, i)? as usize as *mut PgNode
                )?;
                if app.0 as u32 != dr_id {
                    continue;
                }
                let child = if (app.1 as u32) < arr_sz {
                    rel_at(root.cast(), app.1 as i32)?
                } else {
                    core::ptr::null_mut::<PgNode>().cast()
                };
                if child.is_null() {
                    continue;
                }
                let cbr = scope_pg::relation_base(child)?.1 as usize as *mut PgNode;
                let cex = nodes::pathtarget_exprs(scope_pg::relation_paths(child)?.0)? as usize
                    as *mut PgNode;
                let csr = scope_pg::relation_size(child)?[3] as usize as *mut PgNode;
                if nodes::rel_security_ok(root.cast(), child)? == 0
                    || nodes::planned_rinfos_may_raise(root.cast(), cbr)? != 0
                    || nodes::volatile(cbr)? != 0
                    || nodes::subplans(cbr)? != 0
                    || nodes::volatile(cex)? != 0
                    || nodes::subplans(cex)? != 0
                    || nodes::planned_dim_may_raise(root.cast(), (cex) as usize as u64)? != 0
                {
                    return Ok(false);
                }
                if !csr.is_null() {
                    let csrp = scope_pg::planner_query(csr)?.0;
                    if nodes::planned_query_may_raise(csr)? != 0
                        || nodes::query_reads_rls(csrp)? != 0
                        || nodes::volatile(csrp)? != 0
                    {
                        return Ok(false);
                    }
                }
            }
        } else {
            return Ok(false);
        }
        *is_union_all_out = true;
        return Ok(true);
    }
    if (r0.0 & 0xF) == 3 && (r0.0 & 64) == 0 && r0.2 == 0 {
        let body = cost::cte_root_rs(root, rte);
        let rname = unsafe { guard::cstr_or_empty(u2p::<c_char>(r2.2)) };
        let ctes =
            scope_pg::query_clauses(scope_pg::planner_query(root.cast())?.0)?.1 as usize as u64;
        let mut cte_q = core::ptr::null_mut::<PgNode>();
        let mut cte_rec = false;
        for i in 0..list_len(ctes)? {
            let ci = nodes::commontableexpr_ctename_fields(list_nth(ctes, i)?)?;
            let cname = unsafe { guard::cstr_or_empty(u2p::<c_char>(ci.0)) };
            if cname == rname {
                cte_q = (ci.2 as usize as *mut PgNode).cast();
                cte_rec = ci.1 != 0;
            }
        }
        if cte_q.is_null()
            || cte_rec
            || body.is_null()
            || !union_all_query_ok(cte_q.cast())?
            || nodes::planned_query_may_raise((body).cast())? != 0
            || nodes::volatile(read::planner_parse(body).cast())? != 0
        {
            return Ok(false);
        }
        *is_union_all_out = true;
        return Ok(true);
    }
    Ok(false)
}
pub fn has_enforced_fk(
    root: *mut PgNode,
    fact: *mut PgNode,
    fk_att: i16,
    drel: *mut PgNode,
    pk_att: i16,
) -> Result<bool, SiftError> {
    let f_oid = scope_pg::range_relation(rte_fetch(root, scope_pg::relation_base(fact)?.0 as u32)?)?
        .0 as u32;
    let d_oid = scope_pg::range_relation(rte_fetch(root, scope_pg::relation_base(drel)?.0 as u32)?)?
        .0 as u32;
    let f_rel = cat::table_open(u64::from(f_oid))?;
    let fks = tail::foreign_keys(f_rel)?;
    let mut found = false;
    for i in 0..list_len(fks)? {
        let fk = tail::foreign_key_info(list_nth(fks, i)? as usize as *mut PgNode)?;
        let nkeys = (fk.2 & 0xFFFF) as i32;
        let ck0 = ((fk.2 >> 16) & 0xFFFF) as u16 as i16;
        let fk0 = ((fk.2 >> 32) & 0xFFFF) as u16 as i16;
        if fk.0 as u32 != f_oid
            || fk.1 as u32 != d_oid
            || nkeys != 1
            || ck0 != fk_att
            || fk0 != pk_att
        {
            continue;
        }
        if tail::foreign_key_enforced(fk.3)? != 0 {
            found = true;
            break;
        }
    }
    let _ = cat::table_close(f_rel, PG_LOCK_NO_LOCK)?;
    Ok(found)
}
pub fn scope_facts_joininfo_ok(
    root: *mut PgNode,
    fact: *mut PgNode,
    dim_relids: u64,
) -> Result<bool, SiftError> {
    let (mut pool, sjs) = pack_special_joins(scope_pg::planner_join_info(root)?.1)?;
    let f_ji = scope_pg::relation_shape(fact)?.2;
    let nji = list_len(f_ji)?;
    let mut jis = Vec::with_capacity(nji.max(0) as usize);
    for i in 0..nji {
        let req = nodes::restrict_info_fields(list_nth(f_ji, i)?)?.2;
        let off = pool.len() as u32;
        let mut r = bms_next(req, -1)?;
        while r >= 0 {
            pool.push(r as u32);
            r = bms_next(req, r)?;
        }
        jis.push(RtiSpan {
            off,
            len: pool.len() as u32 - off,
        });
    }
    let dims: Vec<u32> = collect_rtis(dim_relids)?
        .into_iter()
        .map(|x| x as u32)
        .collect();
    let f_id = scope_pg::relation_base(fact)?.0 as u32;
    Ok(facts_joininfo_ok(&pool, f_id, &dims, &jis, &sjs))
}
#[derive(Debug)]
pub struct DimJoinEdgeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub root: *mut PgNode,
    pub fact: *mut PgNode,
    pub drel: *mut PgNode,
    pub is_left_out: &'a0 mut bool,
    pub pk_att: &'a1 mut i16,
    pub fk_att: &'a2 mut i16,
    pub pk_type: &'a3 mut u32,
    pub pk_index_out: &'a4 mut u32,
    pub check_unique: bool,
    pub need_fk: bool,
}
pub fn dim_join_edge(
    DimJoinEdgeArgs {
        root,
        fact,
        drel,
        is_left_out,
        pk_att,
        fk_att,
        pk_type,
        pk_index_out,
        check_unique,
        need_fk,
    }: DimJoinEdgeArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    *is_left_out = false;
    *pk_index_out = 0;
    let d_id = scope_pg::relation_base(drel)?.0 as u32;
    let f_id = scope_pg::relation_base(fact)?.0 as u32;
    let r1 = scope_pg::planner_join_info(root)?;
    let (pool, sjs) = pack_special_joins(r1.1)?;
    if nodes::rel_has_placeholder(root, u64::from(d_id))? != 0 {
        return Ok(false);
    }
    let (is_left, ojrelid) = match classify_rel_left_join(&pool, d_id, f_id, false, &sjs) {
        RelLeftJoin::Inner => (false, 0),
        RelLeftJoin::Left(oj) => (true, oj),
        RelLeftJoin::Invalid => return Ok(false),
    };
    let d_ji = scope_pg::relation_shape(drel)?.2;
    if is_left {
        let all_base = scope_pg::planner_query(root)?.1;
        for i in 0..list_len(r1.0)? {
            let ec = list_nth(r1.0, i)?;
            let e0 = scope_pg::equivalence(ec, 0)?;
            let e1 = scope_pg::equivalence(ec, 1)?;
            let ec_base = bms_intersect(e0[2], all_base)?;
            let multi = bms_count(ec_base)? > 1;
            bms_free(ec_base)?;
            if bms_is_member(d_id as i32, e0[2])? && (multi || list_len(e1[1])? > 1) {
                return Ok(false);
            }
        }
        if list_len(d_ji)? != 1 {
            return Ok(false);
        }
        let ri = nodes::restrict_info_fields(list_nth(d_ji, 0)?)?;
        if bms_is_member(ojrelid as i32, ri.2)?
            || nodes::volatile(ri.0 as usize as *mut PgNode)? != 0
            || tag(ri.0)? != 3
        {
            return Ok(false);
        }
        let Some((op, a, b, a0, b0)) = extract_plain_var_op2(ri.0)? else {
            return Ok(false);
        };
        let (dv, fv) = if a0[0] as u32 == d_id && b0[0] as u32 == f_id {
            (a, b)
        } else if b0[0] as u32 == d_id && a0[0] as u32 == f_id {
            (b, a)
        } else {
            return Ok(false);
        };
        let d_ty = scope_pg::variable(dv, 1)?[0] as u32;
        let f_ty = scope_pg::variable(fv, 1)?[0] as u32;
        if !is_int_type(d_ty)
            || !is_int_type(f_ty)
            || nodes::operator_strategy(op[1], INTEGER_BTREE_FAM_OID)? != 3
            || nodes::collation_deterministic((op[3] >> 32) as u32 as u64)? == 0
        {
            return Ok(false);
        }
        *pk_att = scope_pg::variable(dv, 0)?[1] as i16;
        *fk_att = scope_pg::variable(fv, 0)?[1] as i16;
        *pk_type = d_ty;
        *is_left_out = true;
        if !check_unique {
            return Ok(true);
        }
        *pk_index_out = scope_unique_op_index(drel, *pk_att, op[1] as u32)?;
        return Ok(*pk_index_out != 0);
    }
    if d_ji != 0 {
        return Ok(false);
    }
    let mut ec_hits = 0i32;
    let mut hit = 0u64;
    for i in 0..list_len(r1.0)? {
        let ec = list_nth(r1.0, i)?;
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(d_id as i32, e0[2])? || bms_count(e0[2])? == 1 {
            continue;
        }
        if (e0[0] & 4) != 0 {
            return Ok(false);
        }
        let mems = scope_pg::equivalence(ec, 1)?[1];
        let (mut dv, mut fv, mut touches_d, mut bad) = (0u64, 0u64, false, false);
        for j in 0..list_len(mems)? {
            let em = scope_pg::equivalence(list_nth(mems, j)?, 3)?;
            if (em[1] & 3) != 0 {
                continue;
            }
            let (vt, v) = strip_relabel(em[0])?;
            if vt != 1 || scope_pg::variable(v, 0)?[2] != 0 {
                bad = true;
                break;
            }
            let vno = scope_pg::variable(v, 0)?[0] as u32;
            if vno == d_id {
                touches_d = true;
                bad |= dv != 0;
                dv = v;
            } else if vno == f_id {
                bad |= fv != 0;
                fv = v;
            } else {
                bad = true;
            }
        }
        if !touches_d {
            continue;
        }
        if bad || dv == 0 || fv == 0 {
            return Ok(false);
        }
        let d_ty = scope_pg::variable(dv, 1)?[0] as u32;
        let f_ty = scope_pg::variable(fv, 1)?[0] as u32;
        if !is_int_type(d_ty) || !is_int_type(f_ty) {
            return Ok(false);
        }
        *pk_att = scope_pg::variable(dv, 0)?[1] as i16;
        *fk_att = scope_pg::variable(fv, 0)?[1] as i16;
        *pk_type = d_ty;
        hit = ec;
        ec_hits += 1;
    }
    if ec_hits != 1 || !scope_ec_equality(hit, *pk_type)? {
        return Ok(false);
    }
    if check_unique {
        *pk_index_out = scope_unique_col_oid(drel, *pk_att, hit)?;
        if *pk_index_out == 0 {
            return Ok(false);
        }
    }
    if need_fk {
        let d_br = scope_pg::relation_base(drel)?.1;
        let f_nn = scope_pg::relation_paths(fact)?.2;
        if d_br != 0
            || !bms_is_member(i32::from(*fk_att), f_nn)?
            || !has_enforced_fk(root, fact, *fk_att, drel, *pk_att)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn register_dim_out_expr(
    p: *mut CScopePlan,
    k: i32,
    d: i32,
    e: *mut PgNode,
    is_group_key: bool,
) -> Result<i32, SiftError> {
    unsafe {
        let pl = &mut *p;
        for i in 0..pl.spec.ngroup_dims {
            let existing = (*pl.spec.dim_groups.add(i as usize)).expr;
            if expr_eq(existing.cast(), e)? {
                return Ok(i);
            }
        }
        let (is_left, drel) = {
            let dr = &*pl.dim_rels.add(k as usize);
            (dr.left, dr.rel)
        };
        let nout_list = {
            let dj = &mut *pl.spec.dim_joins.add(k as usize);
            let nl = lappend((dj.out_exprs) as usize as u64, (e) as usize as u64)?;
            dj.out_exprs = u2p(nl);
            list_len(nl)?
        };
        if is_left {
            let dr_id = scope_pg::relation_base(drel.cast())?.0 as u32;
            let ne = null_expr(pl.root.cast(), dr_id, e)?;
            pl.dim_null_exprs = u2p(lappend((pl.dim_null_exprs) as usize as u64, ne)?);
        }
        let slot = sift_agg_scope_add_dim_group(p);
        if is_group_key {
            pl.spec.ngroup_key_dims += 1;
        }
        let (ty, _, coll) = expr_type_mod_coll((e) as usize as u64)?;
        *pl.spec.dim_groups.add(slot as usize) = CScopeDimGroup {
            expr: e.cast(),
            dim: d,
            r#type: ty,
            coll,
            join: k,
            attr: 1 + nout_list,
        };
        pl.spec.dim_mask |= 1u32 << (d as u32);
        if slot == 0 {
            pl.spec.group_dim = d;
            pl.spec.group_dim_type = ty;
            pl.dim_group_expr = e.cast();
        }
        Ok(slot)
    }
}
pub fn dim_rel_layout_dim(p: *const CScopePlan, k: i32) -> Result<i32, SiftError> {
    let col = dim_fk_col(p, k)?;
    Ok(if col > 0 {
        unsafe { sift_agg_scope_find_layout_dim(p, col, 0, SIFT_SLDIM_INT) }
    } else {
        -1
    })
}
pub fn pext_expr_single_rel(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut PgNode,
    require_bool: bool,
    require_hashable: bool,
    rid_out: &mut u32,
) -> Result<bool, SiftError> {
    if require_bool && expr_type_mod_coll((n) as usize as u64)?.0 != OID_BOOL {
        return Ok(false);
    }
    let vnos = nodes::base_expression_relids(root.cast(), (n) as usize as u64)?;
    let ok = bms_count(vnos)? == 1
        && nodes::node_quiet((n) as usize as u64)? != 0
        && (!require_hashable || expr_hashable_det(n)?);
    if ok {
        *rid_out = bms_singleton_member(vnos)? as u32;
    }
    bms_free(vnos)?;
    Ok(ok)
}
pub fn pext_topk_dim_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    drel: *mut PgNode,
) -> Result<bool, SiftError> {
    if drel.is_null() {
        return Ok(false);
    }
    let d0 = scope_pg::relation_base(drel)?;
    let d3 = scope_pg::relation_shape(drel)?;
    if (d3.0 & 1) == 0
        || d0.2 != 0
        || !plain_table(rte_fetch(root.cast(), d0.0 as u32)?)?
        || nodes::rel_security_ok(root.cast(), drel)? == 0
    {
        return Ok(false);
    }
    for i in 0..list_len(d0.1)? {
        let cl = nodes::restrict_info_fields(list_nth(d0.1, i)?)?.0;
        if nodes::node_alone(cl)? == 0 || nodes::planned_dim_may_raise(root.cast(), cl)? != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn add_dim_out_walk(p: *mut CScopePlan, n: u64, ok: &mut bool) -> Result<(), SiftError> {
    if n == 0 || !*ok || tag(n)? == 21 {
        return Ok(());
    }
    let pl = unsafe { &*p };
    for i in 0..pl.spec.ngroup_dims {
        let existing = unsafe { (*pl.spec.dim_groups.add(i as usize)).expr };
        if expr_eq(existing.cast(), n as usize as *mut PgNode)? {
            return Ok(());
        }
    }
    let vnos = nodes::base_expression_relids(pl.root.cast(), n)?;
    let t = tag(n)?;
    if bms_count(vnos)? == 1 && t != 28 && t != 29 && t != 49 {
        let rid = bms_singleton_member(vnos)? as u32;
        for k in 0..pl.ndim_rels {
            let dr_id =
                scope_pg::relation_base(unsafe { ((*pl.dim_rels.add(k as usize)).rel).cast() })?.0
                    as u32;
            if dr_id == rid {
                let d = dim_rel_layout_dim(p, k)?;
                bms_free(vnos)?;
                if d < 0
                    || nodes::node_quiet(n)? == 0
                    || register_dim_out_expr(p, k, d, u2p(n), false)? < 0
                {
                    *ok = false;
                }
                return Ok(());
            }
        }
    }
    bms_free(vnos)?;
    let kids = cat::walk_expr_children(n)?;
    for i in 0..list_len(kids)? {
        add_dim_out_walk(p, list_nth(kids, i)?, ok)?;
    }
    Ok(())
}
pub fn pext_walk_dim_outs(
    p: *mut CScopePlan,
    out: *mut PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let mut ok = true;
    crate::plan::scope::lookup_map::walk_output_expressions(out, extra, |expr| {
        add_dim_out_walk(p, expr, &mut ok)
    })?;
    Ok(ok)
}
pub fn topk_dim_expr(
    p: &mut CScopePlan,
    e: u64,
    dim_needed: &mut [bool],
) -> Result<i32, SiftError> {
    let pl = &mut *p;
    if pl.ndim_rels == 0 || e == 0 {
        return Ok(-1);
    }
    let vnos = nodes::base_expression_relids(pl.root.cast(), e)?;
    if bms_count(vnos)? != 1 {
        bms_free(vnos)?;
        return Ok(-1);
    }
    let rid = bms_singleton_member(vnos)? as u32;
    bms_free(vnos)?;
    if nodes::volatile(e as usize as *mut PgNode)? != 0
        || nodes::subplans(e as usize as *mut PgNode)? != 0
        || nodes::planned_dim_may_raise(pl.root.cast(), e)? != 0
    {
        return Ok(-1);
    }
    for k in 0..pl.ndim_rels as usize {
        let dr_id = scope_pg::relation_base(unsafe { (*pl.dim_rels.add(k)).rel.cast() })?.0 as u32;
        if dr_id == rid {
            let rew = strip_nullingrels(e)?;
            let idx = list_len((pl.spec.topk_dim_exprs) as usize as u64)?;
            let _ = cat::change_vars(rew, u64::from(rid), 1)?;
            let _ = nodes::fix_ops(rew)?;
            dim_needed[k] = true;
            let pair = lappend(list_make1(cat::make_integer(k as u64)?)?, rew)?;
            pl.spec.topk_dim_exprs = u2p(lappend((pl.spec.topk_dim_exprs) as usize as u64, pair)?);
            return Ok(-6 - 2 - idx * 8);
        }
    }
    Ok(-1)
}
pub fn pext_collect_topk_quals(p: *mut CScopePlan, k: i32) -> Result<(), SiftError> {
    let dr = unsafe { (*(*p).dim_rels.add(k as usize)).rel };
    let d0 = scope_pg::relation_base(dr.cast())?;
    let mut quals = 0u64;
    for i in 0..list_len(d0.1)? {
        let q = copy_obj(nodes::restrict_info_fields(list_nth(d0.1, i)?)?.0)?;
        let _ = cat::change_vars(q, d0.0, 1)?;
        let _ = nodes::fix_ops(q)?;
        quals = lappend(quals, q)?;
    }
    unsafe {
        let td = (*p).spec.topk_dims.cast::<CScopeTopkDim>().add(k as usize);
        (*td).quals = u2p(quals);
    }
    Ok(())
}
/// C-ABI mirror of `ScopeTopkDim` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeTopkDim {
    pub left: bool,
    pub pk_index: u32,
    pub fk_col: c_int,
    pub fk_att: i16,
    pub fk_type: u32,
    pub quals: *mut c_void,
}
#[inline]
pub fn pext_ref_pair(ref_list: *const PgNode) -> Result<(i32, i32), SiftError> {
    Ok((
        list_nth_int((ref_list.cast_mut()) as usize as u64, 0)?,
        list_nth_int((ref_list.cast_mut()) as usize as u64, 1)?,
    ))
}
#[inline]
pub fn pext_append_map_meas(
    p: *mut CScopePlan,
    m: i32,
    path: i32,
    key: *const c_char,
) -> Result<(), SiftError> {
    let t0 = cat::make_integer(m as i64 as u64)?;
    let t1 = cat::make_integer(path as i64 as u64)?;
    let t2 = cat::make_string(key.cast_mut().cast())?;
    let triple = lappend(lappend(list_make1(t0)?, t1)?, t2)?;
    unsafe {
        let pl = &mut *p;
        pl.spec.map_meas = u2p(lappend((pl.spec.map_meas) as usize as u64, triple)?);
    }
    Ok(())
}
