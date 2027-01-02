use super::*;
use crate::ile::{host_spec, safety, unique_key};
use crate::pg::{NodeOpt, planner_ints, planner_node};
use crate::plan::fields::{Child, child, field, required, set_fields, typed, write_fields};
use crate::plan::host::client::{list_length, list_node};
use crate::plan::host::inlines::scalar_array;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{invoke, pg, snapshot};
use crate::plan::s1::{RelationKind, ScanRelation};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_type;
pub fn is_score_expr(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    let mut im = false;
    let ok =
        u64::from(unsafe { pg_try_call(|| sift_is_score_expr(a0.as_ptr().cast(), a1 as u32, (&raw mut im).cast())) }?);
    Ok(ok | (u64::from(im) << 1))
}
pub fn target_member(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let ap = pg::target_member(a1.as_ptr(), a0.as_ptr())?;
    Ok(u64::from(!ap.is_null()))
}
pub fn copy<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let mut list = unsafe { PgListRef::from_raw(a0.as_ptr().cast()) };
        crate::plan::host::inlines::sift_agg_tlist_add(&mut list, crate::plan::pb::pg_copy_ref(a1)?)?;
        unsafe { sift_pg_base::pg::planner::live(list.as_ptr()) }
    })
}
pub fn planner_settings(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output: Option<PgRef<'_, sift_pg_sys::pg::RelOptInfo>>,
    rte: Option<PgRef<'_, sift_pg_sys::pg::RangeTblEntry>>,
    a3: NodeOpt<'_>,
    exprs: NodeOpt<'_>,
    having: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let g0 = snapshot::planner_settings();
        let g6 = snapshot::path_settings();
        let a0 = root.as_ptr().cast::<PgNode>();
        let pmok = root.glob().is_some_and(|g| g.parallel_mode_ok());
        let hrs = root.parse().is_some_and(|q| q.has_row_security());
        let cpar = rel.consider_parallel();
        let spar = (g0.flags & (1 << 4)) != 0;
        let ps_ok = |node| pg::parallel_safe(a0, node).map(|safe| safe != 0);
        let oex = output.and_then(|r| r.reltarget()).map_or(ptr::null_mut(), |t| t.exprs().as_ptr().cast());
        let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
        let cd = u64::from(unsafe { sift_agg_par_count_distinct(sp.as_ptr().cast()) });
        let sp_ref = unsafe { &*sp.as_ptr().cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>() };
        let nk = sp_ref.keys.len();
        let ns = sp_ref.sets.len();
        let lk = sp_ref.lock_k;
        let ext = sp_ref.ext;
        let ex_fl = (g0.flags & (1 << 3)) != 0;
        let par_sp = (lk as i64) <= 0
            && ext.is_null()
            && crate::plan::expr::compile::spec_serial_why(unsafe { PgRef::from_raw(a0.cast()) }, sp_ref)?.is_none()
            && !(ex_fl && crate::plan::expr::compile::has_float_sum_avg(sp_ref)?)
            && unsafe { sift_agg_par_distinct_why(sp_ref) }.is_null();
        let ok = g0.max_workers > 0
            && spar
            && cpar
            && pmok
            && !hrs
            && rte.is_some_and(|entry| entry.security_quals().is_empty() && !entry.security_barrier())
            && par_sp
            && ps_ok(exprs.as_ptr())?
            && ps_ok(oex)?
            && ps_ok(having.map_or(ptr::null_mut(), |n| n.as_ptr().cast()))?;
        out[1..3].copy_from_slice(&[g0.min_rows as u64, cd | ((nk as u32 as u64) << 16) | ((ns as u32 as u64) << 32)]);
        f[0] = g0.setup_cost;
        f[1] = g0.tuple_cost;
        f[2] = g6.parallel_cost;
        let dbg_par = ((g6.flags >> 4) & 1) != 0;
        u64::from(ok)
            | (u64::from(g0.setup_cost == 0.0 || dbg_par || g0.min_rows == 0) << 1)
            | ((g0.max_workers as u32 as u64) << 32)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn hyb_plan_hyb_scratch_ptrs(a3: NodeOpt<'_>, a4: u64, f: &mut [f64; 4]) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
        let cd = u64::from(unsafe { sift_agg_par_count_distinct(sp.as_ptr().cast()) }) != 0;
        let nw = i64::from(sift_agg_par_fit_workers(a4 as i32, false, cd));
        out[1] = if nw > 0 { u64::from(crate::plan::host::inlines::sift_agg_par_two_stage_cap(nw as u32)) } else { 0 };
        f[0] = if nw > 0 { sift_agg_par_participants(nw as i32) } else { 1.0 };
        nw as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn add_parallel_path(
    a0: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: u64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
    let ps_buf = pg::alloc(size_of::<sift_pg_base::abi::agg_types::CSiftAggSpec>() as u64)?;
    let spec = unsafe {
        sift_pg_base::guard::copy_opt(
            sp.as_ptr().cast::<u8>(),
            ps_buf.cast::<u8>(),
            size_of::<sift_pg_base::abi::agg_types::CSiftAggSpec>(),
        );
        &mut *ps_buf.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>()
    };
    spec.par_strategy = ((a5 >> 16) & 0xffff) as i32;
    spec.par_workers = (a5 & 0xffff) as i32;
    spec.part_finish = false;
    spec.serial_because = ptr::null();
    let ls = a4.as_ptr();
    let l = |i| list_node(ls.cast(), i).cast();
    let ni = pg::make_integer((a5 >> 32) as i32 as i64)?;
    let l5 = pg::list2(l(3), ni)?;
    let pk = host_spec::pack_spec(spec)?.as_ptr().cast::<PgNode>();
    let mut priv_ = pg::list2(l(0), l(1))?;
    priv_ = pg::append(priv_, pk)?;
    priv_ = pg::append(priv_, l(2))?;
    priv_ = pg::append(priv_, l5)?;
    let meth = unsafe { sift_ap_s1_cb(1) };
    let mut gr = f[1];
    let cp = unsafe {
        use sift_pg_base::pg::borrow::{PgListRef, PgRef};
        crate::plan::rewrites::path_build::make_path_impl(
            PgRef::from_raw(a2.as_ptr().cast()),
            PgRef::from_raw(meth.cast()),
            f[0],
            f[0],
            gr / f[2],
            PgListRef::from_raw(ptr::null()),
            PgListRef::from_raw(priv_.cast()),
            PgListRef::from_raw(ptr::null()),
        )
    }?;
    crate::plan::host::rewrite::set::parallelism(cp.path(), true, true, (a5 & 0xFFFF) as i32);
    let tgt = child!(a2, RelOptInfo, reltarget).as_ptr();
    let g = unsafe {
        pg_try_call(|| {
            create_gather_path(
                a0.as_ptr().cast(),
                a2.as_ptr().cast(),
                cp.into_raw().cast(),
                tgt.cast(),
                ptr::null_mut(),
                (&raw mut gr).cast(),
            )
        })
    }?
    .cast::<PgNode>();
    set_fields!(g, Path, startup_cost = f[0], total_cost = f[0]);
    // SAFETY: the gather path is fresh and owns the custom subpath.
    let gather = unsafe { pg::PathCandidate::new(g)? };
    let mut lists = RelationPaths::new(gather.owner());
    gather.publish(&mut lists)
}
pub fn query_has_extern_param(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        out[1] = u64::from(safety::query_has_extern_param_impl(planner_node(&a0.as_ptr()))?);
        let g6 = snapshot::path_settings();
        let ct = field!(a0, Query, command_type.0) as u64;
        let hsl = u64::from(field!(a0, Query, has_sub_links));
        let rm = child!(a0, Query, row_marks).as_ptr() as u64;
        u64::from(((g6.flags >> 5) & 1) != 0 && ct == 1 && hsl != 0 && rm == 0)
    };
    Ok((out[0], out[1]))
}
pub fn hyb_plan_list_ptr(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    match node_tags(a0.as_ptr(), false).1 {
        27 => Ok((2, field!(a0, SubPlan, sub_link_type.0) as u64)),
        28 => Ok((
            1,
            crate::plan::host::client::list_ptr(child!(a0, AlternativeSubPlan, subplans).as_ptr().cast(), 0) as usize
                as u64,
        )),
        _ => Ok((0, 0)),
    }
}
pub fn path_settings() -> Result<(u64, u64, u64), SiftError> {
    let g6 = snapshot::path_settings();
    let g7 = snapshot::store_settings();
    Ok((g7.match_op | (g7.match_func << 32), g7.match_index | (((g6.flags >> 5) & 1) << 32), g7.semi_planning))
}
pub fn booleantest_location_fields(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    Ok((field!(a0, BooleanTest, booltesttype.0) as u64, field!(a0, BooleanTest, location) as i64 as u64))
}
pub fn hyb_plan_copy<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: u64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let s = pg::ast_copy(a0.as_ptr())?;
        let op = crate::pg::tagged(a1).and_then(|n| n.operator()).map(|(_, op)| op);
        let opno = op.map_or(0, |v| v.opno() as u64);
        let coll = op.map_or(0, |v| v.inputcollid() as u64);
        let oa = pg::operator_info(opno)?;
        let arr = pg::make_or_copy(19, core::ptr::null_mut())?;
        set_fields!(
            arr,
            SubLink,
            subLinkType = pg_type::SubLinkType(6 as _),
            subselect = s.cast(),
            location = (-1i64) as _
        );
        let cv = pg::ast_copy(a3.as_ptr())?;
        set_fields!(cv, Var, varlevelsup = 0);
        let sa = scalar_array(planner_node(&cv.cast()), planner_node(&arr.cast()), opno, oa.function, coll)?
            .as_ptr()
            .cast::<PgNode>();
        set_fields!(sa, ScalarArrayOpExpr, location = (-1i64) as _);
        let tl1 = pg::list1(a2.as_ptr())?;
        let mq = pg::ast_ands_explicit(a4.as_ptr())?;
        let s_query = required::<pg_type::Query>(unsafe { PgRef::from_raw(s) })?;
        write_fields!(s_query, targetList = tl1.cast(), limitCount = u2p(a5).cast());
        set_fields!(Child::node_opt(s_query.jointree()).as_ptr(), FromExpr, quals = mq.cast());
        unsafe { sift_pg_base::pg::planner::live(sa) }
    })
}
pub fn ands_explicit(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    let mq = pg::ast_ands_explicit(a1.as_ptr())?;
    set_fields!(child!(a0, Query, jointree).as_ptr(), FromExpr, quals = mq.cast());
    Ok(())
}
pub fn s1_cb(a0: u64, f: &mut [f64; 4]) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        if a0 == 0 {
            f[0] = 0.0;
            return {
                out[0] = 0;
                Ok((out[0], out[1], out[2]))
            };
        }
        let node = super::super::ast::node_u64(a0);
        let plan = required::<pg_type::Plan>(node)?;
        out[1] = plan.lefttree().as_ptr() as u64;
        out[2] = plan.righttree().as_ptr() as u64;
        f[0] = plan.total_cost();
        let Some(scan) = typed::<pg_type::CustomScan>(node) else { return Ok((0, out[1], out[2])) };
        let m = scan.methods().cast_mut().cast::<sift_abi::PgNode>();
        let (m1, m2) = unsafe { (sift_ap_s1_cb(2), sift_ap_s1_cb(3)) };
        u64::from(m == m1 || m == m2)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn make_or_copy<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    scan_rel: Option<u64>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let ls = a2.as_ptr();
        let ints = list_node(ls.cast(), 0);
        let cs = pg::make_or_copy(22, core::ptr::null_mut())?;
        let fl = field!(a1, CustomPath, flags) as u64;
        let (method, aware, safe) = if scan_rel.is_some() {
            (2, 0, 0)
        } else {
            (3, u64::from(field!(a1, Path, parallel_aware)), u64::from(field!(a1, Path, parallel_safe)))
        };
        let meth = unsafe { sift_ap_s1_cb(method) };
        set_fields!(cs, Plan, targetlist = list_ptr(ls.cast(), 1).cast(), qual = list_ptr(ls.cast(), 2).cast());
        set_fields!(
            cs,
            CustomScan,
            custom_scan_tlist = list_ptr(ls.cast(), 3).cast(),
            custom_exprs = list_ptr(ls.cast(), 4).cast(),
            custom_private = list_ptr(ls.cast(), 5).cast(),
            flags = (fl) as _
        );
        set_fields!(cs, Plan, parallel_aware = aware != 0, parallel_safe = safe != 0);
        set_fields!(cs, Scan, scanrelid = (scan_rel.unwrap_or_default()) as _);
        set_fields!(cs, CustomScan, methods = meth.cast());
        let glob = child!(a0, PlannerInfo, glob);
        let glob_planner_global = required::<pg_type::PlannerGlobal>(glob)?;
        let roids = Child::node_opt(glob_planner_global.relation_oids()).as_ptr();
        let r1 = pg::append_oid(roids, crate::plan::host::client::list_int(planner_ints(&(ints as *mut PgNode)), 0))?;
        let r2 = pg::append_oid(r1, crate::plan::host::client::list_int(planner_ints(&(ints as *mut PgNode)), 1))?;
        write_fields!(glob_planner_global, relationOids = r2.cast());
        unsafe { sift_pg_base::pg::planner::live(cs) }
    })
}
pub fn add_aggregate_path(
    rel: NodeOpt<'_>,
    scratch: NodeOpt<'_>,
    parts: NodeOpt<'_>,
    serial: bool,
    total_cost: f64,
    groups: f64,
) -> Result<i64, SiftError> {
    let [_, spec, _, targets, _] = hyb_scratch_ptrs(scratch)?;
    let ngroup = list_length(unsafe { *targets.as_ptr().cast::<*mut PgNode>() }.cast()) as i64;
    if serial {
        let part = |index| list_node(parts.as_ptr().cast(), index).cast();
        let shape = pg::list2(part(3), pg::make_integer(ngroup)?)?;
        let packed = host_spec::pack_spec(unsafe { &*spec.as_ptr().cast() })?.as_ptr().cast();
        let mut private = pg::list2(part(0), part(1))?;
        for item in [packed, part(2), shape] {
            private = pg::append(private, item)?;
        }
        invoke::caught!(
            sift_agg_add_path,
            rel.as_ptr().cast(),
            sift_ap_s1_cb(1).cast(),
            total_cost,
            total_cost,
            groups,
            core::ptr::null_mut(),
            private.cast(),
            core::ptr::null_mut(),
        )?;
    }
    Ok(ngroup)
}
pub fn hyb_acl_push_max(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_hyb_acl_push_max(a0 as i64, a1 as i64) as u64)
}
pub fn relation_open(oid: u64) -> Result<ScanRelation, SiftError> {
    ScanRelation::open(oid, RelationKind::Any)
}
pub fn att_not_null(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(unique_key::att_not_null_impl(a0 as u32, a1 as i32).map(u64::from)?)
}
pub(crate) use pg::append_unique;
pub fn relation_close(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::relation_close(a0.as_ptr(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn custompath_custom_private<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(child!(a0, CustomPath, custom_private))
}
pub(crate) use pg::list_member;
