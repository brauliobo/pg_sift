pub use crate::abi::externs::*;
pub use crate::abi::inline::*;
pub use crate::abi::pg_sys::*;
use crate::pg::externs::{CurrentMemoryContext, MyProcPid, ParallelWorkerNumber};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};
use sift_host::SiftError;
pub use sift_pg_base::pg::pg_try_call as c_try;
use sift_pg_base::sys as pg;
pub fn fast_parent(p0: *mut u8) -> u64 {
    unsafe { sift_fast_parent(p0.cast()) }
}
pub fn fast_tag(p0: *mut u8) -> u64 {
    if p0.is_null() {
        return 0;
    }
    let tag = unsafe { pg::pg_node_tag(p0.cast()) };
    let l = pg::pg_layout();
    if tag == l.t_var {
        1
    } else if tag == l.t_const {
        2
    } else if tag == l.t_param {
        3
    } else if tag == l.t_opexpr {
        4
    } else if tag == l.t_funcexpr {
        5
    } else if tag == l.t_nulltest {
        6
    } else if tag == l.t_scalararrayopexpr {
        7
    } else if tag == l.t_caseexpr {
        8
    } else if tag == l.t_relabeltype {
        9
    } else if tag == l.t_coerceviaio {
        10
    } else if tag == l.t_placeholdervar {
        11
    } else if tag == l.t_targetentry {
        12
    } else if tag == l.t_windowfunc {
        13
    } else if tag == l.t_aggref {
        14
    } else if tag == l.t_custompath {
        15
    } else if tag == l.t_subqueryscanpath {
        16
    } else if tag == l.t_projectionpath {
        17
    } else if tag == l.t_memoizepath {
        18
    } else if tag == l.t_limitpath {
        19
    } else if tag == l.t_sortpath {
        20
    } else if tag == l.t_incrementalsortpath {
        21
    } else if tag == l.t_gatherpath {
        22
    } else if tag == l.t_gathermergepath {
        23
    } else if tag == l.t_nestpath {
        24
    } else if tag == l.t_indexpath {
        25
    } else {
        255
    }
}
pub fn fast_window_tag(a0: u64) -> u64 {
    let l = pg::pg_layout();
    if a0 != 0 {
        l.t_windowfunc as u64
    } else {
        l.t_invalid as u64
    }
}
pub fn fast_mvcc(p0: *mut u8) -> u64 {
    unsafe { sift_fast_mvcc(p0.cast()) }
}
pub fn fast_disabled(p0: *mut u8) -> u64 {
    unsafe { sift_fast_disabled(p0.cast()) }
}
pub fn fast_size(p0: *mut u8) -> u64 {
    unsafe { sift_fast_size(p0.cast()) }
}
pub fn fast_string(p0: *mut u8) -> u64 {
    p_u64(unsafe { pg::pg_str_value(p0.cast()) })
}
pub fn fast_natts(p0: *mut u8) -> u64 {
    unsafe { pg::pg_tupdesc_natts(pg::pg_relation_desc(p0.cast())) as i64 as u64 }
}
pub fn fast_plan_state(p1: *mut u8) -> u64 {
    p_u64(p1)
}
pub fn fast_state(p0: *mut u8) -> u64 {
    unsafe { sift_fast_state(p0.cast()) }
}
pub fn fast_set_state(p0: *mut u8, p2: *mut u8) -> u64 {
    unsafe { sift_fast_set_state(p0.cast(), p2.cast()) }
}
pub fn fast_tuple(p0: *mut u8, p1: *mut u8) -> u64 {
    unsafe {
        let desc = pg::pg_slot_desc(p0.cast());
        let out = p1.cast::<u64>();
        *out = p_u64(pg::pg_slot_values(p0.cast()));
        *out.add(1) = p_u64(pg::pg_slot_isnull(p0.cast()));
        *out.add(2) = p_u64(desc);
        *out.add(3) = i64::from(pg::pg_tupdesc_natts(desc)) as u64;
    }
    0
}
pub fn fast_scan(p0: *mut u8, p1: *mut u8) -> u64 {
    unsafe { sift_fast_scan(p0.cast(), p1.cast()) }
}
pub fn fast_flags(p0: *mut u8) -> u64 {
    unsafe { sift_fast_flags(p0.cast()) }
}
pub fn fast_owner(p0: *mut u8) -> u64 {
    p_u64(unsafe { sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(p0) })
}
pub fn fast_grant(p0: *mut u8) -> u64 {
    unsafe { sift_fast_grant(p0.cast()) }
}
pub fn fast_budget_join(p0: *mut u8, a2: u64) -> u64 {
    unsafe { sift_fast_budget_join(p0.cast(), a2) }
}
pub fn fast_budget_leave(p0: *mut u8, a2: u64) -> u64 {
    unsafe { sift_fast_budget_leave(p0.cast(), a2) }
}
pub fn fast_budget_close(p0: *mut u8, a2: u64) -> u64 {
    unsafe { sift_fast_budget_close(p0.cast(), a2) }
}
pub fn fast_relation(p0: *mut u8, p1: *mut u8) -> u64 {
    unsafe { sift_fast_relation(p0.cast(), p1.cast()) }
}
pub fn fast_workers(p0: *mut u8, p1: *mut u8) -> u64 {
    unsafe { sift_fast_workers(p0.cast(), p1.cast()) }
}
pub fn fast_worker(p0: *mut u8, a1: u64) -> u64 {
    unsafe { sift_fast_worker(p0.cast(), a1) }
}
pub fn fast_estate(p0: *mut u8, p1: *mut u8) -> u64 {
    unsafe {
        let out = p1.cast::<u64>();
        *out = p_u64(pg::pg_estate_snapshot(p0.cast()));
        *out.add(1) = p_u64(pg::pg_estate_param_list_info(p0.cast()));
    }
    0
}
pub fn fast_lock_init(p1: *mut u8) -> u64 {
    unsafe { sift_pg_base::pg::externs::sift_cf2_rt_spin_init(p1) };
    0
}
pub fn fast_lock_acquire(p1: *mut u8) -> u64 {
    unsafe { sift_pg_base::pg::externs::sift_shm_host_spin_lock(p1) };
    0
}
pub fn fast_lock_release(p1: *mut u8) -> u64 {
    unsafe { sift_pg_base::pg::externs::sift_shm_host_spin_unlock(p1) };
    0
}
pub fn fast_barrier() -> u64 {
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    0
}
pub fn fast_phase(a0: u64) -> u64 {
    unsafe { sift_fast_phase(a0) }
}
pub fn fast_clear(p0: *mut u8) -> u64 {
    unsafe { sift_fast_clear(p0.cast()) }
}
pub fn fast_store(p0: *mut u8) -> u64 {
    unsafe { sift_fast_store(p0.cast()) }
}
pub fn fast_length(p0: *mut u8) -> u64 {
    unsafe { pg::pg_list_len(p0.cast()) as u64 }
}
pub fn fast_item(p0: *mut u8, a1: u64) -> u64 {
    unsafe { pg::pg_list_nth_ptr::<u8>(p0.cast(), a1 as usize).map_or(0, |p| p_u64(p)) }
}

