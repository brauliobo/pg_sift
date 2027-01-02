use super::*;
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::host::client::{list_node, read};
use crate::plan::host::{inspect, snapshot};
use crate::plan::pb::backend::abi::{MemoRing, ScopeMemoHeader, TextQual};
use crate::plan::pb::{Expr, sys_ref};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
#[derive(Clone, Copy, Debug)]
pub struct Cte {
    pub name: *mut PgNode,
    pub recursive: u64,
}
pub fn cte(p0: NodeOpt<'_>) -> Cte {
    let nm = child!(&p0.as_ptr(), CommonTableExpr, ctename).as_ptr();
    let rc = u64::from(field!(&p0.as_ptr(), CommonTableExpr, cterecursive));
    Cte { name: nm, recursive: rc }
}
/// The planner state of the plan that `owner` made for its CTE number `index`.
pub fn subroot<'a>(root: PlanRootOpt<'a>, owner: PlanRootOpt<'a>, index: usize) -> PlanRootOpt<'a> {
    let id = sys_ref(owner)?.cte_plan_ids().get(index).filter(|&id| id > 0)?;
    let sub = sys_ref(root)?.glob()?.subroots().get((id - 1) as usize)?;
    crate::plan::pb::host_ref(sub.cast::<sys::PlannerInfo>())
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateInfo {
    pub aggref: *mut PgNode,
    pub transno: i64,
}
pub fn aggregate_info(p0: NodeOpt<'_>) -> AggregateInfo {
    let info = unsafe { &*p0.as_ptr().cast::<super::super::abi::AggInfo>() };
    AggregateInfo { aggref: list_node(info.aggrefs.cast(), 0).cast(), transno: info.transno.into() }
}
#[derive(Clone, Copy, Debug)]
pub struct FromExpr {
    pub from: *mut PgNode,
    pub quals: *mut PgNode,
}
pub fn from_expr(p0: Option<PgRef<'_, sys::FromExpr>>) -> FromExpr {
    FromExpr {
        from: p0.and_then(|n| Child::node_opt(n.fromlist())).as_ptr(),
        quals: p0.and_then(|n| n.quals()).as_ptr().cast(),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    pub start: *mut PgNode,
    pub end: *mut PgNode,
    pub order: *mut PgNode,
    pub partition: *mut PgNode,
    pub reference: u64,
    pub options: i64,
}
pub fn window(p0: Option<PgRef<'_, sys::WindowClause>>) -> Window {
    let Some(w) = p0 else { return Window::default() };
    Window {
        start: w.start_offset().as_ptr().cast(),
        end: w.end_offset().as_ptr().cast(),
        order: w.order_clause().as_ptr().cast(),
        partition: w.partition_clause().as_ptr().cast(),
        reference: u64::from(w.winref()),
        options: i64::from(w.frame_options()),
    }
}
pub use sift_plan_ir::pb_backend_query_node_fields_wire_types::{AggCallInfo, WindowFunction};
pub fn window_function(p0: Option<PgRef<'_, sys::WindowFunc>>) -> WindowFunction {
    WindowFunction {
        function: p0.map_or(0, |w| u64::from(w.winfnoid())),
        reference: p0.map_or(0, |w| u64::from(w.winref())),
    }
}
pub fn string_width(p0: PlanRelOpt<'_>, p1: PlanIndexOpt<'_>, i0: i64) -> f64 {
    let Some(index) = sys_ref(p1) else { return 0.0 };
    let Some(rel) = sys_ref(p0) else { return 0.0 };
    let Some(att) = index.key_columns().get(i0 as usize) else { return 0.0 };
    if att <= 0
        || att > i32::from(rel.max_attr())
        || !matches!(index.key_input_types().get(i0 as usize), Some(25 | 1043 | 1042))
    {
        return 0.0;
    }
    arr_rw(rel.attr_widths().cast(), 4, (att - i32::from(rel.min_attr())) as u64, false, 1) as i64 as f64
}
pub fn sift_id_check(p0: NodeOpt<'_>, u0: u64) -> u64 {
    match u0 {
        0 => crate::plan::fields::typed(p0).map_or(0, |n| inspect::agg_path(n)),
        8 => crate::pg::tagged(p0).and_then(|n| n.cast()).map_or(0, |p| inspect::group_path(p)),
        6 => crate::plan::fields::typed(p0).map_or(0, |n| inspect::scan_order(n)),
        1..=5 => (crate::plan::fields::typed(p0).map_or(0, |cs| inspect::method_flags(cs)) >> u0) & 1,
        _ => (crate::plan::fields::typed(p0).map_or(0, |cs| inspect::method_flags(cs)) >> 7) & 1,
    }
}
pub(crate) struct ScopeMemoEntry<'a> {
    pub context: Option<PgRef<'a, sift_abi::HostMemCtx>>,
    pub used: u64,
    pub bytes: &'a mut [core::mem::MaybeUninit<u8>],
}
pub(crate) fn memo_ring(ring: &mut MemoRing) -> impl ExactSizeIterator<Item = ScopeMemoEntry<'_>> {
    let bytes: &mut [core::mem::MaybeUninit<u8>] =
        unsafe { crate::guard::opt_slice_mut(ring.ring.cast(), ring.stride * ring.n as usize) };
    bytes.chunks_exact_mut(ring.stride).map(|bytes| {
        let (context, used) = unsafe {
            let slot = &*bytes.as_ptr().cast::<ScopeMemoHeader>();
            (PgRef::from_raw(slot.cx), slot.used)
        };
        ScopeMemoEntry { context, used, bytes }
    })
}
pub fn why_desc_natts(p0: PgRef<'_, sift_pg_sys::pg::TupleDescData>) -> u64 {
    let tuple_attr = inspect::tuple_attr(p0, 0);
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
    let q = unsafe { &*p0.as_ptr().cast::<TextQual>() };
    TextQualInfo {
        bytes: q.bytes.cast_mut().cast(),
        needle: (&raw const q.needle).cast_mut().cast(),
        flags: u64::from(q.like) | (u64::from(q.negate) << 1),
        shape: u64::from(q.shape),
        len: u64::from(q.len),
    }
}
pub fn write_text_qual(p0: NodeOpt<'_>, bytes: &[u8], flags: u64, shape: u64) {
    let q = unsafe { &mut *p0.as_ptr().cast::<TextQual>() };
    q.like = flags & 1 != 0;
    q.negate = flags & 2 != 0;
    q.shape = shape as u32;
    q.bytes = bytes.as_ptr();
    q.len = bytes.len() as u32;
}
pub fn agg_call_info(p0: NodeOpt<'_>) -> AggCallInfo {
    let call = unsafe { &*p0.as_ptr().cast::<sift_pg_agg_abi::agg::CSiftAggCall>() };
    AggCallInfo {
        kind: u64::from(call.kind),
        arg_type: u64::from(call.arg.typid),
        json_leaf: i64::from(call.arg.jleaf),
    }
}
pub fn set_targets(p: PgRef<'_, sys::Query>, targets: Expr<'_>, having: Expr<'_>) {
    crate::plan::fields::write_fields!(p, targetList = targets.as_ptr().cast(), havingQual = having.as_ptr().cast());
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
    unsafe { PgRef::from_raw((*clause?.as_ptr().cast::<super::super::abi::IndexClause>()).rinfo) }
}
pub fn index_clause(clause: Expr<'_>) -> Expr<'_> {
    restriction(clause).and_then(|rinfo| rinfo.clause())
}
pub fn index_column(clause: Expr<'_>) -> u64 {
    clause.map_or(0, |c| unsafe { (*c.as_ptr().cast::<super::super::abi::IndexClause>()).indexcol as u64 })
}
pub fn join_type(p0: NodeOpt<'_>) -> u64 {
    field!(&p0.as_ptr(), JoinExpr, jointype.0) as u64
}
pub fn placeholder_expr(p0: Option<PgRef<'_, sys::PlaceHolderVar>>) -> Expr<'_> {
    p0.and_then(|v| v.phexpr()).map(|v| v.node())
}
pub fn grouping_refs(p0: Option<PgRef<'_, sys::GroupingFunc>>) -> PgIntList<'_> {
    p0.map(|g| g.refs()).unwrap_or_default()
}
pub(crate) use read::param_kind;
pub fn stats_kind(stats: Expr<'_>) -> u64 {
    stats.map_or(0, |s| unsafe { (*s.as_ptr().cast::<super::super::abi::StatisticExtInfo>()).kind.into() })
}
pub fn aggregate_infos(p0: PlanRootOpt<'_>) -> PgListRef<'_, PgNode> {
    unsafe { PgListRef::from_raw(sys_ref(p0).map(|r| r.agginfos()).unwrap_or_default().as_ptr()) }
}
pub fn opfamily(p0: Option<PgRef<'_, sys::IndexOptInfo>>, i0: i64) -> u64 {
    let p0 = p0.as_ptr().cast::<PgNode>();
    arr_rw(
        planner_node::<pg_type::IndexOptInfo>(&p0)
            .map_or(core::ptr::null_mut(), |v| v.opfamily().cast::<sift_abi::PgNode>()),
        4,
        i0 as u64,
        false,
        0,
    )
}
pub fn set_target_expr(p: PgRef<'_, sys::TargetEntry>, expr: Expr<'_>) {
    crate::plan::fields::write_fields!(p, expr = expr.as_ptr().cast())
}
pub fn set_rows(p: PgRef<'_, sys::RelOptInfo>, rows: f64) {
    crate::plan::fields::write_fields!(p, rows = rows)
}
pub fn set_quals(p: PgRef<'_, sys::FromExpr>, quals: Expr<'_>) {
    crate::plan::fields::write_fields!(p, quals = quals.as_ptr().cast())
}
use crate::pg::planner_node;
use crate::plan::fields::Child;
use crate::plan::fields::child;
use crate::plan::fields::field;

use sift_pg_sys::pg as pg_type;
