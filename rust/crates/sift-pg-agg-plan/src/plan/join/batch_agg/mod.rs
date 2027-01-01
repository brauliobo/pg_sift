use sift_pg_base::pg::ast::list_iter_ptr;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::hooks::sift_distinct_type_ok;
use crate::plan::consts::OUTER_VAR;
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::SIFT_PIPE_MAX_COLS;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    ExprCbHeader, bms_singleton, list_append, list_first, list_len, list_make_ints, list_make_ptrs, list_member,
    list_nth, list_nth_int, pg_call, pg_call_ret, pg_copy_object, pg_cost_gucs, pg_equal, pg_expr_type_mod_coll,
    pg_node_tag, pg_var_info,
};
use crate::plan::join::search::exports::join_rels_have_index;
use crate::plan::join::search::exports::{batch_path_rows, child_resno, target_has};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;
use sift_planner::join::batch_agg::{bagg_classify_agg_packed, bagg_plan_costs, bagg_plan_gate_ok};
pub const BAGG_MAX_KEYS: usize = SIFT_AGG_MAX_KEYS;
pub const BAGG_MAX_AGGS: usize = 64;
fn plan_has_sift(p_r: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError> {
    let Some(p_r) = p_r else {
        return Ok(false);
    };
    let p: *mut sift_abi::PgNode = p_r.as_ptr().cast();
    let p0 = join_host::structs::tail::plan(p)?;
    let p1 = join_host::structs::tail::plan_children(p)?;
    let p2 = join_host::structs::tail::scan(p)?;
    let p3 = join_host::structs::tail::custom_scan(p)?;
    let tag = (p0.0 & 0xffff) as u32;
    if tag == 6 && p3.2 != 0 {
        return Ok(true);
    }
    if matches!(tag, 6 | 13 | 14) && !p2.2.is_null() {
        let items = unsafe { sift_pg_base::pg::borrow::PgListRef::<sift_pg_sys::pg::Node>::from_raw(p2.2.cast()) };
        for item in items.iter().flatten() {
            if plan_has_sift(Some(item))? {
                return Ok(true);
            }
        }
    }
    let (r3, r0, r1) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(p3.3.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(p0.3.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(p1[0].cast()),
        )
    };
    Ok((tag == 10 && plan_has_sift(r3)?) || plan_has_sift(r0)? || plan_has_sift(r1)?)
}
fn cte_touches_sift(
    root_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    rte_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    let (root, rte): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (root_r.as_ptr().cast(), rte_r.as_ptr().cast());
    let rte0 = join_host::complex::tail::rte_info(rte)?;
    let rte1 = join_host::complex::tail::rte_subquery_node(rte)?;
    let mut cur = root;
    for _ in 0..rte0.2 {
        if cur.is_null() {
            break;
        }
        cur = crate::pg::node_ptr(join_host::structs::planner(cur)?[1]);
    }
    if cur.is_null() {
        return Ok(false);
    }
    let parse = join_host::structs::planner(cur)?[0];
    let ctes = join_host::structs::query_tree(parse)?[0];
    let pids = join_host::structs::planner_params_ptrs(cur)[3];
    let subplans = join_host::complex::tail::planned_subplans(root)?.1;
    let nsub = list_len(subplans.cast())?;
    for (cte, pid) in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ctes.cast())
            .zip(sift_pg_base::pg::ast::list_iter_int(pids.cast()))
    } {
        if join_host::structs::cte(cte, rte1)?[1] != 0 {
            if pid > 0 && (pid as usize) <= nsub {
                let sp = list_nth(subplans.cast(), (pid - 1) as usize)?;
                return plan_has_sift(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sp.cast()) });
            }
            return Ok(false);
        }
    }
    Ok(false)
}
fn unwrap_path(
    p: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pp: *mut sift_abi::PgNode = p.as_ptr().cast();
    let tag = (join_host::complex::tail::path_info(pp)?[0] & 0xff) as u32;
    if matches!(tag, 24 | 19 | 18 | 8 | 15) {
        return join_host::subpath(pp, 2).map(|v| crate::pg::node_ptr(v[0]));
    }
    Ok(ptr::null_mut())
}
pub fn path_has_sift(
    root: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    allow_base_rel: bool,
) -> Result<bool, SiftError> {
    if p.is_null() || root.is_null() {
        return Ok(false);
    }
    let p0 = join_host::complex::tail::path_info(p)?;
    let tag = (p0[0] & 0xff) as u32;
    if tag == 13 && (join_host::ext::tail::custom_path(unsafe { sift_pg_base::pg::planner::live(p)? })?.0 & 32) != 0 {
        return Ok(true);
    }
    let sub = if let Some(pr) = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()) } {
        unwrap_path(pr)?
    } else {
        ptr::null_mut()
    };
    if !sub.is_null() {
        return path_has_sift(root, sub, allow_base_rel);
    }
    if tag == 14 {
        let sr = if p0[2] != 0 {
            let s = join_host::structs::relation_subquery_ptrs(crate::pg::node_ptr(p0[2]))[0];
            if !s.is_null() { s } else { root }
        } else {
            root
        };
        return path_has_sift(sr, crate::pg::node_ptr(join_host::complex::tail::path_children(p)?[0]), allow_base_rel);
    }
    if tag == 5 || tag == 6 {
        let subs = crate::pg::node_ptr(join_host::complex::tail::path_children(p)?[0]);
        for item in unsafe { list_iter_ptr::<sift_abi::HostIndexOptInfo>((subs).cast()) } {
            if path_has_sift(root, item.cast(), allow_base_rel)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if matches!(tag, 2..=4) {
        let jp = join_host::structs::tail::join_path(p)?;
        return Ok(path_has_sift(root, crate::pg::node_ptr(jp[2]), allow_base_rel)?
            || path_has_sift(root, crate::pg::node_ptr(jp[3]), allow_base_rel)?);
    }
    if p0[2] != 0 {
        let r0 = join_host::structs::relation(crate::pg::node_ptr(p0[2]))?[0];
        let rti = (r0 >> 32) as u32;
        let parse = join_host::structs::planner(root)?[0];
        let rtable = crate::pg::node_ptr(join_host::structs::query_flags(parse)?[1]);
        if (r0 & 0xff) == 0 && rti > 0 && (rti as usize) <= list_len(rtable.cast())? {
            let sr = join_host::structs::planner_relation(root, u64::from(rti))?[1];
            let rte = if !sr.is_null() {
                sr
            } else {
                crate::pg::node_ptr(join_host::complex::tail::rte_by_index(rtable, u64::from(rti))?.1)
            };
            if !rte.is_null() {
                let rk = (join_host::complex::tail::rte_info(rte)?.0 & 0xff) as u32;
                if rk == 6 {
                    if let (Some(rr), Some(rter)) = unsafe {
                        (
                            sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                            sift_pg_base::pg::borrow::PgRef::from_raw(rte.cast()),
                        )
                    } {
                        return cte_touches_sift(rr, rter);
                    }
                    return Ok(false);
                }
                if allow_base_rel && rk == 0 {
                    return join_rels_have_index(root.cast(), crate::pg::u64_ptr(bms_singleton(rti)?));
                }
            }
        }
    }
    Ok(false)
}
pub extern "C" fn sift_agg_path_has_sift_op(
    root: *mut sift_abi::HostPlannerInfo,
    p: *const sift_pg_sys::pg::Path,
) -> bool {
    let p: *const sift_abi::PgNode = p.cast();
    pg_call_ret(false, || path_has_sift((root).cast(), p.cast_mut(), false))
}
#[repr(C)]
struct VarCheck {
    hdr: ExprCbHeader,
    target: u64,
    ok: bool,
}
impl crate::plan::join::pg::ExprWalk for VarCheck {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        if n == 0 || !self.ok {
            return Ok(false);
        }
        let exprs = join_host::pathtarget_exprs(crate::pg::node_ptr(self.target))?;
        if list_member(exprs, n)? {
            return Ok(false);
        }
        let tag = pg_node_tag(crate::pg::node_ptr(n))?;
        let is_exec_param = tag == 3 && (join_host::structs::parameter(n, ptr::null_mut())?[0] & 0xffff_ffff) == 1;
        if matches!(tag, 1 | 11 | 8 | 12 | 13 | 10) || is_exec_param {
            self.ok &= tag == 1 && pg_var_info(crate::pg::node_ptr(n))?.3 == 0 && target_has(self.target, n)?;
            return Ok(false);
        }
        Ok(join_host::mutate(n, ptr::from_mut(self).cast(), 1, &[])?[0] != 0)
    }
}
fn expr_resolvable(target: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    if join_host::volatile(n)? != 0 {
        return Ok(false);
    }
    let mut vc = VarCheck { hdr: ExprCbHeader::for_walk::<VarCheck>(), target, ok: true };
    crate::plan::join::pg::ExprWalk::step(&mut vc, n)?;
    Ok(vc.ok)
}
struct BaggPlanItem {
    kind: u32,
    aggref: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    filter: *mut sift_abi::PgNode,
    arg_typid: u32,
    restype: u32,
    is_gen: bool,
}
#[repr(C)]
struct BaggPlan {
    hdr: ExprCbHeader,
    in_pt: u64,
    keys: u64,
    aggs: Vec<BaggPlanItem>,
    ok: bool,
    keys_pass: bool,
}
impl crate::plan::join::pg::ExprWalk for BaggPlan {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        let bp = self;
        if n == 0 || !bp.ok {
            return Ok(false);
        }
        let tag = pg_node_tag(crate::pg::node_ptr(n))?;
        if bp.keys_pass {
            if tag == 12 {
                return Ok(false);
            }
            for item in unsafe {
                list_iter_ptr::<sift_abi::HostIndexOptInfo>(crate::pg::u64_ptr::<sift_abi::PgList>(bp.keys).cast())
            } {
                if pg_equal(crate::pg::node_ptr(n), item.cast())? {
                    return Ok(false);
                }
            }
            if tag == 1 {
                bp.ok = false;
                return Ok(false);
            }
            return Ok(join_host::mutate(n, ptr::from_mut(bp).cast(), 1, &[])?[0] != 0);
        }
        if tag == 12 {
            for it in &bp.aggs {
                if pg_equal(it.aggref, crate::pg::node_ptr(n))? {
                    return Ok(false);
                }
            }
            let ag = join_host::complex::aggregate_properties(crate::pg::node_ptr(n))?;
            let flags0 = ag.0;
            let pkind = ((flags0 >> 8) & 0xff) as u32;
            let agglevelsup = ((flags0 >> 16) & 0xffff) as u32;
            let nargs = (flags0 >> 32) as i32;
            let arg = ag.1;
            let filter = ag.2;
            let restype = ag.3 as u32;
            let incoll = (ag.3 >> 32) as u32;
            let (atyp, acoll) = if arg != 0 {
                let e = pg_expr_type_mod_coll(crate::pg::node_ptr(arg))?;
                (e.0, e.2)
            } else {
                (0, 0)
            };
            let a_info = if atyp != 0 { join_host::ext::aggregate_class(u64::from(atyp), 0)? } else { [0; 4] };
            let fl = ((flags0 & 1) as u32)
                | (((flags0 >> 1) as u32 & 1) << 1)
                | (((flags0 >> 2) as u32 & 1) << 2)
                | (((flags0 >> 3) as u32 & 1) << 3)
                | (((flags0 >> 4) as u32 & 1) << 4)
                | (u32::from(filter == 0 || expr_resolvable(bp.in_pt, filter)?) << 5)
                | (((flags0 >> 5) as u32 & 1) << 6)
                | (u32::from(arg != 0 && expr_resolvable(bp.in_pt, arg)?) << 7)
                | (u32::from(atyp != 0 && a_info[2] != 0) << 8)
                | (u32::from(atyp != 0 && sift_distinct_type_ok(atyp)) << 9)
                | (u32::from(arg != 0 && join_host::ext::aggregate_class(u64::from(acoll), 1)?[3] != 0) << 10)
                | (((flags0 >> 6) as u32 & 1) << 11)
                | (u32::from(join_host::ext::aggregate_class(u64::from(incoll), 1)?[1] != 0) << 12);
            let cls = if atyp != 0 { a_info[0] as u32 } else { 0 };
            let res = bagg_classify_agg_packed(fl, agglevelsup, pkind, nargs, atyp, cls);
            if bp.aggs.len() >= BAGG_MAX_AGGS || !res.ok {
                bp.ok = false;
            } else {
                bp.aggs.push(BaggPlanItem {
                    kind: res.kind,
                    aggref: crate::pg::node_ptr(n),
                    arg: if pkind == SAGG_COUNT_STAR { ptr::null_mut() } else { crate::pg::node_ptr(arg) },
                    filter: crate::pg::node_ptr(filter),
                    arg_typid: res.arg_typid,
                    restype,
                    is_gen: res.is_gen,
                });
            }
            return Ok(false);
        }
        if tag == 31 || tag == 13 {
            bp.ok = false;
            return Ok(false);
        }
        Ok(join_host::mutate(n, ptr::from_mut(bp).cast(), 1, &[])?[0] != 0)
    }
}
#[repr(C)]
struct RemapOuterCtx {
    hdr: ExprCbHeader,
    tlist: u64,
}
impl crate::plan::join::pg::ExprMutate for RemapOuterCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        let c = self;
        for te in unsafe { list_iter_ptr::<c_void>(crate::pg::u64_ptr::<sift_abi::PgList>(c.tlist).cast()) } {
            let ti = join_host::structs::target_fields(te.cast());
            if ti.2 == 0 && pg_equal(ti.0, crate::pg::node_ptr(n))? {
                let (ty, tm, co) = pg_expr_type_mod_coll(ti.0)?;
                return join_host::complex::make_var(
                    u64::from(OUTER_VAR),
                    ti.1,
                    u64::from(ty),
                    tm as u32 as u64,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
        }
        if pg_node_tag(crate::pg::node_ptr(n))? == 1 {
            let resno = child_resno(c.tlist, n)?;
            if resno > 0 {
                let (_, _, ty, _, tm, co, _) = pg_var_info(crate::pg::node_ptr(n))?;
                return join_host::complex::make_var(
                    u64::from(OUTER_VAR),
                    resno as u64,
                    u64::from(ty),
                    tm as u32 as u64,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
            return Ok(n);
        }
        join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|v| v[0])
    }
}
pub extern "C" fn sift_agg_batch_agg_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_call(|| {
        if input_rel.is_null() {
            return Ok(());
        }
        let (r, in_r, out_r, ex) =
            (root.cast::<c_void>(), input_rel.cast::<c_void>(), output_rel.cast::<c_void>(), extra);
        let in_path = join_host::structs::relation_paths_ptrs(in_r.cast())[2];
        if in_path.is_null() {
            return Ok(());
        }
        let out2 = join_host::structs::relation_paths_ptrs(out_r.cast());
        let mut has_native = false;
        for &pl in &[out2[0], out2[1]] {
            if has_native {
                break;
            }
            for q0 in unsafe { sift_pg_base::pg::borrow::PgListRef::<sift_pg_sys::pg::Node>::from_raw(pl.cast()) }
                .iter()
                .flatten()
            {
                let mut q = Some(q0);
                while let Some(qr) = q {
                    let tag = (join_host::complex::tail::path_info(qr.as_ptr().cast())?[0] & 0xff) as u32;
                    if tag == 13 {
                        break;
                    }
                    if tag == 8 {
                        q = None;
                        break;
                    }
                    let next = unwrap_path(qr)?;
                    q = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(next.cast()) };
                }
                if let Some(qr) = q {
                    if (join_host::ext::tail::custom_path(qr)?.0 & 32) != 0 {
                        has_native = true;
                        break;
                    }
                }
            }
        }
        let gexprs = crate::plan::pb::core::group_exprs_of_rs(r.cast())?;
        let gucs = pg_cost_gucs()?;
        let r0 = join_host::structs::planner(r.cast())?;
        let q0 = join_host::structs::query_flags(r0[0])?;
        let q1 = join_host::structs::query_clauses(r0[0])?;
        let in0 = join_host::structs::relation(in_r.cast())?;
        let is_base_rel =
            (in0[0] & 0xff) == 0 && (join_host::complex::tail::planner_rte_info(r.cast(), in0[0] >> 32)?.0 & 0xff) == 0;
        let fail = u32::from(!gucs.sift_enable_agg)
            | (u32::from(gucs.sift_planning_without_sift_agg) << 1)
            | (u32::from((q0[0] & 0xff) != 1) << 2)
            | (u32::from(q1[3] != 0) << 3)
            | (u32::from(crate::ile::safety::query_has_rls_root_impl(r.cast())?) << 4)
            | (u32::from(((r0[3] >> 2) & 1) != 0) << 5)
            | (u32::from(((q0[0] >> 14) & 1) != 0) << 6)
            | (u32::from(((q0[0] >> 9) & 1) != 0) << 7)
            | (u32::from(join_host::complex::tail::path_info(in_path)?[3] != 0) << 8)
            | (u32::from(is_base_rel) << 9)
            | (u32::from(!path_has_sift(r.cast(), in_path, false)?) << 10)
            | (u32::from(has_native) << 11);
        let in_pt = join_host::structs::tail::path_keys(in_path)?;
        let in_ncols = list_len(crate::pg::u64_ptr::<sift_abi::PgList>(in_pt[1]))? as i32;
        if !bagg_plan_gate_ok(
            fail,
            in_ncols,
            SIFT_PIPE_MAX_COLS as i32,
            list_len(gexprs.cast())? as i32,
            BAGG_MAX_KEYS as i32,
        ) {
            return Ok(());
        }
        let mut bp = BaggPlan {
            hdr: ExprCbHeader::for_walk::<BaggPlan>(),
            in_pt: in_pt[0],
            keys: 0,
            aggs: Vec::new(),
            ok: true,
            keys_pass: false,
        };
        for k in unsafe { list_iter_ptr::<c_void>((gexprs).cast()) } {
            if !expr_resolvable(bp.in_pt, k as usize as u64)? {
                return Ok(());
            }
            bp.keys = list_append(bp.keys, pg_copy_object(k.cast())?)?;
        }
        let having = if !ex.is_null() { join_host::grouppathextradata_havingqual(ex.cast())? } else { 0 };
        let out_exprs = join_host::structs::relation(out_r.cast())?[3];
        for pass in 0..2 {
            bp.keys_pass = pass == 1;
            crate::plan::join::pg::ExprWalk::step(&mut bp, out_exprs)?;
            if having != 0 {
                crate::plan::join::pg::ExprWalk::step(&mut bp, having)?;
            }
            if !bp.ok || (pass == 0 && bp.keys == 0 && bp.aggs.is_empty()) {
                return Ok(());
            }
        }
        let (mut scan_tlist, mut agg_items) = (0u64, 0u64);
        for item in unsafe {
            list_iter_ptr::<sift_abi::HostIndexOptInfo>(crate::pg::u64_ptr::<sift_abi::PgList>(bp.keys).cast())
        } {
            let k = pg_copy_object(item.cast())?;
            let resno = (list_len(crate::pg::u64_ptr::<sift_abi::PgList>(scan_tlist))? + 1) as u64;
            scan_tlist = list_append(scan_tlist, join_host::make_target_entry(k, resno)?)?;
        }
        for it in &bp.aggs {
            let meta = list_make_ints(&[it.kind as i32, it.arg_typid as i32, it.restype as i32, i32::from(it.is_gen)])?;
            let resno = (list_len(crate::pg::u64_ptr::<sift_abi::PgList>(scan_tlist))? + 1) as u64;
            scan_tlist = list_append(scan_tlist, join_host::make_target_entry(pg_copy_object(it.aggref)?, resno)?)?;
            let item = list_make_ptrs(&[
                meta,
                pg_copy_object(it.arg)?,
                pg_copy_object(it.filter)?,
                pg_copy_object(it.aggref)?,
            ])?;
            agg_items = list_append(agg_items, u64_p(item))?;
        }
        let ip1 = join_host::structs::tail::path_costs(in_path)?;
        let in_rows = f64::from_bits(ip1[0]);
        let groups = f64::from_bits(join_host::estimate_groups(r.cast(), crate::pg::node_ptr(bp.keys), ip1[0])?);
        let (startup, total) = bagg_plan_costs(
            f64::from_bits(ip1[2]),
            gucs.cpu_operator_cost,
            gucs.cpu_tuple_cost,
            list_len(crate::pg::u64_ptr::<sift_abi::PgList>(bp.keys))? as i32,
            bp.aggs.len() as i32,
            in_ncols,
            in_rows,
            batch_path_rows(u64_p(in_path))?,
            groups,
        );
        let priv_l = list_make_ptrs(&[scan_tlist, bp.keys, agg_items, pg_copy_object(crate::pg::node_ptr(having))?])?;
        let cpaths = list_make_ptrs(&[u64_p(in_path)])?;
        let cp = join_host::complex::tail::custom_path_for_dimension(
            out_r.cast(),
            startup.to_bits(),
            total.to_bits(),
            groups.to_bits(),
            priv_l,
            cpaths,
            (ip1[3] >> 32) as i32 as i64 as u64,
        )?;
        join_host::add_path(out_r.cast(), cp)?;
        Ok(())
    });
}
pub fn bagg_plan_path(
    _root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    _rel: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    best_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    tlist_r: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    _clauses: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    custom_plans_r: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (best, tlist, custom_plans) = (
        best_r.as_ptr().cast::<sift_abi::PgNode>(),
        tlist_r.as_ptr().cast::<sift_abi::PgNode>(),
        custom_plans_r.as_ptr().cast::<sift_abi::PgNode>(),
    );
    let (_, cp) = join_host::ext::tail::custom_path(best_r)?;
    let priv_l = cp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<sift_abi::PgNode>());
    let ctlist = u64_p(join_host::structs::tail::plan(list_first(custom_plans.cast())?.cast())?.1);
    let mut rctx = RemapOuterCtx { hdr: ExprCbHeader::for_mutate::<RemapOuterCtx>(), tlist: ctlist };
    let mut keys_out = 0u64;
    let keys_in = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
    for k in unsafe { list_iter_ptr::<c_void>((keys_in).cast()) } {
        let m = crate::plan::join::pg::ExprMutate::step(&mut rctx, pg_copy_object(k.cast())?)?;
        let dres = if m != 0 && pg_node_tag(crate::pg::node_ptr(m))? == 1 {
            let v = pg_var_info(crate::pg::node_ptr(m))?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let coll = pg_expr_type_mod_coll(k.cast())?.2;
        let entry = list_make_ptrs(&[
            join_host::make_integer(i64::from(dres) as u64)?,
            join_host::make_integer(u64::from(coll))?,
            m,
        ])?;
        keys_out = list_append(keys_out, u64_p(entry))?;
    }
    let mut aggs_out = 0u64;
    let aggs_in = list_nth(priv_l.cast(), 2)?;
    for (i, item) in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgList>(aggs_in.cast()) }.enumerate() {
        let meta = list_first(item)?;
        let marg = crate::plan::join::pg::ExprMutate::step(&mut rctx, pg_copy_object(list_nth(item, 1)?.cast())?)?;
        let mfilt = crate::plan::join::pg::ExprMutate::step(&mut rctx, pg_copy_object(list_nth(item, 2)?.cast())?)?;
        let gref = if list_nth_int(meta.cast(), 3)? != 0 {
            join_host::complex::copy(
                list_nth(item, 3)?.cast(),
                (i + 1) as u64,
                list_nth_int(meta.cast(), 1)? as u32 as u64,
            )?
        } else {
            ptr::null_mut()
        };
        let dres = if marg != 0 && pg_node_tag(crate::pg::node_ptr(marg))? == 1 {
            let v = pg_var_info(crate::pg::node_ptr(marg))?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let entry =
            list_make_ptrs(&[u64_p(meta), join_host::make_integer(i64::from(dres) as u64)?, marg, mfilt, u64_p(gref)])?;
        aggs_out = list_append(aggs_out, u64_p(entry))?;
    }
    let best_rows = f64::from_bits(join_host::structs::tail::path_costs(best)?[0]);
    let rows_int = best_rows.min(f64::from(i32::MAX)) as i32;
    let cpriv = list_make_ptrs(&[keys_out, aggs_out, join_host::make_integer(i64::from(rows_int) as u64)?])?;
    join_host::complex::tail::custom_scan_plan(
        2,
        tlist,
        list_nth(priv_l.cast(), 3)?.cast(),
        u64::from(cp.flags()),
        custom_plans,
        list_first(priv_l.cast())?.cast(),
        cpriv,
        0,
    )
    .map(|v| v[0])
}
