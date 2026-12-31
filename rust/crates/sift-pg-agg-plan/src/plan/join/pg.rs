use crate::guard::run_ffi;
pub use crate::plan::consts::{
    OID_BOOL, OID_DATE, OID_INT4, OID_INT8, OID_JSONB, OID_TEXT, OID_TIMESTAMP, OID_TIMESTAMPTZ,
};
use crate::plan::host::{client, join as join_host, snapshot};
use crate::plan::join::{asof_exec, batch_agg, batch_pipe, hash_exec, lookup_found, push, shared_dim};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{HostRel, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
pub fn mcxt_create_small(
    parent: sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostMemCtx>,
    name: &'static CStr,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_pg_base::pg::mcxt::mcxt_create_small(parent.as_ptr(), name) }?.cast())
}
pub fn mcxt_reset(cx: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostMemCtx>>) -> Result<(), SiftError> {
    if let Some(c) = cx {
        unsafe { host_mcxt_reset(c.as_ptr()) }?;
    }
    Ok(())
}
pub fn mcxt_delete(cx: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostMemCtx>>) -> Result<(), SiftError> {
    if let Some(c) = cx {
        unsafe { host_mcxt_delete(c.as_ptr()) }?;
    }
    Ok(())
}
pub fn pump_pipe_batch<F>(
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    out: &mut batch_pipe::CSiftPipeBatch,
    mut next_slot: F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<*mut PgNode, SiftError>,
{
    let node = node_r.as_ptr().cast::<PgNode>();
    unsafe {
        let ecxt = u64_p(join_host::structs::tail::plan_state(node)?.3);
        let ps1 = join_host::structs::tail::state_exprs(node, 0)?;
        batch_pipe::sift_pipe_batch_reset(out);
        while usize::from(out.nrows) < sift_abi::agg::SIFT_VEC_LEN {
            let slot = next_slot(ecxt)?;
            if slot.is_null() {
                break;
            }
            join_host::set_exprcontext_ecxt_scantuple(ecxt, slot)?;
            if !ps1[1].is_null() && join_host::eval_qual(ps1[1], ecxt)? == 0 {
                continue;
            }
            let proj = if !ps1[2].is_null() { join_host::project(ps1[2])? } else { slot };
            if let Some(proj_r) = sift_pg_base::pg::borrow::PgRef::from_raw(proj.cast()) {
                batch_pipe::pipe_batch_append_slot(out, proj_r)?;
            }
        }
        if out.nrows == 0 {
            return Ok(0);
        }
        batch_pipe::sift_pipe_batch_finalize(out);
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
#[inline]
pub fn u64_pm<T>(p: *mut T) -> u64 {
    u64_p(p)
}
pub use crate::pg::u64_const as pc_u64;
pub use crate::pg::u64_ptr as p_u64;
pub use crate::plan::scope::pg::{
    bms_add, bms_copy, bms_del, bms_equal, bms_free, bms_intersect, bms_is_subset, bms_overlap, bms_union,
    lappend as list_append, lappend_int as list_append_int, list_concat, list_concat_copy, list_copy, list_free,
    list_member, list_member_oid, list_member_ptr,
};
pub use join_host::{bms_singleton, list_append_unique_ptr, list_concat_unique_ptr};
pub fn list_make_ints(items: &[i32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = items.iter().map(|&x| x as i64 as u64).collect();
    join_host::complex::make_ints(&vals).map(|v| u64_p(v[0]))
}
pub fn bms_members(bms: *mut PgNode) -> Result<Vec<u32>, SiftError> {
    Ok(crate::plan::bridge::pg_ast::bms_members(sift_plan_ir::pg_ast::PgPtr::new(bms.cast())))
}
pub fn unpack_cscan_args(
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    a_r: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    b_r: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
) -> (*mut PgNode, *mut PgNode, *mut PgNode) {
    (
        node_r.as_ptr().cast::<PgNode>(),
        a_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>()),
        b_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>()),
    )
}
pub fn bms_from_u32s(ids: &[u32]) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let vals: Vec<u64> = ids.iter().map(|&x| u64::from(x)).collect();
    join_host::complex::make_bitmap(&vals).map(|v| v[0].cast())
}
pub fn pg_copy_object(n: *mut PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    join_host::copy(n).map(|v| u64_p(v[0]))
}
pub fn pg_node_to_string(n: u64) -> Result<String, SiftError> {
    let p = join_host::node_string(crate::pg::node_ptr(n))?;
    if p.is_null() {
        return Ok(String::new());
    }
    let s = unsafe { CStr::from_ptr(p.cast::<c_char>()) }.to_string_lossy().into_owned();
    join_host::free(p)?;
    Ok(s)
}
pub fn pg_expr_type_mod_coll(n: *mut PgNode) -> Result<(u32, i32, u32), SiftError> {
    let o = join_host::structs::expression_type(n)?;
    Ok((o[0] as u32, o[1] as i64 as i32, o[2] as u32))
}
pub fn pg_var_info(v: *const PgNode) -> Result<(u32, i16, u32, u32, i32, u32, bool), SiftError> {
    let o = join_host::structs::variable(v.cast_mut())?;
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
        planner_epoch: g6.flags >> 32,
    })
}
pub use sift_pg_base::pg::mcxt::pg_own_box;
pub fn pg_drop_owned_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    if !slot.is_null() {
        crate::plan::host::pg::drop_owned(slot.cast())?;
    }
    Ok(())
}
pub fn cscan_end_owned<T, F>(
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    cleanup: F,
) -> Result<*mut PgNode, SiftError>
where
    F: FnOnce(
        Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
        &mut T,
    ) -> Result<*mut PgNode, SiftError>,
{
    let node: *mut PgNode = node_r.as_ptr().cast();
    let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
    let (st, scan_slot) =
        unsafe { (cs[2].cast::<T>().as_mut(), sift_pg_base::pg::borrow::PgRef::from_raw(cs[0].cast())) };
    if let Some(st) = st {
        let slot = cleanup(scan_slot, st)?;
        join_host::structs::tail::update_state(node, ptr::null_mut(), 2)?[0];
        pg_drop_owned_slot(slot.cast())?;
    }
    Ok(ptr::null_mut())
}
raw_enum!(JoinScan { Hash = 0, Asof = 1, Aggregate = 2, Push = 3 });
raw_enum!(JoinScanStep { Begin = 1, Next = 2, End = 3, Rescan = 4, Explain = 5, EstimateParallel = 6, InitParallel = 7, ReinitParallel = 8, AttachWorker = 9, Shutdown = 10 });
raw_enum!(JoinCallback { FilterPair = 3, BuildParallel = 4, NextAsofBatch = 5, RetainAsofRow = 6, NextPushedRow = 7, NextJoinBatch = 8, ResetJoinBatch = 9, NextAggregateBatch = 10, ResetAggregateBatch = 11, ResetPlanRelations = 12, ForgetBatchFilter = 13, ForgetSharedDimension = 14, MutateExpression = 15, WalkExpression = 16, WalkLookupReads = 17 });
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
            let (r, rl, b, tl, cl, cp) = (
                root.cast::<c_void>(),
                rel,
                best,
                (tlist).cast::<c_void>(),
                clauses.cast::<c_void>(),
                (custom_plans).cast::<c_void>(),
            );
            type PlanPathFn = fn(
                sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
                Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
                sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
                sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
                sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
                sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
            ) -> Result<*mut PgNode, SiftError>;
            let f: Option<PlanPathFn> = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => Some(hash_exec::join_plan_path),
                Some(JoinScan::Asof) => Some(asof_exec::asof_plan_path),
                Some(JoinScan::Aggregate) => Some(batch_agg::bagg_plan_path),
                Some(JoinScan::Push) => Some(push::exec::push_plan_path),
                _ => None,
            };
            let plan = match (
                f,
                sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(b.cast()),
            ) {
                (Some(f), Some(rr), Some(br)) => f(
                    rr,
                    sift_pg_base::pg::borrow::PgRef::from_raw(rl.cast()),
                    br,
                    sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()),
                    sift_pg_base::pg::borrow::PgListRef::from_raw(cl.cast()),
                    sift_pg_base::pg::borrow::PgListRef::from_raw(cp.cast()),
                )?,
                _ => ptr::null_mut(),
            };
            if !out.is_null() {
                *out = plan.cast();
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
            let Some(nr) = sift_pg_base::pg::borrow::PgRef::from_raw(node.cast()) else {
                sift_pg_base::guard::write_opt(out, ptr::null_mut());
                return Ok(());
            };
            let (pa, pb) = (
                sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(b.cast()),
            );
            let Some(op) = JoinScanStep::from_raw(op) else {
                return Err(SiftError::invariant(format!("unknown join scan step {op}")));
            };
            let val = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => hash_exec::join_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Asof) => asof_exec::exec::asof_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Aggregate) => batch_agg::exec::bagg_cscan_exec(op, nr, pa, pb, flags)?,
                Some(JoinScan::Push) => push::exec::push_cscan_exec(op, nr, pa, pb, flags)?,
                _ => ptr::null_mut(),
            };
            sift_pg_base::guard::write_opt(out, val.cast());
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
                Some(JoinCallback::FilterPair) => hash_exec::cb_gjoin_filter(&mut *ctx.cast(), &*a.cast())?,
                Some(JoinCallback::BuildParallel) => {
                    hash_exec::cb_jpar_build(&mut *ctx.cast(), !a.is_null(), &mut *b.cast())?;
                    0
                }
                Some(JoinCallback::NextAsofBatch) => asof_exec::exec::cb_dim_next(&mut *ctx.cast(), &mut *a.cast())?,
                Some(JoinCallback::RetainAsofRow) => {
                    asof_exec::exec::cb_dim_retain(&mut *ctx.cast(), u64_p(a))?;
                    0
                }
                Some(JoinCallback::NextPushedRow) => {
                    if let Some(slot_r) = sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()) {
                        push::exec::cb_push_group_next(&*ctx.cast(), slot_r)?
                    } else {
                        0
                    }
                }
                Some(JoinCallback::NextJoinBatch) => hash_exec::cb_join_batch_next(&mut *ctx.cast(), &mut *a.cast())?,
                Some(JoinCallback::ResetJoinBatch) => {
                    hash_exec::cb_join_batch_reset(&mut *ctx.cast())?;
                    0
                }
                Some(JoinCallback::NextAggregateBatch) => {
                    batch_agg::exec::cb_bagg_batch_next(&mut *ctx.cast(), &mut *a.cast())?
                }
                Some(JoinCallback::ResetAggregateBatch) => {
                    batch_agg::exec::cb_bagg_batch_reset(&mut *ctx.cast())?;
                    0
                }
                Some(JoinCallback::ResetPlanRelations) => {
                    sift_col_api::agg_join::rels::reset_plan_rels_if(u64_p(ctx));
                    0
                }
                Some(JoinCallback::ForgetBatchFilter) => {
                    if let Some(er) = sift_pg_base::pg::borrow::PgRef::from_raw(ctx.cast()) {
                        batch_pipe::batch_reg_forget(er);
                    }
                    0
                }
                Some(JoinCallback::ForgetSharedDimension) => {
                    if let Some(sd) = ctx.cast::<shared_dim::CSiftAggSharedDim>().as_ref() {
                        shared_dim::shared_dim_forget(sd);
                    }
                    0
                }
                Some(JoinCallback::MutateExpression | JoinCallback::WalkExpression) => {
                    ((*ctx.cast::<ExprCbHeader>()).step)(ctx.cast(), u64_pm(a))?
                }
                Some(JoinCallback::WalkLookupReads) => {
                    if let Some(ps_r) = sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()) {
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
pub type ExprStep = unsafe fn(*mut PgNode, u64) -> Result<u64, SiftError>;
pub trait ExprWalk: Sized {
    fn step(&mut self, n: u64) -> Result<bool, SiftError>;
}
pub trait ExprMutate: Sized {
    fn step(&mut self, n: u64) -> Result<u64, SiftError>;
}
#[repr(C)]
#[derive(Debug)]
pub struct ExprCbHeader {
    pub step: ExprStep,
}
impl ExprCbHeader {
    pub const fn for_walk<T: ExprWalk>() -> Self {
        unsafe fn tramp<T: ExprWalk>(ctx: *mut PgNode, n: u64) -> Result<u64, SiftError> {
            unsafe { (&mut *ctx.cast::<T>()).step(n).map(u64::from) }
        }
        Self { step: tramp::<T> }
    }
    pub const fn for_mutate<T: ExprMutate>() -> Self {
        unsafe fn tramp<T: ExprMutate>(ctx: *mut PgNode, n: u64) -> Result<u64, SiftError> {
            unsafe { (&mut *ctx.cast::<T>()).step(n) }
        }
        Self { step: tramp::<T> }
    }
}
pub fn list_make_ptrs(items: &[u64]) -> Result<*mut PgNode, SiftError> {
    join_host::complex::make_list(items).map(|v| v[0])
}
pub fn pg_strip_relabel(n: u64) -> Result<u64, SiftError> {
    Ok(unsafe { sift_pg_base::pg::ast::strip_relabel(crate::pg::u64_ptr(n)) } as u64)
}
pub fn list_len(l: *mut sift_abi::PgList) -> Result<usize, SiftError> {
    Ok(client::list_length(l.cast_const()) as usize)
}
pub fn list_nth(l: *mut sift_abi::PgList, idx: usize) -> Result<*mut sift_abi::HostIndexOptInfo, SiftError> {
    Ok((client::list_ptr(l.cast_const(), idx as i64)).cast())
}
#[inline]
pub fn list_first(l: *mut sift_abi::PgList) -> Result<*mut sift_abi::HostIndexOptInfo, SiftError> {
    list_nth(l, 0)
}
pub fn list_nth_oid(l: *mut PgList, idx: usize) -> Result<u32, SiftError> {
    Ok(client::list_oid(l.cast_const(), idx as i64) as u32)
}
pub fn list_nth_int(l: *mut sift_abi::PgList, idx: usize) -> Result<i32, SiftError> {
    Ok(client::list_int(l.cast_const(), idx as i64) as i32)
}
pub fn bms_is_member(bms: *mut sift_abi::PgBitmapset, m: u32) -> Result<bool, SiftError> {
    Ok(client::bitmap(bms.cast_const()).member(m as i32))
}
pub fn bms_num_members(bms: *mut sift_abi::PgBitmapset) -> Result<usize, SiftError> {
    Ok(client::bitmap(bms.cast_const()).count() as usize)
}
pub fn pg_node_tag(n: *mut PgNode) -> Result<u32, SiftError> {
    Ok(join_host::node_kind(n)?[0] as u32)
}
pub fn pg_equal(a: *const PgNode, b: *const PgNode) -> Result<bool, SiftError> {
    Ok(join_host::equal(a.cast_mut(), b.cast_mut())? != 0)
}
pub fn pg_expr_type(n: *const PgNode) -> Result<u32, SiftError> {
    Ok(join_host::structs::expression_type(n.cast_mut())?[0] as u32)
}
pub fn pg_pull_varnos(root: *mut PgNode, n: *mut PgNode) -> Result<u64, SiftError> {
    join_host::variables(root, n, 0).map(|v| v[0])
}
pub fn pg_pull_var_clause(n: *mut PgNode) -> Result<u64, SiftError> {
    join_host::variables(n, ptr::null_mut(), 1).map(|v| v[0])
}
pub fn pg_plain_var(n: *const PgNode) -> Result<*mut PgNode, SiftError> {
    join_host::ext::is_plain_var(n.cast_mut()).map(|v| crate::pg::node_ptr(v[0]))
}
pub fn pg_cfi(check_stack: bool) -> Result<(), SiftError> {
    join_host::ext::tail::count(u64::from(check_stack))?[0];
    Ok(())
}
