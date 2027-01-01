use super::*;
use crate::pg::{NodeOpt, opt_abi, planner_node, required_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::fields::{Child, child, field, set_fields};
use crate::plan::host::client::{fd_batch, fd_ptr, read};
use crate::plan::host::{inspect, invoke, pg, snapshot};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub fn index(a: Option<PgRef<'_, sys::IndexOptInfo>>) -> Result<[u64; 4], SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let oid = a.indexoid() as u64;
    let am = a.relam() as u64;
    let nkc = a.nkeycolumns() as u64;
    let nc = a.ncolumns() as u64;
    let hy = u64::from(a.hypothetical());
    let pd = a.indpred().as_ptr() as u64;
    let ts = a.reltablespace() as u64;
    Ok([oid, am, (nkc & 0xFFFF) | ((nc & 0xFFFF) << 16) | (u64::from(hy != 0) << 32) | (u64::from(pd != 0) << 33), ts])
}
pub fn index_size(a: Option<PgRef<'_, sys::IndexOptInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let pg = a.pages() as u64;
    let tp = a.tuples().to_bits();
    let nc = a.ncolumns() as u64;
    let ik = a.indexkeys().cast();
    Ok([pg, tp, if b < nc { ap_host::arr_rw(ik, 4, b, false, 1) } else { 0 }, 0])
}
pub fn special_join(a: Option<PgRef<'_, sys::SpecialJoinInfo>>) -> Result<[u64; 4], SiftError> {
    let jt = a.map(|v| v.jointype().0).unwrap_or_default() as u64;
    let oj = a.map(|v| v.ojrelid()).unwrap_or_default() as u64;
    let ml = a.and_then(|v| Child::node_opt(v.min_lefthand())).as_ptr() as u64;
    let mr = a.and_then(|v| Child::node_opt(v.min_righthand())).as_ptr() as u64;
    let ap = pg::join_type(jt)?;
    Ok([ap, oj, ml, mr])
}
pub fn join_sides(a: Option<PgRef<'_, sys::SpecialJoinInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let sl = a.syn_lefthand().as_ptr() as u64;
    let sr = a.syn_righthand().as_ptr() as u64;
    let cal = a.commute_above_l().as_ptr() as u64;
    let car = a.commute_above_r().as_ptr() as u64;
    let cbr = a.commute_below_r().as_ptr() as u64;
    Ok([sl, sr, cal, if b == 1 { cbr } else { car }])
}
pub fn path_costs(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let rw = a.map_or(0, |v| v.rows().to_bits() as u64);
    let sc = a.map_or(0, |v| v.startup_cost().to_bits() as u64);
    let tc = a.map_or(0, |v| v.total_cost().to_bits() as u64);
    let pw = a.map(|v| v.parallel_workers()).unwrap_or_default() as u64;
    let ap = pg::disabled_nodes(p)?;
    Ok([rw, sc, tc, (pw & 0xFFFF_FFFF) | ((ap & 0xFFFF_FFFF) << 32)])
}
pub fn path_keys(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let target = a.pathtarget();
    Ok([
        target.as_ptr() as u64,
        target.map_or(0, |t| t.exprs().as_ptr() as u64),
        target.map_or(0, |t| t.width() as u64),
        a.pathkeys().as_ptr() as u64,
    ])
}
pub fn join_path(a: Option<PgRef<'_, sys::JoinPath>>) -> Result<[u64; 4], SiftError> {
    let jt = a.map(|v| v.jointype().0).unwrap_or_default() as u64;
    let iu = u64::from(a.map(|v| v.inner_unique()).unwrap_or_default());
    let jri = a.and_then(|v| Child::node_opt(v.joinrestrictinfo())).as_ptr() as u64;
    let ojp = a.and_then(|v| Child::node_opt(v.outerjoinpath())).as_ptr() as u64;
    let ijp = a.and_then(|v| Child::node_opt(v.innerjoinpath())).as_ptr() as u64;
    let ap = pg::join_type(jt)?;
    Ok([(ap & 0xFFFF_FFFF) | (u64::from(iu != 0) << 32), jri, ojp, ijp])
}
pub fn hash_path(a: Option<PgRef<'_, sys::HashPath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let hc = a.and_then(|v| Child::node_opt(v.path_hashclauses())).as_ptr() as u64;
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_hash_outer_first(planner_node(&p.cast())));
    Ok([hc, ap, 0, 0])
}
pub fn merge_path(a: Option<PgRef<'_, sys::MergePath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let mc = a.and_then(|v| Child::node_opt(v.path_mergeclauses())).as_ptr() as u64;
    let isk = a.and_then(|v| Child::node_opt(v.innersortkeys())).as_ptr() as u64;
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(planner_node(&p.cast()))?);
    Ok([mc, ap, u64::from(isk != 0), 0])
}
pub fn path_params(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let p_param_path_info = required_node::<sys::ParamPathInfo>(&p)?;
    let ro = Child::node_opt(p_param_path_info.ppi_req_outer()).as_ptr() as u64;
    let cl = Child::node_opt(p_param_path_info.ppi_clauses()).as_ptr() as u64;
    Ok([ro, cl, 0, 0])
}
pub fn costs() -> Result<[u64; 4], SiftError> {
    let settings = snapshot::planner_settings();
    Ok([
        settings.seq_cost.to_bits(),
        settings.tuple_cost.to_bits(),
        settings.operator_cost.to_bits(),
        settings.index_cost.to_bits(),
    ])
}
pub fn settings() -> Result<[u64; 4], SiftError> {
    let settings = snapshot::planner_settings();
    let (fl, wm, mpw) = (settings.flags, settings.work_mem as u64, settings.max_workers as u64);
    let blksz = settings.block_size & 0xFFFF_FFFF;
    let g6 = snapshot::path_settings();
    let flags = (g6.flags & 1)
        | (((fl >> 11) & 1) << 1)
        | (((g6.flags >> 1) & 1) << 2)
        | (((fl >> 8) & 1) << 3)
        | ((fl & 1) << 4)
        | (((fl >> 6) & 1) << 5)
        | ((mpw & 0xFFFF_FFFF) << 16);
    Ok([g6.disable_cost.to_bits(), wm, flags, blksz | (g6.flags & 0xFFFF_FFFF_0000_0000)])
}
pub fn disabled(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let ap = pg::compare_disabled(a, b)?;
    Ok([ap.more, ap.less, 0, 0])
}
pub fn join_extra(a: Option<PgRef<'_, sys::JoinPathExtraData>>) -> Result<[u64; 4], SiftError> {
    let extra = invoke::need(invoke::live!(a.as_ptr()), "missing join data")?;
    let (rl, iu) = (extra.restrictlist as u64, u64::from(extra.inner_unique));
    let ap = pg::allow_materialize(opt_abi(a))?;
    Ok([rl, iu, ap, 0])
}
pub fn plan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(u64, NodeOpt<'_>, NodeOpt<'_>, NodeOpt<'_>), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (raw, _, pt, _, _) = node_tags(p, false);
    let pa = u64::from(a.map(|v| v.parallel_aware()).unwrap_or_default());
    let tl = a.and_then(|v| Child::node_opt(v.targetlist()));
    let ql = a.and_then(|v| Child::node_opt(v.qual()));
    let lt = a.and_then(|v| Child::node_opt(v.lefttree()));
    Ok((jpg_plan_tag_code(pt) | (u64::from(pa != 0) << 16) | (u64::from(raw) << 32), tl, ql, lt))
}
pub fn plan_children(a: Option<PgRef<'_, sys::Plan>>) -> Result<[NodeOpt<'_>; 4], SiftError> {
    Ok([
        a.and_then(|v| Child::node_opt(v.righttree())),
        a.and_then(|v| Child::node_opt(v.init_plan())),
        a.and_then(|v| Child::node_opt(v.ext_param())),
        a.and_then(|v| Child::node_opt(v.all_param())),
    ])
}
pub fn scan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(NodeOpt<'_>, u64, NodeOpt<'_>, NodeOpt<'_>), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let aprm = a.and_then(|v| Child::node_opt(v.all_param()));
    let rid = field!(&p, Scan, scanrelid) as u64;
    let ch = match pt {
        20 => child!(opt_abi(a), CustomScan, custom_plans),
        21 => child!(opt_abi(a), Append, appendplans),
        22 => child!(opt_abi(a), MergeAppend, mergeplans),
        _ => None,
    };
    let cp = if pt == 20 { child!(opt_abi(a), CustomScan, custom_private) } else { None };
    Ok((aprm, rid, ch, cp))
}
pub fn custom_scan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(u64, u64, u64, NodeOpt<'_>), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let is_cs = pt == 20;
    let cs = a.and_then(|v| v.cast::<sys::CustomScan>());
    let fl = cs.map_or(0, |v| v.flags() as u64);
    let g5 = snapshot::plan_methods();
    let is_agg_m = cs.is_some_and(|v| v.methods().cast::<PgNode>() == g5.scan.cast());
    let is_fam = if is_cs { (inspect::scan_flags(required_node(&p.cast())?) >> 4) & 1 } else { 0 };
    let o3 = match pt {
        7 => child!(opt_abi(a), SubqueryScan, subplan),
        32 => child!(opt_abi(a), ValuesScan, values_lists),
        4 => child!(opt_abi(a), Hash, hashkeys),
        _ => None,
    };
    Ok((fl, u64::from(is_agg_m), is_fam, o3))
}
pub fn plan_state(
    a: Option<PgRef<'_, sys::PlanState>>,
) -> Result<(u64, NodeOpt<'_>, NodeOpt<'_>, NodeOpt<'_>), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (raw, _, pt, _, _) = node_tags(p, false);
    let pl = a.and_then(|v| Child::node_opt(v.plan()));
    let st = a.and_then(|v| Child::node_opt(v.state()));
    let ec = a.and_then(|v| Child::node_opt(v.ps_expr_context()));
    Ok((
        u64::from(raw)
            | (u64::from(pt == 34) << 16)
            | (u64::from(pt == 43) << 17)
            | (u64::from(pt == 44) << 18)
            | (u64::from(pt == 45) << 19),
        pl,
        st,
        ec,
    ))
}
pub fn state_exprs(a: Option<PgRef<'_, sys::PlanState>>, b: u64) -> Result<[NodeOpt<'_>; 4], SiftError> {
    let Some(state) = a else { return Ok([None; 4]) };
    unsafe {
        let last = if b == 1 { state.chg_param().node_opt() } else { crate::pg::borrow_node(state.instrument()) };
        Ok([state.sub_plan().node_opt(), state.qual().node_opt(), crate::pg::borrow_node(state.ps_proj_info()), last])
    }
}
pub fn state_children(a: Option<PgRef<'_, sys::PlanState>>) -> Result<[NodeOpt<'_>; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let lt = a.and_then(|v| Child::node_opt(v.lefttree()));
    let rt = a.and_then(|v| Child::node_opt(v.righttree()));
    let sq = if pt == 34 { child!(opt_abi(a), SubqueryScanState, subplan) } else { None };
    let cs = if pt == 46 { unsafe { PgRef::from_raw(fd_ptr(p, FD_CTESCANSTATE_CTEPLANSTATE)) } } else { None };
    Ok([lt, rt, sq, cs])
}
pub fn append_state(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr();
    Ok(fd_batch(p, APPEND_STATE_FIELDS))
}
pub fn executor(
    a: Option<PgRef<'_, sys::EState>>,
    b: u64,
) -> Result<(NodeOpt<'_>, NodeOpt<'_>, NodeOpt<'_>, u64), SiftError> {
    let Some(es) = a else { return Ok(Default::default()) };
    let rte =
        b.checked_sub(1).and_then(|i| es.es_range_table().get(i as usize)).and_then(|r| r.cast::<sys::RangeTblEntry>());
    unsafe {
        Ok((
            crate::pg::borrow_node(es.es_query_cxt()),
            crate::pg::borrow_node(es.es_snapshot()),
            crate::pg::borrow_node(es.es_param_list_info()),
            read::rte_relid(rte),
        ))
    }
}
pub fn relation_info(a: Option<PgRef<'_, sys::RelationData>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let a = invoke::need(a, "missing relation")?;
    let relation_info = inspect::relation_info(a);
    let (relid, td) = (relation_info.oid, inspect::relation_desc(a).as_ptr().cast::<PgNode>());
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], i = [1], p = [p])?;
    Ok([relid, (td) as usize as u64, ra.type_id, 0])
}
pub fn aggregate_state(a: NodeOpt<'_>) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr();
    let tail = unsafe { sift_pg_agg_exec::abi::state::agg_state_tail(p.cast()) };
    let (sp, fb) = (tail.spec.cast(), tail.pg_fallback.cast());
    let css = unsafe { &*p.cast::<sys::CustomScanState>() };
    let (cps, sl) = (css.custom_ps.cast(), css.ss.ss_ScanTupleSlot.cast::<PgNode>());
    let td = if !sl.is_null() {
        let ap = pg::slot_info(sl, 0)?;
        ap.desc
    } else {
        ptr::null_mut()
    };
    Ok([sp, fb, cps, td])
}
pub fn aggregate_plan(a: Option<PgRef<'_, CAggPlan>>) -> Result<[u64; 4], SiftError> {
    let Some(plan) = invoke::live!(a.as_ptr()) else { return Ok([0; 4]) };
    Ok([plan.root as u64, plan.rel as u64, plan.out as u64, plan.xseed as u64])
}
#[derive(Clone, Copy, Debug)]
pub struct ElementPlan {
    pub spec: *mut PgNode,
    pub relation: *mut PgNode,
    pub map: *mut PgNode,
    pub stream: i32,
}
pub fn aggregate_flags(a: Option<PgRef<'_, CAggPlan>>) -> Result<[u64; 4], SiftError> {
    let Some(plan) = invoke::live!(a.as_ptr()) else { return Ok([0; 4]) };
    let features = inspect::features(crate::plan::host::invoke::live!(
        plan.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
    ));
    let mors = (features.order & 2) != 0; // SIFT_ROWS_MORSELS == 2
    let urr = ((features.json >> 3) & 1) != 0;
    let f8b = features.zone != 0 && ((features.json >> 13) & 1) != 0;
    Ok([
        u64::from(plan.is_table)
            | (u64::from(plan.derive_raises) << 1)
            | (u64::from(plan.kexpr_raises) << 2)
            | (u64::from(mors) << 3)
            | (u64::from(urr) << 4)
            | (u64::from(f8b) << 5),
        plan.dim_rels as u64,
        plan.pair_src.as_ptr() as u64,
        plan.dead_dim_idx as u64,
    ])
}
pub fn update_state(
    a: Option<PgRef<'_, sys::CustomScanState>>,
    b: NodeOpt<'_>,
    c: u64,
) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    if c == 1 {
        set_fields!(p, CustomScanState, custom_ps = b.as_ptr().cast());
    } else if c == 2 {
        pg::scope_shell(p, b.as_ptr(), 1)?;
    }
    let sl = child!(&p, ScanState, ss_scan_tuple_slot).as_ptr();
    let cps = child!(&p, CustomScanState, custom_ps).as_ptr();
    let ap = pg::scope_shell(p, ptr::null_mut(), 0)?;
    Ok([sl, cps, ap, ptr::null_mut()])
}
fn scan_info(id: u32, dir: i32, lists: [u64; 3]) -> (u64, u64, u64, u64) {
    let [first, second, third] = lists;
    (u64::from(id) | ((dir as u64) << 32), first, second, third)
}
pub fn index_scan_info(a: Option<PgRef<'_, sys::IndexScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok(a.map_or(Default::default(), |a| {
        scan_info(
            a.indexid(),
            a.indexorderdir().0 as i32,
            [a.indexorderbyops().as_ptr() as u64, a.indexqual().as_ptr() as u64, a.indexqualorig().as_ptr() as u64],
        )
    }))
}
pub fn index_only_scan_info(a: Option<PgRef<'_, sys::IndexOnlyScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok(a.map_or(Default::default(), |a| {
        scan_info(
            a.indexid(),
            a.indexorderdir().0 as i32,
            [a.indexqual().as_ptr() as u64, a.recheckqual().as_ptr() as u64, a.indextlist().as_ptr() as u64],
        )
    }))
}
pub fn join_plan_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let (_, _, pt, _, _) = node_tags(p, false);
    let p_join = required_node::<sys::Join>(&p)?;
    let jt = p_join.jointype().0 as u64;
    let iu = u64::from(p_join.inner_unique());
    let jq = Child::node_opt(p_join.joinqual()).as_ptr() as u64;
    let o2 = if pt == 3 {
        child!(&p, NestLoop, nest_params).as_ptr() as u64
    } else {
        child!(&p, HashJoin, hashoperators).as_ptr() as u64
    };
    let o3 = if pt == 1 { child!(&p, HashJoin, hashcollations).as_ptr() as u64 } else { 0 };
    let jt = pg::join_type(jt)?;
    Ok((jt | (u64::from(iu != 0) << 32), jq, o2, o3))
}
pub fn cte_scan_info(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr();
    let p_cte_scan = required_node::<sys::CteScan>(&p)?;
    let pid = p_cte_scan.cte_plan_id() as u64;
    let prm = p_cte_scan.cte_param() as u64;
    Ok((pid, prm))
}
pub fn limit_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let limit = crate::plan::fields::required::<sys::Limit>(a)?;
    Ok((
        limit.limit_count().as_ptr() as u64,
        limit.limit_offset().as_ptr() as u64,
        u64::from(limit.limit_option().0 as u64 == LIMIT_OPTION_COUNT),
    ))
}
pub fn nestloop_param(a: Option<PgRef<'_, sys::NestLoopParam>>) -> Result<(u64, u64), SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let pn = a.paramno() as u64;
    let pv = a.paramval().as_ptr() as u64;
    Ok((pn, pv))
}
pub fn index_order_by(a: Option<PgRef<'_, sys::IndexScan>>) -> Result<(u64, u64), SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let io = a.indexorderby().as_ptr() as u64;
    let ioo = a.indexorderbyorig().as_ptr() as u64;
    Ok((io, ioo))
}
pub fn indexonlyscan_indexorderby(a: Option<PgRef<'_, sys::IndexOnlyScan>>) -> Result<u64, SiftError> {
    Ok(a.and_then(|v| Child::node_opt(v.indexorderby())).as_ptr() as u64)
}
pub fn hash_join_keys(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr();
    let p_hash_join = required_node::<sys::HashJoin>(&p)?;
    let hc = Child::node_opt(p_hash_join.hashclauses()).as_ptr() as u64;
    let hk = Child::node_opt(p_hash_join.hashkeys()).as_ptr() as u64;
    Ok((hc, hk))
}
pub fn materialpath_subpath(a: Option<PgRef<'_, sys::MaterialPath>>) -> Result<NodeOpt<'_>, SiftError> {
    Ok(a.and_then(|v| Child::node_opt(v.subpath())))
}
pub fn limitpath_limitoffset_fields(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let path = crate::plan::fields::required::<sys::LimitPath>(a)?;
    Ok((path.limit_offset().as_ptr() as u64, path.limit_count().as_ptr() as u64, path.subpath().as_ptr() as u64))
}
const APPEND_STATE_FIELDS: [u16; 4] =
    [FD_APPENDSTATE_AS_NPLANS, FD_APPENDSTATE_AS_SYNCDONE, FD_APPENDSTATE_AS_PSTATE, FD_APPENDSTATE_APPENDPLANS];
pub fn element_plan(plan: &CAggPlan) -> ElementPlan {
    ElementPlan {
        spec: ptr::from_ref(&plan.spec).cast_mut().cast(),
        relation: plan.elem_rel.cast(),
        map: plan.elem_map.cast_mut().cast(),
        stream: plan.elem_stream,
    }
}
pub fn attribute(a: Option<PgRef<'_, sys::TupleDescData>>, b: u64) -> Result<[u64; 4], SiftError> {
    let attr = inspect::tuple_attr(invoke::need(a, "missing tuple descriptor")?, b as i64);
    Ok([attr.ty, attr.typmod, attr.collation, attr.flags])
}
