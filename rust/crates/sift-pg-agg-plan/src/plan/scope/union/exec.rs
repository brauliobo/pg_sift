use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- Planner path generation (`sift_agg_union_semi_probe_paths`) ---- */
pub fn find_join_eq_outer(
    outerrel: u64,
    innerrel: u64,
    restrictlist: u64,
) -> Result<u64, SiftError> {
    let in_id = scope_pg::relation(innerrel, 0)?[0];
    let out_relids = scope_pg::relation(outerrel, 3)?[1];
    for i in 0..list_len(restrictlist)? {
        let ri = list_nth(restrictlist, i)?;
        let r12 = scope_pg::node_fields(ri, 0, 12)?;
        if tag(r12[0])? != 3 {
            continue;
        }
        let op = scope_pg::node_fields(r12[0], 0, 1)?;
        if list_len(op[0])? != 2 {
            continue;
        }
        let l = list_nth(op[0], 0)?;
        let r = list_nth(op[0], 1)?;
        let lr = scope_pg::node_fields(ri, 0, 28)?;
        let (iv, oe) = if tag(l)? == 1
            && scope_pg::variable(l, 0)?[0] == in_id
            && scope_pg::variable(l, 0)?[1] as i16 == 1
            && bms_is_subset(lr[1], out_relids)?
        {
            (l, r)
        } else if tag(r)? == 1
            && scope_pg::variable(r, 0)?[0] == in_id
            && scope_pg::variable(r, 0)?[1] as i16 == 1
            && bms_is_subset(lr[0], out_relids)?
        {
            (r, l)
        } else {
            continue;
        };
        let iv_ty = scope_pg::variable(iv, 1)?[0] as u32;
        let eq_fn = i64_eq_func(iv_ty);
        if eq_fn == 0
            || expr_type_mod_coll(oe)?.0 != iv_ty
            || scope_pg::expression(op[1], 0, 19)?[0] as u32 != eq_fn
        {
            continue;
        }
        return Ok(oe);
    }
    Ok(0)
}
pub fn is_union_subquery_rel(rel: u64) -> Result<bool, SiftError> {
    let r3 = scope_pg::relation(rel, 3)?;
    let sr = scope_pg::relation(rel, 4)?[3];
    if (r3[0] & 3) != 3 || sr == 0 {
        return Ok(false);
    }
    let parse = scope_pg::relation(sr, 6)?[0];
    Ok(parse != 0 && scope_pg::query_fields(parse, 1)?[0] != 0)
}
pub fn inner_var_bad_walk(
    node: u64,
    inner_relid: u32,
    inner_var: &mut u64,
) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    let t = tag(node)?;
    if t == 1 {
        let v0 = scope_pg::variable(node, 0)?;
        if v0[0] as u32 == inner_relid {
            if v0[1] as i16 != 1 || v0[2] != 0 || v0[3] != 0 {
                return Ok(true);
            }
            if *inner_var == 0 {
                *inner_var = node;
            }
        }
        return Ok(false);
    }
    if t == 24 {
        return bms_is_member(inner_relid as i32, scope_pg::node_fields(node, 2, 31)?[0]);
    }
    let kids = cat(2, node, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if inner_var_bad_walk(list_nth(kids, i)?, inner_relid, inner_var)? {
            return Ok(true);
        }
    }
    Ok(false)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_union_semi_probe_paths(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut c_void,
) {
    unsafe {
        scope_pg_call((), || {
            let guc = guc_snapshot()?.0;
            let pg19_plus = (guc & 256) != 0;
            let r6 = scope_pg::relation(p2u(root), 6)?;
            let r8 = scope_pg::relation(p2u(root), 8)?;
            if (guc & 2) == 0 || (scope_pg::query_fields(r6[0], 0)?[0] & 1) == 0 || r8[2] != 0 {
                return Ok(());
            }
            let u_outer = ((guc >> 16) & 0xFF) as c_int;
            let jt_code = if jointype == 0 {
                0
            } else if jointype == 4 {
                1
            } else if jointype == u_outer {
                2
            } else if jointype == u_outer + 1 {
                3
            } else {
                -1
            };
            let sjinfo = scope_pg::plan_fields(p2u(extra), 3, 9)?[0];
            let orient = orient_union_semi_join(
                jt_code,
                is_union_subquery_rel(p2u(outerrel))?,
                is_union_subquery_rel(p2u(innerrel))?,
                sjinfo != 0,
                pg19_plus,
            );
            if !orient.ok {
                return Ok(());
            }
            let (swap_sides, need_unique_outer) = (orient.swap_sides, orient.need_unique_outer);
            let (probe_outer, probe_inner) = if swap_sides {
                (p2u(innerrel), p2u(outerrel))
            } else {
                (p2u(outerrel), p2u(innerrel))
            };
            let pi3 = scope_pg::relation(probe_inner, 3)?;
            let po3 = scope_pg::relation(probe_outer, 3)?;
            let pi_sr = scope_pg::relation(probe_inner, 4)?[3];
            if (pi3[0] & 3) != 3
                || pi_sr == 0
                || po3[3] == 0
                || (scope_pg::plan_fields(po3[3], 0, 2)?[3] & 2) == 0
                || pi3[3] == 0
            {
                return Ok(());
            }
            let subq = scope_pg::relation(pi_sr, 6)?[0];
            if subq == 0 {
                return Ok(());
            }
            let so = scope_pg::query_fields(subq, 1)?[0];
            let rlist = scope_pg::plan_fields(p2u(extra), 4, 9)?[0];
            if so == 0
                || tag(so)? != 48
                || (scope_pg::node_fields(so, 0, 23)?[0] & 3) != 1
                || list_len(scope_pg::query_fields(subq, 0)?[3])? != 1
                || list_len(rlist)? != 1
            {
                return Ok(());
            }
            let outer_expr = find_join_eq_outer(probe_outer, probe_inner, rlist)?;
            if outer_expr == 0 {
                return Ok(());
            }
            let jexprs = scope_pg::plan_fields(scope_pg::relation(p2u(joinrel), 5)?[0], 1, 9)?[0];
            let pi_id = scope_pg::relation(probe_inner, 0)?[0] as u32;
            let mut inner_var = 0u64;
            if inner_var_bad_walk(jexprs, pi_id, &mut inner_var)? {
                return Ok(());
            }
            let mut opath = po3[3];
            if need_unique_outer {
                opath = cat(1, p2u(root), 10, 1, &[probe_outer, opath, sjinfo])?[0];
            }
            let op2 = scope_pg::plan_fields(opath, 0, 2)?;
            let ip2 = scope_pg::plan_fields(pi3[3], 0, 2)?;
            let (cpu_op, _, cpu_ix, seq_pg, _, _) = cost_snapshot()?;
            let Some(probe_cost) = check_union_probe_cost(
                f64::from_bits(op2[2]),
                f64::from_bits(ip2[2]),
                f64::from_bits(ip2[1]),
                seq_pg,
                cpu_ix,
                cpu_op,
            ) else {
                return Ok(());
            };
            let (mut scope_ix, mut key_type, mut via_rel) = (0u32, 0u32, 0u32);
            let (mut scope_ord, mut target_key) = (0i32, 0i64);
            if !sift_agg_scope_match_union_probe(
                u2p(subq),
                &mut scope_ix,
                &mut scope_ord,
                &mut target_key,
                &mut key_type,
                &mut via_rel,
            ) {
                return Ok(());
            }
            let po_id = scope_pg::relation(probe_outer, 0)?[0] as u32;
            let outer_is_via = (po3[0] & 5) == 5
                && via_rel != 0
                && scope_pg::range_table(rte_fetch(p2u(root), po_id)?, 1)?[0] as u32 == via_rel;
            let jr_rows = f64::from_bits(scope_pg::relation(p2u(joinrel), 4)?[0]);
            let est_rows = estimate_union_probe_rows(
                f64::from_bits(op2[2]),
                f64::from_bits(ip2[2]),
                jr_rows,
                outer_is_via,
            );
            if est_rows > jr_rows {
                let _ = cat(1, p2u(joinrel), 27, 1, &[est_rows.to_bits()])?;
            }
            let mk_const = |ty: u32, len: u64, val: u64| -> Result<u64, SiftError> {
                Ok(cat(1, u64::from(ty), 1, 0, &[0, len, val, 0, 1, u64::MAX])?[0])
            };
            let mut cpriv = list_make1(mk_const(OID_OID, 4, u64::from(scope_ix))?)?;
            cpriv = lappend(cpriv, mk_const(OID_INT4, 4, scope_ord as i64 as u64)?)?;
            cpriv = lappend(cpriv, mk_const(OID_INT8, 8, target_key as u64)?)?;
            cpriv = lappend(cpriv, mk_const(OID_OID, 4, u64::from(key_type))?)?;
            cpriv = lappend(cpriv, cat(1, op2[2], 6, 0, &[])?[0])?;
            cpriv = lappend(cpriv, cat(1, ip2[2], 6, 0, &[])?[0])?;
            cpriv = lappend(cpriv, copy_obj(outer_expr)?)?;
            if inner_var != 0 {
                cpriv = lappend(cpriv, copy_obj(inner_var)?)?;
            }
            let cp = cat(
                1,
                p2u(joinrel),
                6,
                1,
                &[
                    op2[0],
                    (f64::from_bits(op2[1]) + probe_cost).to_bits(),
                    est_rows.to_bits(),
                    0,
                    cpriv,
                    list_make1(opath)?,
                    p2u(&raw const sift_agg_scope_union_path_methods),
                ],
            )?[0];
            let _ = cat(1, p2u(joinrel), 22, 1, &[cp])?;
            Ok(())
        })
    }
}
/* ---- UnionSemiProbe executor & member memo ---- */
pub fn same_legs(a: &[CSiftScopeLeg; 2], b: &[CSiftScopeLeg; 2]) -> bool {
    for i in 0..2 {
        if a[i].rel != b[i].rel
            || a[i].member != b[i].member
            || a[i].key != b[i].key
            || a[i].btree != b[i].btree
            || a[i].via_rel != b[i].via_rel
            || a[i].via_join != b[i].via_join
            || a[i].via_member != b[i].via_member
            || a[i].via_btree != b[i].via_btree
        {
            return false;
        }
    }
    true
}
pub fn memo_find(pr: &CSiftScopeUnionProbe) -> Result<*mut CUnionMemberMemo, SiftError> {
    for i in 0..UNION_MEMO_N {
        let m = u2p::<CUnionMemberMemo>(exec(3, i as u64, 0, 1, &[])?[0]);
        let mr = unsafe { &*m };
        if !mr.cx.is_null()
            && mr.index == pr.scope_ix
            && mr.ord == pr.scope_ord
            && mr.key == pr.target_key
            && same_legs(&mr.legs, &pr.legs)
        {
            return Ok(m);
        }
    }
    Ok(ptr::null_mut())
}
pub fn copy_members(cx: u64, members: *const i64, n: u32) -> Result<*mut i64, SiftError> {
    let bytes = n.max(1) as usize * 8;
    let dst = u2p::<i64>(exec(1, cx, 4, 1, &[bytes as u64])?[0]);
    if n > 0 && !members.is_null() {
        unsafe { ptr::copy_nonoverlapping(members, dst, n as usize) };
    }
    Ok(dst)
}
pub fn members_recall(st: &mut UnionSemiProbeRt, snap: u64) -> Result<(), SiftError> {
    let m = memo_find(&st.probe)?;
    if m.is_null() {
        return Ok(());
    }
    let ok = exec(
        3,
        p2u(m),
        1,
        1,
        &[
            st.scope_ix,
            st.probe.scope_ord as u64,
            snap,
            p2u(&st.probe.target_key),
            p2u(&mut st.changed),
        ],
    )?[0]
        != 0;
    if ok {
        let cur_cx = exec(1, 0, 0, 1, &[])?[0];
        let mr = unsafe { &*m };
        st.members = copy_members(cur_cx, mr.members, mr.n)?;
        st.nmembers = mr.n;
    }
    Ok(())
}
pub fn members_load(st: &mut UnionSemiProbeRt, snap: u64) -> Result<(), SiftError> {
    let ix = st.scope_ix;
    let fact_oid = cat(5, ix, 21, 4, &[])?[0];
    let heap = cat(3, fact_oid, 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let key_name = cat(5, ix, 20, 4, &[st.probe.scope_ord as u64])?[0];
    let mut stamp = [CSiftConnStamp::default(); SIFT_SCOPE_JOURNALS];
    let ci = cat(3, 0, 100, 4, &[])?;
    let in_tx = ((ci[3] >> 33) & 1) != 0;
    let keep = !in_tx
        && exec(
            3,
            ix,
            3,
            1,
            &[st.probe.scope_ord as u64, snap, p2u(stamp.as_mut_ptr())],
        )?[0]
            != 0;
    let cx = exec(1, 0, 0, 1, &[])?[0];
    let scratch = exec(
        1,
        cx,
        2,
        1,
        &[p2u(c"sift scope union member read".as_ptr())],
    )?[0];
    let _ = exec(1, scratch, 1, 1, &[])?;
    let mr = exec(
        3,
        heap,
        2,
        1,
        &[ix, key_name, snap, p2u(&st.probe.target_key)],
    )?;
    let _ = exec(1, cx, 1, 1, &[])?;
    st.nmembers = mr[1] as u32;
    st.members = copy_members(cx, u2p(mr[0]), st.nmembers)?;
    let _ = exec(1, scratch, 3, 1, &[])?;
    if keep {
        let slot = memo_find(&st.probe)?;
        let pr = exec(3, p2u(slot), 4, 1, &[])?;
        if pr[0] != 0 {
            let m = unsafe { &mut *u2p::<CUnionMemberMemo>(pr[0]) };
            let kept = copy_members(pr[1], st.members, st.nmembers)?;
            m.index = st.probe.scope_ix;
            m.ord = st.probe.scope_ord;
            m.key = st.probe.target_key;
            m.legs = st.probe.legs;
            m.stamp = stamp;
            m.members = kept;
            m.n = st.nmembers;
        }
    }
    let _ = cat(3, heap, 6, 0, &[PG_LOCK_ACCESS_SHARE])?;
    Ok(())
}
pub fn union_has_member(
    st: &mut UnionSemiProbeRt,
    qcx: u64,
    member: i64,
    econtext: u64,
    snap: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let ci = cat(3, 0, 100, 4, &[])?;
        let serializable = ((ci[3] >> 34) & 1) != 0;
        let is_mvcc = cat(3, snap, 102, 4, &[])?[0] != 0;
        let sets = st.scope_ix != 0 && is_mvcc && !serializable;
        if sets && st.members.is_null() {
            let old = exec(1, qcx, 1, 1, &[])?[0];
            if !st.recalled {
                st.recalled = true;
                members_recall(st, snap)?;
            }
            if st.members.is_null() {
                let p = st.probed;
                st.probed += 1;
                if p == st.load_after {
                    members_load(st, snap)?;
                }
            }
            let _ = exec(1, old, 1, 1, &[])?;
        }
        if !st.members.is_null() {
            let ms = crate::guard::opt_slice(st.members, st.nmembers as usize);
            let ch = crate::guard::opt_slice(st.changed.keys, st.changed.n as usize);
            let r = member_lookup(ms, ch, member);
            if r != Membership::Changed {
                return Ok(r == Membership::Present);
            }
        }
        Ok(sift_agg_scope_union_probe_has_member(
            &st.probe,
            member,
            u2p(econtext),
            u2p(snap),
        ))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_union_probe_cb(
    op: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    _e: *mut c_void,
    f: *mut c_void,
    g: c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            match op {
                0 => {
                    let bp4 = scope_pg::plan_fields(p2u(c), 0, 4)?;
                    let cpriv_in = bp4[1];
                    let outer_plan = list_nth(p2u(f), 0)?;
                    let mut scan_tlist = copy_obj(scope_pg::plan_fields(outer_plan, 0, 5)?[3])?;
                    if list_len(cpriv_in)? > 7 {
                        let iv = copy_obj(list_nth(cpriv_in, 7)?)?;
                        let te = cat(1, iv, 8, 0, &[(list_len(scan_tlist)? + 1) as u64])?[0];
                        scan_tlist = lappend(scan_tlist, te)?;
                    }
                    let outer_expr = copy_obj(list_nth(cpriv_in, 6)?)?;
                    let mut priv_out = list_make1(list_nth(cpriv_in, 0)?)?;
                    for i in 1..6 {
                        priv_out = lappend(priv_out, list_nth(cpriv_in, i)?)?;
                    }
                    let plan = cat(
                        1,
                        bp4[2],
                        9,
                        1,
                        &[
                            p2u(d),
                            0,
                            priv_out,
                            scan_tlist,
                            0,
                            list_make1(outer_expr)?,
                            outer_plan,
                            p2u(&raw const sift_agg_scope_union_semi_probe_methods),
                            0,
                        ],
                    )?[0];
                    *out_ptr = u2p(plan);
                }
                1 => {
                    let nd = p2u(a);
                    let ps0 = exec(2, nd, 0, 1, &[])?;
                    let ps1 = exec(2, nd, 1, 1, &[])?;
                    let cscan = ps0[3];
                    let priv_l = scope_pg::plan_fields(cscan, 0, 6)?[3];
                    let outer_plan = scope_pg::plan_fields(cscan, 0, 5)?[0];
                    let outer_ps =
                        exec(2, outer_plan, p2u(b), 0, &[g as u64, 0, 0, 0, 0, 0, 0, 0])?[0];
                    let _ = exec(2, nd, 2, 1, &[0, outer_ps])?;
                    let outer_natts = exec(2, ps1[0], 4, 1, &[outer_ps])?[1] as usize;
                    let scan_natts = exec(2, ps1[0], 3, 1, &[])?[1] as usize;
                    let outer_expr = list_nth(scope_pg::plan_fields(cscan, 0, 7)?[1], 0)?;
                    let outer_expr_state =
                        exec(2, outer_expr, nd, 0, &[0, 0, 0, 0, 0, 0, 0, 4])?[0];
                    let mut probe = CSiftScopeUnionProbe::default();
                    let scope_ix_oid = scope_pg::constant(list_nth(priv_l, 0)?, 0)?[2] as u32;
                    let scope_ord = scope_pg::constant(list_nth(priv_l, 1)?, 0)?[2] as i32;
                    let target_key = scope_pg::constant(list_nth(priv_l, 2)?, 0)?[2] as i64;
                    sift_agg_scope_union_probe_open(
                        &mut probe,
                        scope_ix_oid,
                        scope_ord,
                        target_key,
                    );
                    let scope_ix = if probe.leg0_ok {
                        p2u(union_open_scope_ix(probe.scope_ix)?)
                    } else {
                        0
                    };
                    let mut load_after = 0u64;
                    if scope_ix != 0 {
                        let blks = cat(3, p2u(probe.leg0_idx), 2, 2, &[])?[0]
                            + cat(3, p2u(probe.leg1_idx), 2, 2, &[])?[0]
                            + cat(3, p2u(probe.via_idx), 2, 2, &[])?[0];
                        let orows =
                            f64::from_bits(scope_pg::node_fields(list_nth(priv_l, 4)?, 2, 30)?[0]);
                        let mrows =
                            f64::from_bits(scope_pg::node_fields(list_nth(priv_l, 5)?, 2, 30)?[0]);
                        let budget = exec(1, 0, 2, 0, &[])?[3];
                        load_after = probes_before_load(blks, orows, mrows, budget);
                    }
                    let rt = Box::new(UnionSemiProbeRt {
                        outer_ps,
                        outer_expr_state,
                        probe,
                        scope_ix,
                        outer_natts,
                        has_inner_col: scan_natts == outer_natts + 1,
                        members: ptr::null_mut(),
                        nmembers: 0,
                        changed: MaybeUninit::zeroed().assume_init(),
                        load_after,
                        probed: 0,
                        recalled: false,
                    });
                    let raw = Box::into_raw(rt);
                    let _ = exec(
                        1,
                        ps0[2],
                        8,
                        1,
                        &[p2u(raw), drop_union_probe_rt as *const () as usize as u64],
                    )?;
                    let _ = exec(2, nd, 6, 1, &[1, p2u(raw)])?;
                }
                2 => {
                    let nd = p2u(a);
                    let st = &mut *u2p::<UnionSemiProbeRt>(exec(2, nd, 6, 1, &[0, 0])?[0]);
                    let ps0 = exec(2, nd, 0, 1, &[])?;
                    let ps1 = exec(2, nd, 1, 1, &[])?;
                    let (econtext, snap, qcx) = (ps0[0], ps0[1], ps0[2]);
                    let (scan_slot, proj_info) = (ps1[0], ps1[2]);
                    let mut res_slot = 0u64;
                    loop {
                        let slot = exec(2, st.outer_ps, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 3])?[0];
                        let sl = exec(2, slot, 3, 1, &[])?;
                        if sl[0] != 0 {
                            break;
                        }
                        if st.has_inner_col {
                            let _ = exec(2, slot, 4, 2, &[])?;
                            let _ = exec(2, scan_slot, 0, 2, &[])?;
                            let sc_sl = exec(2, scan_slot, 3, 1, &[])?;
                            if st.outer_natts > 0 {
                                ptr::copy_nonoverlapping(
                                    u2p::<u64>(sl[2]),
                                    u2p::<u64>(sc_sl[2]),
                                    st.outer_natts,
                                );
                                ptr::copy_nonoverlapping(
                                    u2p::<bool>(sl[3]),
                                    u2p::<bool>(sc_sl[3]),
                                    st.outer_natts,
                                );
                            }
                            *u2p::<u64>(sc_sl[2]).add(st.outer_natts) = 0;
                            *u2p::<bool>(sc_sl[3]).add(st.outer_natts) = true;
                            let _ = exec(2, scan_slot, 1, 2, &[])?;
                        } else {
                            let _ = exec(2, scan_slot, 2, 2, &[slot])?;
                        }
                        let _ = exec(2, econtext, 5, 2, &[scan_slot, slot])?;
                        let ev = exec(
                            2,
                            st.outer_expr_state,
                            econtext,
                            0,
                            &[0, 0, 0, 0, 0, 0, 0, 6],
                        )?;
                        if ev[1] != 0 {
                            continue;
                        }
                        let Some(member) = datum_to_i64(ev[0], ev[2] as u32) else {
                            continue;
                        };
                        if !union_has_member(st, qcx, member, econtext, snap)? {
                            continue;
                        }
                        if st.has_inner_col {
                            let sc_sl = exec(2, scan_slot, 3, 1, &[])?;
                            *u2p::<u64>(sc_sl[2]).add(st.outer_natts) = ev[0];
                            *u2p::<bool>(sc_sl[3]).add(st.outer_natts) = false;
                        }
                        res_slot = if proj_info != 0 {
                            exec(2, proj_info, 3, 2, &[])?[0]
                        } else {
                            scan_slot
                        };
                        break;
                    }
                    *out_ptr = u2p(res_slot);
                }
                3 => {
                    let nd = p2u(a);
                    let st = &mut *u2p::<UnionSemiProbeRt>(exec(2, nd, 6, 1, &[0, 0])?[0]);
                    if st.outer_ps != 0 {
                        let _ = exec(2, st.outer_ps, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 1])?;
                    }
                    sift_agg_scope_union_probe_close(&mut st.probe);
                    if st.scope_ix != 0 {
                        let _ = cat(3, st.scope_ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
                        st.scope_ix = 0;
                    }
                }
                4 => {
                    let nd = p2u(a);
                    let st = &mut *u2p::<UnionSemiProbeRt>(exec(2, nd, 6, 1, &[0, 0])?[0]);
                    if st.outer_ps != 0 {
                        let _ = exec(2, st.outer_ps, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?;
                    }
                }
                _ => {}
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
