use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- plan_ext (`agg_plan_scope_plan_ext.c`) ---- */
pub fn pext_match_json(
    p: *const CScopePlan,
    arg: *const c_void,
    col_out: &mut i32,
    path_out: &mut i32,
    typid_out: &mut u32,
    store_out: &mut u32,
    key_out: &mut *const c_char,
) -> Result<bool, SiftError> {
    *key_out = ptr::null();
    let r = cat(5, p2u(p), p2u(arg), 1, &[1, 0, 0])?;
    if r[0] != 0 {
        *col_out = r[1] as u32 as i32;
        *path_out = (r[1] >> 32) as u32 as i32;
        *typid_out = r[2] as u32;
        *store_out = (r[2] >> 32) as u32;
        *key_out = u2p(r[3]);
        return Ok(true);
    }
    let (bt, bare) = strip_relabel(p2u(arg))?;
    if bt == 12 {
        let ci = scope_pg::node_fields(bare, 0, 3)?;
        if let Some((alt_ty, _)) = measure_json_retry_cast(true, ci[1] as u32, 0) {
            let r2 = cat(5, p2u(p), bare, 1, &[2, u64::from(alt_ty), 0])?;
            if r2[0] != 0 {
                *col_out = r2[1] as u32 as i32;
                *path_out = (r2[1] >> 32) as u32 as i32;
                *typid_out = ci[1] as u32;
                *store_out = (r2[2] >> 32) as u32;
                *key_out = u2p(r2[3]);
                return Ok(true);
            }
        }
    } else if bt == 4 {
        let fe = scope_pg::node_fields(bare, 0, 2)?;
        if list_len(fe[0])? == 1
            && let Some((alt_ty, alt_fn)) = measure_json_retry_cast(false, 0, fe[1] as u32)
        {
            let r2 = cat(
                5,
                p2u(p),
                bare,
                1,
                &[3, u64::from(alt_ty), u64::from(alt_fn)],
            )?;
            if r2[0] != 0 {
                *col_out = r2[1] as u32 as i32;
                *path_out = (r2[1] >> 32) as u32 as i32;
                *typid_out = fe[2] as u32;
                *store_out = (r2[2] >> 32) as u32;
                *key_out = u2p(r2[3]);
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn strip_nullingrels(n: u64) -> Result<u64, SiftError> {
    let cp = copy_obj(n)?;
    Ok(cat(2, cp, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 9])?[0])
}
pub fn null_expr(_root: u64, relid: u32, e: u64) -> Result<u64, SiftError> {
    let cp = copy_obj(e)?;
    let out = cat(2, cp, 1, 0, &[u64::from(relid), 0, 0, 0, 0, 0, 0, 9])?[0];
    let _ = scope_pg::expression(out, 0, 59)?;
    Ok(out)
}
pub fn expr_hashable_det(g: u64) -> Result<bool, SiftError> {
    let (bt, bare) = strip_relabel(g)?;
    let (ty, _, coll) = expr_type_mod_coll(g)?;
    if scope_pg::expression(u64::from(coll), 0, 13)?[0] == 0 {
        return Ok(false);
    }
    if bt == 1 && scope_pg::expression(scope_pg::variable(bare, 1)?[2], 0, 13)?[0] == 0 {
        return Ok(false);
    }
    let tc = cat(3, u64::from(ty), 13, 1, &[0x11])?;
    let eq_opr = tc[1] as u32;
    let hash_proc = (tc[1] >> 32) as u32;
    Ok(eq_opr != 0 && hash_proc != 0)
}
pub unsafe extern "C" fn sift_agg_scope_expr_hashable_det(g: *const c_void) -> bool {
    unsafe { scope_pg_call(false, || expr_hashable_det(p2u(g))) }
}
pub fn expr_only_rel(root: u64, n: u64, relid: u32) -> Result<bool, SiftError> {
    let vnos = scope_pg::expression(root, n, 55)?[0];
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
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if collect_rel_atts_bad(list_nth(kids, i)?, relid, grp_atts)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dim_out_walk(
    root: u64,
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
        let ar = scope_pg::node_fields(n, 0, 17)?;
        if bms_is_member(relid as i32, scope_pg::expression(0, ar[0], 5)?[0])? {
            return Ok(true);
        }
        if (ar[3] & 3) != 0 {
            let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
            for i in 0..list_len(kids)? {
                let ch = list_nth(kids, i)?;
                if ch != ar[1] && bms_is_member(relid as i32, scope_pg::expression(0, ch, 5)?[0])? {
                    return Ok(true);
                }
            }
        }
        if ar[1] != 0
            && bms_is_member(relid as i32, scope_pg::expression(0, ar[1], 5)?[0])?
            && (!expr_only_rel(root, ar[1], relid)? || scope_pg::expression(ar[1], 0, 16)?[0] == 0)
        {
            return Ok(true);
        }
        return Ok(false);
    }
    if expr_only_rel(root, n, relid)? && t != 28 && t != 29 && t != 49 {
        if scope_pg::expression(n, 0, 16)?[0] == 0
            || scope_pg::expression(u64::from(expr_type_mod_coll(n)?.2), 0, 13)?[0] == 0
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
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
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
    root: u64,
    relid: u32,
    out: u64,
    extra: u64,
    pk_att: i16,
    used_out: &mut bool,
) -> Result<bool, SiftError> {
    *used_out = false;
    let r6 = scope_pg::relation(root, 6)?;
    let tlist = scope_pg::query_fields(r6[0], 0)?[3];
    let gc = r6[2];
    let mut grp_exprs = 0u64;
    let mut grp_atts = 0u64;
    let mut pk_in_group = false;
    for i in 0..list_len(gc)? {
        let g = cat(2, list_nth(gc, i)?, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
        let vnos = scope_pg::expression(root, g, 55)?[0];
        let is_mem = bms_is_member(relid as i32, vnos)?;
        let cnt = bms_count(vnos)?;
        bms_free(vnos)?;
        if !is_mem {
            continue;
        }
        if cnt != 1 || scope_pg::expression(g, 0, 16)?[0] == 0 || !expr_hashable_det(g)? {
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
    let out_exprs = scope_pg::plan_fields(scope_pg::relation(out, 5)?[0], 1, 9)?[0];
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
    let hv = if extra != 0 {
        scope_pg::plan_fields(extra, 2, 9)?[0]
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
pub fn union_all_branch_ok(q: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 48 {
        let so = scope_pg::node_fields(n, 0, 23)?;
        return Ok((so[0] & 3) == 3
            && union_all_branch_ok(q, so[1])?
            && union_all_branch_ok(q, so[2])?);
    }
    if t == 34 {
        let rti = scope_pg::node_fields(n, 0, 14)?[0] as i32;
        let rte = list_nth(scope_pg::query_fields(q, 0)?[1], rti - 1)?;
        let r0 = scope_pg::range_table(rte, 0)?;
        let sub = if (r0[0] & 0xF) == 2 { r0[1] } else { 0 };
        if sub == 0 || (r0[0] & (256 | 32)) != 0 {
            return Ok(false);
        }
        let q0 = scope_pg::query_fields(sub, 0)?;
        let q1 = scope_pg::query_fields(sub, 1)?;
        let q2 = scope_pg::query_fields(sub, 2)?;
        let q3 = scope_pg::query_fields(sub, 3)?;
        if (q0[0] & 1) == 0
            || q3[3] != 0
            || (q2[0] & 64) != 0
            || scope_pg::expression(sub, 0, 38)?[0] != 0
            || scope_pg::expression(sub, 0, 7)?[0] != 0
            || scope_pg::expression(sub, 0, 9)?[0] != 0
        {
            return Ok(false);
        }
        return Ok(if q1[0] != 0 {
            union_all_branch_ok(sub, q1[0])?
        } else {
            scope_pg::expression(sub, 0, 43)?[0] == 0
        });
    }
    Ok(false)
}
pub fn union_all_query_ok(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let q0 = scope_pg::query_fields(q, 0)?;
    let q1 = scope_pg::query_fields(q, 1)?;
    let q2 = scope_pg::query_fields(q, 2)?;
    let q3 = scope_pg::query_fields(q, 3)?;
    Ok((q0[0] & 1) != 0
        && q3[3] == 0
        && (q2[0] & (64 | 8 | 1 | 2 | 4)) == 0
        && q1[0] != 0
        && q1[3] == 0
        && q3[0] == 0
        && q3[1] == 0
        && q2[3] == 0
        && scope_pg::expression(q, 0, 38)?[0] == 0
        && scope_pg::expression(q, 0, 7)?[0] == 0
        && scope_pg::expression(q, 0, 9)?[0] == 0
        && union_all_branch_ok(q, q1[0])?)
}
pub fn dim_rel_source_ok(
    root: u64,
    drel: u64,
    is_union_all_out: &mut bool,
) -> Result<bool, SiftError> {
    *is_union_all_out = false;
    let dr_id = scope_pg::relation(drel, 0)?[0] as u32;
    let rte = rte_fetch(root, dr_id)?;
    if plain_table(rte)? {
        return Ok(true);
    }
    let r0 = scope_pg::range_table(rte, 0)?;
    let r2 = scope_pg::range_table(rte, 2)?;
    if (r0[0] & 0xF) == 2 && r0[1] != 0 && (r0[0] & (256 | 32)) == 0 {
        if !union_all_query_ok(r0[1])? {
            return Ok(false);
        }
        let subroot = scope_pg::relation(drel, 4)?[3];
        if subroot != 0 {
            let subp = scope_pg::relation(subroot, 6)?[0];
            if scope_pg::expression(subroot, 0, 41)?[0] != 0
                || scope_pg::expression(subp, 0, 7)?[0] != 0
            {
                return Ok(false);
            }
        } else if (r2[0] & 1) != 0 {
            let r8 = scope_pg::relation(root, 8)?;
            let arr_sz = (r8[0] >> 33) as u32;
            let apps = r8[3];
            for i in 0..list_len(apps)? {
                let app = scope_pg::node_fields(list_nth(apps, i)?, 0, 26)?;
                if app[0] as u32 != dr_id {
                    continue;
                }
                let child = if (app[1] as u32) < arr_sz {
                    rel_at(root, app[1] as i32)?
                } else {
                    0
                };
                if child == 0 {
                    continue;
                }
                let cbr = scope_pg::relation(child, 0)?[1];
                let cex = scope_pg::plan_fields(scope_pg::relation(child, 5)?[0], 1, 9)?[0];
                let csr = scope_pg::relation(child, 4)?[3];
                if scope_pg::expression(root, child, 37)?[0] == 0
                    || scope_pg::expression(root, cbr, 42)?[0] != 0
                    || scope_pg::expression(cbr, 0, 7)?[0] != 0
                    || scope_pg::expression(cbr, 0, 8)?[0] != 0
                    || scope_pg::expression(cex, 0, 7)?[0] != 0
                    || scope_pg::expression(cex, 0, 8)?[0] != 0
                    || scope_pg::expression(root, cex, 40)?[0] != 0
                {
                    return Ok(false);
                }
                if csr != 0 {
                    let csrp = scope_pg::relation(csr, 6)?[0];
                    if scope_pg::expression(csr, 0, 41)?[0] != 0
                        || scope_pg::expression(csrp, 0, 38)?[0] != 0
                        || scope_pg::expression(csrp, 0, 7)?[0] != 0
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
    if (r0[0] & 0xF) == 3 && (r0[0] & 64) == 0 && r0[2] == 0 {
        let body = crate::plan::pb::cost::cte_root_rs(root as *mut _, u2p(rte));
        let rname = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(r2[2])) };
        let ctes = scope_pg::query_fields(scope_pg::relation(root, 6)?[0], 1)?[1];
        let mut cte_q = 0u64;
        let mut cte_rec = false;
        for i in 0..list_len(ctes)? {
            let ci = scope_pg::node_fields(list_nth(ctes, i)?, 0, 25)?;
            let cname = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(ci[0])) };
            if cname == rname {
                cte_q = ci[2];
                cte_rec = ci[1] != 0;
            }
        }
        if cte_q == 0
            || cte_rec
            || body.is_null()
            || !union_all_query_ok(cte_q)?
            || scope_pg::expression(body as u64, 0, 41)?[0] != 0
            || scope_pg::expression(
                crate::plan::host::client::read::planner_parse(body as u64),
                0,
                7,
            )?[0]
                != 0
        {
            return Ok(false);
        }
        *is_union_all_out = true;
        return Ok(true);
    }
    Ok(false)
}
pub fn has_enforced_fk(
    root: u64,
    fact: u64,
    fk_att: i16,
    drel: u64,
    pk_att: i16,
) -> Result<bool, SiftError> {
    let f_oid = scope_pg::range_table(rte_fetch(root, scope_pg::relation(fact, 0)?[0] as u32)?, 1)?
        [0] as u32;
    let d_oid = scope_pg::range_table(rte_fetch(root, scope_pg::relation(drel, 0)?[0] as u32)?, 1)?
        [0] as u32;
    let f_rel = cat(3, u64::from(f_oid), 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let fks = cat(3, f_rel, 3, 2, &[])?[0];
    let mut found = false;
    for i in 0..list_len(fks)? {
        let fk = cat(3, list_nth(fks, i)?, 4, 3, &[])?;
        let nkeys = (fk[2] & 0xFFFF) as i32;
        let ck0 = ((fk[2] >> 16) & 0xFFFF) as u16 as i16;
        let fk0 = ((fk[2] >> 32) & 0xFFFF) as u16 as i16;
        if fk[0] as u32 != f_oid
            || fk[1] as u32 != d_oid
            || nkeys != 1
            || ck0 != fk_att
            || fk0 != pk_att
        {
            continue;
        }
        if cat(3, fk[3], 1, 3, &[])?[0] != 0 {
            found = true;
            break;
        }
    }
    let _ = cat(3, f_rel, 6, 0, &[PG_LOCK_NO_LOCK])?;
    Ok(found)
}
pub fn scope_facts_joininfo_ok(root: u64, fact: u64, dim_relids: u64) -> Result<bool, SiftError> {
    let (mut pool, sjs) = pack_special_joins(scope_pg::relation(root, 1)?[1])?;
    let f_ji = scope_pg::relation(fact, 3)?[2];
    let nji = list_len(f_ji)?;
    let mut jis = Vec::with_capacity(nji.max(0) as usize);
    for i in 0..nji {
        let req = scope_pg::node_fields(list_nth(f_ji, i)?, 0, 12)?[2];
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
    let f_id = scope_pg::relation(fact, 0)?[0] as u32;
    Ok(facts_joininfo_ok(&pool, f_id, &dims, &jis, &sjs))
}
#[allow(clippy::too_many_arguments)]
pub fn dim_join_edge(
    root: u64,
    fact: u64,
    drel: u64,
    is_left_out: &mut bool,
    pk_att: &mut i16,
    fk_att: &mut i16,
    pk_type: &mut u32,
    pk_index_out: &mut u32,
    check_unique: bool,
    need_fk: bool,
) -> Result<bool, SiftError> {
    *is_left_out = false;
    *pk_index_out = 0;
    let d_id = scope_pg::relation(drel, 0)?[0] as u32;
    let f_id = scope_pg::relation(fact, 0)?[0] as u32;
    let r1 = scope_pg::relation(root, 1)?;
    let (pool, sjs) = pack_special_joins(r1[1])?;
    if scope_pg::expression(root, u64::from(d_id), 54)?[0] != 0 {
        return Ok(false);
    }
    let (is_left, ojrelid) = match classify_rel_left_join(&pool, d_id, f_id, false, &sjs) {
        RelLeftJoin::Inner => (false, 0),
        RelLeftJoin::Left(oj) => (true, oj),
        RelLeftJoin::Invalid => return Ok(false),
    };
    let d_ji = scope_pg::relation(drel, 3)?[2];
    if is_left {
        let all_base = scope_pg::relation(root, 6)?[1];
        for i in 0..list_len(r1[0])? {
            let ec = list_nth(r1[0], i)?;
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
        let ri = scope_pg::node_fields(list_nth(d_ji, 0)?, 0, 12)?;
        if bms_is_member(ojrelid as i32, ri[2])?
            || scope_pg::expression(ri[0], 0, 7)?[0] != 0
            || tag(ri[0])? != 3
        {
            return Ok(false);
        }
        let Some((op, a, b, a0, b0)) = extract_plain_var_op2(ri[0])? else {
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
            || scope_pg::expression(op[1], INTEGER_BTREE_FAM_OID, 23)?[0] != 3
            || scope_pg::expression((op[3] >> 32) as u32 as u64, 0, 13)?[0] == 0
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
    for i in 0..list_len(r1[0])? {
        let ec = list_nth(r1[0], i)?;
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
        let d_br = scope_pg::relation(drel, 0)?[1];
        let f_nn = scope_pg::relation(fact, 5)?[2];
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
    e: *mut c_void,
    is_group_key: bool,
) -> Result<i32, SiftError> {
    unsafe {
        let pl = &mut *p;
        for i in 0..pl.spec.ngroup_dims {
            let existing = (*pl.spec.dim_groups.add(i as usize)).expr;
            if expr_eq(p2u(existing), p2u(e))? {
                return Ok(i);
            }
        }
        let (is_left, drel) = {
            let dr = &*pl.dim_rels.add(k as usize);
            (dr.left, p2u(dr.rel))
        };
        let nout_list = {
            let dj = &mut *pl.spec.dim_joins.add(k as usize);
            let nl = lappend(p2u(dj.out_exprs), p2u(e))?;
            dj.out_exprs = u2p(nl);
            list_len(nl)?
        };
        if is_left {
            let dr_id = scope_pg::relation(drel, 0)?[0] as u32;
            let ne = null_expr(p2u(pl.root), dr_id, p2u(e))?;
            pl.dim_null_exprs = u2p(lappend(p2u(pl.dim_null_exprs), ne)?);
        }
        let slot = sift_agg_scope_add_dim_group(p);
        if is_group_key {
            pl.spec.ngroup_key_dims += 1;
        }
        let (ty, _, coll) = expr_type_mod_coll(p2u(e))?;
        *pl.spec.dim_groups.add(slot as usize) = CScopeDimGroup {
            expr: e,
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
            pl.dim_group_expr = e;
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
    n: *mut c_void,
    require_bool: bool,
    require_hashable: bool,
    rid_out: &mut u32,
) -> Result<bool, SiftError> {
    if require_bool && expr_type_mod_coll(p2u(n))?.0 != OID_BOOL {
        return Ok(false);
    }
    let vnos = scope_pg::expression(p2u(root), p2u(n), 55)?[0];
    let ok = bms_count(vnos)? == 1
        && scope_pg::expression(p2u(n), 0, 16)?[0] != 0
        && (!require_hashable || expr_hashable_det(p2u(n))?);
    if ok {
        *rid_out = bms_singleton_member(vnos)? as u32;
    }
    bms_free(vnos)?;
    Ok(ok)
}
pub fn pext_topk_dim_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    drel: *mut c_void,
) -> Result<bool, SiftError> {
    if drel.is_null() {
        return Ok(false);
    }
    let d0 = scope_pg::relation(p2u(drel), 0)?;
    let d3 = scope_pg::relation(p2u(drel), 3)?;
    if (d3[0] & 1) == 0
        || d0[2] != 0
        || !plain_table(rte_fetch(p2u(root), d0[0] as u32)?)?
        || scope_pg::expression(p2u(root), p2u(drel), 37)?[0] == 0
    {
        return Ok(false);
    }
    for i in 0..list_len(d0[1])? {
        let cl = scope_pg::node_fields(list_nth(d0[1], i)?, 0, 12)?[0];
        if scope_pg::expression(cl, 0, 44)?[0] == 0
            || scope_pg::expression(p2u(root), cl, 40)?[0] != 0
        {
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
        if expr_eq(p2u(existing), n)? {
            return Ok(());
        }
    }
    let vnos = scope_pg::expression(p2u(pl.root), n, 55)?[0];
    let t = tag(n)?;
    if bms_count(vnos)? == 1 && t != 28 && t != 29 && t != 49 {
        let rid = bms_singleton_member(vnos)? as u32;
        for k in 0..pl.ndim_rels {
            let dr_id = scope_pg::relation(p2u(unsafe { (*pl.dim_rels.add(k as usize)).rel }), 0)?
                [0] as u32;
            if dr_id == rid {
                let d = dim_rel_layout_dim(p, k)?;
                bms_free(vnos)?;
                if d < 0
                    || scope_pg::expression(n, 0, 16)?[0] == 0
                    || register_dim_out_expr(p, k, d, u2p(n), false)? < 0
                {
                    *ok = false;
                }
                return Ok(());
            }
        }
    }
    bms_free(vnos)?;
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        add_dim_out_walk(p, list_nth(kids, i)?, ok)?;
    }
    Ok(())
}
pub fn pext_walk_dim_outs(
    p: *mut CScopePlan,
    out: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let mut ok = true;
    let out_exprs = scope_pg::plan_fields(scope_pg::relation(p2u(out), 5)?[0], 1, 9)?[0];
    add_dim_out_walk(p, out_exprs, &mut ok)?;
    if !extra.is_null() {
        let hv = scope_pg::plan_fields(p2u(extra), 2, 9)?[0];
        if hv != 0 {
            add_dim_out_walk(p, hv, &mut ok)?;
        }
    }
    Ok(ok)
}
pub fn topk_dim_expr(
    p: *mut CScopePlan,
    e: u64,
    dim_needed: &mut [bool],
) -> Result<i32, SiftError> {
    let pl = unsafe { &mut *p };
    if pl.ndim_rels == 0 || e == 0 {
        return Ok(-1);
    }
    let vnos = scope_pg::expression(p2u(pl.root), e, 55)?[0];
    if bms_count(vnos)? != 1 {
        bms_free(vnos)?;
        return Ok(-1);
    }
    let rid = bms_singleton_member(vnos)? as u32;
    bms_free(vnos)?;
    if scope_pg::expression(e, 0, 7)?[0] != 0
        || scope_pg::expression(e, 0, 8)?[0] != 0
        || scope_pg::expression(p2u(pl.root), e, 40)?[0] != 0
    {
        return Ok(-1);
    }
    for k in 0..pl.ndim_rels as usize {
        let dr_id = scope_pg::relation(p2u(unsafe { (*pl.dim_rels.add(k)).rel }), 0)?[0] as u32;
        if dr_id == rid {
            let rew = strip_nullingrels(e)?;
            let idx = list_len(p2u(pl.spec.topk_dim_exprs))?;
            let _ = cat(2, rew, u64::from(rid), 0, &[1, 0, 0, 0, 0, 0, 0, 1])?;
            let _ = scope_pg::expression(rew, 0, 59)?;
            dim_needed[k] = true;
            let pair = lappend(list_make1(cat(1, k as u64, 4, 0, &[])?[0])?, rew)?;
            pl.spec.topk_dim_exprs = u2p(lappend(p2u(pl.spec.topk_dim_exprs), pair)?);
            return Ok(-6 - 2 - idx * 8);
        }
    }
    Ok(-1)
}
pub fn pext_collect_topk_quals(p: *mut CScopePlan, k: i32) -> Result<(), SiftError> {
    let dr = unsafe { p2u((*(*p).dim_rels.add(k as usize)).rel) };
    let d0 = scope_pg::relation(dr, 0)?;
    let mut quals = 0u64;
    for i in 0..list_len(d0[1])? {
        let q = copy_obj(scope_pg::node_fields(list_nth(d0[1], i)?, 0, 12)?[0])?;
        let _ = cat(2, q, d0[0], 0, &[1, 0, 0, 0, 0, 0, 0, 1])?;
        let _ = scope_pg::expression(q, 0, 59)?;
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
pub fn pext_ref_pair(ref_list: *const c_void) -> Result<(i32, i32), SiftError> {
    Ok((
        list_nth_int(p2u(ref_list), 0)?,
        list_nth_int(p2u(ref_list), 1)?,
    ))
}
#[inline]
pub fn pext_append_map_meas(
    p: *mut CScopePlan,
    m: i32,
    path: i32,
    key: *const c_char,
) -> Result<(), SiftError> {
    let t0 = cat(1, m as i64 as u64, 4, 0, &[])?[0];
    let t1 = cat(1, path as i64 as u64, 4, 0, &[])?[0];
    let t2 = cat(1, p2u(key), 3, 0, &[])?[0];
    let triple = lappend(lappend(list_make1(t0)?, t1)?, t2)?;
    unsafe {
        let pl = &mut *p;
        pl.spec.map_meas = u2p(lappend(p2u(pl.spec.map_meas), triple)?);
    }
    Ok(())
}
