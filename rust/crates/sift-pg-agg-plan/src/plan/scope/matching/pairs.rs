use super::*;
use crate::guard;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::nodes;
use core::ffi::c_void;
pub fn paths_exclusive(legs: &[CSiftScopeLeg; 2]) -> Result<bool, SiftError> {
    let rel = cat::table_open(u64::from(legs[0].rel))?;
    let mut both = 0u64;
    for leg in legs {
        let att = cat::tail::attribute_layout(u64::from(legs[0].rel), leg.member as u64)?;
        let v = cat::make_var(1, att.0, att.1, att.2, leg.member as u64)?;
        let nt = cat::nulltest_arg_fields(v)?;
        both = lappend(both, (nt) as usize as u64)?;
    }
    let checks = cat::tail::check_constraints(rel)?;
    let excl = nodes::refuted(both as usize as *mut sift_abi::PgNode, checks)? != 0;
    let _ = cat::table_close(rel, PG_LOCK_NO_LOCK)?;
    Ok(excl)
}
pub fn match_left_paths(
    q: *mut sift_abi::PgNode,
    legs: &[CSiftScopeLeg; 2],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let q0 = scope_pg::query_shape(q)?;
    let q2 = scope_pg::query_features(q)?;
    let fl = if q0[2] != 0 {
        nodes::fromexpr_fromlist_fields(q0[2])?.0 as usize as u64
    } else {
        0
    };
    let j = if list_len(fl)? == 1 && tag(list_nth(fl, 0)?)? == 32 {
        list_nth(fl, 0)?
    } else {
        0
    };
    let co = if list_len(q0[3])? == 1 {
        nodes::target_entry_fields(list_nth(q0[3], 0)?)?.0 as usize as *mut sift_abi::PgNode
    } else {
        core::ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    if j == 0 || co.is_null() || tag((co) as usize as u64)? != 13 {
        return Ok(core::ptr::null_mut());
    }
    let ji = nodes::joinexpr_jointype_fields(j)?;
    let co_args = nodes::coalesceexpr_args(co)?;
    if (ji.0 & 0xFF) != 1
        || tag(ji.1)? != 34
        || tag(ji.2)? != 34
        || list_len(co_args)? != 2
        || list_len(q2.3)? != 1
        || !plain_select(q, false, true)?
        || legs[0].rel != legs[1].rel
        || legs[0].key != legs[1].key
    {
        return Ok(core::ptr::null_mut());
    }
    let jquals = scope_quals(nodes::fromexpr_fromlist_fields(q0[2])?.1)?;
    let mut where_l = 0u64;
    for i in 0..list_len(jquals)? {
        let x = list_nth(jquals, i)?;
        let is_co_nn = tag(x)? == 6 && {
            let nt = nodes::nulltest_arg_fields(x)?;
            nt.1 == 1 && nt.2 == 0 && expr_eq(nt.0 as usize as *mut sift_abi::PgNode, co)?
        };
        if !is_co_nn {
            where_l = lappend(where_l, x)?;
        }
    }
    let g = nodes::rangetblref_rtindex(ji.1)? as i32;
    let m = nodes::rangetblref_rtindex(ji.2)? as i32;
    if !plain_rel_rte(q, g, legs[0].rel)?
        || !plain_rel_rte(q, m, legs[1].via_rel)?
        || !is_var_att(list_nth(co_args, 0)?, g, legs[0].member)?
        || !is_var_att(list_nth(co_args, 1)?, m, legs[1].via_member)?
    {
        return Ok(core::ptr::null_mut());
    }
    let (mut on_via, mut joined) = (0u64, false);
    let jq = scope_quals(ji.3 as usize as *mut sift_abi::PgNode)?;
    for i in 0..list_len(jq)? {
        let x = list_nth(jq, i)?;
        if join_clause(x, g, legs[1].member, m, legs[1].via_join)? {
            joined = true;
        } else if only_varno(x, m)? {
            on_via = lappend(on_via, x)?;
        } else {
            return Ok(core::ptr::null_mut());
        }
    }
    let Some(c) = split_conditions(where_l, g, legs[0].key, 0)? else {
        return Ok(core::ptr::null_mut());
    };
    if !joined
        || !pred_exact(legs[1].via_pred.cast(), on_via, m, 0, 0, None, None)?
        || c.key == 0
        || !pred_exact(legs[0].pred.cast(), c.rest, g, 0, 0, None, None)?
        || !pred_exact(legs[1].pred.cast(), c.rest, g, 0, 0, None, None)?
        || !paths_exclusive(legs)?
    {
        return Ok(core::ptr::null_mut());
    }
    let att = cat::tail::attribute_layout(u64::from(legs[0].rel), legs[0].member as u64)?;
    let quals = copy_obj(lcons(c.clause, c.rest)? as usize as u64)?;
    let _ = cat::change_vars(quals, g as u64, 1)?;
    let rte_cp = copy_obj(list_nth(q0[1], g - 1)?)? as usize as *mut sift_abi::PgNode;
    let v = cat::make_var(1, att.0, att.1, att.2, legs[0].member as u64)?;
    let te = cat::target_entry(v, 1)?;
    Ok(cat::single_rel_query(
        rte_cp,
        nodes::ands_explicit(quals)?,
        list_make1(te as usize as u64)?,
    )?)
}
pub fn member_equality(ec: u64, typid: u32) -> Result<bool, SiftError> {
    let e0 = scope_pg::equivalence(ec, 0)?;
    let e1 = scope_pg::equivalence(ec, 1)?;
    let coll = e0[3] as u32;
    let opf = cat::tail::type_operators(u64::from(typid), 0x200)?.0 as u32;
    Ok((e0[0] & 1) == 0
        && (coll == 0 || nodes::deterministic(u64::from(coll))? != 0)
        && list_member_oid(e1[0], opf)?)
}
pub fn joined_by_member(p: *const CScopePlan, fk: i16) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        let p_relids = scope_pg::relation_shape(pl.pairs.cast())?.1;
        let f_relids = scope_pg::relation_shape(pl.fact.cast())?.1;
        let f_id = scope_pg::relation_base(pl.fact.cast())?.0;
        let allowed = if pl.folded != 0 {
            bms_add(bms_copy(p_relids)?, pl.folded as i32)?
        } else {
            p_relids
        };
        let ecs = scope_pg::planner_join_info(pl.root.cast())?.0;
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
                            scope_pg::relation_base((*pl.lookup_rels.add(k)).rel.cast())?.0 as i32;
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
                    let em_expr = scope_pg::equivalence(list_nth(mems, j)?, 2)?[0] as usize
                        as *mut sift_abi::PgNode;
                    let v = nodes::plain_var(em_expr)?;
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
pub fn plain_table(rte: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let r0 = scope_pg::range_entry(rte)?;
    let r1 = scope_pg::range_relation(rte)?;
    let r2 = scope_pg::range_details(rte)?;
    Ok((r0.0 & 0xF) == 5 && (r1.1 as u8) == b'r' && (r2.0 & 3) == 0 && (r0.0 & 32) == 0)
}
pub fn plain_relation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
) -> Result<bool, SiftError> {
    if rel.is_null() {
        return Ok(false);
    }
    let r0 = scope_pg::relation_base(rel.cast())?;
    let r3 = scope_pg::relation_shape(rel.cast())?;
    Ok((r3.0 & 1) != 0
        && plain_table(rte_fetch(root.cast(), r0.0 as u32)?)?
        && r0.2 == 0
        && r3.2 == 0)
}
pub fn single_table_query(q: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let q0 = scope_pg::query_shape(q)?;
    if !plain_select(q, false, false)? || list_len(q0[1])? != 1 {
        return Ok(false);
    }
    let fl = nodes::fromexpr_fromlist_fields(q0[2])?.0 as usize as u64;
    if list_len(fl)? != 1 || tag(list_nth(fl, 0)?)? != 34 {
        return Ok(false);
    }
    let rte = list_nth(q0[1], 0)? as usize as *mut sift_abi::PgNode;
    let r0 = scope_pg::range_entry(rte)?;
    let r1 = scope_pg::range_relation(rte)?;
    let r2 = scope_pg::range_details(rte)?;
    if (r0.0 & 0xF) != 5
        || (r1.1 as u8) != b'r'
        || ((r2.0 & 1) != 0 && cat::tail::has_subclass(r1.0)? != 0)
        || (r2.0 & 2) != 0
        || (r0.0 & 32) != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(q0[3])? {
        let te = nodes::target_entry_fields(list_nth(q0[3], i)?)?;
        if te.1 != 0 {
            return Ok(false);
        }
        let et = tag(te.0)?;
        let ok = if et == 1 {
            scope_pg::variable(te.0, 0)?[0] == 1
        } else {
            et == 2 && scope_pg::constant(te.0, 0)?[0] != 0
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn cte_query(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let r0 = scope_pg::range_entry(rte)?;
        if (r0.0 & 0xF) != 3 || (r0.0 & 64) != 0 {
            return Ok(core::ptr::null_mut());
        }
        let mut cur = root.cast::<c_void>();
        let mut up = r0.2;
        while up > 0 && !cur.is_null() {
            cur = scope_pg::planner_query(cur.cast())?.3.cast();
            up -= 1;
        }
        if cur.is_null() {
            return Ok(core::ptr::null_mut());
        }
        let parse = scope_pg::planner_query(cur.cast())?.0;
        if parse.is_null() {
            return Ok(core::ptr::null_mut());
        }
        let rname = guard::cstr_or_empty(u2p::<c_char>(scope_pg::range_details(rte)?.2));
        let ctes = scope_pg::query_clauses(parse)?.1 as usize as u64;
        for i in 0..list_len(ctes)? {
            let ci = nodes::commontableexpr_ctename_fields(list_nth(ctes, i)?)?;
            let cname = guard::cstr_or_empty(u2p::<c_char>(ci.0));
            if cname == rname {
                return Ok(
                    if nodes::vars_at_level(ci.2 as usize as *mut sift_abi::PgNode)? != 0 {
                        core::ptr::null_mut::<sift_abi::PgNode>().cast()
                    } else {
                        ci.2 as usize as *mut sift_abi::PgNode
                    },
                );
            }
        }
        Ok(core::ptr::null_mut())
    }
}
pub fn written_semi(n: u64, pairs_relid: u32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 33 {
        let fl = nodes::fromexpr_fromlist_fields(n)?.0 as usize as u64;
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
    let j = nodes::joinexpr_jointype_fields(n)?;
    let jt = j.0 & 0xFF;
    let rtidx = (j.0 >> 16) as u32;
    if (jt == 4 || (jt == 0 && rtidx == 0))
        && bms_is_member(
            pairs_relid as i32,
            (nodes::jointree_relids(j.2 as usize as *mut sift_abi::PgNode)?) as usize as u64,
        )?
    {
        return Ok(true);
    }
    Ok(written_semi(j.1, pairs_relid)? || written_semi(j.2, pairs_relid)?)
}
pub fn semi_joins(root: *mut sift_abi::PgNode, pairs_relid: u32) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(root)?.1;
    let sgl = bms_singleton(pairs_relid as i32)?;
    let mut hit = false;
    for i in 0..list_len(jinfo)? {
        let sj = nodes::specialjoininfo_jointype_fields(list_nth(jinfo, i)?)?;
        if sj.0 == 4 && bms_equal(sj.1, sgl.cast())? {
            hit = true;
            break;
        }
    }
    bms_free(sgl as usize as u64)?;
    Ok(hit)
}
pub fn match_pairs_joined_flags(p: *const CScopePlan) -> Result<(bool, bool, bool), SiftError> {
    let pl = unsafe { &*p };
    let root = pl.root.cast::<c_void>();
    let (pool, sjs) = pack_special_joins(scope_pg::planner_join_info(root.cast())?.1)?;
    let f_id = scope_pg::relation_base(pl.fact.cast())?.0 as u32;
    let p_id = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
    let (has_semi, has_outer) = classify_pairs_sjs(&pool, f_id, p_id, pl.folded, &sjs);
    let jt = scope_pg::query_shape(scope_pg::planner_query(root.cast())?.0)?[2];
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
pub fn match_covers(
    root: *mut sift_abi::PgNode,
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let a0 = scope_pg::relation_base(a)?;
    let b0 = scope_pg::relation_base(b)?;
    let b3 = scope_pg::relation_shape(b)?;
    let rte_a = rte_fetch(root, a0.0 as u32)?;
    let rte_b = rte_fetch(root, b0.0 as u32)?;
    if (b3.0 & 1) == 0
        || !plain_table(rte_b)?
        || scope_pg::range_relation(rte_a)?.0 != scope_pg::range_relation(rte_b)?.0
        || nodes::volatile(a0.1 as usize as *mut sift_abi::PgNode)? != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(a0.1)? {
        let c = copy_obj(nodes::restrict_info_fields(list_nth(a0.1, i)?)?.0)?;
        let _ = cat::change_vars(c, a0.0, b0.0)?;
        let mut found = false;
        for j in 0..list_len(b0.1)? {
            let rb = nodes::restrict_info_fields(list_nth(b0.1, j)?)?.0 as usize
                as *mut sift_abi::PgNode;
            if expr_eq(c as usize as *mut sift_abi::PgNode, rb)? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    let b_nn = scope_pg::relation_paths(b)?.2;
    let ecs = scope_pg::planner_join_info(root)?.0;
    for i in 0..list_len(ecs)? {
        let ec = list_nth(ecs, i)?;
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(a0.0 as i32, e0[2])? {
            continue;
        }
        let acol = ec_column(ec, a0.0 as u32)?;
        let bcol = ec_column(ec, b0.0 as u32)?;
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
pub fn match_folded_semi_target(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, i32), SiftError> {
    let jinfo = scope_pg::planner_join_info(root.cast())?.1;
    if list_len(jinfo)? != 1 {
        return Ok((core::ptr::null_mut::<sift_abi::PgNode>().cast(), 0));
    }
    let sj = nodes::specialjoininfo_jointype_fields(list_nth(jinfo, 0)?)?;
    if sj.0 != 4 || bms_count(sj.2)? != 1 {
        return Ok((core::ptr::null_mut::<sift_abi::PgNode>().cast(), 0));
    }
    let m = bms_singleton_member(sj.2)?;
    if !bms_is_member(m, (rels) as usize as u64)? {
        return Ok((core::ptr::null_mut::<sift_abi::PgNode>().cast(), 0));
    }
    let semi = rel_at(root.cast(), m)?;
    if !semi.is_null()
        && plain_relation(root, semi.cast())?
        && nodes::rel_security_ok(root.cast(), semi)? != 0
    {
        Ok((semi, m))
    } else {
        Ok((core::ptr::null_mut::<sift_abi::PgNode>().cast(), m))
    }
}
pub fn match_is_semi_or_written(root: *mut sift_abi::PgNode, rti: u32) -> Result<bool, SiftError> {
    let jt = scope_pg::query_shape(scope_pg::planner_query(root)?.0)?[2];
    Ok(semi_joins(root, rti)? || written_semi(jt, rti)?)
}
pub fn barrier_view_ok(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let r0 = scope_pg::relation_base(rel)?;
    let rte = rte_fetch(root, r0.0 as u32)?;
    let re0 = scope_pg::range_entry(rte)?;
    let q = if (re0.0 & 0xF) == 2 {
        re0.1 as usize as *mut sift_abi::PgNode
    } else {
        core::ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    let qsec = scope_pg::planner_limits(root)?.0 as u32;
    if q.is_null()
        || (re0.0 & 256) == 0
        || (re0.0 & 32) != 0
        || qsec > 0
        || nodes::query_reads_rls(q)? != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(r0.1)? {
        if nodes::restrict_info_fields(list_nth(r0.1, i)?)?.3 > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn match_pairs_ok_eval(
    p: *const CScopePlan,
) -> Result<Option<(bool, *mut sift_abi::PgNode, *mut sift_abi::PgNode)>, SiftError> {
    let pl = unsafe { &*p };
    let rel = pl.pairs;
    let root = pl.root.cast::<c_void>();
    if rel.is_null() {
        return Ok(None);
    }
    let r0 = scope_pg::relation_base(rel.cast())?;
    let r3 = scope_pg::relation_shape(rel.cast())?;
    if (r3.0 & 1) == 0
        || r0.2 != 0
        || !(nodes::rel_security_ok(root.cast(), rel.cast())? != 0
            || barrier_view_ok(root.cast(), rel.cast())?)
    {
        return Ok(None);
    }
    let rte = rte_fetch(root.cast(), r0.0 as u32)?;
    if plain_table(rte)? {
        return Ok(Some((
            true,
            core::ptr::null_mut::<sift_abi::PgNode>().cast(),
            core::ptr::null_mut::<sift_abi::PgNode>().cast(),
        )));
    }
    let re0 = scope_pg::range_entry(rte)?;
    let subroot = scope_pg::relation_size(rel.cast())?[3] as usize as *mut sift_abi::PgNode;
    let pq = if (re0.0 & 0xF) == 2 {
        if !subroot.is_null() {
            scope_pg::planner_query(subroot)?.0
        } else {
            re0.1 as usize as *mut sift_abi::PgNode
        }
    } else {
        cte_query(pl.root, rte)?
    };
    if !pq.is_null() && !single_table_query(pq)? {
        let raw = if !subroot.is_null() {
            scope_pg::planner_query(subroot)?.0
        } else {
            pq
        };
        Ok(Some((
            false,
            core::ptr::null_mut::<sift_abi::PgNode>().cast(),
            raw,
        )))
    } else {
        Ok(Some((
            false,
            pq,
            core::ptr::null_mut::<sift_abi::PgNode>().cast(),
        )))
    }
}
pub fn match_planned(
    p: *mut CScopePlan,
    legs: *const CSiftScopeLeg,
) -> Result<*mut sift_abi::handles::Query, SiftError> {
    unsafe {
        let pl = &mut *p;
        let root = pl.root.cast::<c_void>();
        let pid = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
        let written = scope_pg::range_entry(rte_fetch(root.cast(), pid)?)?.1 as usize
            as *mut sift_abi::PgNode;
        let (mut why, mut ignored) = (ptr::null(), ptr::null());
        let q = sift_agg_scope_match_two_paths(pl.pairs_raw.cast(), legs, pl.once, &mut why);
        let rel0 = (*legs).rel;
        if q.is_null()
            && !written.is_null()
            && written != pl.pairs_raw.cast()
            && !scope_pg::query_clauses(written)?.0.is_null()
            && !(sift_agg_scope_match_two_paths(
                written.cast_const().cast(),
                legs,
                pl.once,
                &mut ignored,
            ))
            .is_null()
        {
            let key = summary::scope_union_key_col(written, legs.cast_mut().cast())? as i64 as i16;
            why = ptr::null();
            let jt = scope_pg::query_shape(scope_pg::planner_query(root.cast())?.0)?[2];
            let jquals = scope_quals(nodes::fromexpr_fromlist_fields(jt)?.1)?;
            let psgl = bms_singleton(pid as i32)?;
            for i in 0..list_len(jquals)? {
                let c = list_nth(jquals, i)?;
                let mut k = 0u64;
                if bms_equal(nodes::varnos(root.cast(), c)?, psgl.cast())?
                    && !key_clause(c, pid as i32, key, &mut k)?
                {
                    let dp =
                        cat::deparse_planning(root.cast(), c as usize as *mut sift_abi::PgNode, 1)?;
                    let txt = guard::cstr_or_empty(dp.cast::<c_char>());
                    why = cstr_to_pg(&format!(
                        "the union of the two paths of the scope has another condition: {txt}"
                    ))?;
                    break;
                }
            }
            bms_free(psgl as usize as u64)?;
        }
        if pl.why.is_null() && reads_rel(pl.pairs_raw.cast(), rel0)? {
            pl.why = why;
        }
        Ok(q)
    }
}
pub fn match_pairs_table_oid(p: &CScopePlan) -> Result<u32, SiftError> {
    let pl = p;
    let rte = if !pl.pairs_query.is_null() {
        list_nth(scope_pg::query_shape(pl.pairs_query.cast())?[1], 0)? as usize
            as *mut sift_abi::PgNode
    } else {
        let pid = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
        rte_fetch(pl.root.cast(), pid)?
    };
    Ok(scope_pg::range_relation(rte)?.0 as u32)
}
pub fn match_refuse_flags(p: *const CScopePlan, leg0_rel: u32) -> Result<(bool, bool), SiftError> {
    let pl = unsafe { &*p };
    let pid = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
    let rte = rte_fetch(pl.root.cast(), pid)?;
    let written = scope_pg::range_entry(rte)?.1 as usize as *mut sift_abi::PgNode;
    let pairs_eq = scope_pg::range_relation(rte)?.0 as u32 == leg0_rel;
    let mut only_bad = false;
    if !pl.pairs_raw.is_null() && !written.is_null() {
        let rtab = scope_pg::query_shape(written)?[1];
        if list_len(rtab)? == 1 {
            let only = list_nth(rtab, 0)? as usize as *mut sift_abi::PgNode;
            let r0 = scope_pg::range_entry(only)?;
            let r1 = scope_pg::range_relation(only)?;
            let r2 = scope_pg::range_details(only)?;
            if (r0.0 & 0xF) == 5 && r1.0 as u32 == leg0_rel {
                only_bad = ((r2.0 & 1) != 0 && cat::tail::has_subclass(u64::from(leg0_rel))? != 0)
                    || (r2.0 & 2) != 0;
            }
        }
    }
    Ok((pairs_eq, only_bad))
}
pub fn match_set_join_why(p: *mut CScopePlan, fk: i16) -> Result<(), SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.why.is_null() {
            let fid = scope_pg::relation_base(pl.fact.cast())?.0 as u32;
            let f_oid = scope_pg::range_relation(rte_fetch(pl.root.cast(), fid)?)?.0;
            let a1 = cat::tail::attribute_name(u64::from(pl.leg.rel), pl.leg.member as u64)?;
            let a2 = cat::tail::attribute_name(f_oid, fk as u64)?;
            let s1 = guard::cstr_or_empty(a1.cast::<c_char>());
            let s2 = guard::cstr_or_empty(a2.cast::<c_char>());
            pl.why = cstr_to_pg(&format!(
                "the join is not by the declared member column {s1} and the declared column {s2} of the scanned table"
            ))?;
        }
        Ok(())
    }
}
