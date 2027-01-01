use super::*;
use crate::pg::NodeOpt;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set_ptr};
use crate::plan::host::client::{field_pointer, list_node, read};
use crate::plan::host::{inspect, pg, snapshot};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub fn index(a: Option<PgRef<'_, sys::IndexOptInfo>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let oid = fd_get(p, FD_INDEXOPTINFO_INDEXOID);
    let am = fd_get(p, FD_INDEXOPTINFO_RELAM);
    let nkc = fd_get(p, FD_INDEXOPTINFO_NKEYCOLUMNS);
    let nc = fd_get(p, FD_INDEXOPTINFO_NCOLUMNS);
    let hy = fd_get(p, FD_INDEXOPTINFO_HYPOTHETICAL);
    let pd = fd_get(p, FD_INDEXOPTINFO_INDPRED);
    let ts = fd_get(p, FD_INDEXOPTINFO_RELTABLESPACE);
    Ok([oid, am, (nkc & 0xFFFF) | ((nc & 0xFFFF) << 16) | (u64::from(hy != 0) << 32) | (u64::from(pd != 0) << 33), ts])
}
pub fn index_size(a: Option<PgRef<'_, sys::IndexOptInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let pg = fd_get(p, FD_INDEXOPTINFO_PAGES);
    let tp = fd_get(p, FD_INDEXOPTINFO_TUPLES);
    let nc = fd_get(p, FD_INDEXOPTINFO_NCOLUMNS);
    let ik = fd_ptr(p, FD_INDEXOPTINFO_INDEXKEYS);
    Ok([pg, tp, if b < nc { ap_host::arr_rw(ik, 4, b, false, 1) } else { 0 }, 0])
}
pub fn special_join(a: Option<PgRef<'_, sys::SpecialJoinInfo>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let jt = fd_get(p, FD_SPECIALJOININFO_JOINTYPE);
    let oj = fd_get(p, FD_SPECIALJOININFO_OJRELID);
    let ml = fd_get(p, FD_SPECIALJOININFO_MIN_LEFTHAND);
    let mr = fd_get(p, FD_SPECIALJOININFO_MIN_RIGHTHAND);
    let ap = pg::join_type(jt)?;
    Ok([ap, oj, ml, mr])
}
pub fn join_sides(a: Option<PgRef<'_, sys::SpecialJoinInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let sl = fd_get(p, FD_SPECIALJOININFO_SYN_LEFTHAND);
    let sr = fd_get(p, FD_SPECIALJOININFO_SYN_RIGHTHAND);
    let cal = fd_get(p, FD_SPECIALJOININFO_COMMUTE_ABOVE_L);
    let car = fd_get(p, FD_SPECIALJOININFO_COMMUTE_ABOVE_R);
    let cbr = fd_get(p, FD_SPECIALJOININFO_COMMUTE_BELOW_R);
    Ok([sl, sr, cal, if b == 1 { cbr } else { car }])
}
pub fn path_costs(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let rw = fd_get(p, FD_PATH_ROWS);
    let sc = fd_get(p, FD_PATH_STARTUP_COST);
    let tc = fd_get(p, FD_PATH_TOTAL_COST);
    let pw = fd_get(p, FD_PATH_PARALLEL_WORKERS);
    let ap = pg::disabled_nodes(p)?;
    Ok([rw, sc, tc, (pw & 0xFFFF_FFFF) | ((ap & 0xFFFF_FFFF) << 32)])
}
pub fn path_keys(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let ptg = fd_get(p, FD_PATH_PATHTARGET);
    let pk = fd_get(p, FD_PATH_PATHKEYS);
    let [ex, w] = if ptg != 0 { fd_batch(u2p(ptg), [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH]) } else { [0; 2] };
    Ok([ptg, ex, w, pk])
}
pub fn join_path(a: Option<PgRef<'_, sys::JoinPath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let jt = fd_get(p, FD_JOINPATH_JOINTYPE);
    let iu = fd_get(p, FD_JOINPATH_INNER_UNIQUE);
    let jri = fd_get(p, FD_JOINPATH_JOINRESTRICTINFO);
    let ojp = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
    let ijp = fd_get(p, FD_JOINPATH_INNERJOINPATH);
    let ap = pg::join_type(jt)?;
    Ok([(ap & 0xFFFF_FFFF) | (u64::from(iu != 0) << 32), jri, ojp, ijp])
}
pub fn hash_path(a: Option<PgRef<'_, sys::HashPath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let hc = fd_get(p, FD_HASHPATH_PATH_HASHCLAUSES);
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_hash_outer_first(p));
    Ok([hc, ap, 0, 0])
}
pub fn merge_path(a: Option<PgRef<'_, sys::MergePath>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let mc = fd_get(p, FD_MERGEPATH_PATH_MERGECLAUSES);
    let isk = fd_get(p, FD_MERGEPATH_INNERSORTKEYS);
    let ap = u64::from(crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?);
    Ok([mc, ap, u64::from(isk != 0), 0])
}
pub fn path_params(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let ro = fd_get(p, FD_PARAMPATHINFO_PPI_REQ_OUTER);
    let cl = fd_get(p, FD_PARAMPATHINFO_PPI_CLAUSES);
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
    let p = a.as_ptr();
    let ap = pg::compare_disabled(unsafe { PgRef::from_raw(p) }, b)?;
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
    let pa = fd_get(p, FD_PLAN_PARALLEL_AWARE);
    let tl = fd_ptr(p, FD_PLAN_TARGETLIST);
    let ql = fd_ptr(p, FD_PLAN_QUAL);
    let lt = fd_ptr(p, FD_PLAN_LEFTTREE);
    Ok((jpg_plan_tag_code(pt) | (u64::from(pa != 0) << 16) | (u64::from(raw) << 32), tl, ql, lt))
}
pub fn plan_children(a: Option<PgRef<'_, sys::Plan>>) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    Ok([
        fd_ptr(p, FD_PLAN_RIGHTTREE),
        fd_ptr(p, FD_PLAN_INITPLAN),
        fd_ptr(p, FD_PLAN_EXTPARAM),
        fd_ptr(p, FD_PLAN_ALLPARAM),
    ])
}
pub fn scan(a: Option<PgRef<'_, sys::Plan>>) -> Result<(*mut PgNode, u64, *mut PgNode, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let aprm = fd_ptr(p, FD_PLAN_ALLPARAM);
    let rid = fd_get(p, FD_SCAN_SCANRELID);
    let ch = match pt {
        20 => fd_ptr(p, FD_CUSTOMSCAN_CUSTOM_PLANS),
        21 => fd_ptr(p, FD_APPEND_APPENDPLANS),
        22 => fd_ptr(p, FD_MERGEAPPEND_MERGEPLANS),
        _ => ptr::null_mut(),
    };
    let cp = if pt == 20 { fd_ptr(p, FD_CUSTOMSCAN_CUSTOM_PRIVATE) } else { ptr::null_mut() };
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
        7 => fd_ptr(p, FD_SUBQUERYSCAN_SUBPLAN),
        32 => fd_ptr(p, FD_VALUESSCAN_VALUES_LISTS),
        4 => fd_ptr(p, FD_HASH_HASHKEYS),
        _ => ptr::null_mut(),
    };
    Ok((fl, u64::from(is_agg_m), is_fam, o3))
}
pub fn plan_state(
    a: Option<PgRef<'_, sys::PlanState>>,
) -> Result<(u64, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (raw, _, pt, _, _) = node_tags(p, false);
    let pl = fd_ptr(p, FD_PLANSTATE_PLAN);
    let st = fd_ptr(p, FD_PLANSTATE_STATE);
    let ec = fd_ptr(p, FD_PLANSTATE_PS_EXPRCONTEXT);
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
    let p = a.as_ptr().cast::<PgNode>();
    let sp = fd_ptr(p, FD_PLANSTATE_SUBPLAN);
    let ql = fd_ptr(p, FD_PLANSTATE_QUAL);
    let pi = fd_ptr(p, FD_PLANSTATE_PS_PROJINFO);
    let cp = fd_ptr(p, FD_PLANSTATE_CHGPARAM);
    let ins = fd_ptr(p, FD_PLANSTATE_INSTRUMENT);
    Ok([sp, ql, pi, if b == 1 { cp } else { ins }])
}
pub fn state_children(a: Option<PgRef<'_, sys::PlanState>>) -> Result<[*mut PgNode; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let (_, _, pt, _, _) = node_tags(p, false);
    let lt = fd_ptr(p, FD_PLANSTATE_LEFTTREE);
    let rt = fd_ptr(p, FD_PLANSTATE_RIGHTTREE);
    let sq = if pt == 34 { fd_ptr(p, FD_SUBQUERYSCANSTATE_SUBPLAN) } else { ptr::null_mut() };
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
    let p = a.as_ptr().cast::<PgNode>();
    let qc = fd_ptr(p, FD_ESTATE_ES_QUERY_CXT);
    let sn = fd_ptr(p, FD_ESTATE_ES_SNAPSHOT);
    let pl = fd_ptr(p, FD_ESTATE_ES_PARAM_LIST_INFO);
    let rid = if b != 0 {
        let table = field_pointer(p, FD_ESTATE_ES_RANGE_TABLE);
        read::rte_relid(crate::pg::planner_node(&list_node(table.cast(), b as i64 - 1).cast()))
    } else {
        0
    };
    Ok((qc, sn, pl, rid))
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
        fd_set_ptr(p, FD_CUSTOMSCANSTATE_CUSTOM_PS, b);
    } else if c == 2 {
        pg::scope_shell(p, b, 1)?;
    }
    let sl = fd_ptr(p, FD_SCANSTATE_SS_SCANTUPLESLOT);
    let cps = fd_ptr(p, FD_CUSTOMSCANSTATE_CUSTOM_PS);
    let ap = pg::scope_shell(p, ptr::null_mut(), 0)?;
    Ok([sl, cps, ap, ptr::null_mut()])
}
pub fn index_scan_info(a: Option<PgRef<'_, sys::IndexScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let id = fd_get(p, FD_INDEXSCAN_INDEXID);
    let dir = fd_get(p, FD_INDEXSCAN_INDEXORDERDIR);
    let ops = fd_get(p, FD_INDEXSCAN_INDEXORDERBYOPS);
    let iq = fd_get(p, FD_INDEXSCAN_INDEXQUAL);
    let iqo = fd_get(p, FD_INDEXSCAN_INDEXQUALORIG);
    Ok((id | ((dir & 0xFFFF_FFFF) << 32), ops, iq, iqo))
}
pub fn index_only_scan_info(a: Option<PgRef<'_, sys::IndexOnlyScan>>) -> Result<(u64, u64, u64, u64), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let id = fd_get(p, FD_INDEXONLYSCAN_INDEXID);
    let dir = fd_get(p, FD_INDEXONLYSCAN_INDEXORDERDIR);
    let iq = fd_get(p, FD_INDEXONLYSCAN_INDEXQUAL);
    let rc = fd_get(p, FD_INDEXONLYSCAN_RECHECKQUAL);
    let itl = fd_get(p, FD_INDEXONLYSCAN_INDEXTLIST);
    Ok((id | ((dir & 0xFFFF_FFFF) << 32), iq, rc, itl))
}
pub fn join_plan_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let (_, _, pt, _, _) = node_tags(p, false);
    let jt = fd_get(p, FD_JOIN_JOINTYPE);
    let iu = fd_get(p, FD_JOIN_INNER_UNIQUE);
    let jq = fd_get(p, FD_JOIN_JOINQUAL);
    let o2 = if pt == 3 { fd_get(p, FD_NL_NESTPARAMS) } else { fd_get(p, FD_HASHJOIN_HASHOPERATORS) };
    let o3 = if pt == 1 { fd_get(p, FD_HASHJOIN_HASHCOLLATIONS) } else { 0 };
    let jt = pg::join_type(jt)?;
    Ok((jt | (u64::from(iu != 0) << 32), jq, o2, o3))
}
pub fn cte_scan_info(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr();
    let pid = fd_get(p, FD_CTESCAN_CTEPLANID);
    let prm = fd_get(p, FD_CTESCAN_CTEPARAM);
    Ok((pid, prm))
}
pub fn limit_info(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let lc = fd_get(p, FD_LIMIT_LIMITCOUNT);
    let lo = fd_get(p, FD_LIMIT_LIMITOFFSET);
    let lopt = fd_get(p, FD_LIMIT_LIMITOPTION);
    Ok((lc, lo, u64::from(lopt == LIMIT_OPTION_COUNT)))
}
pub fn nestloop_param(a: Option<PgRef<'_, sys::NestLoopParam>>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let pn = fd_get(p, FD_NESTLOOPPARAM_PARAMNO);
    let pv = fd_get(p, FD_NESTLOOPPARAM_PARAMVAL);
    Ok((pn, pv))
}
pub fn index_order_by(a: Option<PgRef<'_, sys::IndexScan>>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let io = fd_get(p, FD_INDEXSCAN_INDEXORDERBY);
    let ioo = fd_get(p, FD_INDEXSCAN_INDEXORDERBYORIG);
    Ok((io, ioo))
}
pub fn indexonlyscan_indexorderby(a: Option<PgRef<'_, sys::IndexOnlyScan>>) -> Result<u64, SiftError> {
    let p = a.as_ptr().cast::<PgNode>();

    Ok(fd_get(p, FD_INDEXONLYSCAN_INDEXORDERBY))
}
pub fn hash_join_keys(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let p = a.as_ptr();
    let hc = fd_get(p, FD_HASHJOIN_HASHCLAUSES);
    let hk = fd_get(p, FD_HASHJOIN_HASHKEYS);
    Ok((hc, hk))
}
pub fn materialpath_subpath(a: Option<PgRef<'_, sys::MaterialPath>>) -> Result<*mut PgNode, SiftError> {
    let p = a.as_ptr().cast::<PgNode>();

    Ok(crate::pg::node_ptr(fd_get(p, FD_MATERIALPATH_SUBPATH)))
}
pub fn limitpath_limitoffset_fields(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let p = a.as_ptr();
    let lo = fd_get(p, FD_LIMITPATH_LIMITOFFSET);
    let lc = fd_get(p, FD_LIMITPATH_LIMITCOUNT);
    let sp = fd_get(p, FD_LIMITPATH_SUBPATH);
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
