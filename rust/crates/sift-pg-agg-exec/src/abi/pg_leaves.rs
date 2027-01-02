pub use crate::abi::externs::*;
pub use crate::abi::inline::*;
pub use crate::abi::pg_sys::*;
use crate::pg::externs::{MyProcPid, ParallelWorkerNumber};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::handles::{SiftAggRelSource, SiftRsScanState};
pub use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};
use sift_abi::{
    HostMemCtx, HostPlannerInfo, HostRel, HostRelOptInfo, HostSnap, PgCustomScanState, PgExecutorState, PgExplainState,
    PgExprContext, PgList, PgNode,
};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::executor::Executor;
use sift_pg_base::pg::explain::Explain;
pub use sift_pg_base::pg::pg_try_call as c_try;
use sift_pg_base::sys as pg;
pub fn node_tag(node: Option<sift_pg_base::pg::borrow::PgRef<'_, pg::pg::Node>>) -> u64 {
    let Some(node) = node else { return 0 };
    let tag = node.tag().0 as i32;
    let l = pg::pg_layout();
    let tags = [
        l.t_var,
        l.t_const,
        l.t_param,
        l.t_opexpr,
        l.t_funcexpr,
        l.t_nulltest,
        l.t_scalararrayopexpr,
        l.t_caseexpr,
        l.t_relabeltype,
        l.t_coerceviaio,
        l.t_placeholdervar,
        l.t_targetentry,
        l.t_windowfunc,
        l.t_aggref,
        l.t_custompath,
        l.t_subqueryscanpath,
        l.t_projectionpath,
        l.t_memoizepath,
        l.t_limitpath,
        l.t_sortpath,
        l.t_incrementalsortpath,
        l.t_gatherpath,
        l.t_gathermergepath,
        l.t_nestpath,
        l.t_indexpath,
    ];
    tags.iter().position(|&t| t == tag).map_or(255, |i| (i + 1) as u64)
}
pub fn fast_window_tag(a0: u64) -> u64 {
    let l = pg::pg_layout();
    if a0 != 0 { l.t_windowfunc as u64 } else { l.t_invalid as u64 }
}
#[repr(C)]
struct CSiftRsScanState {
    css: pg::pg::CustomScanState,
    rs: *mut core::ffi::c_void,
}

