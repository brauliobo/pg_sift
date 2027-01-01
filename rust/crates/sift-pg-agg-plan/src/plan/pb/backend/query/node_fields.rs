use super::*;
use crate::pg::PlanRootOpt;
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt};
use crate::plan::host::client::{fd_get, fd_ptr, fd_ptrs, fd_set, fd_set_ptr, field_pointer, list_node, read};
use crate::plan::host::{inspect, snapshot};
use crate::plan::pb::{Expr, sys_ref};
use sift_abi::{HostRelOptInfo, PgNode};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
#[derive(Clone, Copy, Debug)]
pub struct Cte {
    pub name: *mut PgNode,
    pub recursive: u64,
}
pub fn cte(p0: NodeOpt<'_>) -> Cte {
    let nm = fd_ptr(p0.as_ptr(), FD_COMMONTABLEEXPR_CTENAME);
    let rc = fd_get(p0.as_ptr(), FD_COMMONTABLEEXPR_CTERECURSIVE);
    Cte { name: nm, recursive: rc }
}
/// The planner state of the plan that `owner` made for its CTE number `index`.
pub fn subroot<'a>(root: PlanRootOpt<'a>, owner: PlanRootOpt<'a>, index: usize) -> PlanRootOpt<'a> {
    let id = sys_ref(owner)?.cte_plan_ids().get(index).filter(|&id| id > 0)?;
    let glob = field_pointer(root.as_ptr().cast(), FD_PLANNERINFO_GLOB);
    let roots = field_pointer::<PgNode>(glob, FD_PLANNERGLOBAL_SUBROOTS);
    let sub = crate::plan::host::client::list_ptr(roots.cast(), i64::from(id - 1));
    // SAFETY: the list holds the planner state of each plan.
    unsafe { PgRef::from_raw(sub.cast()) }
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateInfo {
    pub aggref: *mut PgNode,
    pub transno: i64,
}
pub fn aggregate_info(p0: NodeOpt<'_>) -> AggregateInfo {
    let ar = fd_ptr(p0.as_ptr(), FD_AGGINFO_AGGREFS);
    let tn = fd_get(p0.as_ptr(), FD_AGGINFO_TRANSNO);
    AggregateInfo { aggref: list_node(ar.cast(), 0).cast(), transno: tn as i64 }
}
#[derive(Clone, Copy, Debug)]
pub struct FromExpr {
    pub from: *mut PgNode,
    pub quals: *mut PgNode,
}
pub fn from_expr(p0: Option<PgRef<'_, sys::FromExpr>>) -> FromExpr {
    let p0 = p0.as_ptr().cast::<PgNode>();
    let fl = fd_ptr(p0, FD_FROMEXPR_FROMLIST);
    let q = fd_ptr(p0, FD_FROMEXPR_QUALS);
    FromExpr { from: fl, quals: q }
}
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub start: *mut PgNode,
    pub end: *mut PgNode,
    pub order: *mut PgNode,
    pub partition: *mut PgNode,
    pub reference: u64,
    pub options: i64,
}
pub fn window(p0: Option<PgRef<'_, sys::WindowClause>>) -> Window {
    let p0 = p0.as_ptr().cast::<PgNode>();
    let [so, eo, oc, pc] = fd_ptrs(
        p0,
        [
            FD_WINDOWCLAUSE_STARTOFFSET,
            FD_WINDOWCLAUSE_ENDOFFSET,
            FD_WINDOWCLAUSE_ORDERCLAUSE,
            FD_WINDOWCLAUSE_PARTITIONCLAUSE,
        ],
    );
    let wr = fd_get(p0, FD_WINDOWCLAUSE_WINREF);
    let fo = fd_get(p0, FD_WINDOWCLAUSE_FRAMEOPTIONS);
    Window { start: so, end: eo, order: oc, partition: pc, reference: wr, options: fo as i64 }
}
pub use sift_plan_ir::pb_backend_query_node_fields_wire_types::{AggCallInfo, RefuseCandInfo, WindowFunction};
pub fn window_function(p0: Option<PgRef<'_, sys::WindowFunc>>) -> WindowFunction {
    let p0 = p0.as_ptr().cast::<PgNode>();
    let wf = fd_get(p0, FD_WINDOWFUNC_WINFNOID);
    let wr = fd_get(p0, FD_WINDOWFUNC_WINREF);
    WindowFunction { function: wf, reference: wr }
}
pub fn string_width(p0: PlanRelOpt<'_>, p1: PlanIndexOpt<'_>, i0: i64) -> f64 {
    let nc = fd_get(p1.as_ptr().cast(), FD_INDEXOPTINFO_NCOLUMNS);
    let ik = fd_ptr(p1.as_ptr().cast(), FD_INDEXOPTINFO_INDEXKEYS);
    let ot = fd_ptr(p1.as_ptr().cast(), FD_INDEXOPTINFO_OPCINTYPE);
    let ma = fd_get(p0.as_ptr().cast(), FD_RELOPTINFO_MAX_ATTR);
    let mna = fd_get(p0.as_ptr().cast(), FD_RELOPTINFO_MIN_ATTR);
    let aw = fd_ptr(p0.as_ptr().cast(), FD_RELOPTINFO_ATTR_WIDTHS);
    if i0 >= 0 && i0 < nc as i64 {
        let att = arr_rw(ik, 4, i0 as u64, false, 1) as i64;
        let ty = arr_rw(ot, 4, i0 as u64, false, 0);
        if att > 0 && (ty == 25 || ty == 1043 || ty == 1042) && att <= ma as i64 {
            arr_rw(aw, 4, (att - mna as i64) as u64, false, 1) as i64 as f64
        } else {
            0.0
        }
    } else {
        0.0
    }
}
pub fn sift_id_check(p0: NodeOpt<'_>, u0: u64) -> u64 {
    match u0 {
        0 => inspect::agg_path(p0),
        8 => crate::pg::tagged(p0).and_then(|n| n.cast()).map_or(0, |p| inspect::group_path(p)),
        6 => inspect::scan_order(p0),
        1..=5 => (inspect::method_flags(p0.as_ptr()) >> u0) & 1,
        _ => (inspect::method_flags(p0.as_ptr()) >> 7) & 1,
    }
}
pub unsafe fn memo_ring(ring: NodeOpt<'_>) -> (&mut [core::mem::MaybeUninit<u8>], usize) {
    let base = fd_ptr(ring.as_ptr(), FD_SIFTSCOPEMEMORING_RING);
    let stride = fd_get(ring.as_ptr(), FD_SIFTSCOPEMEMORING_STRIDE) as usize;
    let count = fd_get(ring.as_ptr(), FD_SIFTSCOPEMEMORING_N) as usize;
    (unsafe { crate::guard::opt_slice_mut(base.cast(), stride * count) }, stride)
}
pub fn memo_slot(slot: &[core::mem::MaybeUninit<u8>]) -> (Option<PgRef<'_, sift_abi::HostMemCtx>>, u64) {
    let context = fd_ptr(slot.as_ptr().cast(), FD_SIFTSCOPEMEMOSLOT_CX);
    let used = fd_get(slot.as_ptr().cast(), FD_SIFTSCOPEMEMOSLOT_USED);
    (unsafe { PgRef::from_raw(context.cast()) }, used)
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggplanInfo<'a> {
    pub root: *mut PgNode,
    pub rel: *mut HostRelOptInfo,
    pub spec: Option<PgRef<'a, sift_pg_agg_abi::agg::CSiftAggSpec>>,
    pub output: *mut HostRelOptInfo,
    pub seed: *mut PgNode,
    pub scan_targets: *mut PgNode,
    pub key_bit: *mut PgNode,
    pub flags: u64,
    pub dimensions: i64,
}
pub fn aggplan_info(p0: NodeOpt<'_>) -> AggplanInfo<'_> {
    let rt = fd_ptr(p0.as_ptr(), FD_AGGPLAN_ROOT);
    let rl = fd_ptr(p0.as_ptr(), FD_AGGPLAN_REL);
    let out = fd_ptr(p0.as_ptr(), FD_AGGPLAN_OUT);
    let xs = fd_ptr(p0.as_ptr(), FD_AGGPLAN_XSEED);
    let stl = fd_ptr(p0.as_ptr(), FD_AGGPLAN_SCAN_TLIST);
    let kb = fd_ptr(p0.as_ptr(), FD_AGGPLAN_KEY_BIT);
    let inf = fd_get(p0.as_ptr(), FD_AGGPLAN_IN_FILTER);
    let bo = fd_get(p0.as_ptr(), FD_AGGPLAN_BATCH_OK);
    let sp = fd_addr(p0.as_ptr(), FD_AGGPLAN_SPEC);
    let (un, nd) = if !xs.is_null() {
        let u = fd_get(xs, FD_SIFTAGGEXT_UNNEST);
        let n = fd_get(xs, FD_SIFTAGGEXT_NDIMS);
        (u, n as i64)
    } else {
        (0, 0)
    };
    AggplanInfo {
        root: rt,
        rel: rl.cast(),
        spec: unsafe { PgRef::from_raw(sp.cast()) },
        output: out.cast(),
        seed: xs,
        scan_targets: stl,
        key_bit: kb,
        flags: inf | (bo << 1) | (un << 2),
        dimensions: nd,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SpecInfo {
    pub sets: *const u32,
    pub tid_range: u64,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub keys: i64,
    pub aggs: i64,
    pub sets_count: i64,
}
pub fn spec_info(p0: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggSpec>>) -> SpecInfo {
    let p0 = p0.as_ptr().cast();
    let sm = fd_ptr(p0, FD_SIFTAGGSPEC_SET_MASK);
    let tr = fd_get(p0, FD_SIFTAGGSPEC_TID_RANGE);
    let tl = fd_get(p0, FD_SIFTAGGSPEC_TID_LO);
    let th = fd_get(p0, FD_SIFTAGGSPEC_TID_HI);
    let nk = fd_get(p0, FD_SIFTAGGSPEC_NKEYS);
    let na = fd_get(p0, FD_SIFTAGGSPEC_NAGGS);
    let ns = fd_get(p0, FD_SIFTAGGSPEC_NSETS);
    SpecInfo {
        sets: sm.cast_const().cast(),
        tid_range: tr,
        tid_lo: tl,
        tid_hi: th,
        keys: nk as i64,
        aggs: na as i64,
        sets_count: ns as i64,
    }
}
pub fn set_tid_range(p0: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggSpec>>, lo: u64, hi: u64) {
    let p0 = p0.as_ptr().cast();
    fd_set(p0, FD_SIFTAGGSPEC_TID_RANGE, 1);
    fd_set(p0, FD_SIFTAGGSPEC_TID_LO, lo);
    fd_set(p0, FD_SIFTAGGSPEC_TID_HI, hi);
}
pub fn refuse_cand_info(p0: NodeOpt<'_>) -> RefuseCandInfo {
    let io_ = fd_get(p0.as_ptr(), FD_SIFTREFUSALCANDIDATE_INDEXOID);
    let am = fd_get(p0.as_ptr(), FD_SIFTREFUSALCANDIDATE_AMOID);
    let co = fd_get(p0.as_ptr(), FD_SIFTREFUSALCANDIDATE_CUBE_ORDINAL);
    let cv = fd_get(p0.as_ptr(), FD_SIFTREFUSALCANDIDATE_COVERAGE);
    let lr = fd_get(p0.as_ptr(), FD_SIFTREFUSALCANDIDATE_LINKED_RATIO);
    RefuseCandInfo {
        index_oid: io_,
        am_oid: am,
        ordinal: co as i64,
        coverage: f64::from_bits(cv),
        linked_ratio: f64::from_bits(lr),
    }
}
pub fn why_desc_natts(p0: NodeOpt<'_>) -> u64 {
    let tuple_attr = inspect::tuple_attr(p0.as_ptr(), 0);
    tuple_attr.flags >> 32
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TextQualInfo {
    pub bytes: *mut PgNode,
    pub needle: *mut PgNode,
    pub flags: u64,
    pub shape: u64,
    pub len: u64,
}
pub fn text_qual_info(p0: NodeOpt<'_>) -> TextQualInfo {
    let lk = fd_get(p0.as_ptr(), FD_SIFTTEXTQUAL_LIKE);
    let ng = fd_get(p0.as_ptr(), FD_SIFTTEXTQUAL_NEGATE);
    let sh = fd_get(p0.as_ptr(), FD_SIFTTEXTQUAL_SHAPE);
    let by = fd_ptr(p0.as_ptr(), FD_SIFTTEXTQUAL_BYTES);
    let ln = fd_get(p0.as_ptr(), FD_SIFTTEXTQUAL_LEN);
    let nd = fd_addr(p0.as_ptr(), FD_SIFTTEXTQUAL_NEEDLE);
    TextQualInfo { bytes: by, needle: nd, flags: lk | (ng << 1), shape: sh, len: ln }
}
pub fn write_text_qual(p0: NodeOpt<'_>, bytes: &[u8], u0: u64, shape: u64) {
    fd_set(p0.as_ptr(), FD_SIFTTEXTQUAL_LIKE, u64::from((u0 & 1) != 0));
    fd_set(p0.as_ptr(), FD_SIFTTEXTQUAL_NEGATE, u64::from((u0 & 2) != 0));
    fd_set(p0.as_ptr(), FD_SIFTTEXTQUAL_SHAPE, shape);
    fd_set_ptr(p0.as_ptr(), FD_SIFTTEXTQUAL_BYTES, bytes.as_ptr().cast_mut());
    fd_set(p0.as_ptr(), FD_SIFTTEXTQUAL_LEN, bytes.len() as u64);
}
pub fn agg_call_info(p0: NodeOpt<'_>) -> AggCallInfo {
    let k = fd_get(p0.as_ptr(), FD_SIFTAGGCALL_KIND);
    let ty = fd_get(p0.as_ptr(), FD_SIFTAGGCALL_ARG_TYPID);
    let jl = fd_get(p0.as_ptr(), FD_SIFTAGGCALL_ARG_JLEAF);
    AggCallInfo { kind: k, arg_type: ty, json_leaf: jl as i64 }
}
pub fn set_targets(p: NodeOpt<'_>, targets: Expr<'_>, having: Expr<'_>) {
    fd_set_ptr(p.as_ptr(), FD_QUERY_TARGETLIST, targets.as_ptr());
    fd_set_ptr(p.as_ptr(), FD_QUERY_HAVINGQUAL, having.as_ptr());
}
pub fn count_specs() {
    unsafe { snapshot::sift_ap_count_specs() }
}
pub fn count_legs() {
    unsafe { snapshot::sift_ap_count_legs() }
}
pub fn used_in_transaction(used: u64) -> Result<bool, sift_host::SiftError> {
    Ok(sift_cache_used_in_xact(used))
}
/// The restriction of an `IndexClause`, which the bindings do not describe.
pub fn restriction(clause: Expr<'_>) -> Option<PgRef<'_, sys::RestrictInfo>> {
    // SAFETY: an `IndexClause` points to the live `RestrictInfo` it was made from.
    unsafe { PgRef::from_raw(field_pointer(clause.as_ptr().cast(), FD_INDEXCLAUSE_RINFO)) }
}
pub fn index_clause(clause: Expr<'_>) -> Expr<'_> {
    restriction(clause).and_then(|rinfo| rinfo.clause())
}
pub fn index_column(clause: Expr<'_>) -> u64 {
    fd_get(clause.as_ptr().cast(), FD_INDEXCLAUSE_INDEXCOL)
}
pub fn join_type(p0: NodeOpt<'_>) -> u64 {
    fd_get(p0.as_ptr(), FD_JOINEXPR_JOINTYPE)
}
pub fn placeholder_expr(p0: Option<PgRef<'_, sys::PlaceHolderVar>>) -> Expr<'_> {
    unsafe { PgRef::from_raw(field_pointer(p0.as_ptr(), FD_PLACEHOLDERVAR_PHEXPR).cast()) }
}
pub fn grouping_refs(p0: Option<PgRef<'_, sys::GroupingFunc>>) -> sift_pg_base::pg::borrow::PgIntList<'_> {
    unsafe { sift_pg_base::pg::borrow::PgIntList::from_raw(field_pointer(p0.as_ptr(), FD_GROUPINGFUNC_REFS).cast()) }
}
pub(crate) use read::param_kind;
pub fn stats_kind(stats: Expr<'_>) -> u64 {
    fd_get(stats.as_ptr().cast(), FD_STATISTICEXTINFO_KIND) & 0xFF
}
pub fn aggregate_infos(p0: PlanRootOpt<'_>) -> sift_pg_base::pg::borrow::PgListRef<'_, PgNode> {
    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(field_pointer(p0.as_ptr(), FD_PLANNERINFO_AGGINFOS).cast()) }
}
pub fn opfamily(p0: Option<PgRef<'_, sys::IndexOptInfo>>, i0: i64) -> u64 {
    let p0 = p0.as_ptr().cast::<PgNode>();
    arr_rw(field_pointer(p0, FD_INDEXOPTINFO_OPFAMILY), 4, i0 as u64, false, 0)
}
pub fn set_target_expr(p: PgRef<'_, sys::TargetEntry>, expr: Expr<'_>) {
    let p = p.as_ptr().cast::<PgNode>();
    fd_set_ptr(p, FD_TARGETENTRY_EXPR, expr.as_ptr())
}
pub fn set_rows(p: NodeOpt<'_>, rows: f64) {
    fd_set(p.as_ptr(), FD_RELOPTINFO_ROWS, rows.to_bits())
}
pub fn set_quals(p: PgRef<'_, sys::FromExpr>, quals: Expr<'_>) {
    let p = p.as_ptr().cast::<PgNode>();
    fd_set_ptr(p, FD_FROMEXPR_QUALS, quals.as_ptr())
}
