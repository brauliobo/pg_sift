use super::*;
use crate::guard;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::nodes;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::raw_enum;
use sift_pg_base::zero::FromZeros;
/* ---- Planner path generation (`sift_agg_union_semi_probe_paths`) ---- */
pub fn find_join_eq_outer(
    outerrel: *mut PgNode,
    innerrel: *mut PgNode,
    restrictlist: u64,
) -> Result<(u64, u64), SiftError> {
    let in_id = scope_pg::relation_base(innerrel)?.0;
    let out_relids = scope_pg::relation_shape(outerrel)?.1;
    for i in 0..list_len(restrictlist)? {
        let ri = list_nth(restrictlist, i)?;
        let r12 = nodes::restrict_info_fields(ri)?;
        if tag(r12.0)? != 3 {
            continue;
        }
        let op = nodes::op_expr_fields(r12.0)?;
        if list_len(op.0)? != 2 {
            continue;
        }
        let l = list_nth(op.0, 0)?;
        let r = list_nth(op.0, 1)?;
        let lr = nodes::restrictinfo_left_relids_fields(ri as usize as *mut PgNode)?;
        let (iv, oe, oe_relids) = if tag(l)? == 1
            && scope_pg::variable(l, 0)?[0] == in_id
            && scope_pg::variable(l, 0)?[1] as i16 == 1
            && bms_is_subset(lr.1, out_relids)?
        {
            (l, r, lr.1)
        } else if tag(r)? == 1
            && scope_pg::variable(r, 0)?[0] == in_id
            && scope_pg::variable(r, 0)?[1] as i16 == 1
            && bms_is_subset(lr.0, out_relids)?
        {
            (r, l, lr.0)
        } else {
            continue;
        };
        let iv_ty = scope_pg::variable(iv, 1)?[0] as u32;
        let eq_fn = i64_eq_func(iv_ty);
        if eq_fn == 0
            || expr_type_mod_coll(oe)?.0 != iv_ty
            || nodes::operator_info(op.1)? as u32 != eq_fn
        {
            continue;
        }
        return Ok((oe, oe_relids));
    }
    Ok((0, 0))
}
fn union_probe_outer_runs(opath: u64, outer_expr: u64, oe_relids: u64) -> Result<f64, SiftError> {
    let mut cur = opath;
    let mut best = f64::from_bits(nodes::path_startup_cost_fields(cur)?.2);
    if tag(outer_expr)? != 1 || oe_relids == 0 {
        return Ok(best);
    }
    loop {
        let p2 = nodes::path_startup_cost_fields(cur)?;
        if (p2.3 & 8) == 0 {
            break;
        }
        let next = nodes::joinpath_outerjoinpath(cur)?;
        if next == 0 {
            break;
        }
        let par = nodes::path_pathtarget_fields(next)?.2;
        if par.is_null() {
            break;
        }
        let next_relids = scope_pg::relation_shape(par)?.1;
        if !bms_is_subset(oe_relids, next_relids)? {
            break;
        }
        best = best.min(f64::from_bits(nodes::path_startup_cost_fields(next)?.2));
        cur = next;
    }
    Ok(best)
}
pub fn is_union_subquery_rel(rel: *mut PgNode) -> Result<bool, SiftError> {
    let r3 = scope_pg::relation_shape(rel)?;
    let sr = scope_pg::relation_size(rel)?[3] as usize as *mut PgNode;
    if (r3.0 & 3) != 3 || sr.is_null() {
        return Ok(false);
    }
    let parse = scope_pg::planner_query(sr)?.0;
    Ok(!parse.is_null() && !scope_pg::query_clauses(parse)?.0.is_null())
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
        return bms_is_member(
            inner_relid as i32,
            nodes::placeholdervar_phrels(node as usize as *mut PgNode)?,
        );
    }
    let kids = cat::walk_expr_children(node)?;
    for i in 0..list_len(kids)? {
        if inner_var_bad_walk(list_nth(kids, i)?, inner_relid, inner_var)? {
            return Ok(true);
        }
    }
    Ok(false)
}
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
            let r6 = scope_pg::planner_query(root.cast())?;
            let r8 = scope_pg::planner_limits(root.cast())?;
            if (guc & 2) == 0 || (scope_pg::query_shape(r6.0)?[0] & 1) == 0 || r8.2 != 0 {
                return Ok(());
            }
            let u_outer = ((guc >> 16) & 0xFF) as i32;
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
            let sjinfo = nodes::joinpathextradata_sjinfo(extra.cast())?;
            let orient = orient_union_semi_join(
                jt_code,
                is_union_subquery_rel(outerrel.cast())?,
                is_union_subquery_rel(innerrel.cast())?,
                !sjinfo.is_null(),
                pg19_plus,
            );
            if !orient.ok {
                return Ok(());
            }
            let (swap_sides, need_unique_outer) = (orient.swap_sides, orient.need_unique_outer);
            let (probe_outer, probe_inner) = if swap_sides {
                (innerrel.cast::<c_void>(), outerrel.cast::<c_void>())
            } else {
                (outerrel.cast::<c_void>(), innerrel.cast::<c_void>())
            };
            let pi3 = scope_pg::relation_shape(probe_inner.cast())?;
            let po3 = scope_pg::relation_shape(probe_outer.cast())?;
            let pi_sr = scope_pg::relation_size(probe_inner.cast())?[3] as usize as *mut PgNode;
            if (pi3.0 & 3) != 3
                || pi_sr.is_null()
                || po3.3 == 0
                || (nodes::path_startup_cost_fields(po3.3)?.3 & 2) == 0
                || pi3.3 == 0
            {
                return Ok(());
            }
            let subq = scope_pg::planner_query(pi_sr)?.0;
            if subq.is_null() {
                return Ok(());
            }
            let so = scope_pg::query_clauses(subq)?.0;
            let rlist = nodes::joinpathextradata_restrictlist(extra.cast())?;
            if so.is_null()
                || tag(so as usize as u64)? != 48
                || (nodes::setoperationstmt_op_fields(so)?[0] & 3) != 1
                || list_len(scope_pg::query_shape(subq)?[3])? != 1
                || list_len(rlist)? != 1
            {
                return Ok(());
            }
            let (outer_expr, oe_relids) =
                find_join_eq_outer(probe_outer.cast(), probe_inner.cast(), rlist)?;
            if outer_expr == 0 {
                return Ok(());
            }
            let jexprs = nodes::pathtarget_exprs(scope_pg::relation_paths(joinrel.cast())?.0)?;
            let pi_id = scope_pg::relation_base(probe_inner.cast())?.0 as u32;
            let mut inner_var = 0u64;
            if inner_var_bad_walk(jexprs, pi_id, &mut inner_var)? {
                return Ok(());
            }
            let mut opath = po3.3;
            if need_unique_outer {
                opath = (cat::unique_path(
                    root.cast(),
                    probe_outer.cast(),
                    opath as usize as *mut PgNode,
                    sjinfo,
                )?) as usize as u64;
            }
            let op2 = nodes::path_startup_cost_fields(opath)?;
            let ip2 = nodes::path_startup_cost_fields(pi3.3)?;
            let probe_rows = union_probe_outer_runs(opath, outer_expr, oe_relids)?;
            let (cpu_op, _, cpu_ix, seq_pg, _, _) = cost_snapshot()?;
            let Some(probe_cost) = check_union_probe_cost(
                f64::from_bits(op2.2),
                probe_rows,
                f64::from_bits(ip2.2),
                f64::from_bits(ip2.1),
                seq_pg,
                cpu_ix,
                cpu_op,
            ) else {
                return Ok(());
            };
            let (mut scope_ix, mut key_type, mut via_rel) = (0u32, 0u32, 0u32);
            let (mut scope_ord, mut target_key) = (0i32, 0i64);
            if !sift_agg_scope_match_union_probe(
                subq,
                &mut scope_ix,
                &mut scope_ord,
                &mut target_key,
                &mut key_type,
                &mut via_rel,
            ) {
                return Ok(());
            }
            let po_id = scope_pg::relation_base(probe_outer.cast())?.0 as u32;
            let outer_is_via = (po3.0 & 5) == 5
                && via_rel != 0
                && scope_pg::range_relation(rte_fetch(root.cast(), po_id)?)?.0 as u32 == via_rel;
            let jr_rows = f64::from_bits(scope_pg::relation_size(joinrel.cast())?[0]);
            let est_rows = estimate_union_probe_rows(
                f64::from_bits(op2.2),
                f64::from_bits(ip2.2),
                jr_rows,
                outer_is_via,
            );
            if est_rows > jr_rows {
                let _ = cat::set_reloptinfo_rows(joinrel.cast(), est_rows.to_bits())?;
                // Paths already added to `joinrel->pathlist` before this hook ran
                // (e.g. a `parallel_safe` HashJoin surviving `add_path`) still carry
                // the uncalibrated `jr_rows`; raise their `rows` so parent NestLoops
                // do not undercount fact probes.
                let plist = scope_pg::relation_paths(joinrel.cast())?.1;
                for i in 0..list_len(plist)? {
                    let p = list_nth(plist, i)?;
                    let pf = nodes::path_startup_cost_fields(p)?;
                    if (pf.3 & 2) != 0 && f64::from_bits(pf.2) < est_rows {
                        let _ = cat::set_path_rows(p as usize as *mut PgNode, est_rows.to_bits())?;
                    }
                }
            }
            let via_const = find_outer_via_const(
                root.cast(),
                probe_outer.cast(),
                outer_expr,
                scope_ix,
                scope_ord,
                via_rel,
            )?;
            let mk_const = |ty: u32, len: u64, val: u64| -> Result<u64, SiftError> {
                Ok(cat::make_const(u64::from(ty), 0, len, val, 1, u64::MAX)? as usize as u64)
            };
            let mut cpriv = list_make1(mk_const(OID_OID, 4, u64::from(scope_ix))?)?;
            cpriv = lappend(cpriv, mk_const(OID_INT4, 4, scope_ord as i64 as u64)?)?;
            cpriv = lappend(cpriv, mk_const(OID_INT8, 8, target_key as u64)?)?;
            cpriv = lappend(cpriv, mk_const(OID_OID, 4, u64::from(key_type))?)?;
            cpriv = lappend(
                cpriv,
                cat::float_node(probe_rows.to_bits())? as usize as u64,
            )?;
            cpriv = lappend(cpriv, cat::float_node(ip2.2)? as usize as u64)?;
            cpriv = lappend(cpriv, copy_obj(outer_expr)?)?;
            cpriv = lappend(
                cpriv,
                mk_const(OID_INT4, 4, u64::from(via_const.is_some()))?,
            )?;
            cpriv = lappend(
                cpriv,
                mk_const(OID_INT8, 8, via_const.unwrap_or(0) as u64)?,
            )?;
            if inner_var != 0 {
                cpriv = lappend(cpriv, copy_obj(inner_var)?)?;
            }
            let cp = cat::custom_path(
                joinrel.cast(),
                op2.0,
                (f64::from_bits(op2.1) + probe_cost).to_bits(),
                est_rows.to_bits(),
                core::ptr::null_mut(),
                cpriv as usize as *mut PgNode,
                list_make1(opath)?,
                (&raw const sift_agg_scope_union_path_methods)
                    .cast_mut()
                    .cast(),
            )?;
            let _ = cat::add_path(joinrel.cast(), cp)?;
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
        let m =
            exec::union_member_memo(i as u64 as usize as *mut PgNode)?.cast::<CUnionMemberMemo>();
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
pub fn copy_members(cx: *mut PgNode, members: *const i64, n: u32) -> Result<*mut i64, SiftError> {
    let bytes = n.max(1) as usize * 8;
    let dst = exec::context_alloc(cx, bytes as u64)?.cast::<i64>();
    if n > 0 && !members.is_null() {
        unsafe { ptr::copy_nonoverlapping(members, dst, n as usize) };
    }
    Ok(dst)
}
const COVER_MEMO_MIN_LIVE: i32 = 32;
pub(crate) fn probe_members_recall(
    probe: &CSiftScopeUnionProbe,
    scope_ix: *mut PgNode,
    snap: *mut PgNode,
    changed: &mut CSiftConnKeys,
) -> Result<Option<(*mut i64, u32)>, SiftError> {
    let m = memo_find(probe)?;
    if m.is_null() {
        return Ok(None);
    }
    let ok = exec::union_memo_changed(
        m.cast(),
        scope_ix as usize as u64,
        probe.scope_ord as u64,
        snap,
        (&raw const probe.target_key)
            .cast_mut()
            .cast::<c_void>()
            .cast(),
        (changed as *mut CSiftConnKeys).cast(),
    )? != 0;
    if ok {
        let cur_cx = exec::current_context()?;
        let mr = unsafe { &*m };
        let members = copy_members(cur_cx, mr.members, mr.n)?;
        return Ok(Some((members, mr.n)));
    }
    Ok(None)
}
pub(crate) fn probe_members_load(
    probe: &CSiftScopeUnionProbe,
    scope_ix: *mut PgNode,
    snap: *mut PgNode,
) -> Result<(*mut i64, u32), SiftError> {
    let fact_oid = summary::scope_fact_oid(scope_ix)?;
    let heap = cat::table_open(fact_oid)?;
    let key_name = summary::spec_key_name(scope_ix, probe.scope_ord as u64)?;
    let mut stamp = [CSiftConnStamp::default(); SIFT_SCOPE_JOURNALS];
    let ci = cat::tail::catalog_state()?;
    let in_tx = ((ci.3 >> 33) & 1) != 0;
    let snap_u = snap as usize as u64;
    let keep = !in_tx
        && exec::release_union_memo(
            scope_ix,
            probe.scope_ord as u64,
            snap_u,
            (stamp.as_mut_ptr()).cast(),
        )? != 0;
    let cx = exec::current_context()?;
    let scratch = exec::create_context(
        cx,
        c"sift scope union member read"
            .as_ptr()
            .cast_mut()
            .cast::<c_void>()
            .cast(),
    )?;
    let _ = exec::switch_context(scratch)?;
    let mr = exec::publish_union_memo(
        heap,
        scope_ix as usize as u64,
        key_name,
        snap_u,
        (&raw const probe.target_key)
            .cast_mut()
            .cast::<c_void>()
            .cast(),
    )?;
    let _ = exec::switch_context(cx)?;
    let nmembers = mr.1 as u32;
    let members = copy_members(cx, u2p(mr.0), nmembers)?;
    let _ = exec::delete_context(scratch)?;
    if keep {
        let slot = memo_find(probe)?;
        let pr = exec::open_union_memo(slot.cast())?;
        if !pr.0.is_null() {
            let m = unsafe { &mut *pr.0.cast::<CUnionMemberMemo>() };
            let kept = copy_members(pr.1, members, nmembers)?;
            m.index = probe.scope_ix;
            m.ord = probe.scope_ord;
            m.key = probe.target_key;
            m.legs = probe.legs;
            m.stamp = stamp;
            m.members = kept;
            m.n = nmembers;
        }
    }
    let _ = cat::table_close(heap, PG_LOCK_ACCESS_SHARE)?;
    Ok((members, nmembers))
}
pub fn members_recall(st: &mut UnionSemiProbeRt, snap: *mut PgNode) -> Result<(), SiftError> {
    if let Some((members, n)) = probe_members_recall(&st.probe, st.scope_ix, snap, &mut st.changed)?
    {
        st.members = members;
        st.nmembers = n;
    }
    Ok(())
}
pub fn members_load(st: &mut UnionSemiProbeRt, snap: *mut PgNode) -> Result<(), SiftError> {
    let (members, n) = probe_members_load(&st.probe, st.scope_ix, snap)?;
    st.members = members;
    st.nmembers = n;
    Ok(())
}
pub(crate) fn probe_covers_sorted(
    pr: *const CSiftScopeUnionProbe,
    live: *const i64,
    nlive: i32,
    econtext: *mut sift_abi::PgExprContext,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    if nlive <= 0 {
        return Ok(true);
    }
    let Some(p) = (unsafe { pr.as_ref() }) else {
        return Ok(false);
    };
    if live.is_null() {
        return Ok(false);
    }
    let live_sl = unsafe { core::slice::from_raw_parts(live, nlive as usize) };
    let ci = cat::tail::catalog_state()?;
    let serializable = ((ci.3 >> 34) & 1) != 0;
    let is_mvcc = cat::tail::snapshot_is_mvcc(snap.cast())? != 0;
    let use_memo =
        nlive > COVER_MEMO_MIN_LIVE && p.leg0_ok && p.scope_ix != 0 && is_mvcc && !serializable;
    if use_memo {
        let scope_ix = union_open_scope_ix(p.scope_ix)?;
        if !scope_ix.is_null() {
            let cur_cx = exec::current_context()?;
            let scratch = exec::create_context(
                cur_cx,
                c"sift scope union cover read"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>()
                    .cast(),
            )?;
            let mut changed: CSiftConnKeys = FromZeros::new_zeroed();
            let loaded = (|| -> Result<(*mut i64, u32), SiftError> {
                let _ = exec::switch_context(scratch)?;
                if let Some(recalled) =
                    probe_members_recall(p, scope_ix, snap.cast(), &mut changed)?
                {
                    return Ok(recalled);
                }
                probe_members_load(p, scope_ix, snap.cast())
            })();
            let _ = exec::switch_context(cur_cx);
            let _ = cat::index_close(scope_ix, PG_LOCK_ACCESS_SHARE);
            let res = match loaded {
                Ok((members, nmembers)) => {
                    let cover_sl = unsafe { guard::opt_slice(members, nmembers as usize) };
                    let changed_sl = unsafe { guard::opt_slice(changed.keys, changed.n as usize) };
                    Ok(sift_scope_plan::union_probe::sorted_subset_with_dirty(
                        live_sl,
                        cover_sl,
                        changed_sl,
                        |m| unsafe { sift_agg_scope_union_probe_has_member(pr, m, econtext, snap) },
                    ))
                }
                Err(e) => Err(e),
            };
            let _ = exec::delete_context(scratch);
            return res;
        }
    }
    for &mv in live_sl {
        if !unsafe { sift_agg_scope_union_probe_has_member(pr, mv, econtext, snap) } {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn union_has_member(
    st: &mut UnionSemiProbeRt,
    qcx: *mut PgNode,
    member: i64,
    econtext: *mut sift_abi::PgExprContext,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    unsafe {
        let ci = cat::tail::catalog_state()?;
        let serializable = ((ci.3 >> 34) & 1) != 0;
        let is_mvcc = cat::tail::snapshot_is_mvcc(snap.cast())? != 0;
        let sets = !st.scope_ix.is_null() && is_mvcc && !serializable;
        if sets && st.members.is_null() {
            let old = exec::switch_context(qcx)?;
            if !st.recalled {
                st.recalled = true;
                members_recall(st, snap.cast())?;
            }
            if st.members.is_null() {
                let p = st.probed;
                st.probed += 1;
                if p == st.load_after {
                    members_load(st, snap.cast())?;
                }
            }
            let _ = exec::switch_context(old)?;
        }
        if !st.members.is_null() {
            let ms = guard::opt_slice(st.members, st.nmembers as usize);
            let ch = guard::opt_slice(st.changed.keys, st.changed.n as usize);
            let r = member_lookup(ms, ch, member);
            if r != Membership::Changed {
                return Ok(r == Membership::Present);
            }
        }
        Ok(sift_agg_scope_union_probe_has_member(
            &st.probe, member, econtext, snap,
        ))
    }
}
raw_enum!(UnionProbeStep { Plan = 0, Begin = 1, Next = 2, End = 3, Rescan = 4 });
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
            match UnionProbeStep::from_raw(op) {
                Some(UnionProbeStep::Plan) => {
                    let bp4 = nodes::custompath_custom_paths_fields(c.cast())?;
                    let cpriv_in = bp4.1;
                    let outer_plan = list_nth((f) as usize as u64, 0)?;
                    let mut scan_tlist = copy_obj(
                        nodes::plan_lefttree_fields(outer_plan as usize as *mut PgNode)?.3,
                    )?;
                    if list_len(cpriv_in)? > 9 {
                        let iv = copy_obj(list_nth(cpriv_in, 9)?)? as usize as *mut PgNode;
                        let te = cat::target_entry(iv, (list_len(scan_tlist)? + 1) as u64)?;
                        scan_tlist = lappend(scan_tlist, te as usize as u64)?;
                    }
                    let outer_expr = copy_obj(list_nth(cpriv_in, 6)?)?;
                    let mut priv_out = list_make1(list_nth(cpriv_in, 0)?)?;
                    for i in 1..6 {
                        priv_out = lappend(priv_out, list_nth(cpriv_in, i)?)?;
                    }
                    priv_out = lappend(priv_out, list_nth(cpriv_in, 7)?)?;
                    priv_out = lappend(priv_out, list_nth(cpriv_in, 8)?)?;
                    let plan = cat::set_plan_targetlist_fields(
                        bp4.2,
                        d.cast(),
                        core::ptr::null_mut(),
                        priv_out,
                        scan_tlist,
                        0,
                        list_make1(outer_expr)?,
                        outer_plan,
                        (&raw const sift_agg_scope_union_semi_probe_methods)
                            .cast_mut()
                            .cast(),
                        0,
                    )?;
                    *out_ptr = plan.cast();
                }
                Some(UnionProbeStep::Begin) => {
                    let nd = a;
                    let ps0 = exec::plan_state(nd.cast())?;
                    let ps1 = exec::scan_state(nd.cast())?;
                    let cscan = ps0.3;
                    let priv_l = nodes::plan_initplan_fields(cscan)?.3;
                    let outer_plan = nodes::plan_lefttree_fields(cscan)?.0 as usize as *mut PgNode;
                    let outer_ps_u = exec::init_node(outer_plan, b.cast(), g as u64)?;
                    let _ = exec::set_child_state(nd.cast(), outer_ps_u)?;
                    let outer_ps = outer_ps_u as usize as *mut PgNode;
                    let outer_natts = exec::result_count(ps1.0, outer_ps)? as usize;
                    let scan_natts = exec::slot_cells(ps1.0)?.1 as usize;
                    let outer_expr =
                        list_nth(nodes::scan_flags(cscan)?.1, 0)? as usize as *mut PgNode;
                    let outer_expr_state = exec::init_expression(outer_expr, nd.cast())?;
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
                        union_open_scope_ix(probe.scope_ix)?
                    } else {
                        core::ptr::null_mut::<PgNode>().cast()
                    };
                    let mut load_after = 0u64;
                    if !scope_ix.is_null() {
                        let orows = f64::from_bits(nodes::float_value(list_nth(priv_l, 4)?)?);
                        let mrows = f64::from_bits(nodes::float_value(list_nth(priv_l, 5)?)?);
                        let blks =
                            ((mrows.max(0.0) * 8.0 / 8192.0).ceil() as u64).saturating_add(4);
                        let budget = exec::setup_costs()?.3;
                        load_after = probes_before_load(blks, orows, mrows, budget);
                    }
                    let has_via_key = scope_pg::constant(list_nth(priv_l, 6)?, 0)?[2] != 0;
                    let via_key = scope_pg::constant(list_nth(priv_l, 7)?, 0)?[2] as i64;
                    let rt = Box::new(UnionSemiProbeRt {
                        outer_ps,
                        outer_expr_state,
                        probe,
                        scope_ix,
                        outer_natts,
                        has_inner_col: scan_natts == outer_natts + 1,
                        members: ptr::null_mut(),
                        nmembers: 0,
                        changed: FromZeros::new_zeroed(),
                        load_after,
                        probed: 0,
                        recalled: false,
                        last_valid: false,
                        last_member: 0,
                        last_hit: false,
                        has_via_key,
                        via_key,
                        via_checked: false,
                        via_pass_all: false,
                    });
                    let raw = Box::into_raw(rt);
                    let _ = exec::own(
                        ps0.2,
                        raw.cast(),
                        (drop_union_probe_rt as *const ()).cast_mut().cast(),
                    )?;
                    let _ = exec::shared_shell(nd.cast(), 1, raw.cast())?;
                }
                Some(UnionProbeStep::Next) => {
                    let nd = a;
                    let st = &mut *exec::shared_shell(nd.cast(), 0, core::ptr::null_mut())?
                        .cast::<UnionSemiProbeRt>();
                    let ps0 = exec::plan_state(nd.cast())?;
                    let ps1 = exec::scan_state(nd.cast())?;
                    let (econtext, snap, qcx) =
                        (ps0.0.cast::<sift_abi::PgExprContext>(), ps0.1, ps0.2);
                    let (scan_slot, proj_info) = (ps1.0, ps1.2);
                    let mut res_slot = core::ptr::null_mut();
                    loop {
                        let slot = exec::next_slot(st.outer_ps)?;
                        let sl = exec::slot_cells(slot)?;
                        if sl.0 != 0 {
                            break;
                        }
                        if st.has_inner_col {
                            let _ = exec::deform_slot(slot)?;
                            let _ = exec::clear_tuple(scan_slot)?;
                            let sc_sl = exec::slot_cells(scan_slot)?;
                            let dst_vals = u2p::<u64>(sc_sl.2);
                            if st.outer_natts > 0 {
                                ptr::copy_nonoverlapping(
                                    u2p::<u64>(sl.2),
                                    dst_vals,
                                    st.outer_natts,
                                );
                                ptr::copy_nonoverlapping(
                                    u2p::<bool>(sl.3),
                                    u2p::<bool>(sc_sl.3),
                                    st.outer_natts,
                                );
                            }
                            *dst_vals.add(st.outer_natts) = 0;
                            *u2p::<bool>(sc_sl.3).add(st.outer_natts) = true;
                            let _ = exec::store_virtual(scan_slot)?;
                        } else {
                            let _ = exec::copy_slot(scan_slot, slot)?;
                        }
                        let _ = exec::set_expression_tuples(econtext.cast(), scan_slot, slot)?;
                        let ev = exec::evaluate(
                            st.outer_expr_state as usize as *mut PgNode,
                            econtext.cast(),
                        )?;
                        if ev.1 != 0 {
                            continue;
                        }
                        let Some(member) = datum_to_i64(ev.0, ev.2 as u32) else {
                            continue;
                        };
                        if st.has_via_key && !st.via_checked {
                            st.via_checked = true;
                            st.via_pass_all = sift_agg_scope_union_probe_has_via_key(
                                &st.probe,
                                st.via_key,
                                snap.cast(),
                            );
                        }
                        let hit = if st.via_pass_all {
                            true
                        } else if st.last_valid && st.last_member == member {
                            st.last_hit
                        } else {
                            let h = union_has_member(st, qcx, member, econtext, snap.cast())?;
                            st.last_valid = true;
                            st.last_member = member;
                            st.last_hit = h;
                            h
                        };
                        if !hit {
                            continue;
                        }
                        if st.has_inner_col {
                            let sc_sl = exec::slot_cells(scan_slot)?;
                            *u2p::<u64>(sc_sl.2).add(st.outer_natts) = ev.0;
                            *u2p::<bool>(sc_sl.3).add(st.outer_natts) = false;
                        }
                        res_slot = if !proj_info.is_null() {
                            exec::project(proj_info)?.cast()
                        } else {
                            scan_slot.cast()
                        };
                        break;
                    }
                    *out_ptr = res_slot;
                }
                Some(UnionProbeStep::End) => {
                    let nd = a;
                    let st = &mut *exec::shared_shell(nd.cast(), 0, core::ptr::null_mut())?
                        .cast::<UnionSemiProbeRt>();
                    if !st.outer_ps.is_null() {
                        let _ = exec::end_node(st.outer_ps)?;
                    }
                    sift_agg_scope_union_probe_close(&mut st.probe);
                    if !st.scope_ix.is_null() {
                        let _ = cat::index_close(st.scope_ix, PG_LOCK_ACCESS_SHARE)?;
                        st.scope_ix = ptr::null_mut();
                    }
                }
                Some(UnionProbeStep::Rescan) => {
                    let nd = a;
                    let st = &mut *exec::shared_shell(nd.cast(), 0, core::ptr::null_mut())?
                        .cast::<UnionSemiProbeRt>();
                    st.last_valid = false;
                    st.via_checked = false;
                    st.via_pass_all = false;
                    if !st.outer_ps.is_null() {
                        let _ = exec::rescan(st.outer_ps)?;
                    }
                }
                _ => {}
            }
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