pub fn fast_mvcc(snap: &HostSnap) -> u64 {
    // SAFETY: `snap` is a live PostgreSQL `SnapshotData`.
    u64::from(unsafe {
        (*snap.as_ptr().cast::<pg::pg::SnapshotData>()).snapshot_type == pg::pg::SnapshotType::SNAPSHOT_MVCC
    })
}
pub fn fast_disabled(path: &pg::pg::Path) -> bool {
    sift_pg_base::pg::path_disabled(path)
}
pub fn fast_size(datum: &pg::pg::varlena) -> u64 {
    // SAFETY: 4-byte aligned varlena header (matches PG `VARSIZE` on little-endian).
    u64::from(unsafe { (datum as *const pg::pg::varlena).cast::<u32>().read() >> 2 })
}
pub fn fast_string(s: &pg::pg::String) -> u64 {
    p_u64(unsafe { pg::pg_str_value((s as *const pg::pg::String).cast()) })
}
pub fn fast_natts(rel: &HostRel) -> u64 {
    unsafe { pg::pg_tupdesc_natts(pg::pg_relation_desc(rel.as_ptr().cast())) as i64 as u64 }
}
pub fn fast_state(node: &SiftRsScanState) -> u64 {
    // SAFETY: `SiftRsScanState` has layout `CSiftRsScanState`.
    p_u64(unsafe { (*node.as_ptr().cast::<CSiftRsScanState>()).rs })
}
pub fn fast_set_state(node: &SiftRsScanState, state: usize) {
    // SAFETY: `SiftRsScanState` has layout `CSiftRsScanState`.
    unsafe { (*node.as_ptr().cast::<CSiftRsScanState>()).rs = core::ptr::with_exposed_provenance_mut(state) };
}
pub fn fast_scan(node: &PgCustomScanState) -> [u64; 9] {
    // SAFETY: `node` is a live `CustomScanState` whose plan is a `CustomScan`.
    unsafe {
        let css = &*node.as_ptr().cast::<pg::pg::CustomScanState>();
        let es = css.ss.ps.state;
        let cscan = &*css.ss.ps.plan.cast::<pg::pg::CustomScan>();
        let (qcx, snap, params, instr) = if es.is_null() {
            (0, 0, 0, 0)
        } else {
            let es = &*es;
            (
                p_u64(es.es_query_cxt),
                p_u64(es.es_snapshot),
                p_u64(es.es_param_list_info),
                u64::from(es.es_instrument != 0),
            )
        };
        [
            p_u64(cscan.custom_private),
            p_u64(css.ss.ss_ScanTupleSlot),
            p_u64(es),
            p_u64(css.ss.ps.ps_ExprContext),
            p_u64(css.ss.ps.chgParam),
            qcx,
            snap,
            params,
            instr,
        ]
    }
}
pub fn fast_flags(es: &PgExplainState) -> u64 {
    u64::from(es.verbose()) | (u64::from(es.analyze()) << 1)
}
pub fn fast_grant(budget: &crate::abi::par::CSiftParMemBudget) -> u64 {
    let reserved = budget.reserved_bytes.load(core::sync::atomic::Ordering::Relaxed);
    let shared = reserved.wrapping_sub(budget.leader_bytes);
    let rem = budget.total_budget.saturating_sub(shared).saturating_sub(budget.leader_bytes);
    let consumers = u64::from(budget.slots.load(core::sync::atomic::Ordering::Relaxed));
    if consumers == 0 {
        return 0;
    }
    let grant = rem / consumers;
    if grant >= sift_pg_base::abi::consts::SIFT_PAR_MIN_SHARE_BYTES { grant } else { 0 }
}
pub fn fast_relation(rel: &HostRel) -> [u64; 4] {
    // SAFETY: `rel` is a live `RelationData` with non-null `rd_rel`.
    unsafe {
        let r = &*rel.as_ptr().cast::<pg::pg::RelationData>();
        let indrelid = if r.rd_index.is_null() { 0 } else { u64::from((*r.rd_index).indrelid) };
        let reltuples = f64::from((*r.rd_rel).reltuples).to_bits();
        let natts = i64::from((*r.rd_rel).relnatts) as u64;
        let is_heap = u64::from(r.rd_tableam == pg::pg::GetHeapamTableAmRoutine());
        [indrelid, reltuples, natts, is_heap]
    }
}
pub fn fast_workers(pcxt: &pg::pg::ParallelContext) -> [u64; 4] {
    [i64::from(pcxt.nworkers) as u64, i64::from(pcxt.nworkers_launched) as u64, p_u64(pcxt.seg), p_u64(pcxt.toc)]
}
pub fn fast_worker(pcxt: &pg::pg::ParallelContext, idx: usize) -> u64 {
    // SAFETY: `pcxt.worker` has `pcxt.nworkers_launched` entries when non-null.
    let workers = unsafe { sift_pg_base::guard::opt_slice(pcxt.worker, pcxt.nworkers_launched.max(0) as usize) };
    workers.get(idx).map_or(0, |w| p_u64(w.bgwhandle))
}
pub fn fast_estate(es: &PgExecutorState) -> [u64; 2] {
    [es.snapshot().map_or(0, |s| p_u64(s.as_ptr())), p_u64(es.parameters())]
}
pub fn fast_barrier() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
}
#[inline]
pub fn p_u64<T>(p: *const T) -> u64 {
    p as usize as u64
}
#[inline]
pub(crate) fn void_ptr<T>(ptr: *const T) -> *mut core::ffi::c_void {
    ptr.cast::<core::ffi::c_void>().cast_mut()
}
#[inline]
pub fn u64_p<T>(v: u64) -> *mut T {
    core::ptr::with_exposed_provenance_mut(v as usize)
}
#[inline]
pub unsafe fn fn_ptr<F: Copy>(p: *const u8) -> F {
    debug_assert_eq!(core::mem::size_of::<F>(), core::mem::size_of::<*const u8>());
    unsafe { ptr::read((&raw const p).cast::<F>()) }
}
pub use sift_pg_base::pg::xact::current_context as mcxt_cur;
#[inline]
pub fn is_parallel_worker() -> bool {
    par_worker_num() >= 0
}
#[inline]
pub fn par_worker_num() -> i32 {
    unsafe { ParallelWorkerNumber }
}
#[inline]
pub fn my_proc_pid() -> i32 {
    unsafe { MyProcPid }
}
#[inline]
pub fn phase_visit(idx: u64) {
    fast_phase(idx);
}
pub fn fast_phase(idx: u64) -> u64 {
    sift_pg_base::pg::fast_phase(idx)
}
pub use sift_pg_base::pg::{
    check_interrupts, palloc_checked as palloc, palloc0_checked as palloc0, pstrdup_checked as alloc_null_safe_cstr,
};
#[inline]
pub fn mcxt_alloc(cx: McxtRef<'_>, sz: usize) -> Result<*mut u8, SiftError> {
    sift_pg_base::pg::palloc_in_checked(cx.as_ptr(), sz)
}
#[inline]
pub fn mcxt_alloc0(cx: McxtRef<'_>, sz: usize) -> Result<*mut u8, SiftError> {
    sift_pg_base::pg::palloc0_in_checked(cx.as_ptr(), sz)
}
#[inline]
pub fn mcxt_alloc_aligned(cx: McxtRef<'_>, sz: usize, al: usize, zero: bool) -> Result<*mut u8, SiftError> {
    sift_pg_base::pg::palloc_aligned_in_checked(cx.as_ptr(), sz, al, zero)
}
#[inline]
pub fn mcxt_alloc_huge(cx: McxtRef<'_>, sz: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let fl = 1 | if zero { 4 } else { 0 };
    unsafe { c_try(|| MemoryContextAllocExtended(cx.as_ptr(), sz, fl)) }
}
#[inline]
pub fn mcxt_create_small(parent: Option<McxtRef<'_>>, name: &CStr) -> Result<*mut HostMemCtx, SiftError> {
    let parent = parent.map_or(ptr::null_mut(), |cx| cx.as_ptr());
    unsafe {
        c_try(|| sift_pg_sys::pg::AllocSetContextCreateInternal(parent.cast(), name.as_ptr(), 0, 1024, 8192).cast())
    }
}
#[inline]
fn read_fields(read: impl FnOnce(&mut [u64; 8])) -> Result<[u64; 8], SiftError> {
    let mut fields = [0; 8];
    c_try(|| read(&mut fields))?;
    Ok(fields)
}
pub fn pwt_type(
    oid: u32,
    flags: c_int,
    info: Option<&mut pg::pg::FmgrInfo>,
    ctx: Option<McxtRef<'_>>,
    equality: bool,
) -> Result<[u64; 8], SiftError> {
    let info = info.map_or(ptr::null_mut(), |f| f as *mut pg::pg::FmgrInfo);
    let ctx = ctx.map_or(ptr::null_mut(), |c| c.as_ptr());
    read_fields(|out| unsafe { sift_pwt_type(oid, flags, info, ctx, equality, out.as_mut_ptr()) })
}
#[inline]
pub fn pwt_unpack(value: u64) -> Result<[u64; 8], SiftError> {
    read_fields(|out| unsafe { sift_pwt_unpack(value, out.as_mut_ptr()) })
}
#[inline]
pub fn pwt_statistic(relid: u32, att: c_int) -> Result<[u64; 8], SiftError> {
    read_fields(|out| unsafe { sift_pwt_statistic(relid, att, out.as_mut_ptr()) })
}
#[inline]
pub fn pwt_key_read(keys: &[pg::pg::IndexRuntimeKeyInfo], idx: usize) -> Result<[u64; 8], SiftError> {
    if idx >= keys.len() {
        return Err(SiftError::invariant("runtime key index out of bounds"));
    }
    read_fields(|out| unsafe { sift_pwt_key_read(keys.as_ptr().cast_mut(), idx as c_int, out.as_mut_ptr()) })
}
#[inline]
pub fn plan_param(params: Option<&pg::pg::ParamListInfoData>, id: c_int) -> Result<[u64; 8], SiftError> {
    let params = params.map_or(ptr::null_mut(), |p| (p as *const pg::pg::ParamListInfoData).cast_mut());
    read_fields(|out| unsafe { sift_plan_param(params, id, out.as_mut_ptr()) })
}
#[inline]
pub fn plan_rte(
    root: Option<&HostPlannerInfo>,
    estate: Option<&PgExecutorState>,
    index: u32,
    att: c_int,
) -> Result<[u64; 8], SiftError> {
    let root = root.map_or(ptr::null_mut(), |r| r.as_ptr());
    let estate = estate.map_or(ptr::null_mut(), |e| e.as_ptr());
    read_fields(|out| unsafe { sift_plan_rte(root, estate, index, att, out.as_mut_ptr()) })
}
#[inline]
pub fn plan_distinct(root: &HostPlannerInfo, expr: &PgNode) -> Result<[u64; 8], SiftError> {
    read_fields(|out| unsafe { sift_plan_distinct(root.as_ptr(), expr.as_ptr(), out.as_mut_ptr()) })
}
#[inline]
pub fn plan_eval(state: &mut pg::pg::ExprState, ctx: &PgExprContext) -> Result<[u64; 8], SiftError> {
    read_fields(|out| unsafe { sift_plan_eval(state as *mut pg::pg::ExprState, ctx.as_ptr(), out.as_mut_ptr()) })
}
#[inline]
pub fn plan_source_cost(
    root: &HostPlannerInfo,
    rel: &HostRelOptInfo,
    exprs: Option<&PgList>,
    source: &SiftAggRelSource,
) -> Result<[u64; 8], SiftError> {
    let exprs = exprs.map_or(ptr::null_mut(), |l| l.as_ptr());
    read_fields(|out| unsafe { sift_plan_source_cost(root.as_ptr(), rel.as_ptr(), exprs, source, out.as_mut_ptr()) })
}
#[inline]
pub fn plan_sort_cost(
    root: &HostPlannerInfo,
    cost: f64,
    rows: f64,
    width: c_int,
    memory: c_int,
    limit: f64,
) -> Result<[u64; 8], SiftError> {
    read_fields(|out| unsafe { sift_plan_sort_cost(root.as_ptr(), cost, rows, width, memory, limit, out.as_mut_ptr()) })
}
#[inline]
pub fn elog_str(level: i32, msg: &str) -> Result<(), SiftError> {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    unsafe { c_try(|| sift_pwt_log(level as c_int, c.as_ptr())) }
}
#[inline]
pub fn ereport_err(ec_kind: u64, msg: &str, detail: Option<&str>, hint: Option<&str>) -> SiftError {
    let cm = std::ffi::CString::new(msg).unwrap_or_default();
    let cd = detail.and_then(|s| std::ffi::CString::new(s).ok());
    let ch = hint.and_then(|s| std::ffi::CString::new(s).ok());
    match unsafe {
        c_try(|| {
            sift_pwt_error(
                ec_kind as c_int,
                cm.as_ptr(),
                cd.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                ch.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            )
        })
    } {
        Err(e) => e,
        Ok(()) => SiftError::invariant(msg.to_owned()),
    }
}
#[inline]
pub fn invariant_check(cond: bool, msg: &str) -> Result<(), SiftError> {
    if cond {
        return Ok(());
    }
    let cm = std::ffi::CString::new(msg).unwrap_or_default();
    unsafe { c_try(|| sift_pwt_invariant(cm.as_ptr()))? };
    Err(SiftError::invariant(msg.to_owned()))
}
pub use sift_pg_base::pg::ast::{list_iter_int, list_iter_oid, list_iter_ptr};
#[inline]
pub fn list_len(l: Option<&PgList>) -> i32 {
    l.map_or(0, |l| unsafe { pg::pg_list_len(l.as_ptr().cast()) as i32 })
}
#[inline]
pub fn list_nth_ptr(l: Option<&PgList>, i: i32) -> *mut u8 {
    l.and_then(|l| unsafe { sift_pg_base::pg::list_nth(l.as_ptr(), i.try_into().ok()?) }).unwrap_or(ptr::null_mut())
}
pub fn list_nth_i32(l: Option<&PgList>, i: i32) -> i32 {
    l.and_then(|l| unsafe { sift_pg_base::pg::list_nth_int(l.as_ptr(), i.try_into().ok()?) }).unwrap_or_default()
}
pub mod node_fields {
    use sift_pg_base::pg::borrow::PgRef;
    use sift_pg_sys::pg;

