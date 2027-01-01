use super::*;
use crate::pg::NodeOpt;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::fields::{Child, child, field, set_fields};
use crate::plan::host::client::{fd_addr, fd_get, fd_ptr, read};
use crate::plan::host::{inspect, pg, snapshot};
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
    let ptg = a.pathtarget().as_ptr() as u64;
    let pk = a.pathkeys().as_ptr() as u64;
    let [ex, w] = if ptg != 0 { fd_batch(u2p(ptg), [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH]) } else { [0; 2] };
    Ok([ptg, ex, w, pk])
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
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_hash_outer_first(p));
    Ok([hc, ap, 0, 0])
}
pub fn merge_path(a: Option<PgRef<'_, sys::MergePath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let mc = a.and_then(|v| Child::node_opt(v.path_mergeclauses())).as_ptr() as u64;
    let isk = a.and_then(|v| Child::node_opt(v.innersortkeys())).as_ptr() as u64;
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?);
    Ok([mc, ap, u64::from(isk != 0), 0])
}
pub fn path_params(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let p_param_path_info = crate::pg::required_node::<sys::ParamPathInfo>(&p)?;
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
    let p = a.as_ptr().cast::<PgNode>();
    let rl = fd_get(p, FD_JOINPATHEXTRADATA_RESTRICTLIST);
    let iu = fd_get(p, FD_JOINPATHEXTRADATA_INNER_UNIQUE);
    let ap = pg::allow_materialize(unsafe { PgRef::from_raw(p) })?;
    Ok([rl, iu, ap, 0])
}
pub fn plan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(u64, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (raw, _, pt, _, _) = node_tags(p, false);
    let pa = u64::from(a.map(|v| v.parallel_aware()).unwrap_or_default());
    let tl = a.and_then(|v| Child::node_opt(v.targetlist())).as_ptr();
    let ql = a.and_then(|v| Child::node_opt(v.qual())).as_ptr();
    let lt = a.and_then(|v| Child::node_opt(v.lefttree())).as_ptr();
    Ok((jpg_plan_tag_code(pt) | (u64::from(pa != 0) << 16) | (u64::from(raw) << 32), tl, ql, lt))
}
pub fn plan_children(a: Option<PgRef<'_, sys::Plan>>) -> Result<[*mut PgNode; 4], SiftError> {
    Ok([
        a.and_then(|v| Child::node_opt(v.righttree())).as_ptr(),
        a.and_then(|v| Child::node_opt(v.init_plan())).as_ptr(),
        a.and_then(|v| Child::node_opt(v.ext_param())).as_ptr(),
        a.and_then(|v| Child::node_opt(v.all_param())).as_ptr(),
    ])
}
pub fn scan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(*mut PgNode, u64, *mut PgNode, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let aprm = a.and_then(|v| Child::node_opt(v.all_param())).as_ptr();
    let rid = field!(&p, Scan, scanrelid) as u64;
    let ch = match pt {
        20 => child!(&p, CustomScan, custom_plans).as_ptr(),
        21 => child!(&p, Append, appendplans).as_ptr(),
        22 => child!(&p, MergeAppend, mergeplans).as_ptr(),
        _ => ptr::null_mut(),
    };
    let cp = if pt == 20 { child!(&p, CustomScan, custom_private).as_ptr() } else { ptr::null_mut() };
    Ok((aprm, rid, ch, cp))
}
pub fn custom_scan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(u64, u64, u64, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let is_cs = pt == 20;
    let [fl, meth] = if is_cs { fd_batch(p, [FD_CUSTOMSCAN_FLAGS, FD_CUSTOMSCAN_METHODS]) } else { [0; 2] };
    let g5 = snapshot::plan_methods();
    let is_agg_m = is_cs && crate::pg::node_ptr(meth) == g5.scan.cast();
    let is_fam = if is_cs { (inspect::scan_flags(p) >> 4) & 1 } else { 0 };
    let o3 = match pt {
        7 => child!(&p, SubqueryScan, subplan).as_ptr(),
        32 => child!(&p, ValuesScan, values_lists).as_ptr(),
        4 => child!(&p, Hash, hashkeys).as_ptr(),
        _ => ptr::null_mut(),
    };
    Ok((fl, u64::from(is_agg_m), is_fam, o3))
}
pub fn plan_state(
    a: Option<PgRef<'_, sys::PlanState>>,
) -> Result<(u64, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (raw, _, pt, _, _) = node_tags(p, false);
    let pl = a.and_then(|v| Child::node_opt(v.plan())).as_ptr();
    let st = a.and_then(|v| Child::node_opt(v.state())).as_ptr();
    let ec = a.and_then(|v| Child::node_opt(v.ps_expr_context())).as_ptr();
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
pub fn state_exprs(a: Option<PgRef<'_, sys::PlanState>>, b: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let Some(state) = a else { return Ok([ptr::null_mut(); 4]) };
    let last = if b == 1 { state.chg_param().as_ptr().cast() } else { state.instrument().cast() };
    Ok([state.sub_plan().as_ptr().cast(), state.qual().as_ptr().cast(), state.ps_proj_info().cast(), last])
}
pub fn state_children(a: Option<PgRef<'_, sys::PlanState>>) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let lt = a.and_then(|v| Child::node_opt(v.lefttree())).as_ptr();
    let rt = a.and_then(|v| Child::node_opt(v.righttree())).as_ptr();
    let sq = if pt == 34 { child!(&p, SubqueryScanState, subplan).as_ptr() } else { ptr::null_mut() };
    let cs = if pt == 46 { fd_ptr(p, FD_CTESCANSTATE_CTEPLANSTATE) } else { ptr::null_mut() };
    Ok([lt, rt, sq, cs])
}
pub fn append_state(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr();
    Ok(fd_batch(p, APPEND_STATE_FIELDS))
}
pub fn executor(
    a: Option<PgRef<'_, sys::EState>>,
    b: u64,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, u64), SiftError> {
    let Some(es) = a else { return Ok(Default::default()) };
    let rte =
        b.checked_sub(1).and_then(|i| es.es_range_table().get(i as usize)).and_then(|r| r.cast::<sys::RangeTblEntry>());
    Ok((es.es_query_cxt().cast(), es.es_snapshot().cast(), es.es_param_list_info().cast(), read::rte_relid(rte)))
}
pub fn relation_info(a: Option<PgRef<'_, sys::RelationData>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let relation_info = inspect::relation_info(p);
    let (relid, td) = (relation_info.oid, inspect::relation_desc(p));
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], i = [1], p = [p])?;
    Ok([relid, (td) as usize as u64, ra.type_id, 0])
}
pub fn aggregate_state(a: NodeOpt<'_>) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr();
    let sp = fd_ptr(p, FD_SIFTAGGSTATE_SPEC);
    let fb = fd_ptr(p, FD_SIFTAGGSTATE_PG_FALLBACK);
    let cps = fd_ptr(p, FD_SIFTAGGSTATE_CSS_CUSTOM_PS);
    let sl = fd_ptr(p, FD_SIFTAGGSTATE_CSS_SS_SS_SCANTUPLESLOT);
    let td = if !sl.is_null() {
        let ap = pg::slot_info(sl, 0)?;
        ap.desc
    } else {
        ptr::null_mut()
    };
    Ok([sp, fb, cps, td])
}
pub fn aggregate_plan(a: Option<PgRef<'_, crate::plan::abi::rewrite::CAggPlan>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    Ok(fd_batch(p, AGG_PLAN_FIELDS))
}
#[derive(Clone, Copy, Debug)]
pub struct ElementPlan {
    pub spec: *mut PgNode,
    pub relation: *mut PgNode,
    pub map: *mut PgNode,
    pub stream: i32,
}
pub fn aggregate_ops(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr();
    Ok(fd_batch(p, [FD_AGGPLAN_TEST_DIMS, FD_AGGPLAN_OPS, FD_AGGPLAN_RELID, FD_AGGPLAN_INDEX]))
}
pub fn aggregate_flags(a: Option<PgRef<'_, crate::plan::abi::rewrite::CAggPlan>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let it = fd_get(p, FD_AGGPLAN_IS_TABLE);
    let dr = fd_get(p, FD_AGGPLAN_DERIVE_RAISES);
    let kr = fd_get(p, FD_AGGPLAN_KEXPR_RAISES);
    let ops = fd_ptr(p, FD_AGGPLAN_OPS);
    let dm = fd_get(p, FD_AGGPLAN_DIM_RELS);
    let ddi = fd_get(p, FD_AGGPLAN_DEAD_DIM_IDX);
    let ps = fd_addr(p, FD_AGGPLAN_PAIR_SRC);
    let features = inspect::features(ops);
    let mors = (features.order & 2) != 0; // SIFT_ROWS_MORSELS == 2
    let urr = ((features.json >> 3) & 1) != 0;
    let f8b = features.zone != 0 && ((features.json >> 13) & 1) != 0;
    Ok([
        u64::from(it != 0)
            | (u64::from(dr != 0) << 1)
            | (u64::from(kr != 0) << 2)
            | (u64::from(mors) << 3)
            | (u64::from(urr) << 4)
            | (u64::from(f8b) << 5),
        dm,
        (ps) as usize as u64,
        ddi,
    ])
}
pub fn update_state(a: *mut PgNode, b: *mut PgNode, c: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a;
    if c == 1 {
        set_fields!(p, CustomScanState, custom_ps = b.cast());
    } else if c == 2 {
        pg::scope_shell(p, b, 1)?;
    }
    let sl = child!(&p, ScanState, ss_scan_tuple_slot).as_ptr();
    let cps = child!(&p, CustomScanState, custom_ps).as_ptr();
    let ap = pg::scope_shell(p, ptr::null_mut(), 0)?;
    Ok([sl, cps, ap, ptr::null_mut()])
}
pub fn index_scan_info(a: Option<PgRef<'_, sys::IndexScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let id = a.indexid() as u64;
    let dir = a.indexorderdir().0 as u64;
    let ops = a.indexorderbyops().as_ptr() as u64;
    let iq = a.indexqual().as_ptr() as u64;
    let iqo = a.indexqualorig().as_ptr() as u64;
    Ok((id | ((dir & 0xFFFF_FFFF) << 32), ops, iq, iqo))
}
pub fn index_only_scan_info(a: Option<PgRef<'_, sys::IndexOnlyScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    let Some(a) = a else { return Ok(Default::default()) };
    let id = a.indexid() as u64;
    let dir = a.indexorderdir().0 as u64;
    let iq = a.indexqual().as_ptr() as u64;
    let rc = a.recheckqual().as_ptr() as u64;
    let itl = a.indextlist().as_ptr() as u64;
    Ok((id | ((dir & 0xFFFF_FFFF) << 32), iq, rc, itl))
}
pub fn join_plan_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let (_, _, pt, _, _) = node_tags(p, false);
    let p_join = crate::pg::required_node::<sys::Join>(&p)?;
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
    let p_cte_scan = crate::pg::required_node::<sys::CteScan>(&p)?;
    let pid = p_cte_scan.cte_plan_id() as u64;
    let prm = p_cte_scan.cte_param() as u64;
    Ok((pid, prm))
}
pub fn limit_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let p_limit = crate::pg::required_node::<sys::Limit>(&p)?;
    let lc = Child::node_opt(p_limit.limit_count()).as_ptr() as u64;
    let lo = Child::node_opt(p_limit.limit_offset()).as_ptr() as u64;
    let lopt = p_limit.limit_option().0 as u64;
    Ok((lc, lo, u64::from(lopt == LIMIT_OPTION_COUNT)))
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
    let p_hash_join = crate::pg::required_node::<sys::HashJoin>(&p)?;
    let hc = Child::node_opt(p_hash_join.hashclauses()).as_ptr() as u64;
    let hk = Child::node_opt(p_hash_join.hashkeys()).as_ptr() as u64;
    Ok((hc, hk))
}
pub fn materialpath_subpath(a: Option<PgRef<'_, sys::MaterialPath>>) -> Result<*mut PgNode, SiftError> {
    Ok(a.and_then(|v| Child::node_opt(v.subpath())).as_ptr())
}
pub fn limitpath_limitoffset_fields(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let p_limit_path = crate::pg::required_node::<sys::LimitPath>(&p)?;
    let lo = Child::node_opt(p_limit_path.limit_offset()).as_ptr() as u64;
    let lc = Child::node_opt(p_limit_path.limit_count()).as_ptr() as u64;
    let sp = Child::node_opt(p_limit_path.subpath()).as_ptr() as u64;
    Ok((lo, lc, sp))
}
const APPEND_STATE_FIELDS: [u16; 4] =
    [FD_APPENDSTATE_AS_NPLANS, FD_APPENDSTATE_AS_SYNCDONE, FD_APPENDSTATE_AS_PSTATE, FD_APPENDSTATE_APPENDPLANS];
const AGG_PLAN_FIELDS: [u16; 4] = [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL, FD_AGGPLAN_OUT, FD_AGGPLAN_XSEED];
pub fn element_plan(plan: *mut PgNode) -> ElementPlan {
    ElementPlan {
        spec: fd_addr(plan, FD_AGGPLAN_SPEC),
        relation: fd_ptr(plan, FD_AGGPLAN_ELEM_REL),
        map: fd_ptr(plan, FD_AGGPLAN_ELEM_MAP),
        stream: fd_get(plan, FD_AGGPLAN_ELEM_STREAM) as i32,
    }
}
pub fn attribute(a: Option<PgRef<'_, sys::TupleDescData>>, b: u64) -> Result<[u64; 4], SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let attr = inspect::tuple_attr(a, b as i64);
    Ok([attr.ty, attr.typmod, attr.collation, attr.flags])
}
