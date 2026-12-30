use super::*;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, exec, nodes};
use core::ffi::c_void;
use sift_pg_base::pg::ast::list_iter_oid;
use sift_pg_base::zero::FromZeros;
/* ---- Cover engine (`agg_plan_scope_cover.c`) ---- */
pub fn table_col_is_unique(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let rel = cat::table_open(u64::from(relid))?;
    let ixlist = cat::tail::relation_indexes(rel)? as usize as u64;
    let mut found = false;
    for i_item in unsafe { list_iter_oid(ixlist as usize as *const _) } {
        let ixoid = i_item;
        let r = cat::tail::lookup_index(u64::from(ixoid))?;
        if r.0 != 0 && r.1 as i16 == attno {
            found = true;
            break;
        }
    }
    let _ = cat::table_close(rel, PG_LOCK_NO_LOCK)?;
    Ok(found)
}
pub fn rel_has_scope_pairs_index(
    root: *mut sift_abi::HostPlannerInfo,
    rels: u64,
    cand_varno: i32,
) -> Result<bool, SiftError> {
    let scope_am = cat::tail::catalog_state()?.0 as u32;
    if scope_am == 0 {
        return Ok(false);
    }
    let cand_relid = scope_pg::range_relation(rte_fetch(root.cast(), cand_varno as u32)?)?.0 as u32;
    if cand_relid == 0 {
        return Ok(false);
    }
    for rti in crate::plan::scope::pg_leaf::bms_members(rels) {
        if rti != cand_varno {
            let frel = rel_at(root.cast(), rti)?;
            if !frel.is_null() && fact_ok(root, frel.cast())? {
                let ixs = scope_pg::relation_size(frel)?[2];
                for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
                    let ixinfo = item as usize as *mut sift_abi::PgNode;
                    let info = nodes::indexoptinfo_indexoid_fields(ixinfo)?;
                    if info.1 as u32 != scope_am {
                        continue;
                    }
                    let ix = cat::index_open(info.0)?;
                    let ix_meta = cat::tail::relation_shape(ix)?;
                    let mut found = false;
                    if (ix_meta.2 & 1) != 0 {
                        let nspecs = summary::spec_count(ix)? as i32;
                        let mut legs: [CSiftScopeLeg; 2] = FromZeros::new_zeroed();
                        for ord in 0..nspecs {
                            let nlegs =
                                summary::scope_legs(ix, ord as u64, legs.as_mut_ptr().cast())?
                                    as i32;
                            for leg in legs.iter().take(nlegs.max(0) as usize) {
                                if leg.rel == cand_relid {
                                    found = true;
                                }
                            }
                            if found {
                                break;
                            }
                        }
                    }
                    let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
                    if found {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}
pub fn cover_semi_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if plain_relation(root, rel.cast())? {
        return Ok(nodes::rel_security_ok(root.cast(), rel)? != 0);
    }
    let relid = scope_pg::relation_base(rel)?.0 as u32;
    let rte = rte_fetch(root.cast(), relid)?;
    let r0 = scope_pg::range_entry(rte)?;
    let r3 = scope_pg::relation_shape(rel)?;
    let r0_info = scope_pg::relation_base(rel)?;
    if (r0.0 & 0xF) != 2
        || (r0.0 & (256 | 32)) != 0
        || (r3.0 & 1) == 0
        || r0_info.2 != 0
        || r3.2 != 0
        || r0.1 == 0
    {
        return Ok(false);
    }
    let subroot = scope_pg::relation_size(rel)?[3] as usize as *mut sift_abi::PgNode;
    let sub = if !subroot.is_null() {
        scope_pg::planner_query(subroot)?.0
    } else {
        r0.1 as usize as *mut sift_abi::PgNode
    };
    if sub.is_null() {
        return Ok(false);
    }
    let q2 = scope_pg::query_features(sub)?.0;
    Ok((q2 & (8 | 4)) == 0
        && nodes::query_reads_rls(sub)? == 0
        && nodes::volatile(sub)? == 0
        && nodes::vars_at_level(sub)? == 0
        && nodes::rel_security_ok(root.cast(), rel)? != 0
        && nodes::volatile(r0_info.1 as usize as *mut sift_abi::PgNode)? == 0)
}
pub fn exec_scope_key_op(
    p: &CScopePlan,
    op_b: u64,
    keys: *const i64,
    nkeys: i32,
    extra: &[u64],
) -> Result<[u64; 4], SiftError> {
    let mut args = [
        u64::from(p.spec.relid),
        u64::from(p.spec.summary_oid),
        p.spec.ord as u64,
        (keys.cast_mut().cast::<c_void>()) as usize as u64,
        nkeys as u64,
        0,
        0,
    ];
    for (i, &v) in extra.iter().take(2).enumerate() {
        args[5 + i] = v;
    }
    exec::host_operation(
        exec::HostOperation::Scope,
        p.scope.cast_mut().cast(),
        op_b,
        args,
    )
}
pub fn cover_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    _in_u64: &[u64],
    in_i32: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            101 => {
                out[0] = u64::from(plain_select(
                    a as usize as *mut sift_abi::PgNode,
                    b != 0,
                    c != 0,
                )?)
            }
            102 => {
                if c < 0 {
                    let leg = &*u2p::<CSiftScopeLeg>(a);
                    if c == -1 {
                        out[0] = u64::from(leg.rel);
                        out[1] = u64::from(leg.via_rel);
                        out[2] = (leg.member as u16 as u64)
                            | ((leg.key as u16 as u64) << 16)
                            | ((leg.via_join as u16 as u64) << 32)
                            | ((leg.via_member as u16 as u64) << 48);
                    } else {
                        out[0] = (leg.pred) as usize as u64;
                        out[1] = (leg.via_pred) as usize as u64;
                    }
                } else {
                    out[0] = u64::from(plain_rel_rte(
                        a as usize as *mut sift_abi::PgNode,
                        c,
                        b as u32,
                    )?);
                }
            }
            103..=110 => {
                let mut k = 0u64;
                out[0] = match op {
                    103 => u64::from(is_int_eq_op(a)?),
                    104 => u64::from(is_var_att(a, c, in_i32[0] as i16)?),
                    105 => u64::from(is_not_null(a, c, in_i32[0] as i16)?),
                    106 => u64::from(only_varno(a, c)?),
                    107 => u64::from(key_clause(a, c, in_i32[0] as i16, &mut k)?),
                    108 => u64::from(pred_exact(
                        a as usize as *mut sift_abi::PgNode,
                        b,
                        c,
                        in_i32[0] as i16,
                        in_i32[1] as i16,
                        None,
                        None,
                    )?),
                    109 => u64::from(table_col_is_unique(a as u32, c as i16)?),
                    _ => any_sublink_lhs(a)?,
                };
                out[1] = k;
            }
            111 => {
                let mut why = ptr::null();
                out[0] = (sift_agg_scope_match_two_paths(u2p(a), u2p(b), true, &mut why)) as usize
                    as u64;
            }
            112 => {
                let p = &*u2p::<CScopePlan>(a);
                if !p.route
                    && !p.spec.topk
                    && !p.spec.scan
                    && !p.outer
                    && !p.pairs.is_null()
                    && !p.pairs_raw.is_null()
                {
                    let p0 = scope_pg::relation_base(p.pairs.cast())?;
                    let p3 = scope_pg::relation_shape(p.pairs.cast())?;
                    let rte = rte_fetch(p.root.cast(), p0.0 as u32)?;
                    let r0 = scope_pg::range_entry(rte)?.0;
                    if p0.1 == 0
                        && p3.3 != 0
                        && (r0 & 0xF) == 3
                        && (r0 & 64) == 0
                        && nodes::rel_security_ok(p.root.cast(), p.pairs.cast())? != 0
                    {
                        out[0] = 1;
                        out[1] = p2u(p.pairs_raw);
                    }
                }
            }
            113 => {
                let p = &mut *u2p::<CScopePlan>(a);
                let is_filtered = !in_i32.is_empty() && in_i32[0] != 0;
                let pr_id = scope_pg::relation_base(p.pairs.cast())?.0;
                let parse = scope_pg::planner_query(p.root.cast())?.0;
                let q0 = scope_pg::query_shape(parse)?;
                let tv = nodes::varnos(p.root.cast(), q0[3])?;
                let out_uses_pairs = bms_is_member(pr_id as i32, tv)?;
                bms_free(tv)?;
                p.pairs_member_att = c as i16;
                p.once = true;
                if !is_filtered && !out_uses_pairs {
                    let dv1 = scope_pg::variable(b, 1)?;
                    let p_ch = scope_pg::relation_shape(p.pairs.cast())?.3;
                    let pt = cat::empty_target()?;
                    let mv = cat::make_var(pr_id, dv1[0], dv1[1], dv1[2], c as i16 as u64)?;
                    let _ = cat::add_column(pt, mv)?;
                    let _ = cat::cost_target(p.root.cast(), pt)?;
                    p.member_cover_path =
                        cat::project_path(p.root.cast(), p.pairs.cast(), p_ch, pt)?.cast();
                    p.spec.has_member_rel = true;
                }
            }
            114 => {
                let has_rls = c != 0
                    && (scope_pg::query_features(a as usize as *mut sift_abi::PgNode)?.0 & 8) != 0;
                out[0] = u64::from(
                    has_rls || nodes::query_reads_rls(a as usize as *mut sift_abi::PgNode)? != 0,
                );
            }
            115 => {
                let p = &*u2p::<CScopePlan>(a);
                if c == 0 {
                    let ok = !p.spec.topk
                        && !p.spec.scan
                        && !p.spec.by_key
                        && !p.spec.by_member
                        && p.spec.key_given
                        && !p.spec.key_array
                        && p.member_cover_expr.is_null()
                        && !p.spec.has_member_rel
                        && !p.spec.has_cover_probe;
                    out[0] = u64::from(ok);
                    out[1] = p.layout.member_col as u64;
                    out[2] = if ok {
                        u64::from(opfamily(p, p.layout.member_col)?)
                    } else {
                        0
                    };
                } else {
                    out[0] = index_col(p, u2p(b))? as i64 as u64;
                }
            }
            116 => {
                let p = &*u2p::<CScopePlan>(a);
                let rc = scope_pg::constant(b, 0)?;
                let mut stack = [0i64; 64];
                let (nvals, vals) = if rc[0] != 0 {
                    (-1, ptr::null_mut())
                } else {
                    route_keys_eval(rc[1] as u32, rc[2], &mut stack)?
                };
                if nvals > 0 {
                    let mut ok = true;
                    if !p.key_expr.is_null() && tag((p.key_expr) as usize as u64)? == 2 {
                        let kc = scope_pg::constant((p.key_expr) as usize as u64, 0)?;
                        if kc[0] == 0 && is_int_type(kc[1] as u32) {
                            let kv = cat::tail::integer_key(kc[1], kc[2])?;
                            ok = exec::host_operation(
                                exec::HostOperation::Scope,
                                p.scope.cast_mut().cast(),
                                0,
                                [
                                    u64::from(p.spec.relid),
                                    u64::from(p.spec.summary_oid),
                                    p.spec.ord as u64,
                                    kv,
                                    (vals.cast::<c_void>()) as usize as u64,
                                    nvals as u64,
                                ],
                            )?[0]
                                != 0;
                        }
                    }
                    if vals != stack.as_mut_ptr() {
                        pg_free(vals.cast())?;
                    }
                    out[0] = u64::from(ok);
                }
            }
            117 => {
                let p = &mut *u2p::<CScopePlan>(a);
                p.member_cover_expr = u2p(b);
                p.spec.has_member_cover = true;
            }
            118 => {
                let p = &*u2p::<CScopePlan>(a);
                if c == 0 {
                    let kc_ok = !p.key_expr.is_null()
                        && tag((p.key_expr) as usize as u64)? == 2
                        && scope_pg::constant((p.key_expr) as usize as u64, 0)?[0] == 0;
                    let has_fn = exec::host_operation(
                        exec::HostOperation::Scope,
                        p.scope.cast_mut().cast(),
                        1,
                        [],
                    )?[0]
                        != 2;
                    let ok = p.spec.ranged && p.spec.nhi > 0 && has_fn && kc_ok;
                    out[0] = u64::from(ok);
                    out[1] = p.spec.nhi as u64;
                    out[2] = u64::from(p.spec.time_type);
                    out[3] = (p.hi_exprs) as usize as u64;
                } else if c > 0 {
                    let idx = (p.spec.nlo + c - 1) as usize;
                    out[0] = (*p.spec.bound_strat.add(idx)) as i64 as u64;
                } else {
                    let kc = scope_pg::constant((p.key_expr) as usize as u64, 0)?;
                    let mut stack = [0i64; 64];
                    let (nkeys, keys) = route_keys_eval(kc[1] as u32, kc[2], &mut stack)?;
                    out[0] = if nkeys <= 0 {
                        1
                    } else {
                        let lim = (p.spec.limit.max(1) + p.spec.offset.max(0)) as u64;
                        let r = exec_scope_key_op(p, 1, keys, nkeys, &[b, lim])?[0];
                        u64::from(r != 0)
                    };
                    if nkeys > 0 && keys != stack.as_mut_ptr() {
                        pg_free(keys.cast())?;
                    }
                }
            }
            119 => {
                let parse = scope_pg::planner_query(a as usize as *mut sift_abi::PgNode)?.0;
                let tlist = scope_pg::query_shape(parse)?[3];
                let hv = scope_pg::query_clauses(parse)?.2;
                out[0] = bms_union(
                    nodes::varnos(a as usize as *mut sift_abi::PgNode, tlist)?,
                    nodes::varnos(a as usize as *mut sift_abi::PgNode, hv as usize as u64)?,
                )?;
                let r1 = scope_pg::planner_join_info(a as usize as *mut sift_abi::PgNode)?;
                out[1] = r1.0;
                out[2] = r1.1;
            }
            120 => {
                let rel = rel_at(a as usize as *mut sift_abi::PgNode, c)?;
                if !rel.is_null()
                    && cover_semi_rel_ok(a as usize as *mut sift_abi::HostPlannerInfo, rel)?
                    && scope_pg::relation_shape(rel)?.3 != 0
                    && sift_agg_scope_rel_is_semi(u2p(a), c as u32)
                    && member_equality(b, in_i32[0] as u32)?
                {
                    out[0] = 1;
                    out[1] = scope_pg::relation_shape(rel)?.1;
                    out[2] = scope_pg::relation_size(rel)?[0];
                }
            }
            121 => {
                out[0] = u64::from(rel_has_scope_pairs_index(
                    a as usize as *mut sift_abi::HostPlannerInfo,
                    b,
                    c,
                )?)
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn nested_arm(
    b: *const sift_abi::PgNode,
    leg: *const CSiftScopeLeg,
    key: &mut *mut sift_abi::PgNode,
    why: &mut *const c_char,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    if let Some(k) = run_nested_arm(&h, p2u(b), p2u(leg))? {
        *key = u2p(k);

        *why = ptr::null();

        return Ok(true);
    }
    Ok(false)
}
pub fn match_mat_cte(
    p: *mut CScopePlan,
    legs: *const CSiftScopeLeg,
    nlegs: i32,
    matched_out: *mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    if let Some(m) = run_match_mat_cte(
        &h,
        (p.cast::<c_void>()) as usize as u64,
        (legs.cast_mut().cast::<c_void>()) as usize as u64,
        nlegs,
    )? {
        unsafe { *matched_out = u2p(m) };
        return Ok(true);
    }
    Ok(false)
}
pub fn compile_member_cover(
    p: *mut CScopePlan,
    clause: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    run_compile_member_cover(&h, p2u(p), p2u(clause))
}
pub fn topk_in_reach(p: *const CScopePlan) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    run_topk_in_reach(&h, p2u(p))
}
pub fn key_state(
    p: &CScopePlan,
    published: &mut bool,
    dirty_members: &mut i32,
    dirty_lookup_pages: &mut f64,
) -> Result<bool, SiftError> {
    let pl = p;
    if pl.summary_index.is_null() || !pl.spec.key_given || pl.key_expr.is_null() {
        return Ok(false);
    }
    if tag((pl.key_expr) as usize as u64)? != 2 {
        return Ok(false);
    }
    let kc = scope_pg::constant((pl.key_expr) as usize as u64, 0)?;
    if kc[0] != 0 {
        return Ok(false);
    }
    let mut stack = [0i64; 64];
    let (nkeys, keys) = route_keys_eval(kc[1] as u32, kc[2], &mut stack)?;
    if nkeys <= 0 {
        return Ok(false);
    }
    let r = exec_scope_key_op(pl, 2, keys, nkeys, &[])?;
    if keys != stack.as_mut_ptr() {
        pg_free(keys.cast())?;
    }
    if r[0] != 0 {
        *published = r[1] != 0;
        *dirty_members = r[2] as i64 as i32;
        *dirty_lookup_pages = f64::from_bits(r[3]);
    }
    Ok(r[0] != 0)
}
pub fn resolve_semi(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *const sift_abi::HostRelOptInfo,
    out: *mut CSiftScopeSemi,
) -> Result<(), SiftError> {
    let base = bms_intersect(
        scope_pg::relation_shape(input_rel.cast_mut().cast())?.1,
        scope_pg::planner_query(root.cast())?.1,
    )?;
    let mut folded = sift_agg_scope_folded_semi(root, u2p(base));
    let mut folded_att: i16 = 0;
    let has_exec =
        exec::host_operation(exec::HostOperation::Scope, scope.cast_mut(), 4, [])?[0] != 0;
    if folded == 0 && has_exec {
        let h = PgScopeHost::new(&cover_ext);
        let (best, att) = run_cover_semi(&h, p2u(root), base)?;
        folded = best;
        folded_att = att;
    }
    let rels = bms_del(bms_copy(base)?, folded as i32)? as usize as *mut sift_abi::PgNode;
    unsafe {
        (*out).base = u2p(base);
        (*out).rels = rels.cast();
        (*out).folded = folded;
        (*out).folded_att = folded_att;
    }
    Ok(())
}
pub fn attach_cover_semi(p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.folded == 0 || pl.folded_member_att == 0 {
            return Ok(true);
        }
        let crel = rel_at(pl.root.cast(), pl.folded as i32)?;
        if pl.spec.has_member_rel
            || pl.spec.has_cover_probe
            || crel.is_null()
            || scope_pg::relation_shape(crel)?.3 == 0
        {
            return Ok(false);
        }
        let crte = rte_fetch(pl.root.cast(), pl.folded)?;
        let r0 = scope_pg::range_entry(crte)?;
        let (mt, mtm, mco) = if (r0.0 & 0xF) == 2 {
            let subroot = scope_pg::relation_size(crel)?[3] as usize as *mut sift_abi::PgNode;
            let sub = if !subroot.is_null() {
                scope_pg::planner_query(subroot)?.0
            } else {
                r0.1 as usize as *mut sift_abi::PgNode
            };
            let te = if !sub.is_null() {
                let tl = scope_pg::query_shape(sub)?[3] as usize as *mut sift_abi::PgNode;
                cat::tle_by_resno(tl, pl.folded_member_att as u64)?
            } else {
                core::ptr::null_mut()
            };
            if te.is_null() {
                return Ok(false);
            }
            let br = scope_pg::relation_base(crel)?.1;
            if br == 0 && pl.folded_member_att == 1 {
                let (mut cix, mut ckt) = (0u32, 0u32);
                let (mut cord, mut ckey) = (0i32, 0i64);
                if sift_agg_scope_match_union_probe(
                    sub,
                    &mut cix,
                    &mut cord,
                    &mut ckey,
                    &mut ckt,
                    ptr::null_mut(),
                ) {
                    pl.spec.has_cover_probe = true;
                    pl.spec.has_member_subset = true;
                    pl.spec.cover_scope_ix = cix;
                    pl.spec.cover_scope_ord = cord;
                    pl.spec.cover_key = ckey;
                    return Ok(true);
                }
            }
            let te_expr = nodes::target_entry_fields((te) as usize as u64)?.0;
            expr_type_mod_coll(te_expr)?
        } else {
            let cr_oid = scope_pg::range_relation(crte)?.0;
            let r = cat::tail::attribute_layout(cr_oid, pl.folded_member_att as u64)?;
            (r.0 as u32, r.1 as i64 as i32, r.2 as u32)
        };
        let pt = cat::empty_target()?;
        let mv = cat::make_var(
            u64::from(pl.folded),
            u64::from(mt),
            mtm as i64 as u64,
            u64::from(mco),
            pl.folded_member_att as u64,
        )?;
        let _ = cat::add_column(pt, mv)?;
        let _ = cat::cost_target(pl.root.cast(), pt)?;
        let c_ch = scope_pg::relation_shape(crel)?.3;
        pl.member_cover_path = cat::project_path(pl.root.cast(), crel, c_ch, pt)?.cast();
        pl.spec.has_member_rel = true;
        pl.spec.has_member_subset = true;
        Ok(true)
    }
}
pub fn outer_join(root: *const sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(root.cast_mut().cast())?.1;
    run_outer_join(&pg_only_host(), jinfo)
}
pub fn semi_ok(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let pl = unsafe { &*p };
    let kb = if pl.semi || pl.once {
        key_bound(p)?
    } else {
        true
    };
    Ok(semi_ok_check(
        pl.semi,
        pl.once,
        kb,
        pl.spec.key_array,
        pl.spec.scan,
        pl.spec.topk,
        pl.spec.by_key,
    ))
}
pub fn reads_rel(n: *mut sift_abi::PgNode, rel: u32) -> Result<bool, SiftError> {
    Ok(cat::cat_ap_reads_rel_cb(n, u64::from(rel))? != 0)
}