    macro_rules! readers {
        ($($name:ident: $ty:ident => $read:ident,)*) => {$(
            #[inline]
            pub fn $name(node: PgRef<'_, pg::$ty>) -> [u64; 8] {
                let mut fields = [0; 8];
                // SAFETY: each reader takes its declared node type and writes at most eight words.
                unsafe { super::$read(node.as_ptr().cast(), fields.as_mut_ptr()) };
                fields
            }
        )*};
    }

    readers! {
        var: Var => sift_plan_read_var,
        constant: Const => sift_plan_read_constant,
        param: Param => sift_plan_read_param,
        operator: OpExpr => sift_plan_read_operator,
        function: FuncExpr => sift_plan_read_function,
        nulltest: NullTest => sift_plan_read_nulltest,
        scalar_array: ScalarArrayOpExpr => sift_plan_read_scalar_array,
        case: CaseExpr => sift_plan_read_case,
        target: TargetEntry => sift_plan_read_target,
        window: WindowFunc => sift_plan_read_window,
        condition: WindowFuncRunCondition => sift_plan_read_condition,
        clause: WindowClause => sift_plan_read_clause,
        sort: SortGroupClause => sift_plan_read_sort,
        restrict: RestrictInfo => sift_plan_read_restrict,
        aggregate: Aggref => sift_plan_read_aggregate,
        path: Path => sift_plan_read_path,
        path_data: Path => sift_plan_read_path_data,
        relation: RelOptInfo => sift_plan_read_relation,
        rel_target: RelOptInfo => sift_plan_read_rel_target,
        root: PlannerInfo => sift_plan_read_root,
        query_properties: Query => sift_plan_query_properties,
        grouping: PlannerInfo => sift_plan_read_grouping,
        unwrap: Node => sift_plan_read_unwrap,
    }
}
#[inline]
pub fn test_phase_gate() -> i32 {
    #[cfg(feature = "testing")]
    {
        unsafe { sift_test_phase_gate }
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}
#[inline]
pub fn mcxt_alloc_zeroed<T>(cx: McxtRef<'_>) -> Result<*mut T, SiftError> {
    Ok(mcxt_alloc_aligned(cx, core::mem::size_of::<T>(), core::mem::align_of::<T>(), true)?.cast::<T>())
}
#[inline]
pub fn window_path_methods() -> *const u8 {
    (&raw const sift_agg_window_path_methods).cast()
}
#[inline]
pub fn window_plan_methods() -> *const u8 {
    (&raw const sift_agg_window_plan_methods).cast()
}
#[inline]
pub fn pg_type_len_byval(typid: u32) -> Result<(i16, bool), SiftError> {
    let (mut tl, mut bv) = (0i16, false);
    unsafe { c_try(|| sift_pg_sys::pg::get_typlenbyval(typid, &raw mut tl, &raw mut bv)) }?;
    Ok((tl, bv))
}
#[inline]
pub fn pwt_pg_entry<T: Default + Copy>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    crate::common::pg_run(T::default(), f)
}

pub(crate) fn row_cells(slot: &sift_abi::HostSlot) -> (&[core::cell::Cell<usize>], &[core::cell::Cell<bool>]) {
    use sift_pg_base::{
        guard::opt_slice,
        pg::{exec::*, executor::Slot},
    };
    let n = slot.column_count();
    let raw = slot.as_ptr().cast();
    unsafe { (opt_slice(slot_values(raw).cast(), n), opt_slice(slot_isnull(raw).cast(), n)) }
}
