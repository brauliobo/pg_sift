use crate::ile::keys_src::{rel_sources, sift_agg_plan_bind};
use crate::ile::unique_key::{UniqueIndexKey, rel_unique_on_impl};
use crate::plan::unnest::host::{TAG_LIST, list_first, list_len, list_ptrs, mcxt_pfree, node_inspect, requests};
use crate::plan::unnest::{NodeList, PlanResult};
use sift_host::SiftError;

use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{CSiftAggKey, CSiftAggPgIn, CSiftAggPgItem, SVD_PG_EXPR, pgexpr_item_zero};

use crate::plan::host::client::{fd_get, fd_set_ptr, field_pointer, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg};
use crate::plan::pb::core::plan_fact_ok_rs;
use crate::plan::rewrites::plan_paths::add_join_path_impl;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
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
pub(crate) fn root_info(root: PlanRootOpt<'_>) -> PlanResult<requests::PlannerInfo> {
    super::host::planner_info(crate::pg::opt_abi(root))
}
pub fn extra_having<'un>(extra: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    let extra = extra.as_ptr();
    if extra.is_null() {
        return Ok(None);
    }
    Ok(unsafe { PgRef::from_raw(field_pointer(extra, FD_GROUPPATHEXTRADATA_HAVINGQUAL)) })
}
pub fn fact_ok(root: PlanRootOpt<'_>, fact: NodeOpt<'_>) -> PlanResult<bool> {
    plan_fact_ok_rs(root, crate::plan::pb::host_ref(crate::plan::pb::typed::<sift_pg_sys::pg::RelOptInfo>(fact)))
}
pub fn plan_add_path(
    p: &mut CAggPlan,
    group_exprs: NodeOpt<'_>,
    having: NodeOpt<'_>,
    startup: f64,
    total: f64,
    rows: f64,
) -> PlanResult<()> {
    // SAFETY: `group_exprs` is null or a live expression list and `having` is null or a live expression.
    let (groups, having) = unsafe { (PgListRef::from_raw(group_exprs.as_ptr().cast()), having) };
    add_join_path_impl(p, groups, crate::pg::tagged(having), PgListRef::NIL, startup, total, rows)
}
pub(crate) struct ScanSource {
    ptr: *mut PgNode,
    relid: u32,
    pub is_table: bool,
}
fn source_at(sources: NodeOpt<'_>, index: c_int) -> ScanSource {
    let ptr = inspect::source(sources.as_ptr(), index.into());
    let relid = fd_get(ptr, FD_SIFTAGGRELSOURCE_RELOID) as u32;
    ScanSource { ptr, relid, is_table: fd_get(ptr, FD_SIFTAGGRELSOURCE_IS_TABLE) != 0 }
}
fn new_plan<'un>(
    root: PlanRootOpt<'un>,
    fact: NodeOpt<'un>,
    input_rel: PlanRelOpt<'un>,
    out_rel: NodeOpt<'un>,
) -> PlanResult<PgRef<'un, CAggPlan>> {
    let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
    fd_set_ptr(p, FD_AGGPLAN_ROOT, root.as_ptr());
    fd_set_ptr(p, FD_AGGPLAN_REL, fact.as_ptr());
    fd_set_ptr(p, FD_AGGPLAN_PG_INPUT, input_rel.as_ptr());
    fd_set_ptr(p, FD_AGGPLAN_OUT, out_rel.as_ptr());
    unsafe { sift_pg_base::pg::planner::live(p) }
}
pub(crate) fn for_each_source_plan<F>(
    root: PlanRootOpt<'_>,
    fact: NodeOpt<'_>,
    input_rel: PlanRelOpt<'_>,
    out_rel: NodeOpt<'_>,
    mut precheck: impl FnMut(&ScanSource) -> PlanResult<bool>,
    mut f: F,
) -> PlanResult<()>
where
    F: FnMut(&mut CAggPlan, &ScanSource, NodeOpt<'_>) -> PlanResult<bool>,
{
    // SAFETY: `root` and `fact` are live planner inputs for this hook.
    let (sources, nsources) = unsafe {
        rel_sources(sift_pg_base::pg::planner::live(root.as_ptr())?, sift_pg_base::pg::planner::live(fact.as_ptr())?)
    }?;
    for i in 0..nsources as c_int {
        let info = source_at(unsafe { PgRef::from_raw(sources.cast()) }, i);
        if !precheck(&info)? {
            continue;
        }
        let p = new_plan(root, fact, input_rel, out_rel)?;
        let source: *mut PgNode = pg::open_scan_source(info.relid, info.is_table)?;
        let step = (|| -> PlanResult<bool> {
            // SAFETY: `p`, the entry of `sources` and the opened `source` are live for this step.
            let bound = unsafe {
                sift_agg_plan_bind(PgRef::from_raw(p.as_ptr().cast()), info.ptr.cast(), PgRef::from_raw(source.cast()))
            }?;
            if bound {
                // SAFETY: `p` is the plan allocated above, used by nothing else here.
                return f(unsafe { &mut *p.as_ptr() }, &info, unsafe { PgRef::from_raw(source) });
            }
            Ok(true)
        })();
        let closed = pg::close_scan_source(source, info.is_table);
        // SAFETY: `p` was allocated by `new_plan` above and is not used after `step` ends.
        let freed = unsafe { mcxt_pfree(PgRef::from_raw(p.as_ptr().cast())) };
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
pub fn elem_where_may_raise(ew: PgListRef<'_, sift_pg_sys::pg::Node>) -> PlanResult<bool> {
    for q in list_ptrs(ew.as_ptr().cast()) {
        let target = if node_inspect(unsafe { PgRef::from_raw(q) })?.tag == TAG_LIST {
            list_first(unsafe { PgRef::from_raw(q.cast()) })?.as_ptr()
        } else {
            q
        };
        if agg_node_may_raise(crate::pg::planner_node(&target.cast()))? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn load_derive_pgexpr(
    spec: &CSiftAggSpec,
    derive_idx: c_int,
    check_list_bounds: bool,
) -> PlanResult<Option<CSiftAggPgItem>> {
    if derive_idx < 0 || derive_idx >= spec.nderive {
        return Ok(None);
    }
    let d = &spec.derive[derive_idx as usize];
    if d.kind != SVD_PG_EXPR {
        return Ok(None);
    }
    if check_list_bounds && (d.aux < 0 || d.aux >= i64::from(list_len(unsafe { PgRef::from_raw(spec.pgexpr.cast()) })?))
    {
        return Ok(None);
    }
    let it = pgexpr_item(spec, d)?;
    Ok(Some(it))
}
pub fn throw_errdata(ed: NodeOpt<'_>) -> PlanResult<()> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 12;
    r.arg0 = ed.as_ptr();
    r.execute()?;
    Ok(())
}
pub fn pgexpr_item(spec: &CSiftAggSpec, d: &CSiftAggDerive) -> PlanResult<CSiftAggPgItem> {
    let mut item = pgexpr_item_zero();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 1;
    r.arg0 = core::ptr::from_ref(spec).cast_mut().cast();
    r.arg1 = core::ptr::from_ref(d).cast_mut().cast();
    r.arg2 = (&raw mut item).cast();
    r.execute()?;
    Ok(item)
}
pub fn pgexpr_vars<'un>(e: NodeOpt<'un>, relid: u32, level: i32) -> PlanResult<(bool, NodeOpt<'un>)> {
    let mut vars: *mut u8 = core::ptr::null_mut();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 8;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.as_ptr();
    r.arg1 = (&raw mut vars).cast();
    let ok = r.execute()?.u64s[0] != 0;
    Ok((ok, unsafe { PgRef::from_raw(vars.cast()) }))
}
pub fn pgexpr_renumber<'un>(e: NodeOpt<'un>, relid: u32, level: i32, vars: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 9;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.as_ptr();
    r.arg1 = vars.as_ptr();
    Ok(unsafe { PgRef::from_raw(r.execute()?.arg0) })
}
pub fn pgexpr_open<'un>(
    cx: sift_pg_base::pg::McxtRef<'un>,
    e: NodeOpt<'un>,
    pin: &[CSiftAggPgIn],
) -> PlanResult<NodeOpt<'un>> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 3;
    r.i32s[1] = pin.len() as i32;
    r.arg0 = cx.as_ptr().cast();
    r.arg2 = e.as_ptr();
    r.arg3 = pin.as_ptr() as *mut PgNode;
    Ok(unsafe { PgRef::from_raw(r.execute()?.arg0) })
}
pub(super) fn pgexpr_eval(
    pg: PgRef<'_, sift_abi::handles::SiftAggPgExpr>,
    inputs: &[Option<&CSiftVec>; crate::plan::abi::unnest::SIFT_AGG_MAX_COLS],
    bs: &CSiftBatchSel,
    out: Option<&mut CSiftVxOut>,
) -> PlanResult<()> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = if out.is_some() { 5 } else { 4 };
    r.arg0 = pg.as_ptr().cast();
    r.arg1 = inputs.as_ptr().cast_mut().cast();
    r.arg2 = ptr::from_ref(bs).cast_mut().cast();
    r.arg3 = out.map_or(ptr::null_mut(), |v| ptr::from_mut(v).cast());
    r.execute()?;
    Ok(())
}
pub fn pgexpr_info<'un>(
    pg: NodeOpt<'un>,
    set_params: NodeOpt<'un>,
    set_restype: u32,
) -> PlanResult<(i32, Option<PgRef<'un, bool>>, Option<PgRef<'un, u64>>)> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 10;
    r.arg0 = pg.as_ptr();
    r.arg2 = set_params.as_ptr();
    r.u32s[0] = set_restype;
    let out = r.execute()?;
    unsafe { Ok((out.i32s[0], PgRef::from_raw(out.arg0.cast()), PgRef::from_raw(out.arg1.cast()))) }
}
pub fn clause_bind(quals: NodeList<'_>, spec: &CSiftAggSpec) -> PlanResult<Option<CSiftClause>> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    let cx = unsafe { McxtRef::from_raw(super::host::mcxt_current()?.as_ptr()) };
    crate::plan::qual::clause::bind_existing(cx, quals, spec)
}
pub fn star_dim<'un>(star: NodeOpt<'un>, dim_idx: i32) -> PlanResult<Option<PgRef<'un, CSiftStarDim>>> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 9;
    r.i32s[1] = dim_idx;
    r.arg0 = star.as_ptr();
    Ok(unsafe { PgRef::from_raw(r.execute()?.arg0.cast()) })
}
pub fn star_probe<'star>(
    dim: Option<PgRef<'star, CSiftStarDim>>,
    pr: &CSiftStarProbe,
    out: &mut [u32],
) -> PlanResult<()> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 10;
    r.arg0 = dim.as_ptr().cast();
    r.arg1 = core::ptr::from_ref(pr).cast_mut().cast();
    r.arg2 = out.as_mut_ptr().cast();
    r.execute()?;
    Ok(())
}
pub fn pipe_run(
    pipe: Option<PgRef<'_, CSiftAggPipe>>,
    out: &[Option<PgRef<'_, core::mem::MaybeUninit<CSiftVec>>>],
    bs: &mut CSiftBatchSel,
) -> PlanResult<()> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 3;
    r.arg0 = pipe.as_ptr().cast();
    r.arg1 = out.as_ptr() as *mut PgNode;
    r.arg2 = core::ptr::from_mut(bs).cast();
    r.execute()?;
    Ok(())
}
crate::plan::host::pg::pg_direct!(pub pipe_gated(
    pipe: Option<PgRef<'_, CSiftAggPipe>>,
    g: &CSiftAggPipeGate,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: NodeOpt<'_>
) -> () => crate::plan::host::exec::runtime::sift_agg_pipe_gated(pipe.as_ptr().cast(), core::ptr::from_ref(g).cast(), cb, arg.as_ptr().cast()));
pub fn agg_key_unique_on<T>(rel: PgRef<'_, T>, keys: &[CSiftAggKey]) -> PlanResult<bool> {
    // SAFETY: `rel` is a live planner relation and `keys` holds the given number of keys.
    unsafe { rel_unique_on_impl(sift_pg_base::pg::planner::live(rel.as_ptr())?, &UniqueIndexKey::read(keys)) }
}
