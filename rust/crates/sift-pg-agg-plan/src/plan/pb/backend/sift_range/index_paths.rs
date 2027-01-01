use super::*;
use crate::ile::{host_spec, safety, util};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt};
use crate::plan::consts;
use crate::plan::host::{inspect, operations, pg, snapshot};
use crate::plan::pb::{Expr, core::AggSpecRef};
use crate::plan::s1::exports::sift_agg_pgexpr_item;
use crate::plan::scope::pg::store;
use core::ffi::c_void;
use sift_abi::{HostIndexOptInfo, PgList, PgNode};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgSet};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
pub use sift_plan_ir::pb_backend_sift_range_index_paths_wire_types::{ColumnEstimateResult, JsonLeafResult};
pub fn can_use_index(
    root: NodeOpt<'_>,
    rel: PlanRelOpt<'_>,
    index: PlanIndexOpt<'_>,
    spec: &CSiftAggSpec,
) -> Result<u64, SiftError> {
    let ops = match crate::plan::pb::sys_ref(index) {
        Some(ix) if !ix.hypothetical() => store_ops_for_oid(ix.indexoid(), false)?.cast_mut().cast::<PgNode>(),
        _ => ptr::null_mut(),
    };
    let flags = bridge::tail::preagg_flags(crate::plan::host::invoke::live!(
        ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
    ));
    if flags & 1 == 0 {
        return Ok(0);
    }
    if let Some(ext) = unsafe { spec.ext.as_ref() } {
        return Ok(u64::from(ext.unnest && flags & 2 != 0));
    }
    let root = crate::plan::fields::required::<sys::PlannerInfo>(root)?;
    let rel = crate::plan::pb::sys_ref(rel).ok_or_else(|| SiftError::invariant("missing index relation"))?;
    let ids = if rel.reloptkind().0 == 2 { rel.top_parent_relids() } else { rel.relids() };
    Ok(u64::from(
        crate::plan::host::client::bitmap(root.all_baserels().as_ptr().cast())
            .equals(crate::plan::host::client::bitmap(ids.as_ptr().cast())),
    ))
}
pub fn index_selectivity(
    index: PlanIndexOpt<'_>,
    spec: NodeOpt<'_>,
    clauses: PgListRef<'_, sys::Node>,
) -> Result<f64, SiftError> {
    let ioid = planner_node::<pg_type::IndexOptInfo>(&index.as_ptr().cast()).map_or(0, |v| v.indexoid() as u64);
    let ops = store_ops_for_oid(ioid as u32, false)?.cast_mut().cast::<PgNode>();
    bridge::tail::answer_fraction(
        crate::plan::host::invoke::live!(ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()),
        spec,
        clauses,
        ioid,
    )
}
pub fn range_prune(quals: NodeOpt<'_>, index_id: u64) -> Result<f64, SiftError> {
    let ops = store_ops_for_oid(index_id as u32, false)?.cast_mut().cast::<PgNode>();
    bridge::tail::prune_fraction(unsafe { PgRef::from_raw(ops) }, quals, index_id)
}
#[derive(Debug, Default)]
pub struct OpenFlagsResult {
    pub quals: *mut PgNode,
    pub flags: u64,
}
pub fn open_flags(root: crate::pg::PlanRootOpt<'_>, spec: &CSiftAggSpec) -> Result<OpenFlagsResult, SiftError> {
    let iq = spec.indexqual.cast();
    let vq = spec.vqual.cast();
    let ok = spec.parts.count() == 0
        && spec.marker.is_null()
        && spec.text_indexoid == 0
        && !safety::node_has_exec_param_impl(planner_node(&iq))?
        && !safety::node_has_exec_param_impl(planner_node(&vq))?;
    let sb = crate::plan::pb::sys_ref(root)
        .is_none_or(|r| r.glob().is_none_or(|g| g.bound_params().is_null()) && r.init_plans().is_empty());
    let ext = unsafe { spec.ext.as_ref() };
    let un = ext.is_some_and(|x| x.unnest);
    let each = un && ext.is_some_and(|x| x.elem.r#fn == 7 && x.elem.group_leaf >= 0);
    let hr = unsafe { spec.route.cast::<CSiftAggScopeRoute>().as_ref() }.is_some_and(|r| r.summary_oid != 0);
    Ok(OpenFlagsResult {
        quals: vq,
        flags: u64::from(hr)
            | (u64::from(un) << 1)
            | (u64::from(ok) << 2)
            | (u64::from(each) << 3)
            | (u64::from(ext.is_some()) << 4)
            | (u64::from(sb) << 5),
    })
}
pub fn cached_open(relid: u64, is_table: u64) -> Result<u64, SiftError> {
    let ops = store_ops_for_oid(relid as u32, is_table != 0)?.cast_mut().cast::<PgNode>();
    let features = inspect::features(ops);
    Ok(if (features.scope & 4) != 0 {
        u64::from(store::cached_open(
            unsafe { ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref() },
            relid,
        )?)
    } else {
        0
    })
}
#[derive(Debug, Default)]
pub struct DimensionPathsResult<'a> {
    spec: Option<AggSpecRef<'a>>,
    paths: PgListRef<'a, sys::Path>,
    pub count: i64,
}
pub fn dimension_paths(path: NodeOpt<'_>) -> Result<DimensionPathsResult<'_>, SiftError> {
    let Some(cp) = crate::plan::fields::typed::<sys::CustomPath>(path) else {
        return Ok(DimensionPathsResult::default());
    };
    let children = cp.custom_paths();
    let private = cp.custom_private().and_then(PgRef::list).unwrap_or_default();
    if inspect::group_path(cp) == 0 || children.is_empty() || private.is_empty() {
        return Ok(DimensionPathsResult::default());
    }
    let spec = host_spec::unpack_spec(crate::plan::pb::node_list(crate::pg::opt_abi(private.get(0))), None)?;
    let s = unsafe { &*spec.as_ptr() };
    if let Some(ext) = unsafe { s.ext.as_ref() }
        && s.derived_list_preagg == 0
    {
        let count = i64::from(ext.ndims).min(children.len() as i64);
        return Ok(DimensionPathsResult {
            spec: Some(spec),
            paths: unsafe { PgListRef::from_raw(children.as_ptr()) },
            count,
        });
    }
    crate::plan::host::inlines::sift_agg_spec_free(spec.as_ptr().cast())?;
    Ok(DimensionPathsResult::default())
}
impl DimensionPathsResult<'_> {
    pub fn dimensions(
        &self,
    ) -> impl Iterator<Item = (Option<PgRef<'_, sys::Path>>, &sift_pg_agg_abi::agg::CSiftAggXDim)> {
        let ext = self
            .spec
            .and_then(|spec| unsafe { (*spec.as_ptr()).ext.cast::<sift_pg_agg_abi::agg::CSiftAggExt>().as_ref() });
        self.paths
            .iter()
            .zip(ext.into_iter().flat_map(|ext| ext.dim.iter()))
            .take(self.count as usize)
            .filter(|(_, xd)| !xd.probed && xd.nkeys > 0)
    }
    pub fn release(self) -> Result<(), SiftError> {
        crate::plan::host::inlines::sift_agg_spec_free(self.spec.as_ptr().cast())
    }
}
#[derive(Debug, Default)]
pub struct PlanIndexResult {
    pub index: *mut HostIndexOptInfo,
    pub lock_key: i64,
    pub lift_rows: f64,
}
pub fn plan_index(plan: NodeOpt<'_>) -> Result<PlanIndexResult, SiftError> {
    let plan = unsafe { &*plan.as_ptr().cast::<CAggPlan>() };
    Ok(PlanIndexResult { index: plan.index, lock_key: i64::from(plan.spec.lock_k), lift_rows: plan.lift_rows })
}
pub fn visible_blocks(relid: u64) -> Result<f64, SiftError> {
    let rel = pg::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let result = unsafe { pg_try_call(|| u64::from(sift_vis_nblocks(rel.cast()))) }? as f64;
    pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(result)
}
pub fn leading_attribute(index: PlanIndexOpt<'_>) -> Result<i64, SiftError> {
    let index = index.as_ptr();
    let ioid = field!(&index.cast(), IndexOptInfo, indexoid) as u64;
    let nc = field!(&index.cast(), IndexOptInfo, ncolumns) as u64;
    let ik = planner_node::<pg_type::IndexOptInfo>(&index.cast())
        .map_or(core::ptr::null_mut(), |v| v.indexkeys().cast::<sift_abi::PgNode>());
    let ops = store_ops_for_oid(ioid as u32, false)?.cast_mut().cast::<PgNode>();
    let features = inspect::features(ops);
    let mut res = 0i64;
    if (features.order & (1 << 10)) != 0 {
        let l = store::lead_att(
            unsafe { ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref() },
            ioid,
            false,
        )? as i64;
        if l > 0 && l <= nc as i64 {
            res = arr_rw(ik, 4, (l - 1) as u64, false, 1) as i64;
        }
    }
    Ok(res)
}
pub fn column_estimate(
    root: NodeOpt<'_>,
    rel: PlanRelOpt<'_>,
    index: PlanIndexOpt<'_>,
    column: i64,
    relid: u64,
    indexed: u64,
) -> Result<ColumnEstimateResult, SiftError> {
    let result;
    let ix = index.as_ptr();
    let col = column;
    let at = if indexed != 0 {
        let nc = field!(&ix.cast(), IndexOptInfo, ncolumns) as u64;
        let ik = planner_node::<pg_type::IndexOptInfo>(&ix.cast())
            .map_or(core::ptr::null_mut(), |v| v.indexkeys().cast::<sift_abi::PgNode>());
        if col > 0 && col <= nc as i64 { arr_rw(ik, 4, (col - 1) as u64, false, 1) as i64 } else { 0 }
    } else if col > 0 && (ix.is_null() || safety::index_col_impl(planner_node(&ix.cast()), col as i16) >= 0) {
        col
    } else {
        0
    };
    let ty = if at > 0 { pg::attribute_type(relid, at)? } else { 0 };
    if ty == 0 {
        return Ok(ColumnEstimateResult::default());
    }
    let ti = pg::type_is_array(ty as u32)?;
    let rg = pg::type_cache(ty, 0x800)?;
    if rg.element_type != 0 {
        result = ColumnEstimateResult { kind: 1, ..Default::default() };
    } else if ti != 0 {
        let v = pg::make_var(
            planner_node::<pg_type::RelOptInfo>(&rel.as_ptr().cast()).map_or(0, |v| v.relid() as u64),
            at,
            ty,
            -1,
            0,
            0,
        )?;
        let sa = pg::variable_stats(root.as_ptr(), v, 0, 0.0)?;
        let aw = pg::average_width(relid, at as u64)?;
        result = ColumnEstimateResult {
            kind: 2,
            default_estimate: sa.default_estimate,
            distinct: sa.distinct_count,
            width: aw as f64,
        };
    } else {
        result = ColumnEstimateResult::default();
    };
    Ok(result)
}
pub fn json_leaf(spec: Option<AggSpecRef<'_>>, attribute: i64) -> Result<JsonLeafResult, SiftError> {
    let (mut ap, at) = (crate::plan::host::operations::ApStarPlan::default(), attribute as i16);
    let js = crate::plan::host::inlines::sift_agg_vatt_is_json(at as i64);
    let mut jl = 0i64;
    if js && let Some(spec) = spec {
        let mut col = [0u64; 16];
        ap.plan = spec.as_ptr().cast();
        ap.input = col.as_mut_ptr().cast();
        ap.value = 701;
        ap.kind = 14;
        ap.attribute = i64::from(at);
        let _ = operations::star_plan(&mut {
            ap.action = 10;
            ap
        });
        jl = i64::from(unsafe { (*col.as_ptr().cast::<CSiftAggCol>()).jleaf });
    }
    let two = at < 0x6400 || (at >= 0x6800 && at < 0x7000) || (at >= 0x7800 && at < 0x7c00);
    Ok(JsonLeafResult { is_json: u64::from(js), leaf: jl, weight: if js { if two { 2.0 } else { 1.0 } } else { 0.0 } })
}
#[derive(Debug, Default)]
pub struct ExpressionCostResult {
    pub columns: *mut sift_abi::PgBitmapset,
    pub cost: f64,
}
/// The head of a compiled expression; its input columns follow it.
#[repr(C)]
#[derive(Debug)]
struct SiftAggPgItemHdr {
    expr: *mut c_void,
    restype: u32,
    nin: core::ffi::c_int,
}
/// The columns that the derived expression at `position` reads, added to `read`, and its cost per row.
pub fn expression_cost(
    root: NodeOpt<'_>,
    spec: &CSiftAggSpec,
    read: PgSet<'_>,
    position: i64,
) -> Result<ExpressionCostResult, SiftError> {
    let derive = ptr::from_ref(&spec.derive[position as usize]);
    let spec = ptr::from_ref(spec);
    let mut item = [0u64; 1024];
    // SAFETY: the spec has `position` derived expressions, and the item has room for one.
    unsafe { pg_try_call(|| sift_agg_pgexpr_item(spec.cast(), derive.cast(), item.as_mut_ptr().cast())) }?;
    // SAFETY: the item was just filled, and its columns follow the header.
    let header = unsafe { &*item.as_ptr().cast::<SiftAggPgItemHdr>() };
    let cost = pg::qual_cost(header.expr.cast(), root.as_ptr(), 0)?;
    let mut read = read.as_ptr().cast::<sift_abi::PgBitmapset>();
    let first = i64::from(consts::FIRST_LOW_INVALID_HEAP_ATT);
    let columns = item.as_ptr().cast::<u8>().wrapping_add(size_of::<SiftAggPgItemHdr>());
    for j in 0..header.nin as usize {
        let column = unsafe { &*columns.cast::<CSiftAggCol>().add(j) };
        let (source, attribute) = (column.src, i64::from(column.attno));
        if source == 0 && attribute > 0 {
            read = pg::bms_add_member(read.cast(), attribute - first)?.cast();
        }
    }
    let operator_cost = snapshot::planner_settings().operator_cost;
    Ok(ExpressionCostResult { columns: read, cost: cost.per_tuple + f64::from(header.nin) * operator_cost })
}
#[derive(Debug, Default)]
pub struct ReadColumnsResult {
    pub filter: *mut sift_abi::PgBitmapset,
    pub measure: *mut sift_abi::PgBitmapset,
    pub combined: *mut sift_abi::PgBitmapset,
    pub clauses: *mut PgList,
}
pub fn read_columns(
    rel: PlanRelOpt<'_>,
    index: PlanIndexOpt<'_>,
    quals: Expr<'_>,
    attno: i64,
) -> Result<ReadColumnsResult, SiftError> {
    let rl = rel.as_ptr();
    let low = i64::from(consts::FIRST_LOW_INVALID_HEAP_ATT);
    let rid = field!(&rl.cast(), RelOptInfo, relid) as u64;
    let bri = child!(&rl.cast(), RelOptInfo, baserestrictinfo).as_ptr();
    let rtg = child!(&rl.cast(), RelOptInfo, reltarget).as_ptr();
    let mut f = if attno > 0 { pg::bms_singleton(attno - low)? } else { ptr::null_mut() };
    for ri in crate::plan::host::client::list_ptrs(bri) {
        let vs = pg::ast_varattnos(child!(&ri, RestrictInfo, clause).as_ptr(), rid)?;
        f = pg::bms_add_members(f, vs)?;
    }
    let m = pg::ast_varattnos(child!(&rtg, PathTarget, exprs).as_ptr(), rid)?;
    let m2 = if attno > 0 {
        let mc = pg::bms_copy(m)?;
        pg::bms_add_member(mc, attno - low)?
    } else {
        m
    };
    let bq =
        crate::plan::qual::batch::bq_pg_clauses(opt_abi(index), unsafe { PgListRef::from_raw(quals.as_ptr().cast()) })?;
    Ok(ReadColumnsResult { filter: f.cast(), measure: m.cast(), combined: m2.cast(), clauses: bq.as_ptr().cast() })
}
pub fn compatible_types(left: Expr<'_>, right: Expr<'_>) -> Result<u64, SiftError> {
    let t0 = pg::expression_info(left.as_ptr().cast())?;
    let t1 = pg::expression_info(right.as_ptr().cast())?;
    Ok(u64::from(t0.ty == t1.ty || crate::plan::host::inlines::sift_int_pair(t0.ty, t1.ty)))
}
pub use crate::ile::util::node_hash_impl as node_hash;
pub fn cardinality_leaf(column: i64, index_id: u64) -> Result<i64, SiftError> {
    Ok(i64::from(util::rel_card_leaf_impl(index_id as u32, column as i32)?))
}
pub fn table_lead(relid: u64) -> Result<i64, SiftError> {
    Ok(unsafe { pg_try_call(|| (sift_agg_table_lead((relid) as u32)) as i64 as u64) }? as i64)
}
pub fn may_own(access_method: u64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_store_ops_may_own(access_method as u32, false)))
}
pub fn address_fraction(index_id: u64) -> Result<f64, SiftError> {
    sift_agg_index_addr_frac(index_id as u32)
}
pub fn note_qual_estimate(count: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_stat_add(25, count as i64)?;
    Ok(())
}
pub fn base_clauses<'a>(
    index: PlanIndexOpt<'a>,
    quals: PgListRef<'a, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    crate::plan::qual::batch::bq_pg_clauses(opt_abi(index), quals)
}
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::plan::fields::child;
use crate::plan::fields::field;

use sift_pg_sys::pg as pg_type;
