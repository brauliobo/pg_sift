use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- Cover engine (`agg_plan_scope_cover.c`) ---- */
pub fn table_col_is_unique(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let rel = cat(3, u64::from(relid), 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let ixlist = cat(3, rel, 0, 2, &[])?[0];
    let mut found = false;
    for i in 0..list_len(ixlist)? {
        let ixoid = list_nth_oid(ixlist, i)?;
        let r = cat(3, u64::from(ixoid), 0, 3, &[])?;
        if r[0] != 0 && r[1] as i16 == attno {
            found = true;
            break;
        }
    }
    let _ = cat(3, rel, 6, 0, &[PG_LOCK_NO_LOCK])?;
    Ok(found)
}
pub fn rel_has_scope_pairs_index(root: u64, rels: u64, cand_varno: i32) -> Result<bool, SiftError> {
    let scope_am = cat(3, 0, 100, 4, &[])?[0] as u32;
    if scope_am == 0 {
        return Ok(false);
    }
    let cand_relid = scope_pg::range_table(rte_fetch(root, cand_varno as u32)?, 1)?[0] as u32;
    if cand_relid == 0 {
        return Ok(false);
    }
    let mut rti = bms_next(rels, -1)?;
    while rti >= 0 {
        if rti != cand_varno {
            let frel = rel_at(root, rti)?;
            if frel != 0 && fact_ok(u2p(root), u2p(frel))? {
                let ixs = scope_pg::relation(frel, 4)?[2];
                for i in 0..list_len(ixs)? {
                    let ixinfo = list_nth(ixs, i)?;
                    let info = scope_pg::plan_fields(ixinfo, 0, 0)?;
                    if info[1] as u32 != scope_am {
                        continue;
                    }
                    let ix = cat(3, info[0], 1, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
                    let ix_meta = cat(3, ix, 4, 2, &[])?;
                    let mut found = false;
                    if (ix_meta[2] & 1) != 0 {
                        let nspecs = cat(5, ix, 19, 4, &[])?[0] as i32;
                        let mut legs: [CSiftScopeLeg; 2] =
                            unsafe { MaybeUninit::zeroed().assume_init() };
                        for ord in 0..nspecs {
                            let nlegs =
                                cat(5, ix, 17, 4, &[ord as u64, p2u(legs.as_mut_ptr())])?[0] as i32;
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
                    let _ = cat(3, ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
                    if found {
                        return Ok(true);
                    }
                }
            }
        }
        rti = bms_next(rels, rti)?;
    }
    Ok(false)
}
pub fn cover_semi_rel_ok(root: u64, rel: u64) -> Result<bool, SiftError> {
    if plain_relation(u2p(root), u2p(rel))? {
        return Ok(scope_pg::expression(root, rel, 37)?[0] != 0);
    }
    let relid = scope_pg::relation(rel, 0)?[0] as u32;
    let rte = rte_fetch(root, relid)?;
    let r0 = scope_pg::range_table(rte, 0)?;
    let r3 = scope_pg::relation(rel, 3)?;
    let r0_info = scope_pg::relation(rel, 0)?;
    if (r0[0] & 0xF) != 2
        || (r0[0] & (256 | 32)) != 0
        || (r3[0] & 1) == 0
        || r0_info[2] != 0
        || r3[2] != 0
        || r0[1] == 0
    {
        return Ok(false);
    }
    let subroot = scope_pg::relation(rel, 4)?[3];
    let sub = if subroot != 0 {
        scope_pg::relation(subroot, 6)?[0]
    } else {
        r0[1]
    };
    if sub == 0 {
        return Ok(false);
    }
    let q2 = scope_pg::query_fields(sub, 2)?[0];
    Ok((q2 & (8 | 4)) == 0
        && scope_pg::expression(sub, 0, 38)?[0] == 0
        && scope_pg::expression(sub, 0, 7)?[0] == 0
        && scope_pg::expression(sub, 0, 9)?[0] == 0
        && scope_pg::expression(root, rel, 37)?[0] != 0
        && scope_pg::expression(r0_info[1], 0, 7)?[0] == 0)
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
        p2u(keys),
        nkeys as u64,
        0,
        0,
    ];
    for (i, &v) in extra.iter().take(2).enumerate() {
        args[5 + i] = v;
    }
    exec(5, p2u(p.scope), op_b, 1, &args[..5 + extra.len().min(2)])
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
            101 => out[0] = u64::from(plain_select(a, b != 0, c != 0)?),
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
                        out[0] = p2u(leg.pred);
                        out[1] = p2u(leg.via_pred);
                    }
                } else {
                    out[0] = u64::from(plain_rel_rte(a, c, b as u32)?);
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
                        a,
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
                out[0] = p2u(sift_agg_scope_match_two_paths(
                    u2p(a),
                    u2p(b),
                    true,
                    &mut why,
                ));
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
                    let p0 = scope_pg::relation(p2u(p.pairs), 0)?;
                    let p3 = scope_pg::relation(p2u(p.pairs), 3)?;
                    let rte = rte_fetch(p2u(p.root), p0[0] as u32)?;
                    let r0 = scope_pg::range_table(rte, 0)?[0];
                    if p0[1] == 0 && p3[3] != 0 && (r0 & 0xF) == 3 && (r0 & 64) == 0 {
                        out[0] = 1;
                        out[1] = p2u(p.pairs_raw);
                    }
                }
            }
            113 => {
                let p = &mut *u2p::<CScopePlan>(a);
                let dv1 = scope_pg::variable(b, 1)?;
                let pr_id = scope_pg::relation(p2u(p.pairs), 0)?[0];
                let p_ch = scope_pg::relation(p2u(p.pairs), 3)?[3];
                let pt = cat(1, 0, 0, 1, &[])?[0];
                let mv = cat(
                    1,
                    pr_id,
                    0,
                    0,
                    &[dv1[0], dv1[1], dv1[2], 0, c as i16 as u64],
                )?[0];
                let _ = cat(1, pt, 20, 1, &[mv])?;
                let _ = cat(1, p2u(p.root), 21, 1, &[pt])?;
                p.member_cover_path = u2p(cat(1, p2u(p.root), 4, 1, &[p2u(p.pairs), p_ch, pt])?[0]);
                p.pairs_member_att = c as i16;
                p.spec.has_member_rel = true;
                p.once = true;
            }
            114 => {
                let has_rls = c != 0 && (scope_pg::query_fields(a, 2)?[0] & 8) != 0;
                out[0] = u64::from(has_rls || scope_pg::expression(a, 0, 38)?[0] != 0);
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
                    if !p.key_expr.is_null() && tag(p2u(p.key_expr))? == 2 {
                        let kc = scope_pg::constant(p2u(p.key_expr), 0)?;
                        if kc[0] == 0 && is_int_type(kc[1] as u32) {
                            let kv = cat(4, kc[1], 3, 0, &[kc[2]])?[0];
                            ok = exec(
                                5,
                                p2u(p.scope),
                                0,
                                1,
                                &[
                                    u64::from(p.spec.relid),
                                    u64::from(p.spec.summary_oid),
                                    p.spec.ord as u64,
                                    kv,
                                    p2u(vals),
                                    nvals as u64,
                                ],
                            )?[0]
                                != 0;
                        }
                    }
                    if vals != stack.as_mut_ptr() {
                        pg_free(p2u(vals))?;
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
                        && tag(p2u(p.key_expr))? == 2
                        && scope_pg::constant(p2u(p.key_expr), 0)?[0] == 0;
                    let has_fn = exec(5, p2u(p.scope), 1, 1, &[0; 7])?[0] != 2;
                    let ok = p.spec.ranged && p.spec.nhi > 0 && has_fn && kc_ok;
                    out[0] = u64::from(ok);
                    out[1] = p.spec.nhi as u64;
                    out[2] = u64::from(p.spec.time_type);
                    out[3] = p2u(p.hi_exprs);
                } else if c > 0 {
                    let idx = (p.spec.nlo + c - 1) as usize;
                    out[0] = (*p.spec.bound_strat.add(idx)) as i64 as u64;
                } else {
                    let kc = scope_pg::constant(p2u(p.key_expr), 0)?;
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
                        pg_free(p2u(keys))?;
                    }
                }
            }
            119 => {
                let parse = scope_pg::relation(a, 6)?[0];
                let tlist = scope_pg::query_fields(parse, 0)?[3];
                let hv = scope_pg::query_fields(parse, 1)?[2];
                out[0] = bms_union(
                    scope_pg::expression(a, tlist, 5)?[0],
                    scope_pg::expression(a, hv, 5)?[0],
                )?;
                let r1 = scope_pg::relation(a, 1)?;
                out[1] = r1[0];
                out[2] = r1[1];
            }
            120 => {
                let rel = rel_at(a, c)?;
                if rel != 0
                    && cover_semi_rel_ok(a, rel)?
                    && scope_pg::relation(rel, 3)?[3] != 0
                    && sift_agg_scope_rel_is_semi(u2p(a), c as u32)
                    && member_equality(b, in_i32[0] as u32)?
                {
                    out[0] = 1;
                    out[1] = scope_pg::relation(rel, 3)?[1];
                    out[2] = scope_pg::relation(rel, 4)?[0];
                }
            }
            121 => out[0] = u64::from(rel_has_scope_pairs_index(a, b, c)?),
            _ => {}
        }
        Ok(out)
    }
}
pub fn nested_arm(
    b: *const c_void,
    leg: *const CSiftScopeLeg,
    key: *mut *mut c_void,
    why: *mut *const c_char,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    if let Some(k) = run_nested_arm(&h, p2u(b), p2u(leg))? {
        unsafe {
            *key = u2p(k);
            if !why.is_null() {
                *why = ptr::null();
            }
        }
        return Ok(true);
    }
    Ok(false)
}
pub fn match_mat_cte(
    p: *mut CScopePlan,
    legs: *const CSiftScopeLeg,
    nlegs: i32,
    matched_out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    if let Some(m) = run_match_mat_cte(&h, p2u(p), p2u(legs), nlegs)? {
        unsafe { *matched_out = u2p(m) };
        return Ok(true);
    }
    Ok(false)
}
pub fn compile_member_cover(p: *mut CScopePlan, clause: *mut c_void) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    run_compile_member_cover(&h, p2u(p), p2u(clause))
}
pub fn topk_in_reach(p: *const CScopePlan) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&cover_ext);
    run_topk_in_reach(&h, p2u(p))
}
pub fn key_state(
    p: *const CScopePlan,
    published: &mut bool,
    dirty_members: &mut i32,
    dirty_lookup_pages: &mut f64,
) -> Result<bool, SiftError> {
    let pl = unsafe { &*p };
    if pl.summary_index.is_null() || !pl.spec.key_given || pl.key_expr.is_null() {
        return Ok(false);
    }
    if tag(p2u(pl.key_expr))? != 2 {
        return Ok(false);
    }
    let kc = scope_pg::constant(p2u(pl.key_expr), 0)?;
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
        pg_free(p2u(keys))?;
    }
    if r[0] != 0 {
        *published = r[1] != 0;
        *dirty_members = r[2] as i64 as i32;
        *dirty_lookup_pages = f64::from_bits(r[3]);
    }
    Ok(r[0] != 0)
}
pub fn resolve_semi(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *const sift_abi::HostRelOptInfo,
    out: *mut CSiftScopeSemi,
) -> Result<(), SiftError> {
    let base = bms_intersect(
        scope_pg::relation(p2u(input_rel), 3)?[1],
        scope_pg::relation(p2u(root), 6)?[1],
    )?;
    let mut folded = unsafe { sift_agg_scope_folded_semi(root, u2p(base)) };
    let mut folded_att: i16 = 0;
    let has_exec = exec(5, p2u(scope), 4, 1, &[])?[0] != 0;
    if folded == 0 && has_exec {
        let h = PgScopeHost::new(&cover_ext);
        let (best, att) = run_cover_semi(&h, p2u(root), base)?;
        folded = best;
        folded_att = att;
    }
    let rels = bms_del(bms_copy(base)?, folded as i32)?;
    unsafe {
        (*out).base = u2p(base);
        (*out).rels = u2p(rels);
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
        let crel = rel_at(p2u(pl.root), pl.folded as i32)?;
        if pl.spec.has_member_rel
            || pl.spec.has_cover_probe
            || crel == 0
            || scope_pg::relation(crel, 3)?[3] == 0
        {
            return Ok(false);
        }
        let crte = rte_fetch(p2u(pl.root), pl.folded)?;
        let r0 = scope_pg::range_table(crte, 0)?;
        let (mt, mtm, mco) = if (r0[0] & 0xF) == 2 {
            let subroot = scope_pg::relation(crel, 4)?[3];
            let sub = if subroot != 0 {
                scope_pg::relation(subroot, 6)?[0]
            } else {
                r0[1]
            };
            let te = if sub != 0 {
                let tl = scope_pg::query_fields(sub, 0)?[3];
                cat(
                    2,
                    tl,
                    pl.folded_member_att as u64,
                    0,
                    &[0, 0, 0, 0, 0, 0, 0, 6],
                )?[0]
            } else {
                0
            };
            if te == 0 {
                return Ok(false);
            }
            let br = scope_pg::relation(crel, 0)?[1];
            if br == 0 && pl.folded_member_att == 1 {
                let (mut cix, mut ckt) = (0u32, 0u32);
                let (mut cord, mut ckey) = (0i32, 0i64);
                if sift_agg_scope_match_union_probe(
                    u2p(sub),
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
            let te_expr = scope_pg::node_fields(te, 0, 11)?[0];
            expr_type_mod_coll(te_expr)?
        } else {
            let cr_oid = scope_pg::range_table(crte, 1)?[0];
            let r = cat(3, cr_oid, 0, 1, &[pl.folded_member_att as u64])?;
            (r[0] as u32, r[1] as i64 as i32, r[2] as u32)
        };
        let pt = cat(1, 0, 0, 1, &[])?[0];
        let mv = cat(
            1,
            u64::from(pl.folded),
            0,
            0,
            &[
                u64::from(mt),
                mtm as i64 as u64,
                u64::from(mco),
                0,
                pl.folded_member_att as u64,
            ],
        )?[0];
        let _ = cat(1, pt, 20, 1, &[mv])?;
        let _ = cat(1, p2u(pl.root), 21, 1, &[pt])?;
        let c_ch = scope_pg::relation(crel, 3)?[3];
        pl.member_cover_path = u2p(cat(1, p2u(pl.root), 4, 1, &[crel, c_ch, pt])?[0]);
        pl.spec.has_member_rel = true;
        pl.spec.has_member_subset = true;
        Ok(true)
    }
}
pub fn outer_join(root: *const sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    let jinfo = scope_pg::relation(p2u(root), 1)?[1];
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
pub fn reads_rel(n: *mut c_void, rel: u32) -> Result<bool, SiftError> {
    Ok(cat(2, p2u(n), u64::from(rel), 0, &[0, 0, 0, 0, 0, 0, 0, 3])?[0] != 0)
}
