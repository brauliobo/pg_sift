use crate::guard::run_ffi;
use crate::pg::externs::sift_host_pg_mcxt_create_small;
use crate::plan::abi::join::SIFT_STAR_MAX_KEYS;
pub use crate::plan::consts::{
    OID_BOOL, OID_DATE, OID_INT4, OID_INT8, OID_JSONB, OID_TEXT, OID_TIMESTAMP, OID_TIMESTAMPTZ,
};
use crate::plan::host::join as join_host;
use crate::plan::host::snapshot;
use crate::plan::join::asof_exec;
use crate::plan::join::batch_agg;
use crate::plan::join::batch_pipe;
use crate::plan::join::hash_exec;
use crate::plan::join::lookup_found;
use crate::plan::join::plan::lookup;
use crate::plan::join::push;
use crate::plan::join::shared_dim;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::raw_enum;
pub const OID_INT4RANGE: u32 = 3904;
pub use crate::plan::consts::{OID_DATERANGE, OID_TSRANGE, OID_TSTZRANGE};
pub const OID_INT8RANGE: u32 = 3926;
pub use crate::abi::consts::C_COLLATION_OID;
pub use sift_abi::pg::FIRST_NORMAL_OID;
pub const TEXT_EQUAL_OP: u32 = 98;
pub use crate::abi::consts::F_JSONB_BUILD_ARRAY_ANY;
pub use crate::plan::consts::{
    AGG_REFUSE_JOIN as SIFT_AGG_REFUSE_JOIN, F_JSONB_EQ, INDEX_VAR, INNER_VAR, OUTER_VAR,
    SIFT_AGG_ARM_SINGLE, SIFT_AGG_PGX_RELID, SIFT_AGG_REFUSE_JSON_ORDER,
    SIFT_AGG_XFLAG_VATT_ATTNO as SIFT_AGG_XFLAG_VATT,
};
pub const SAGG_RCAT_EVAL_ORDER: u32 = 1;
pub use crate::abi::consts::SVD_PG_EXPR;
pub use crate::plan::consts::{SVD_ARITH, SVD_NUM_EXPR};
/// C-ABI mirror of `SiftAggGuardDim` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggGuardDim {
    pub rels: *mut c_void,
    pub mode: u32,
    pub has_on: bool,
    pub nkeys: c_int,
    pub keys: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub null_safe: u32,
}
pub use crate::plan::abi::unnest::CSiftAggExistsSplit;
/// C-ABI mirror of `SiftBatchFilter` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchFilter {
    pub node: *mut c_void,
    pub state: *mut c_void,
    pub mask: [u64; SIFT_VEC_WORDS],
}
/// C-ABI mirror of `SiftLookupReads` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLookupReads {
    pub read: f64,
    pub loaded: f64,
    pub index_scans: f64,
    pub probes: f64,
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
    parent: *mut sift_abi::HostMemCtx,
    name: &CStr,
) -> Result<*mut PgNode, SiftError> {
    let out: *mut sift_abi::HostMemCtx =
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_host_pg_mcxt_create_small(parent, name.as_ptr(), ptr::from_mut(output), eb)
        })?;
    Ok(out.cast())
}
pub fn mcxt_reset(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    if !cx.is_null() {
        unsafe { host_result!(crate::pg::externs::sift_host_pg_mcxt_reset(cx)) }?;
    }
    Ok(())
}
pub fn mcxt_delete(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    if !cx.is_null() {
        unsafe { host_result!(crate::pg::externs::sift_host_pg_mcxt_delete(cx)) }?;
    }
    Ok(())
}
pub fn pump_pipe_batch<F>(
    node: *mut PgNode,
    out: &mut batch_pipe::CSiftPipeBatch,
    mut next_slot: F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<*mut PgNode, SiftError>,
{
    unsafe {
        let ecxt = join_host::structs::tail::plan_state(node)?[3];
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
            let proj = if !ps1[2].is_null() {
                join_host::project(ps1[2])?
            } else {
                slot
            };
            batch_pipe::pipe_batch_append_slot(out, proj)?;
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
#[inline]
pub fn u64_p<T>(p: *const T) -> u64 {
    p as usize as u64
}
#[inline]
pub fn u64_pm<T>(p: *mut T) -> u64 {
    p as usize as u64
}
#[inline]
pub fn p_u64<T>(v: u64) -> *mut T {
    v as usize as *mut T
}
#[inline]
pub fn pc_u64<T>(v: u64) -> *const T {
    v as usize as *const T
}
use crate::plan::host::client;
pub use crate::plan::scope::pg::{
    bms_add, bms_copy, bms_del, bms_equal, bms_free, bms_intersect, bms_is_subset, bms_overlap,
    bms_union, lappend as list_append, lappend_int as list_append_int, list_concat,
    list_concat_copy, list_copy, list_free, list_member, list_member_oid, list_member_ptr,
};
pub use join_host::{bms_singleton, list_append_unique_ptr, list_concat_unique_ptr};
pub fn list_len(l: *mut sift_abi::PgList) -> Result<usize, SiftError> {
    Ok(client::list_length(l.cast_const()) as usize)
}
pub fn list_nth(
    l: *mut sift_abi::PgList,
    idx: usize,
) -> Result<*mut sift_abi::HostIndexOptInfo, SiftError> {
    Ok((client::list_ptr(l.cast_const(), idx as i64)).cast())
}
pub fn list_nth_oid(l: *mut PgList, idx: usize) -> Result<u32, SiftError> {
    Ok(client::list_oid(l.cast_const(), idx as i64) as u32)
}
pub fn list_nth_int(l: *mut sift_abi::PgList, idx: usize) -> Result<i32, SiftError> {
    Ok(client::list_int(l.cast_const(), idx as i64) as i32)
}
pub fn list_make_ptrs(items: &[u64]) -> Result<*mut PgNode, SiftError> {
    join_host::complex::make_list(items).map(|v| v[0])
}
pub fn list_make_ints(items: &[i32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = items.iter().map(|&x| x as i64 as u64).collect();
    join_host::complex::make_ints(&vals).map(|v| u64_p(v[0]))
}
pub fn bms_members(bms: *mut PgNode) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    if bms.is_null() {
        return Ok(out);
    }
    let mut base = 0u32;
    loop {
        let ch = join_host::complex::window(bms, u64::from(base))?;
        for (wi, &w) in ch[..3].iter().enumerate() {
            let mut bits = w;
            while bits != 0 {
                let tz = bits.trailing_zeros();
                out.push(base + (wi as u32) * 64 + tz);
                bits &= bits - 1;
            }
        }
        if ch[3] == 0 {
            break;
        }
        base = ch[3] as u32;
    }
    Ok(out)
}
pub fn bms_from_u32s(ids: &[u32]) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let vals: Vec<u64> = ids.iter().map(|&x| u64::from(x)).collect();
    join_host::complex::make_bitmap(&vals).map(|v| v[0].cast())
}
pub fn bms_is_member(bms: *mut sift_abi::PgBitmapset, m: u32) -> Result<bool, SiftError> {
    Ok(client::bitmap(bms.cast_const()).member(m as i32))
}
pub fn bms_num_members(bms: *mut sift_abi::PgBitmapset) -> Result<usize, SiftError> {
    Ok(client::bitmap(bms.cast_const()).count() as usize)
}
pub fn bms_mask_u64x4(bms: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut w = [0u64; 4];
    for r in bms_members(bms)? {
        if r < 256 {
            w[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
    }
    Ok(w)
}
pub fn pg_node_tag(n: *mut PgNode) -> Result<u32, SiftError> {
    Ok(join_host::node_kind(n)?[0] as u32)
}
pub fn pg_equal(a: *mut PgNode, b: *mut PgNode) -> Result<bool, SiftError> {
    Ok(join_host::equal(a, b)? != 0)
}
pub fn pg_copy_object(n: *mut PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    join_host::copy(n).map(|v| u64_p(v[0]))
}
pub fn pg_node_to_string(n: u64) -> Result<String, SiftError> {
    let p = join_host::node_string(n as usize as *mut PgNode)?;
    if p.is_null() {
        return Ok(String::new());
    }
    let s = unsafe { CStr::from_ptr(p.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned();
    join_host::free(p)?;
    Ok(s)
}
pub fn pg_expr_type(n: *mut PgNode) -> Result<u32, SiftError> {
    Ok(join_host::structs::expression_type(n)?[0] as u32)
}
pub fn pg_expr_type_mod_coll(n: *mut PgNode) -> Result<(u32, i32, u32), SiftError> {
    let o = join_host::structs::expression_type(n)?;
    Ok((o[0] as u32, o[1] as i64 as i32, o[2] as u32))
}
pub fn pg_var_info(v: *mut PgNode) -> Result<(u32, i16, u32, u32, i32, u32, bool), SiftError> {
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
pub fn pg_pull_varnos(root: *mut PgNode, n: *mut PgNode) -> Result<u64, SiftError> {
    join_host::variables(root, n, 0).map(|v| v[0])
}
pub fn pg_pull_var_clause(n: *mut PgNode) -> Result<u64, SiftError> {
    join_host::variables(n, ptr::null_mut(), 1).map(|v| v[0])
}
pub fn pg_plain_var(n: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    join_host::ext::is_plain_var(n).map(|v| v[0] as usize as *mut PgNode)
}
pub fn pg_strip_relabel(n: u64) -> Result<u64, SiftError> {
    join_host::ext::strip_relabel_const(n).map(|v| v[0])
}
pub fn pg_cfi(check_stack: bool) -> Result<(), SiftError> {
    join_host::ext::tail::count(u64::from(check_stack))?[0];
    Ok(())
}
pub use sift_pg_base::guard::opt_cstr;
#[derive(Copy, Clone, Debug)]
pub struct PgCostGucs {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub disable_cost: f64,
    pub enable_sort: bool,
    pub enable_hashjoin: bool,
    pub enable_mergejoin: bool,
    pub enable_nestloop: bool,
    pub sift_enable_agg: bool,
    pub sift_planning_without_sift_agg: bool,
    pub max_parallel_workers_per_gather: i32,
    pub blcksz: u32,
    pub planner_epoch: u64,
}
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
pub fn cscan_end_owned<T, F>(node: *mut PgNode, cleanup: F) -> Result<*mut PgNode, SiftError>
where
    F: FnOnce(*mut PgNode, *mut T) -> Result<*mut PgNode, SiftError>,
{
    let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
    if !cs[2].is_null() {
        let slot = cleanup(cs[0], cs[2].cast::<T>())?;
        join_host::structs::tail::update_state(node, ptr::null_mut(), 2)?[0];
        pg_drop_owned_slot(slot.cast())?;
    }
    Ok(ptr::null_mut())
}
raw_enum!(JoinScan { Hash = 0, Asof = 1, Aggregate = 2, Push = 3 });
raw_enum!(JoinScanStep { Begin = 1, Next = 2, End = 3, Rescan = 4, Explain = 5, EstimateParallel = 6, InitParallel = 7, ReinitParallel = 8, AttachWorker = 9, Shutdown = 10 });
raw_enum!(JoinCallback { CompileFact = 1, AddFact = 2, FilterPair = 3, BuildParallel = 4, NextAsofBatch = 5, RetainAsofRow = 6, NextPushedRow = 7, NextJoinBatch = 8, ResetJoinBatch = 9, NextAggregateBatch = 10, ResetAggregateBatch = 11, ResetPlanRelations = 12, ForgetBatchFilter = 13, ForgetSharedDimension = 14, MutateExpression = 15, WalkExpression = 16, WalkLookupReads = 17 });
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
                *mut PgNode,
                *mut PgNode,
                *mut PgNode,
                *mut PgNode,
                *mut PgNode,
                *mut PgNode,
            ) -> Result<*mut PgNode, SiftError>;
            let f: Option<PlanPathFn> = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => Some(hash_exec::join_plan_path),
                Some(JoinScan::Asof) => Some(asof_exec::asof_plan_path),
                Some(JoinScan::Aggregate) => Some(batch_agg::bagg_plan_path),
                Some(JoinScan::Push) => Some(push::exec::push_plan_path),
                _ => None,
            };
            let plan = match f {
                Some(f) => f(
                    r.cast(),
                    rl.cast(),
                    b.cast(),
                    tl.cast(),
                    cl.cast(),
                    cp.cast(),
                )?,
                None => ptr::null_mut::<PgNode>().cast(),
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
            let (n, pa, pb) = (node, a, b);
            let Some(op) = JoinScanStep::from_raw(op) else {
                return Err(SiftError::invariant(format!("unknown join scan step {op}")));
            };
            let val = match JoinScan::from_raw(kind) {
                Some(JoinScan::Hash) => {
                    hash_exec::join_cscan_exec(op, n.cast(), pa.cast(), pb.cast(), flags)?
                }
                Some(JoinScan::Asof) => {
                    asof_exec::exec::asof_cscan_exec(op, n.cast(), pa.cast(), pb.cast(), flags)?
                }
                Some(JoinScan::Aggregate) => {
                    batch_agg::exec::bagg_cscan_exec(op, n.cast(), pa.cast(), pb.cast(), flags)?
                }
                Some(JoinScan::Push) => {
                    push::exec::push_cscan_exec(op, n.cast(), pa.cast(), pb.cast(), flags)?
                }
                _ => ptr::null_mut::<PgNode>().cast(),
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
                Some(JoinCallback::CompileFact) => lookup::cb_join_compile(ctx.cast(), a.cast())?,
                Some(JoinCallback::AddFact) => {
                    lookup::cb_join_add(ctx.cast(), a.cast())?;
                    0
                }
                Some(JoinCallback::FilterPair) => hash_exec::cb_gjoin_filter(ctx.cast(), a.cast())?,
                Some(JoinCallback::BuildParallel) => {
                    hash_exec::cb_jpar_build(ctx.cast(), !a.is_null(), b.cast())?;
                    0
                }
                Some(JoinCallback::NextAsofBatch) => {
                    asof_exec::exec::cb_dim_next(ctx.cast(), a.cast())?
                }
                Some(JoinCallback::RetainAsofRow) => {
                    asof_exec::exec::cb_dim_retain(ctx.cast(), u64_p(a))?;
                    0
                }
                Some(JoinCallback::NextPushedRow) => {
                    push::exec::cb_push_group_next(ctx.cast(), a.cast())?
                }
                Some(JoinCallback::NextJoinBatch) => {
                    hash_exec::cb_join_batch_next(ctx.cast(), a.cast())?
                }
                Some(JoinCallback::ResetJoinBatch) => {
                    hash_exec::cb_join_batch_reset(ctx.cast())?;
                    0
                }
                Some(JoinCallback::NextAggregateBatch) => {
                    batch_agg::exec::cb_bagg_batch_next(ctx.cast(), a.cast())?
                }
                Some(JoinCallback::ResetAggregateBatch) => {
                    batch_agg::exec::cb_bagg_batch_reset(ctx.cast())?;
                    0
                }
                Some(JoinCallback::ResetPlanRelations) => {
                    sift_col_api::agg_join::rels::reset_plan_rels_if(u64_p(ctx));
                    0
                }
                Some(JoinCallback::ForgetBatchFilter) => {
                    batch_pipe::batch_reg_forget(ctx.cast());
                    0
                }
                Some(JoinCallback::ForgetSharedDimension) => {
                    shared_dim::shared_dim_forget(ctx.cast());
                    0
                }
                Some(JoinCallback::MutateExpression) => expr_step(ctx.cast(), u64_pm(a))?,
                Some(JoinCallback::WalkExpression) => expr_step(ctx.cast(), u64_pm(a))?,
                Some(JoinCallback::WalkLookupReads) => {
                    lookup_found::cb_lookup_reads_walk(ctx.cast(), a.cast())?
                }
                _ => 0,
            };
            sift_pg_base::guard::write_opt(out, val);
            Ok(())
        })
    }
}
pub type ExprStep = fn(*mut PgNode, u64) -> Result<u64, SiftError>;
#[repr(C)]
#[derive(Debug)]
pub struct ExprCbHeader {
    pub step: ExprStep,
}
unsafe fn expr_step(ctx: *mut PgNode, node: u64) -> Result<u64, SiftError> {
    unsafe { ((*ctx.cast::<ExprCbHeader>()).step)(ctx, node) }
}
