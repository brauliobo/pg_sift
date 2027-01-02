use crate::guard::run_ffi;
use crate::pg::{node_ptr, opt_abi, planner_node, planner_oids};
pub use crate::plan::consts::{
    OID_BOOL, OID_DATE, OID_INT4, OID_INT8, OID_JSONB, OID_TEXT, OID_TIMESTAMP, OID_TIMESTAMPTZ,
};
use crate::plan::host::{client, join as join_host, snapshot};
use crate::plan::join::{asof_exec, batch_agg, batch_pipe, hash_exec, lookup_found, push};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{HostRel, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_base::raw_enum;
pub const OID_INT4RANGE: u32 = 3904;
pub use crate::plan::consts::{OID_DATERANGE, OID_TSRANGE, OID_TSTZRANGE};
pub const OID_INT8RANGE: u32 = 3926;
pub use crate::abi::consts::C_COLLATION_OID;
pub use crate::abi::consts::F_JSONB_BUILD_ARRAY_ANY;
pub use crate::abi::consts::SVD_PG_EXPR;
pub use crate::plan::abi::unnest::CSiftAggExistsSplit;
pub use crate::plan::consts::{
    AGG_REFUSE_JOIN as SIFT_AGG_REFUSE_JOIN, F_JSONB_EQ, INDEX_VAR, INNER_VAR, OUTER_VAR, SIFT_AGG_ARM_SINGLE,
    SIFT_AGG_PGX_RELID, SIFT_AGG_XFLAG_VATT_ATTNO as SIFT_AGG_XFLAG_VATT,
};
pub use crate::plan::consts::{SVD_ARITH, SVD_NUM_EXPR};
pub use sift_abi::pg::FIRST_NORMAL_OID;
pub use sift_plan_ir::join_pg_wire_types::{
    CSiftLookupReads, PgCostGucs, SAGG_RCAT_BUDGET, SAGG_RCAT_CHILD_UNAVAIL, SAGG_RCAT_EVAL_ORDER, SAGG_RCAT_SHAPE,
    TEXT_EQUAL_OP,
};
/// C-ABI mirror of `SiftBatchFilter` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchFilter {
    pub node: *mut c_void,
    pub state: *mut c_void,
    pub mask: [u64; SIFT_VEC_WORDS],
}
/// C-ABI mirror of `SiftAggFoundFact` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoundFact {
    pub ops: *const c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
}
/// C-ABI mirror of `SiftAggFoundStats` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggFoundStats {
    pub proofs: u32,
    pub keys: u64,
    pub probes: u64,
    pub why: *const c_char,
}
pub use crate::abi::sift_types::CSiftAggKey;
pub fn mcxt_create_small<'a>(
    parent: PgRef<'a, sift_abi::HostMemCtx>,
    name: &'static CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'a>, SiftError> {
    Ok(sift_pg_base::pg::PgMemCtx::small(unsafe { sift_pg_base::pg::McxtRef::from_raw(parent.as_ptr()) }, name)?)
}
pub fn mcxt_reset(cx: Option<PgRef<'_, sift_abi::HostMemCtx>>) -> Result<(), SiftError> {
    if let Some(c) = cx {
        unsafe { host_mcxt_reset(c.as_ptr()) }?;
    }
    Ok(())
}
pub fn mcxt_delete(cx: Option<PgRef<'_, sift_abi::HostMemCtx>>) -> Result<(), SiftError> {
    if let Some(c) = cx {
        unsafe { host_mcxt_delete(c.as_ptr()) }?;
    }
    Ok(())
}
pub fn pump_pipe_batch<'pg, F>(
    node_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    out: &mut batch_pipe::CSiftPipeBatch,
    mut next_slot: F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<PgRef<'pg, PgNode>>, SiftError>,
{
    let node = node_r.as_ptr().cast::<PgNode>();
    unsafe {
        let ecxt = u64_p(join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?.3.as_ptr());
        let ps1 = join_host::structs::tail::state_exprs(PgRef::from_raw(node.cast()), 0)?;
        batch_pipe::sift_pipe_batch_reset(out);
        while usize::from(out.nrows) < sift_abi::agg::SIFT_VEC_LEN {
            let Some(slot) = next_slot(ecxt)? else { break };
            let slot = slot.as_ptr();
            join_host::set_exprcontext_ecxt_scantuple(ecxt, PgRef::from_raw(slot))?;
            if ps1[1].is_some()
                && crate::plan::host::pg::exec_qual(ps1[1].as_ptr(), node_ptr(ecxt), core::ptr::null_mut())? == 0
            {
                continue;
            }
            let proj = if ps1[2].is_some() { join_host::project(ps1[2])? } else { slot };
            if let Some(proj_r) = PgRef::from_raw(proj.cast()) {
                batch_pipe::pipe_batch_append_slot(out, proj_r)?;
            }
        }
        if out.nrows == 0 {
            return Ok(0);
        }
        batch_pipe::sift_pipe_batch_finalize(out)?;
        Ok(1)
    }
}
#[inline]
pub fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { pg_global::result(f) };
}
#[inline]
pub fn pg_call_ret<T: Copy>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut ret = default;
    unsafe {
        pg_global::result(|| {
            ret = f()?;
            Ok(())
        });
    }
    ret
}
pub use crate::pg::p2u as u64_p;
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::PgSet;
use sift_pg_sys::pg::{Path, RelOptInfo};
pub(crate) fn u64_node<'a, T>(raw: u64) -> Option<PgRef<'a, T>> {
    unsafe { PgRef::from_raw(node_ptr(raw).cast()) }
}
pub(crate) fn u64_live<'a, T>(raw: u64) -> Result<PgRef<'a, T>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(node_ptr(raw).cast::<T>()) }
}
pub(crate) fn u64_list<'a, T>(raw: u64) -> PgListRef<'a, T> {
    unsafe { PgListRef::from_raw(crate::pg::u64_const(raw)) }
}
pub(crate) fn u64_set<'a>(raw: u64) -> PgSet<'a> {
    unsafe { PgSet::from_raw(crate::pg::u64_ptr(raw)) }
}
pub(crate) fn ref_as_node<'a, T, U>(r: &'a T) -> Option<PgRef<'a, U>> {
    unsafe { PgRef::from_raw(ptr::from_ref(r).cast()) }
}
pub(crate) fn switch_mcxt(cx: crate::pg::NodeOpt<'_>) -> sift_pg_base::pg::PgMcxtGuard {
    unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast()) }
}
pub(crate) fn mcxt_as_node<'a>(cx: sift_pg_base::pg::McxtRef<'a>) -> crate::pg::NodeOpt<'a> {
    unsafe { PgRef::from_raw(cx.as_ptr().cast()) }
}
pub(crate) fn current_mcxt<'a>() -> sift_pg_base::pg::McxtRef<'a> {
    unsafe { sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()) }
}
pub(crate) fn ref_cast<'a, T, U>(r: PgRef<'a, T>) -> Option<PgRef<'a, U>> {
    unsafe { PgRef::from_raw(r.as_ptr().cast()) }
}
pub(crate) fn opt_ref_cast<'a, T, U>(r: Option<PgRef<'a, T>>) -> Option<PgRef<'a, U>> {
    unsafe { PgRef::from_raw(r.as_ptr().cast()) }
}
pub(crate) fn list_cast<'a, T, U>(l: PgListRef<'a, T>) -> PgListRef<'a, U> {
    unsafe { PgListRef::from_raw(l.as_ptr().cast()) }
}
pub(crate) fn ref_as_list<'a, T, U>(r: Option<PgRef<'a, T>>) -> PgListRef<'a, U> {
    unsafe { PgListRef::from_raw(r.as_ptr().cast()) }
}
pub(crate) fn cstr_as_node<'a, U>(s: &'a CStr) -> Option<PgRef<'a, U>> {
    unsafe { PgRef::from_raw(s.as_ptr().cast()) }
}
pub(crate) fn slice_as_node<'a, T, U>(s: &'a [T]) -> Option<PgRef<'a, U>> {
    (!s.is_empty()).then(|| unsafe { PgRef::from_raw(s.as_ptr().cast()) }).flatten()
}
pub(crate) fn rel_as_node<'a, U>(r: &'a HostRel) -> Option<PgRef<'a, U>> {
    unsafe { PgRef::from_raw(r.as_ptr().cast()) }
}
pub(crate) fn ref_as_set<'a, T>(r: Option<PgRef<'a, T>>) -> PgSet<'a> {
    unsafe { PgSet::from_raw(r.as_ptr().cast()) }
}
pub(crate) fn dim_probe<'a>(d: &'a CSiftAggJoinDim, k: usize) -> crate::pg::NodeOpt<'a> {
    unsafe { PgRef::from_raw(d.probe[k].cast_mut().cast()) }
}
pub(crate) fn dim_rels<'a>(d: &'a CSiftAggJoinDim) -> PgSet<'a> {
    unsafe { PgSet::from_raw(d.rels.cast()) }
}
pub(crate) fn dim_rel<'a>(d: &CSiftAggJoinDim) -> Result<PgRef<'a, RelOptInfo>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(d.rel) }
}
pub(in crate::plan::join) fn dim_rel_opt<'a>(d: &CSiftAggJoinDim) -> Option<PgRef<'a, RelOptInfo>> {
    unsafe { PgRef::from_raw(d.rel.cast()) }
}
pub(crate) fn dim_path<'a>(d: &CSiftAggJoinDim) -> Option<PgRef<'a, Path>> {
    unsafe { PgRef::from_raw(d.path.cast()) }
}
pub(crate) fn dim_on<'a>(d: &'a CSiftAggJoinDim) -> PgListRef<'a, sift_pg_sys::pg::Node> {
    unsafe { PgListRef::from_raw(d.on.cast()) }
}
pub(crate) fn shape_fact<'a>(sh: &CSiftAggJoinShape) -> Option<PgRef<'a, RelOptInfo>> {
    unsafe { PgRef::from_raw(sh.fact.cast()) }
}
pub use crate::pg::u64_const as pc_u64;
pub use crate::pg::u64_ptr as p_u64;
pub use crate::plan::scope::pg::{
    bms_add, bms_copy, bms_del, bms_free, bms_intersect, bms_is_subset, bms_overlap, bms_union, lappend as list_append,
    list_concat, list_concat_copy, list_free, list_member, list_member_oid,
};
pub use join_host::bms_singleton;
pub(crate) use join_host::list_append_unique_ptr;
pub fn list_make_ints(items: &[i32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = items.iter().map(|&x| x as i64 as u64).collect();
    join_host::complex::make_ints(&vals).map(|v| u64_p(v.as_ptr()))
}
pub(crate) fn bms_members(bms: client::Bitmap) -> Vec<u32> {
    core::iter::successors(Some(bms.next(-1)), |&i| (i >= 0).then(|| bms.next(i)))
        .take_while(|&i| i >= 0)
        .map(|i| i as u32)
        .collect()
}
pub fn bms_from_u32s(ids: &[u32]) -> Result<Option<PgRef<'_, sift_abi::PgBitmapset>>, SiftError> {
    let vals: Vec<u64> = ids.iter().map(|&x| u64::from(x)).collect();
    join_host::complex::make_bitmap(&vals).map(opt_ref_cast)
}
pub fn pg_node_to_string(n: u64) -> Result<String, SiftError> {
    let p = join_host::node_string(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(n))))?;
    if p.is_null() {
        return Ok(String::new());
    }
    let s = unsafe { CStr::from_ptr(p.cast::<c_char>()) }.to_string_lossy().into_owned();
    crate::plan::host::pg::free(p)?;
    Ok(s)
}
pub fn pg_expr_type_mod_coll(n: Option<PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<(u32, i32, u32), SiftError> {
    let o = join_host::structs::expression_type(n)?;
    Ok((o[0] as u32, o[1] as i64 as i32, o[2] as u32))
}
pub fn pg_var_info(
    v: Option<PgRef<'_, sift_pg_sys::pg::Var>>,
) -> Result<(u32, i16, u32, u32, i32, u32, bool), SiftError> {
    let o = join_host::structs::variable(v)?;
    Ok((
        o[0] as u32,
        (o[0] >> 32) as i32 as i16,
        o[1] as u32,
        (o[1] >> 32) as u32,
        o[2] as i32,
        (o[2] >> 32) as u32,
        o[3] != 0,
    ))
}
pub use sift_pg_base::guard::opt_cstr;
pub fn pg_cost_gucs() -> Result<PgCostGucs, SiftError> {
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
    Ok(PgCostGucs {
        seq_page_cost: g0.seq_cost,
        cpu_tuple_cost: g0.tuple_cost,
        cpu_operator_cost: g0.operator_cost,
        cpu_index_tuple_cost: g0.index_cost,
        disable_cost: g6.disable_cost,
        enable_sort: (g6.flags & 1) != 0,
        enable_hashjoin: ((g0.flags >> 11) & 1) != 0,
        enable_mergejoin: ((g6.flags >> 1) & 1) != 0,
        enable_nestloop: ((g0.flags >> 8) & 1) != 0,
        sift_enable_agg: (g0.flags & 1) != 0,
        sift_planning_without_sift_agg: ((g0.flags >> 6) & 1) != 0,
        max_parallel_workers_per_gather: g0.max_workers as i32,
        blcksz: g0.block_size as u32,
    })
}
pub use sift_pg_base::pg::mcxt::pg_own_box;
pub(super) fn start_child<'pg>(
    node: PgRef<'pg, sift_pg_sys::pg::Node>,
    plans: Option<PgRef<'pg, PgNode>>,
    estate: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    flags: i32,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    let child = crate::plan::host::pg::init_node(
        client::list_node(plans.as_ptr().cast(), 0).cast(),
        opt_abi(estate).as_ptr(),
        i64::from(flags),
    )?;
    unsafe {
        let child = PgRef::from_raw(child).ok_or_else(|| SiftError::invariant("missing join child state"))?;
        let states = join_host::complex::make_list(&[u64_p(child.as_ptr())])?.as_ptr().cast::<PgNode>();
        join_host::structs::tail::update_state(planner_node(&node.as_ptr().cast()), PgRef::from_raw(states.cast()), 1)?;
        Ok(child)
    }
}
pub fn pg_drop_owned_slot(slot: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    if let Some(slot) = slot {
        crate::plan::host::pg::drop_owned(slot.as_ptr())?;
    }
    Ok(())
}
#[derive(Debug)]
pub enum ScanOutput<'pg> {
    Done,
    Tuple(PgRef<'pg, PgNode>),
    ParallelBytes(usize),
}
impl<'pg> From<Option<PgRef<'pg, PgNode>>> for ScanOutput<'pg> {
    fn from(slot: Option<PgRef<'pg, PgNode>>) -> Self {
        slot.map_or(Self::Done, Self::Tuple)
    }
}
pub fn cscan_end_owned<'pg, T, F>(
    node_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    cleanup: F,
) -> Result<ScanOutput<'pg>, SiftError>
where
    F: FnOnce(Option<PgRef<'pg, sift_pg_sys::pg::Node>>, &mut T) -> Result<Option<PgRef<'pg, PgNode>>, SiftError>,
{
    let node: *mut PgNode = node_r.as_ptr().cast();
    let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
    let (st, scan_slot) = unsafe { (cs[2].cast::<T>().as_mut(), PgRef::from_raw(cs[0].cast())) };
    if let Some(st) = st {
        let slot = cleanup(scan_slot, st)?;
        join_host::structs::tail::update_state(planner_node(&node.cast()), None, 2)?[0];
        pg_drop_owned_slot(slot)?;
    }
    Ok(ScanOutput::Done)
}
raw_enum!(JoinScan { Hash = 0, Asof = 1, Aggregate = 2, Push = 3 });
raw_enum!(JoinScanStep { Begin = 1, Next = 2, End = 3, Rescan = 4, Explain = 5, EstimateParallel = 6, InitParallel = 7, ReinitParallel = 8, AttachWorker = 9, Shutdown = 10 });
raw_enum!(JoinCallback { BuildParallel = 4, WalkExpression = 16, WalkLookupReads = 17 });
pub unsafe extern "C" fn sift_rs_join_cscan_plan(
    kind: u32,
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    clauses: *mut PgList,
    custom_plans: *mut PgList,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            type PlanPathFn = for<'pg> fn(
                PgRef<'pg, sift_pg_sys::pg::Node>,
                Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
                PgRef<'pg, sift_pg_sys::pg::Node>,
                PgListRef<'pg, sift_pg_sys::pg::Node>,
                PgListRef<'pg, sift_pg_sys::pg::Node>,
                PgListRef<'pg, sift_pg_sys::pg::Node>,
            ) -> Result<Option<PgRef<'pg, PgNode>>, SiftError>;
            let f: Option<PlanPathFn> = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => Some(hash_exec::join_plan_path),
                Some(JoinScan::Asof) => Some(asof_exec::asof_plan_path),
                Some(JoinScan::Aggregate) => Some(batch_agg::bagg_plan_path),
                Some(JoinScan::Push) => Some(push::exec::push_plan_path),
                _ => None,
            };
            let plan = match (f, PgRef::from_raw(root.cast()), PgRef::from_raw(best.cast())) {
                (Some(f), Some(rr), Some(br)) => f(
                    rr,
                    PgRef::from_raw(rel.cast()),
                    br,
                    PgListRef::from_raw(tlist.cast()),
                    PgListRef::from_raw(clauses.cast()),
                    PgListRef::from_raw(custom_plans.cast()),
                )?,
                _ => None,
            };
            if !out.is_null() {
                *out = plan.as_ptr().cast();
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_join_cscan_exec(
    kind: u32,
    op: u32,
    node: *mut c_void,
    a: *mut c_void,
    b: *mut c_void,
    flags: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let Some(nr) = PgRef::from_raw(node.cast()) else {
                sift_pg_base::guard::write_opt(out, ptr::null_mut());
                return Ok(());
            };
            let (pa, pb) = (PgRef::from_raw(a.cast()), PgRef::from_raw(b.cast()));
            let Some(op) = JoinScanStep::from_raw(op) else {
                return Err(SiftError::invariant(format!("unknown join scan step {op}")));
            };
            let val = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => hash_exec::join_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Asof) => asof_exec::exec::asof_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Aggregate) => batch_agg::exec::bagg_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Push) => push::exec::push_cscan_exec(op, nr, pa, pb, flags)?,
                _ => ScanOutput::Done,
            };
            sift_pg_base::guard::write_opt(
                out,
                match val {
                    ScanOutput::Done => ptr::null_mut(),
                    ScanOutput::Tuple(p) => p.as_ptr().cast(),
                    ScanOutput::ParallelBytes(bytes) => ptr::without_provenance_mut(bytes),
                },
            );
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_join_cb_dispatch(
    kind: u32,
    ctx: *mut c_void,
    a: *mut c_void,
    b: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let val = match JoinCallback::from_raw(kind) {
                Some(JoinCallback::BuildParallel) => {
                    hash_exec::cb_jpar_build(&mut *ctx.cast(), !a.is_null(), &mut *b.cast())?;
                    0
                }
                Some(JoinCallback::WalkExpression) => (*ctx.cast::<ExprCallback<'_>>()).step(u64_p(a))?,
                Some(JoinCallback::WalkLookupReads) => {
                    if let Some(ps_r) = PgRef::from_raw(a.cast()) {
                        lookup_found::cb_lookup_reads_walk(&mut *ctx.cast(), ps_r)?
                    } else {
                        0
                    }
                }
                _ => 0,
            };
            sift_pg_base::guard::write_opt(out, val);
            Ok(())
        })
    }
}
pub trait ExprWalk {
    fn step(&mut self, n: u64) -> Result<bool, SiftError>;
}
pub trait ExprMutate {
    fn step(&mut self, n: u64) -> Result<u64, SiftError>;
}
pub(crate) enum ExprCallback<'a> {
    Walk(&'a mut dyn ExprWalk),
    Mutate(&'a mut dyn ExprMutate),
}
pub(crate) unsafe extern "C" fn mutate_node(n: *mut PgNode, ctx: *mut PgNode) -> *mut PgNode {
    pg_call_ret(ptr::null_mut(), || unsafe { (*ctx.cast::<ExprCallback<'_>>()).step(u64_p(n)).map(node_ptr) })
}
impl ExprCallback<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        match self {
            Self::Walk(ctx) => ctx.step(n).map(u64::from),
            Self::Mutate(ctx) => ctx.step(n),
        }
    }
}
pub fn pg_strip_relabel(n: u64) -> Result<u64, SiftError> {
    Ok(unsafe { sift_pg_base::pg::ast::strip_relabel(crate::pg::u64_ptr(n)) } as u64)
}
pub fn list_nth_oid(l: PgOidList<'_>, idx: usize) -> Result<u32, SiftError> {
    Ok(client::list_oid(planner_oids(&(l.as_ptr() as *mut PgNode)), idx as i64) as u32)
}