/* ---- High-level safe-ish PG leaf helpers ---- */
#[inline]
pub fn p_u64<T>(p: *const T) -> u64 {
    p as usize as u64
}
#[inline]
pub fn opaque<T>(p: *const T) -> *mut u8 {
    p.cast_mut().cast()
}
#[inline]
pub fn u64_p<T>(v: u64) -> *mut T {
    v as usize as *mut T
}
#[inline]
pub unsafe fn fn_ptr<F: Copy>(p: *const u8) -> F {
    debug_assert_eq!(core::mem::size_of::<F>(), core::mem::size_of::<*const u8>());
    unsafe { ptr::read((&raw const p).cast::<F>()) }
}
#[inline]
pub fn mcxt_cur() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}
#[inline]
pub fn mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = cx;
        old
    }
}
#[inline]
pub fn mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    u64_p(fast_parent(opaque(cx)))
}
#[inline]
pub fn mcxt_chunk_cx(p: *const u8) -> *mut HostMemCtx {
    u64_p(fast_owner(opaque(p)))
}
#[inline]
pub fn is_parallel_worker() -> bool {
    unsafe { ParallelWorkerNumber >= 0 }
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
pub use sift_pg_base::pg::check_interrupts;
#[inline]
pub fn palloc(sz: usize) -> Result<*mut u8, SiftError> {
    let cx = mcxt_cur();
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}
#[inline]
pub fn palloc0(sz: usize) -> Result<*mut u8, SiftError> {
    let cx = mcxt_cur();
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}
#[inline]
pub fn mcxt_alloc(cx: *mut HostMemCtx, sz: usize) -> Result<*mut u8, SiftError> {
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}
#[inline]
pub fn mcxt_alloc0(cx: *mut HostMemCtx, sz: usize) -> Result<*mut u8, SiftError> {
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}
#[inline]
pub fn mcxt_alloc_aligned(
    cx: *mut HostMemCtx,
    sz: usize,
    al: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    let fl = if zero { 4 } else { 0 };
    unsafe { c_try(|| MemoryContextAllocAligned(cx, sz, al, fl)) }
}
#[inline]
pub fn mcxt_alloc_huge(cx: *mut HostMemCtx, sz: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let fl = 1 | if zero { 4 } else { 0 };
    unsafe { c_try(|| MemoryContextAllocExtended(cx, sz, fl)) }
}
#[inline]
pub fn mcxt_create_small(
    parent: *mut HostMemCtx,
    name: &CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe { c_try(|| AllocSetContextCreateInternal(parent, name.as_ptr(), 0, 1024, 8192)) }
}
#[inline]
pub fn pwt_slot_getattr(sl: *mut sift_abi::HostSlot, att: c_int) -> Result<(u64, bool), SiftError> {
    unsafe {
        c_try(|| {
            let s = sl.cast();
            sift_pg_base::pg::exec::slot_getsomeattrs(s, att);
            let idx = (att - 1) as usize;
            (
                *sift_pg_base::pg::exec::slot_values(s).add(idx) as u64,
                *sift_pg_base::pg::exec::slot_isnull(s).add(idx),
            )
        })
    }
}
#[inline]
pub fn pwt_slot_getallattrs(sl: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            let s = sl.cast();
            sift_pg_base::pg::exec::slot_getsomeattrs(
                s,
                sift_pg_base::pg::exec::slot_natts(s) as c_int,
            );
        })
    }
}
#[inline]
pub fn pwt_release_slot_buf(sl: *mut sift_abi::HostSlot, buf: &mut i32) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            if *buf != 0 {
                fast_clear(sl.cast());
                sift_pg_base::pg::buf::release_buffer(*buf);
                *buf = 0;
            }
        })
    }
}
#[inline]
pub fn pwt_type(
    oid: u32,
    flags: c_int,
    info: *mut sift_abi::handles::FmgrInfo,
    ctx: *mut HostMemCtx,
    equality: bool,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_pwt_type(oid, flags, info, ctx, equality, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn pwt_unpack(value: u64) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_pwt_unpack(value, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn pwt_statistic(relid: u32, att: c_int) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_pwt_statistic(relid, att, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn pwt_key_read(
    keys: *mut sift_abi::handles::IndexRuntimeKeyInfo,
    idx: c_int,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_pwt_key_read(keys, idx, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_param(
    params: *mut sift_abi::handles::ParamListInfoData,
    id: c_int,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_plan_param(params, id, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_rte(
    root: *mut sift_abi::HostPlannerInfo,
    estate: *mut sift_abi::PgExecutorState,
    index: u32,
    att: c_int,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_plan_rte(root, estate, index, att, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_distinct(
    root: *mut sift_abi::HostPlannerInfo,
    expr: *mut sift_abi::PgNode,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_plan_distinct(root, expr, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_eval(
    state: *mut sift_abi::handles::ExprState,
    ctx: *mut sift_abi::PgExprContext,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_plan_eval(state, ctx, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_source_cost(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    exprs: *mut sift_abi::PgList,
    source: *const sift_abi::handles::SiftAggRelSource,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe { c_try(|| sift_plan_source_cost(root, rel, exprs, source, r.as_mut_ptr()))? };
    Ok(r)
}
#[inline]
pub fn plan_sort_cost(
    root: *mut sift_abi::HostPlannerInfo,
    cost: f64,
    rows: f64,
    width: c_int,
    memory: c_int,
    limit: f64,
) -> Result<[u64; 8], SiftError> {
    let mut r = [0u64; 8];
    unsafe {
        c_try(|| sift_plan_sort_cost(root, cost, rows, width, memory, limit, r.as_mut_ptr()))?
    };
    Ok(r)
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
#[inline]
pub fn list_len(l: *const sift_abi::PgList) -> i32 {
    unsafe { pg::pg_list_len(l.cast()) as i32 }
}
#[inline]
pub fn list_nth_ptr(l: *const sift_abi::PgList, i: i32) -> *mut u8 {
    unsafe { pg::pg_list_nth_ptr(l.cast(), i as usize).expect("valid list index") }
}
#[inline]
pub fn list_nth_i32(l: *const sift_abi::PgList, i: i32) -> i32 {
    unsafe { pg::pg_cell_int(list_cell(l, i)) }
}
#[inline]
pub(crate) fn list_nth_oid(l: *const sift_abi::PgList, i: i32) -> u32 {
    unsafe { pg::pg_cell_oid(list_cell(l, i)) }
}
#[inline]
fn list_cell(l: *const sift_abi::PgList, i: i32) -> *mut pg::ListCell {
    unsafe { pg::pg_list_nth_cell(l.cast(), i as usize).expect("valid list index") }
}
#[inline]
pub fn node_tag(n: *const sift_abi::PgNode) -> u64 {
    fast_tag(opaque(n))
}
#[inline]
pub fn node_fields(kind: u32, p: *const u8) -> Result<[u64; 8], SiftError> {
    let mut r = [0; 8];
    unsafe {
        match kind {
            0 => sift_plan_read_var(p.cast(), r.as_mut_ptr()),
            1 => sift_plan_read_constant(p.cast(), r.as_mut_ptr()),
            2 => sift_plan_read_param(p.cast(), r.as_mut_ptr()),
            3 => sift_plan_read_operator(p.cast(), r.as_mut_ptr()),
            4 => sift_plan_read_function(p.cast(), r.as_mut_ptr()),
            5 => sift_plan_read_nulltest(p.cast(), r.as_mut_ptr()),
            6 => sift_plan_read_scalar_array(p.cast(), r.as_mut_ptr()),
            7 => sift_plan_read_case(p.cast(), r.as_mut_ptr()),
            8 => sift_plan_read_target(p.cast(), r.as_mut_ptr()),
            9 => sift_plan_read_window(p.cast(), r.as_mut_ptr()),
            10 => sift_plan_read_condition(p.cast(), r.as_mut_ptr()),
            11 => sift_plan_read_clause(p.cast(), r.as_mut_ptr()),
            12 => sift_plan_read_sort(p.cast(), r.as_mut_ptr()),
            13 => sift_plan_read_restrict(p.cast(), r.as_mut_ptr()),
            14 => sift_plan_read_aggregate(p.cast(), r.as_mut_ptr()),
            15 => sift_plan_read_path(p.cast(), r.as_mut_ptr()),
            16 => sift_plan_read_path_data(p.cast(), r.as_mut_ptr()),
            17 => sift_plan_read_relation(p.cast(), r.as_mut_ptr()),
            18 => sift_plan_read_rel_target(p.cast(), r.as_mut_ptr()),
            19 => sift_plan_read_root(p.cast(), r.as_mut_ptr()),
            20 => sift_plan_query_properties(p.cast(), r.as_mut_ptr()),
            21 => sift_plan_read_grouping(p.cast(), r.as_mut_ptr()),
            22 => sift_plan_read_unwrap(p.cast(), r.as_mut_ptr()),
            _ => {
                return Err(SiftError::invariant(format!("unknown planner node {kind}")));
            }
        }
    }
    Ok(r)
}
#[inline]
pub fn cstr_from_ptr<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(p).to_str().unwrap_or("") }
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
pub fn mcxt_alloc_zeroed<T>(cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    Ok(mcxt_alloc_aligned(
        cx,
        core::mem::size_of::<T>(),
        core::mem::align_of::<T>(),
        true,
    )?
    .cast::<T>())
}
#[inline]
pub fn window_path_methods() -> *const u8 {
    u64_p(unsafe { sift_fast_window_path() })
}
#[inline]
pub fn window_plan_methods() -> *const u8 {
    u64_p(unsafe { sift_fast_window_plan() })
}
#[inline]
pub fn topn_path_methods() -> *const u8 {
    u64_p(unsafe { sift_fast_topn_path() })
}
#[inline]
pub fn topn_plan_methods() -> *const u8 {
    u64_p(unsafe { sift_fast_topn_plan() })
}
#[inline]
pub fn pg_type_len_byval(typid: u32) -> Result<(i16, bool), SiftError> {
    let (mut tl, mut bv) = (0i16, false);
    unsafe { c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut bv)) }?;
    Ok((tl, bv))
}
#[inline]
pub unsafe fn pg_realloc(p: *mut u8, sz: usize) -> Result<*mut u8, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let out = unsafe { sift_pg_base::c::sift_host_realloc(p, ptr::null_mut(), sz.max(1), &mut eb) };
    if out.is_null() {
        return Err(sift_pg_base::pg::err_from_buf(
            sift_abi::SiftStatus::ErrOom,
            &eb,
        ));
    }
    Ok(out)
}
#[inline]
pub fn alloc_null_safe_cstr(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = std::ffi::CString::new(s).unwrap_or_default();
    unsafe { c_try(|| crate::pg::externs::MemoryContextStrdup(CurrentMemoryContext, cs.as_ptr())) }
}
#[inline]
pub fn pwt_pg_entry<T: Default + Copy>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    crate::common::pg_run(T::default(), f)
}
