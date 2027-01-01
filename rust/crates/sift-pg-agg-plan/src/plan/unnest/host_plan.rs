use crate::ile::keys_src::{rel_sources, sift_agg_plan_bind};
use crate::ile::unique_key::{UniqueIndexKey, rel_unique_on_impl};
use crate::ile::util::rel_card_view_impl;
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt, node_ptr};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{CSiftAggKey, CSiftAggPgIn, CSiftAggPgItem, SVD_PG_EXPR, pgexpr_item_zero};
use crate::plan::cost::model::SiftCardStatsView;
use crate::plan::host::client::{fd_get, fd_set_ptr, field_pointer, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::pb::core::plan_fact_ok_rs;
use crate::plan::rewrites::plan_paths::add_join_path_impl;
use crate::plan::unnest::host::{UNNEST_TAG_LIST as TAG_LIST, requests};
use crate::plan::unnest::host::{list_first, list_len, mcxt_pfree, node_inspect};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::{CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
impl CAggPlan {
    fn store_ops(&self) -> Option<&CSiftStoreOps> {
        // SAFETY: a plan has no store or the operations of its store, which are static.
        unsafe { self.ops.cast::<CSiftStoreOps>().as_ref() }
    }
    fn json_feature(&self, bit: u32) -> bool {
        (crate::plan::host::inspect::features(self.ops.cast()).json as u32 >> bit) & 1 != 0
    }
    pub fn has_jsonb(&self) -> bool {
        self.store_ops().is_some_and(|ops| !ops.jsonb.is_null())
    }
    pub fn jb_row_quals(&self) -> bool {
        self.json_feature(10)
    }
    pub fn jb_unnest_keys(&self) -> bool {
        self.json_feature(5)
    }
    pub fn jb_exact_values(&self) -> bool {
        self.json_feature(0)
    }
    pub fn jb_unnest_raise_rows(&self) -> bool {
        self.json_feature(3)
    }
    pub fn jb_streams(&self) -> bool {
        self.json_feature(11)
    }
    pub fn jb_where_flags(&self) -> bool {
        self.json_feature(12)
    }
    pub fn has_float8_paths_bounded(&self) -> bool {
        self.store_ops().is_some_and(|ops| !ops.zone.is_null()) && self.json_feature(13)
    }
}
pub(crate) fn root_info(root: PlanRootOpt<'_>) -> Result<requests::PlannerInfo, SiftError> {
    super::host::planner_info(crate::pg::opt_abi(root))
}
pub fn extra_having(extra: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let extra = extra.as_ptr();
    if extra.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(field_pointer(extra, FD_GROUPPATHEXTRADATA_HAVINGQUAL))
}
pub fn fact_ok(root: PlanRootOpt<'_>, fact: NodeOpt<'_>) -> Result<bool, SiftError> {
    plan_fact_ok_rs(root, crate::plan::pb::host_ref(crate::plan::pb::typed::<sift_pg_sys::pg::RelOptInfo>(fact)))
}
pub fn plan_add_path(
    p: &mut CAggPlan,
    group_exprs: NodeOpt<'_>,
    having: NodeOpt<'_>,
    startup: f64,
    total: f64,
    rows: f64,
) -> Result<(), SiftError> {
    // SAFETY: `group_exprs` is null or a live expression list and `having` is null or a live expression.
    let (groups, having) =
        unsafe { (PgListRef::from_raw(group_exprs.as_ptr().cast()), PgRef::from_raw(having.as_ptr().cast())) };
    add_join_path_impl(p, groups, having, PgListRef::NIL, startup, total, rows)
}
pub(crate) struct ScanSource {
    ptr: *mut PgNode,
    relid: u32,
    pub is_table: bool,
}
fn source_at(sources: *mut PgNode, index: c_int) -> ScanSource {
    let ptr = inspect::source(sources, index.into());
    let relid = fd_get(ptr, FD_SIFTAGGRELSOURCE_RELOID) as u32;
    ScanSource { ptr, relid, is_table: fd_get(ptr, FD_SIFTAGGRELSOURCE_IS_TABLE) != 0 }
}
fn new_plan(
    root: PlanRootOpt<'_>,
    fact: *mut PgNode,
    input_rel: PlanRelOpt<'_>,
    out_rel: NodeOpt<'_>,
) -> Result<*mut CAggPlan, SiftError> {
    let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
    fd_set_ptr(p, FD_AGGPLAN_ROOT, root.as_ptr());
    fd_set_ptr(p, FD_AGGPLAN_REL, fact);
    fd_set_ptr(p, FD_AGGPLAN_PG_INPUT, input_rel.as_ptr());
    fd_set_ptr(p, FD_AGGPLAN_OUT, out_rel.as_ptr());
    Ok(p.cast())
}
pub(crate) fn for_each_source_plan<F>(
    root: PlanRootOpt<'_>,
    fact: *mut PgNode,
    input_rel: PlanRelOpt<'_>,
    out_rel: NodeOpt<'_>,
    mut precheck: impl FnMut(&ScanSource) -> Result<bool, SiftError>,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(&mut CAggPlan, &ScanSource, *mut PgNode) -> Result<bool, SiftError>,
{
    // SAFETY: `root` and `fact` are live planner inputs for this hook.
    let (sources, nsources) = unsafe {
        rel_sources(sift_pg_base::pg::planner::live(root.as_ptr())?, sift_pg_base::pg::planner::live(fact)?)
    }?;
    for i in 0..nsources as c_int {
        let info = source_at(sources.cast(), i);
        if !precheck(&info)? {
            continue;
        }
        let p = new_plan(root, fact, input_rel, out_rel)?;
        let source: *mut PgNode = node_ptr(invoke::source_open(info.relid.into(), info.is_table.into())?);
        let step = (|| -> Result<bool, SiftError> {
            // SAFETY: `p`, the entry of `sources` and the opened `source` are live for this step.
            let bound = unsafe {
                sift_agg_plan_bind(PgRef::from_raw(p.cast()), info.ptr.cast(), PgRef::from_raw(source.cast()))
            }?;
            if bound {
                // SAFETY: `p` is the plan allocated above, used by nothing else here.
                return f(unsafe { &mut *p }, &info, source);
            }
            Ok(true)
        })();
        let closed = invoke::source_close(source.cast(), info.is_table.into());
        // SAFETY: `p` was allocated by `new_plan` above and is not used after `step` ends.
        let freed = unsafe { mcxt_pfree(p.cast()) };
        let more = step?;
        closed?;
        freed?;
        if !more {
            return Ok(());
        }
    }
    Ok(())
}
pub(crate) use crate::ile::safety::node_may_raise_impl as agg_node_may_raise;
pub fn elem_where_may_raise(ew: PgListRef<'_, sift_pg_sys::pg::Node>) -> Result<bool, SiftError> {
    for q in crate::plan::unnest::host::list_ptrs(ew.as_ptr().cast()) {
        let target = if node_inspect(q)?.tag == TAG_LIST { list_first(q.cast())? } else { q };
        if agg_node_may_raise(target.cast())? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn load_derive_pgexpr(
    spec: &CSiftAggSpec,
    derive_idx: c_int,
    check_list_bounds: bool,
) -> Result<Option<CSiftAggPgItem>, SiftError> {
    if derive_idx < 0 || derive_idx >= spec.nderive {
        return Ok(None);
    }
    let d = &spec.derive[derive_idx as usize];
    if d.kind != SVD_PG_EXPR {
        return Ok(None);
    }
    if check_list_bounds && (d.aux < 0 || d.aux >= i64::from(list_len(spec.pgexpr.cast())?)) {
        return Ok(None);
    }
    let it = pgexpr_item(spec, d)?;
    Ok(Some(it))
}
pub fn throw_errdata(ed: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 12;
    r.arg0 = ed.as_ptr();
    r.execute()?;
    Ok(())
}
pub fn pgexpr_item(spec: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<CSiftAggPgItem, SiftError> {
    let mut item = pgexpr_item_zero();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 1;
    r.arg0 = core::ptr::from_ref(spec).cast_mut().cast();
    r.arg1 = core::ptr::from_ref(d).cast_mut().cast();
    r.arg2 = (&raw mut item).cast();
    r.execute()?;
    Ok(item)
}
pub fn pgexpr_vars(e: NodeOpt<'_>, relid: u32, level: i32) -> Result<(bool, *mut PgNode), SiftError> {
    let mut vars: *mut u8 = core::ptr::null_mut();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 8;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.as_ptr();
    r.arg1 = (&raw mut vars).cast();
    let ok = r.execute()?.u64s[0] != 0;
    Ok((ok, vars.cast()))
}
pub fn pgexpr_renumber(e: NodeOpt<'_>, relid: u32, level: i32, vars: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 9;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.as_ptr();
    r.arg1 = vars.as_ptr();
    Ok(r.execute()?.arg0)
}
pub fn pgexpr_open(
    cx: sift_pg_base::pg::McxtRef<'_>,
    e: *mut PgNode,
    pin: &[CSiftAggPgIn],
) -> Result<*mut PgNode, SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 3;
    r.i32s[1] = pin.len() as i32;
    r.arg0 = cx.as_ptr().cast();
    r.arg2 = e;
    r.arg3 = pin.as_ptr() as *mut PgNode;
    Ok(r.execute()?.arg0)
}
pub(super) fn pgexpr_eval(
    pg: PgRef<'_, sift_abi::handles::SiftAggPgExpr>,
    inputs: &[Option<&CSiftVec>; crate::plan::abi::unnest::SIFT_AGG_MAX_COLS],
    bs: &CSiftBatchSel,
    out: Option<&mut CSiftVxOut>,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = if out.is_some() { 5 } else { 4 };
    r.arg0 = pg.as_ptr().cast();
    r.arg1 = inputs.as_ptr().cast_mut().cast();
    r.arg2 = ptr::from_ref(bs).cast_mut().cast();
    r.arg3 = out.map_or(ptr::null_mut(), |v| ptr::from_mut(v).cast());
    r.execute()?;
    Ok(())
}
pub fn pgexpr_info(
    pg: *mut PgNode,
    set_params: *mut PgNode,
    set_restype: u32,
) -> Result<(i32, *const bool, *const u64), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 10;
    r.arg0 = pg;
    r.arg2 = set_params;
    r.u32s[0] = set_restype;
    let out = r.execute()?;
    Ok((out.i32s[0], out.arg0.cast(), out.arg1.cast()))
}
pub fn clause_bind(quals: *const sift_abi::PgList, spec: &CSiftAggSpec) -> Result<Option<CSiftClause>, SiftError> {
    let mut clause: CSiftClause = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 0;
    r.arg0 = super::host::mcxt_current()?.cast();
    r.arg1 = quals as *mut PgNode;
    r.arg2 = core::ptr::from_ref(spec).cast_mut().cast();
    r.arg3 = (&raw mut clause).cast();
    Ok((r.execute()?.u64s[0] != 0).then_some(clause))
}
pub fn rel_card_view(relid: u32, is_table: bool) -> Result<*const SiftCardStatsView, SiftError> {
    Ok(rel_card_view_impl(relid, is_table)?.cast())
}
pub fn star_dim(star: NodeOpt<'_>, dim_idx: i32) -> Result<*const CSiftStarDim, SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 9;
    r.i32s[1] = dim_idx;
    r.arg0 = star.as_ptr();
    Ok(r.execute()?.arg0.cast())
}
pub fn star_probe(dim: *const CSiftStarDim, pr: *const CSiftStarProbe, out: *mut u32) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 10;
    r.arg0 = dim as *mut PgNode;
    r.arg1 = pr as *mut PgNode;
    r.arg2 = out.cast();
    r.execute()?;
    Ok(())
}
pub fn pipe_run(pipe: *mut CSiftAggPipe, out: *const *mut CSiftVec, bs: *mut CSiftBatchSel) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 3;
    r.arg0 = pipe.cast();
    r.arg1 = out as *mut PgNode;
    r.arg2 = bs.cast();
    r.execute()?;
    Ok(())
}
pub fn pipe_gated(
    pipe: *mut CSiftAggPipe,
    g: *const CSiftAggPipeGate,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 5;
    r.arg0 = pipe.cast();
    r.arg1 = g as *mut PgNode;
    r.arg2 = (cb as *mut u8).cast();
    r.arg3 = arg.as_ptr();
    r.execute()?;
    Ok(())
}
pub fn agg_key_unique_on<T>(rel: PgRef<'_, T>, keys: &[CSiftAggKey]) -> Result<bool, SiftError> {
    // SAFETY: `rel` is a live planner relation and `keys` holds the given number of keys.
    unsafe { rel_unique_on_impl(sift_pg_base::pg::planner::live(rel.as_ptr())?, &UniqueIndexKey::read(keys)) }
}
