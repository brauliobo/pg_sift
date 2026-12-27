use super::*;
use crate::plan::scope::pg as scope_pg;
pub fn paths_exclusive(legs: &[CSiftScopeLeg; 2]) -> Result<bool, SiftError> {
    let rel = cat(3, u64::from(legs[0].rel), 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let mut both = 0u64;
    for leg in legs {
        let att = cat(3, u64::from(legs[0].rel), 0, 1, &[leg.member as u64])?;
        let v = cat(1, 1, 0, 0, &[att[0], att[1], att[2], 0, leg.member as u64])?[0];
        let nt = cat(1, v, 11, 0, &[1])?[0];
        both = lappend(both, nt)?;
    }
    let checks = cat(3, rel, 6, 2, &[])?[0];
    let excl = scope_pg::expression(both, checks, 57)?[0] != 0;
    let _ = cat(3, rel, 6, 0, &[PG_LOCK_NO_LOCK])?;
    Ok(excl)
}
pub fn match_left_paths(q: u64, legs: &[CSiftScopeLeg; 2]) -> Result<u64, SiftError> {
    let q0 = scope_pg::query_fields(q, 0)?;
    let q2 = scope_pg::query_fields(q, 2)?;
    let fl = if q0[2] != 0 {
        scope_pg::node_fields(q0[2], 0, 13)?[0]
    } else {
        0
    };
    let j = if list_len(fl)? == 1 && tag(list_nth(fl, 0)?)? == 32 {
        list_nth(fl, 0)?
    } else {
        0
    };
    let co = if list_len(q0[3])? == 1 {
        scope_pg::node_fields(list_nth(q0[3], 0)?, 0, 11)?[0]
    } else {
        0
    };
    if j == 0 || co == 0 || tag(co)? != 13 {
        return Ok(0);
    }
    let ji = scope_pg::node_fields(j, 0, 19)?;
    let co_args = scope_pg::node_fields(co, 0, 9)?[0];
    if (ji[0] & 0xFF) != 1
        || tag(ji[1])? != 34
        || tag(ji[2])? != 34
        || list_len(co_args)? != 2
        || list_len(q2[3])? != 1
        || !plain_select(q, false, true)?
        || legs[0].rel != legs[1].rel
        || legs[0].key != legs[1].key
    {
        return Ok(0);
    }
    let jquals = scope_quals(scope_pg::node_fields(q0[2], 0, 13)?[1])?;
    let mut where_l = 0u64;
    for i in 0..list_len(jquals)? {
        let x = list_nth(jquals, i)?;
        let is_co_nn = tag(x)? == 6 && {
            let nt = scope_pg::node_fields(x, 0, 7)?;
            nt[1] == 1 && nt[2] == 0 && expr_eq(nt[0], co)?
        };
        if !is_co_nn {
            where_l = lappend(where_l, x)?;
        }
    }
    let g = scope_pg::node_fields(ji[1], 0, 14)?[0] as i32;
    let m = scope_pg::node_fields(ji[2], 0, 14)?[0] as i32;
    if !plain_rel_rte(q, g, legs[0].rel)?
        || !plain_rel_rte(q, m, legs[1].via_rel)?
        || !is_var_att(list_nth(co_args, 0)?, g, legs[0].member)?
        || !is_var_att(list_nth(co_args, 1)?, m, legs[1].via_member)?
    {
        return Ok(0);
    }
    let (mut on_via, mut joined) = (0u64, false);
    let jq = scope_quals(ji[3])?;
    for i in 0..list_len(jq)? {
        let x = list_nth(jq, i)?;
        if join_clause(x, g, legs[1].member, m, legs[1].via_join)? {
            joined = true;
        } else if only_varno(x, m)? {
            on_via = lappend(on_via, x)?;
        } else {
            return Ok(0);
        }
    }
    let Some(c) = split_conditions(where_l, g, legs[0].key, 0)? else {
        return Ok(0);
    };
    if !joined
        || !pred_exact(p2u(legs[1].via_pred), on_via, m, 0, 0, None, None)?
        || c.key == 0
        || !pred_exact(p2u(legs[0].pred), c.rest, g, 0, 0, None, None)?
        || !pred_exact(p2u(legs[1].pred), c.rest, g, 0, 0, None, None)?
        || !paths_exclusive(legs)?
    {
        return Ok(0);
    }
    let att = cat(3, u64::from(legs[0].rel), 0, 1, &[legs[0].member as u64])?;
    let quals = copy_obj(lcons(c.clause, c.rest)?)?;
    let _ = cat(2, quals, g as u64, 0, &[1, 0, 0, 0, 0, 0, 0, 1])?;
    let rte_cp = copy_obj(list_nth(q0[1], g - 1)?)?;
    let v = cat(
        1,
        1,
        0,
        0,
        &[att[0], att[1], att[2], 0, legs[0].member as u64],
    )?[0];
    let te = cat(1, v, 8, 0, &[1])?[0];
    Ok(cat(
        1,
        rte_cp,
        10,
        0,
        &[scope_pg::expression(quals, 0, 4)?[0], list_make1(te)?],
    )?[0])
}
pub fn member_equality(ec: u64, typid: u32) -> Result<bool, SiftError> {
    let e0 = scope_pg::equivalence(ec, 0)?;
    let e1 = scope_pg::equivalence(ec, 1)?;
    let coll = e0[3] as u32;
    let opf = cat(3, u64::from(typid), 13, 1, &[0x200])?[0] as u32;
    Ok((e0[0] & 1) == 0
        && (coll == 0 || scope_pg::expression(u64::from(coll), 0, 29)?[0] != 0)
        && list_member_oid(e1[0], opf)?)
}
pub fn joined_by_member(p: *const CScopePlan, fk: i16) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        let p_relids = scope_pg::relation(p2u(pl.pairs), 3)?[1];
        let f_relids = scope_pg::relation(p2u(pl.fact), 3)?[1];
        let f_id = scope_pg::relation(p2u(pl.fact), 0)?[0];
        let allowed = if pl.folded != 0 {
            bms_add(bms_copy(p_relids)?, pl.folded as i32)?
        } else {
            p_relids
        };
        let ecs = scope_pg::relation(p2u(pl.root), 1)?[0];
        let mut found = false;
        for i in 0..list_len(ecs)? {
            let ec = list_nth(ecs, i)?;
            let e0 = scope_pg::equivalence(ec, 0)?;
            let mems = e0[1];
            let mut extra = 0i32;
            for j in 0..list_len(mems)? {
                let em_relids = scope_pg::equivalence(list_nth(mems, j)?, 3)?[2];
                if pl.folded != 0 && bms_is_member(pl.folded as i32, em_relids)? {
                    extra += 1;
                } else {
                    for k in 0..pl.nlookup_rels as usize {
                        let lr_id =
                            scope_pg::relation(p2u((*pl.lookup_rels.add(k)).rel), 0)?[0] as i32;
                        if bms_is_member(lr_id, em_relids)? {
                            extra += 1;
                            break;
                        }
                    }
                }
            }
            if (e0[0] & (2 | 4)) == 0 && (pl.route || list_len(mems)? - extra == 2) {
                let (mut has_fact, mut is_vars, mut has_folded, mut pairs_ty) =
                    (false, true, pl.folded_member_att == 0, 0u32);
                for j in 0..list_len(mems)? {
                    let em_expr = scope_pg::equivalence(list_nth(mems, j)?, 2)?[0];
                    let v = scope_pg::expression(em_expr, 0, 26)?[0];
                    if v == 0 || !bms_is_empty(scope_pg::variable(v, 0)?[3])? {
                        is_vars = false;
                        break;
                    }
                    let v0 = scope_pg::variable(v, 0)?;
                    has_fact |= v0[0] == f_id && v0[1] as i16 == fk;
                    if pl.folded != 0
                        && pl.folded_member_att != 0
                        && v0[0] == u64::from(pl.folded)
                        && v0[1] as i16 == pl.folded_member_att
                    {
                        has_folded = true;
                    }
                    if pairs_attno(p, u2p(v))? == pl.leg.member {
                        pairs_ty = scope_pg::variable(v, 1)?[0] as u32;
                    }
                }
                if is_vars
                    && has_fact
                    && has_folded
                    && pairs_ty != 0
                    && member_equality(ec, pairs_ty)?
                {
                    found = true;
                    continue;
                }
            }
            if !pl.route
                && !((e0[0] & 2) != 0 && (e0[0] & 1) == 0)
                && bms_overlap(e0[2], p_relids)?
                && (bms_overlap(e0[2], f_relids)?
                    || (pl.key_path.is_null() && !bms_is_subset(e0[2], allowed)?))
            {
                return Ok(false);
            }
        }
        Ok(found)
    }
}
pub fn plain_table(rte: u64) -> Result<bool, SiftError> {
    let r0 = scope_pg::range_table(rte, 0)?;
    let r1 = scope_pg::range_table(rte, 1)?;
    let r2 = scope_pg::range_table(rte, 2)?;
    Ok((r0[0] & 0xF) == 5 && (r1[1] as u8) == b'r' && (r2[0] & 3) == 0 && (r0[0] & 32) == 0)
}
pub fn plain_relation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
) -> Result<bool, SiftError> {
    if rel.is_null() {
        return Ok(false);
    }
    let r0 = scope_pg::relation(p2u(rel), 0)?;
    let r3 = scope_pg::relation(p2u(rel), 3)?;
    Ok((r3[0] & 1) != 0
        && plain_table(rte_fetch(p2u(root), r0[0] as u32)?)?
        && r0[2] == 0
        && r3[2] == 0)
}
pub fn single_table_query(q: u64) -> Result<bool, SiftError> {
    let q0 = scope_pg::query_fields(q, 0)?;
    if !plain_select(q, false, false)? || list_len(q0[1])? != 1 {
        return Ok(false);
    }
    let fl = scope_pg::node_fields(q0[2], 0, 13)?[0];
    if list_len(fl)? != 1 || tag(list_nth(fl, 0)?)? != 34 {
        return Ok(false);
    }
    let rte = list_nth(q0[1], 0)?;
    let r0 = scope_pg::range_table(rte, 0)?;
    let r1 = scope_pg::range_table(rte, 1)?;
    let r2 = scope_pg::range_table(rte, 2)?;
    if (r0[0] & 0xF) != 5
        || (r1[1] as u8) != b'r'
        || ((r2[0] & 1) != 0 && cat(3, r1[0], 10, 1, &[])?[0] != 0)
        || (r2[0] & 2) != 0
        || (r0[0] & 32) != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(q0[3])? {
        let te = scope_pg::node_fields(list_nth(q0[3], i)?, 0, 11)?;
        if te[2] != 0 {
            return Ok(false);
        }
        let et = tag(te[0])?;
        let ok = if et == 1 {
            scope_pg::variable(te[0], 0)?[0] == 1
        } else {
            et == 2 && scope_pg::constant(te[0], 0)?[0] != 0
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn cte_query(root: *mut sift_abi::HostPlannerInfo, rte: u64) -> Result<u64, SiftError> {
    unsafe {
        let r0 = scope_pg::range_table(rte, 0)?;
        if (r0[0] & 0xF) != 3 || (r0[0] & 64) != 0 {
            return Ok(0);
        }
        let mut cur = p2u(root);
        let mut up = r0[2];
        while up > 0 && cur != 0 {
            cur = scope_pg::relation(cur, 6)?[3];
            up -= 1;
        }
        if cur == 0 {
            return Ok(0);
        }
        let parse = scope_pg::relation(cur, 6)?[0];
        if parse == 0 {
            return Ok(0);
        }
        let rname = crate::guard::cstr_or_empty(u2p::<c_char>(scope_pg::range_table(rte, 2)?[2]));
        let ctes = scope_pg::query_fields(parse, 1)?[1];
        for i in 0..list_len(ctes)? {
            let ci = scope_pg::node_fields(list_nth(ctes, i)?, 0, 25)?;
            let cname = crate::guard::cstr_or_empty(u2p::<c_char>(ci[0]));
            if cname == rname {
                return Ok(if scope_pg::expression(ci[2], 0, 9)?[0] != 0 {
                    0
                } else {
                    ci[2]
                });
            }
        }
        Ok(0)
    }
}
pub fn written_semi(n: u64, pairs_relid: u32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 33 {
        let fl = scope_pg::node_fields(n, 0, 13)?[0];
        for i in 0..list_len(fl)? {
            if written_semi(list_nth(fl, i)?, pairs_relid)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if t != 32 {
        return Ok(false);
    }
    let j = scope_pg::node_fields(n, 0, 19)?;
    let jt = j[0] & 0xFF;
    let rtidx = (j[0] >> 16) as u32;
    if (jt == 4 || (jt == 0 && rtidx == 0))
        && bms_is_member(pairs_relid as i32, scope_pg::expression(j[2], 0, 53)?[0])?
    {
        return Ok(true);
    }
    Ok(written_semi(j[1], pairs_relid)? || written_semi(j[2], pairs_relid)?)
}
pub fn semi_joins(root: u64, pairs_relid: u32) -> Result<bool, SiftError> {
    let jinfo = scope_pg::relation(root, 1)?[1];
    let sgl = bms_singleton(pairs_relid as i32)?;
    let mut hit = false;
    for i in 0..list_len(jinfo)? {
        let sj = scope_pg::node_fields(list_nth(jinfo, i)?, 0, 21)?;
        if sj[0] == 4 && bms_equal(sj[1], sgl)? {
            hit = true;
            break;
        }
    }
    bms_free(sgl)?;
    Ok(hit)
}
pub fn match_pairs_joined_flags(p: *const CScopePlan) -> Result<(bool, bool, bool), SiftError> {
    let pl = unsafe { &*p };
    let root = p2u(pl.root);
    let (pool, sjs) = pack_special_joins(scope_pg::relation(root, 1)?[1])?;
    let f_id = scope_pg::relation(p2u(pl.fact), 0)?[0] as u32;
    let p_id = scope_pg::relation(p2u(pl.pairs), 0)?[0] as u32;
    let (has_semi, has_outer) = classify_pairs_sjs(&pool, f_id, p_id, pl.folded, &sjs);
    let jt = scope_pg::query_fields(scope_pg::relation(root, 6)?[0], 0)?[2];
    let ws = written_semi(jt, p_id)?;
    Ok((has_semi, has_outer, ws))
}
pub fn ec_column(ec: u64, rel: u32) -> Result<i16, SiftError> {
    let mut att = 0i16;
    let mems = scope_pg::equivalence(ec, 0)?[1];
    for i in 0..list_len(mems)? {
        let em = scope_pg::equivalence(list_nth(mems, i)?, 3)?;
        if !bms_is_member(rel as i32, em[2])? {
            continue;
        }
        let (vt, v) = strip_relabel(em[0])?;
        if att != 0 || vt != 1 {
            return Ok(0);
        }
        let v0 = scope_pg::variable(v, 0)?;
        if v0[0] as u32 != rel || v0[2] != 0 {
            return Ok(0);
        }
        att = v0[1] as i16;
    }
    Ok(att)
}
pub fn match_covers(root: u64, a: u64, b: u64) -> Result<bool, SiftError> {
    let a0 = scope_pg::relation(a, 0)?;
    let b0 = scope_pg::relation(b, 0)?;
    let b3 = scope_pg::relation(b, 3)?;
    let rte_a = rte_fetch(root, a0[0] as u32)?;
    let rte_b = rte_fetch(root, b0[0] as u32)?;
    if (b3[0] & 1) == 0
        || !plain_table(rte_b)?
        || scope_pg::range_table(rte_a, 1)?[0] != scope_pg::range_table(rte_b, 1)?[0]
        || scope_pg::expression(a0[1], 0, 7)?[0] != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(a0[1])? {
        let c = copy_obj(scope_pg::node_fields(list_nth(a0[1], i)?, 0, 12)?[0])?;
        let _ = cat(2, c, a0[0], 0, &[b0[0], 0, 0, 0, 0, 0, 0, 1])?;
        let mut found = false;
        for j in 0..list_len(b0[1])? {
            let rb = scope_pg::node_fields(list_nth(b0[1], j)?, 0, 12)?[0];
            if expr_eq(c, rb)? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    let b_nn = scope_pg::relation(b, 5)?[2];
    let ecs = scope_pg::relation(root, 1)?[0];
    for i in 0..list_len(ecs)? {
        let ec = list_nth(ecs, i)?;
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(a0[0] as i32, e0[2])? {
            continue;
        }
        let acol = ec_column(ec, a0[0] as u32)?;
        let bcol = ec_column(ec, b0[0] as u32)?;
        if (e0[0] & (1 | 4)) != 0
            || acol <= 0
            || acol != bcol
            || !bms_is_member(i32::from(bcol), b_nn)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn match_folded_semi_target(root: u64, rels: u64) -> Result<(u64, i32), SiftError> {
    let jinfo = scope_pg::relation(root, 1)?[1];
    if list_len(jinfo)? != 1 {
        return Ok((0, 0));
    }
    let sj = scope_pg::node_fields(list_nth(jinfo, 0)?, 0, 21)?;
    if sj[0] != 4 || bms_count(sj[2])? != 1 {
        return Ok((0, 0));
    }
    let m = bms_singleton_member(sj[2])?;
    if !bms_is_member(m, rels)? {
        return Ok((0, 0));
    }
    let semi = rel_at(root, m)?;
    if semi != 0
        && plain_relation(u2p(root), u2p(semi))?
        && scope_pg::expression(root, semi, 37)?[0] != 0
    {
        Ok((semi, m))
    } else {
        Ok((0, m))
    }
}
pub fn match_is_semi_or_written(root: u64, rti: u32) -> Result<bool, SiftError> {
    let jt = scope_pg::query_fields(scope_pg::relation(root, 6)?[0], 0)?[2];
    Ok(semi_joins(root, rti)? || written_semi(jt, rti)?)
}
pub fn barrier_view_ok(root: u64, rel: u64) -> Result<bool, SiftError> {
    let r0 = scope_pg::relation(rel, 0)?;
    let rte = rte_fetch(root, r0[0] as u32)?;
    let re0 = scope_pg::range_table(rte, 0)?;
    let q = if (re0[0] & 0xF) == 2 { re0[1] } else { 0 };
    let qsec = scope_pg::relation(root, 8)?[0] as u32;
    if q == 0
        || (re0[0] & 256) == 0
        || (re0[0] & 32) != 0
        || qsec > 0
        || scope_pg::expression(q, 0, 38)?[0] != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(r0[1])? {
        if scope_pg::node_fields(list_nth(r0[1], i)?, 0, 12)?[3] > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn match_pairs_ok_eval(p: *const CScopePlan) -> Result<Option<(bool, u64, u64)>, SiftError> {
    let pl = unsafe { &*p };
    let rel = p2u(pl.pairs);
    let root = p2u(pl.root);
    if rel == 0 {
        return Ok(None);
    }
    let r0 = scope_pg::relation(rel, 0)?;
    let r3 = scope_pg::relation(rel, 3)?;
    if (r3[0] & 1) == 0
        || r0[2] != 0
        || !(scope_pg::expression(root, rel, 37)?[0] != 0 || barrier_view_ok(root, rel)?)
    {
        return Ok(None);
    }
    let rte = rte_fetch(root, r0[0] as u32)?;
    if plain_table(rte)? {
        return Ok(Some((true, 0, 0)));
    }
    let re0 = scope_pg::range_table(rte, 0)?;
    let subroot = scope_pg::relation(rel, 4)?[3];
    let pq = if (re0[0] & 0xF) == 2 {
        if subroot != 0 {
            scope_pg::relation(subroot, 6)?[0]
        } else {
            re0[1]
        }
    } else {
        cte_query(pl.root, rte)?
    };
    if pq != 0 && !single_table_query(pq)? {
        let raw = if subroot != 0 {
            scope_pg::relation(subroot, 6)?[0]
        } else {
            pq
        };
        Ok(Some((false, 0, raw)))
    } else {
        Ok(Some((false, pq, 0)))
    }
}
pub fn match_planned(
    p: *mut CScopePlan,
    legs: *const CSiftScopeLeg,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let pl = &mut *p;
        let root = p2u(pl.root);
        let pid = scope_pg::relation(p2u(pl.pairs), 0)?[0] as u32;
        let written = scope_pg::range_table(rte_fetch(root, pid)?, 0)?[1];
        let (mut why, mut ignored) = (ptr::null(), ptr::null());
        let q = sift_agg_scope_match_two_paths(pl.pairs_raw, legs, pl.once, &mut why);
        let rel0 = (*legs).rel;
        if q.is_null()
            && written != 0
            && written != p2u(pl.pairs_raw)
            && scope_pg::query_fields(written, 1)?[0] != 0
            && !(sift_agg_scope_match_two_paths(u2p(written), legs, pl.once, &mut ignored))
                .is_null()
        {
            let key = cat(5, written, 10, 3, &[p2u(legs)])?[0] as i64 as i16;
            why = ptr::null();
            let jt = scope_pg::query_fields(scope_pg::relation(root, 6)?[0], 0)?[2];
            let jquals = scope_quals(scope_pg::node_fields(jt, 0, 13)?[1])?;
            let psgl = bms_singleton(pid as i32)?;
            for i in 0..list_len(jquals)? {
                let c = list_nth(jquals, i)?;
                let mut k = 0u64;
                if bms_equal(scope_pg::expression(root, c, 5)?[0], psgl)?
                    && !key_clause(c, pid as i32, key, &mut k)?
                {
                    let dp = cat(2, root, c, 0, &[1, 0, 0, 0, 0, 0, 0, 8])?[0];
                    let txt = crate::guard::cstr_or_empty(u2p::<c_char>(dp));
                    why = cstr_to_pg(&format!(
                        "the union of the two paths of the scope has another condition: {txt}"
                    ))?;
                    break;
                }
            }
            bms_free(psgl)?;
        }
        if pl.why.is_null() && reads_rel(pl.pairs_raw, rel0)? {
            pl.why = why;
        }
        Ok(q)
    }
}
pub fn match_pairs_table_oid(p: *const CScopePlan) -> Result<u32, SiftError> {
    let pl = unsafe { &*p };
    let rte = if !pl.pairs_query.is_null() {
        list_nth(scope_pg::query_fields(p2u(pl.pairs_query), 0)?[1], 0)?
    } else {
        let pid = scope_pg::relation(p2u(pl.pairs), 0)?[0] as u32;
        rte_fetch(p2u(pl.root), pid)?
    };
    Ok(scope_pg::range_table(rte, 1)?[0] as u32)
}
pub fn match_refuse_flags(p: *const CScopePlan, leg0_rel: u32) -> Result<(bool, bool), SiftError> {
    let pl = unsafe { &*p };
    let pid = scope_pg::relation(p2u(pl.pairs), 0)?[0] as u32;
    let rte = rte_fetch(p2u(pl.root), pid)?;
    let written = scope_pg::range_table(rte, 0)?[1];
    let pairs_eq = scope_pg::range_table(rte, 1)?[0] as u32 == leg0_rel;
    let mut only_bad = false;
    if !pl.pairs_raw.is_null() && written != 0 {
        let rtab = scope_pg::query_fields(written, 0)?[1];
        if list_len(rtab)? == 1 {
            let only = list_nth(rtab, 0)?;
            let r0 = scope_pg::range_table(only, 0)?;
            let r1 = scope_pg::range_table(only, 1)?;
            let r2 = scope_pg::range_table(only, 2)?;
            if (r0[0] & 0xF) == 5 && r1[0] as u32 == leg0_rel {
                only_bad = ((r2[0] & 1) != 0 && cat(3, u64::from(leg0_rel), 10, 1, &[])?[0] != 0)
                    || (r2[0] & 2) != 0;
            }
        }
    }
    Ok((pairs_eq, only_bad))
}
pub fn match_set_join_why(p: *mut CScopePlan, fk: i16) -> Result<(), SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.why.is_null() {
            let fid = scope_pg::relation(p2u(pl.fact), 0)?[0] as u32;
            let f_oid = scope_pg::range_table(rte_fetch(p2u(pl.root), fid)?, 1)?[0];
            let a1 = cat(3, u64::from(pl.leg.rel), 3, 1, &[pl.leg.member as u64])?[0];
            let a2 = cat(3, f_oid, 3, 1, &[fk as u64])?[0];
            let s1 = crate::guard::cstr_or_empty(u2p::<c_char>(a1));
            let s2 = crate::guard::cstr_or_empty(u2p::<c_char>(a2));
            pl.why = cstr_to_pg(&format!(
                "the join is not by the declared member column {s1} and the declared column {s2} of the scanned table"
            ))?;
        }
        Ok(())
    }
}
