use super::pg;
use super::pg_syms::{
    ExecStartHook, ObjectAccessHook, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT,
    XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT,
    XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE, sift_db_has_extension, sift_r3_before_hooks, sift_r3_sift_hooks,
    standard_ExecutorFinish, standard_ExecutorStart,
};
use super::{io_meta, io_stream};
use crate::crt::host::{misc, shm_budget};
use crate::crt::meta_peek::SIFT_FORMAT2_MAJOR;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{PgExplainState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::pg_consts::{SIFT_MAINT_TIER_DEFAULT, SIFT_MK_QUARANTINE_MARK};
use sift_maint::sched::request::CMaintReq;
use sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_needs_mark;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::rel::OpenRel;
use sift_pg_base::pg::types::LockMode;
sift_pg_base::pg_backend_local! {
    pub(crate) static PREV_GUARD_START: Cell<Option<ExecStartHook>> = const { Cell::new(None) };
    pub(crate) static PREV_OA_HOOK: Cell<Option<ObjectAccessHook>> = const { Cell::new(None) };
}
#[repr(C)]
pub(crate) struct CWorkerExtra {
    pub(crate) db: u32,
    pub(crate) kind: c_int,
    pub(crate) slot: c_int,
    pub(crate) claim: u64,
}
pub(crate) unsafe extern "C" fn sift_crt_start_worker(p0: *const c_void) -> crate::crt::worker::CWorkerMainFn {
    let ex = unsafe { &*p0.cast::<CWorkerExtra>() };
    let f = crate::crt::worker::sift_rs_r3_worker_get_main(ex.kind);
    crate::crt::worker::sift_rs_r3_worker_started(ex.slot, ex.claim, ex.kind);
    f
}
pub(crate) unsafe extern "C" fn sift_crt_worker_connected(p0: *const c_char, p1: *const c_char) {
    sift_pg_base::ffi_catch_keep!((), unsafe {
        misc::sift_bgw_check_build();
        shm_budget::sift_shm_exit_after_connect();
        if crate::crt::worker::sift_worker_paced() {
            crate::maint::pacer::sift_maint_ring_open();
            crate::maint::pace_crash::sift_f2_pace_reset();
            crate::maint::pace_crash::sift_f2_pace_begin();
        }
        if !p0.is_null() && !p1.is_null() {
            let ty = core::ffi::CStr::from_ptr(p0).to_bytes();
            let nm = core::ffi::CStr::from_ptr(p1).to_bytes();
            let target = nm.get(ty.len() + 1..).unwrap_or(b"");
            let mut cmd = Vec::with_capacity(ty.len() + 4 + target.len() + 1);
            cmd.extend_from_slice(ty);
            cmd.extend_from_slice(b" of ");
            cmd.extend_from_slice(target);
            cmd.push(0);
            super::pg_syms::pgstat_report_activity(3, cmd.as_ptr().cast());
        }
    })
}
/// Looks at one index or table for maintenance it is owed; a derived index says so in `is_derived`.
fn rescan_one(relid: u32, is_derived: &mut bool) -> Result<(), SiftError> {
    let Some(rel) = <OpenRel>::existing(relid, LockMode::ACCESS_SHARE)? else { return Ok(()) };
    let index = rel.as_ptr().cast();
    // SAFETY: the relation stays open until `rel` is dropped.
    unsafe {
        if sift_quarantine_needs_mark(&*index) {
            crate::maint::runtime::enqueue(&CMaintReq {
                db: crate::maint::my_db_id(),
                rel: relid,
                kind: SIFT_MK_QUARANTINE_MARK,
                tier: SIFT_MAINT_TIER_DEFAULT,
                ..Default::default()
            });
            return Ok(());
        }
        if super::pg_syms::sift_am_oid_is_derived(super::leaf::q_sql::sql_rel_am(&rel)) {
            *is_derived = true;
            let mut restart = false;
            pg::sift_crt_pg_derived_wants_restart(index, &mut restart)?;
            if restart {
                let _ = pg::sift_crt_pg_derived_request(index);
            }
            return Ok(());
        }
        if io_meta::peek_meta_page(&rel)?.major == SIFT_FORMAT2_MAJOR {
            pg::sift_crt_pg_rescan(index)?;
        }
        Ok(())
    }
}
pub(crate) extern "C" fn sift_crt_rescan_relation(
    relid: u32,
    is_derived: Option<&mut bool>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let mut derived = false;
    let res = rescan_one(relid, &mut derived);
    if derived && let Some(flag) = is_derived {
        *flag = true;
    }
    super::write_res(err, res)
}
pub(crate) unsafe extern "C" fn sift_crt_status_candidate(
    candidate: *mut c_void,
    row: *mut c_void,
    emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *emit = false;
        super::write_out_res(
            emit.as_mut(),
            &mut *err,
            crate::csys::sql_status::sift_rs_status_one(&*candidate.cast(), &mut *row.cast()),
        )
    }
}
fn is_xact_end(ev: c_int) -> bool {
    matches!(ev, XACT_EVENT_COMMIT | XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_COMMIT | XACT_EVENT_PARALLEL_ABORT)
}
pub(crate) extern "C" fn cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if is_xact_end(ev) {
        unsafe {
            pg_global::call(|eb| crate::crt::cachebudget_evict::sift_rs_r3_cache_xact_end(eb));
        }
    }
}
pub(crate) fn cache_reclaim_cb() {
    unsafe {
        pg_global::call(|eb| crate::crt::cachebudget_evict::sift_rs_r3_cache_reclaim_for_admit(eb));
    }
}
pub(crate) unsafe extern "C-unwind" fn cache_assign_cb(newval: c_int, extra: *mut c_void) {
    unsafe {
        let explicit = !extra.is_null() && *extra.cast::<bool>();
        pg_global::call(|eb| crate::crt::cachebudget_evict::sift_rs_r3_cache_assign(newval, explicit, eb));
    }
}
pub(crate) extern "C" fn prog_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::progress::sift_rs_r3_progress_exit();
}
pub(crate) extern "C" fn prog_xact_cb(ev: c_int, _arg: *mut c_void) {
    if is_xact_end(ev) {
        crate::crt::progress::sift_rs_r3_progress_xact_end(matches!(ev, XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT));
    }
}
pub(crate) extern "C" fn prog_subxact_cb(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        crate::crt::progress::sift_rs_r3_progress_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
    }
}
pub(crate) extern "C" fn hor_xact_cb(ev: c_int, _arg: *mut c_void) {
    if is_xact_end(ev) {
        crate::crt::horizon::sift_rs_r3_horizon_xact_end();
    }
}
pub(crate) extern "C" fn hor_subxact_cb(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        crate::crt::horizon::sift_rs_r3_horizon_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
    }
}
pub(crate) extern "C" fn xact_entry(ev: c_int, _arg: *mut c_void) {
    let is_end = matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PREPARE
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    );
    let is_pre_end = matches!(ev, XACT_EVENT_PRE_COMMIT | XACT_EVENT_PRE_PREPARE);
    if is_end {
        sift_pg_base::kept::discard();
    }
    crate::crt::dispatch::sift_rs_r3_dispatch_xact(ev, is_end, is_pre_end);
    if is_end {
        sift_pg_base::kept::discard();
    } else {
        // SAFETY: PostgreSQL called this function, and it holds only plain values.
        unsafe { sift_pg_base::pg::frame::global::result(|| Ok(())) };
    }
}
pub(crate) extern "C" fn subxact_entry(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    if ev == SUBXACT_EVENT_ABORT_SUB {
        sift_pg_base::kept::discard();
    }
    crate::crt::dispatch::sift_rs_r3_dispatch_subxact(ev, sub, parent);
}
pub(crate) extern "C" fn syscache_cb(_arg: usize, cacheid: c_int, hashval: u32) {
    crate::crt::dispatch::sift_rs_r3_dispatch_syscache(cacheid, hashval);
}
pub(crate) extern "C" fn worker_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::worker::sift_rs_r3_worker_release_self();
    #[cfg(feature = "testing")]
    crate::crt::worker::release_held_slots();
}
pub(crate) extern "C" fn par_members_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::parbuild::sift_rs_r3_par_members_exit();
}
pub(crate) extern "C" fn shm_budget_xact_cb(ev: c_int, _arg: *mut c_void) {
    if is_xact_end(ev) {
        shm_budget::sift_crt_shm_budget_xact_end();
    }
}
pub(crate) extern "C-unwind" fn shm_max_mem_assign_cb(newval: c_int, _extra: *mut c_void) {
    shm_budget::sift_crt_shm_max_mem_assign(newval);
}
pub(crate) extern "C" fn comb_lead_exit_cb(_code: c_int, _arg: usize) {
    crate::shm::combiner::sift_rs_comb_lead_exit();
}
pub(crate) extern "C" fn lease_fill_exit_cb(_code: c_int, _arg: usize) {
    crate::shm::lease::sift_rs_lease_fill_exit();
}
pub(crate) extern "C" fn par_pool_exit_cb(_code: c_int, _arg: usize) {
    crate::csys::par_pool::sift_rs_par_pool_before_shmem_exit();
}
pub(crate) extern "C" fn par_pool_proc_exit_cb(_code: c_int, _arg: usize) {
    crate::csys::par_pool::sift_rs_par_pool_proc_exit();
}
pub(crate) extern "C" fn par_pool_fork_cb() {
    crate::csys::par_pool::sift_rs_par_pool_fork_child();
}
#[cfg(feature = "testing")]
pub(crate) extern "C" fn census_exit_cb(_code: c_int, _arg: usize) {
    let has_top = unsafe { !super::pg_syms::TopMemoryContext.is_null() };
    crate::crt::memcensus_limits::sift_rs_r3_census_at_exit(has_top);
}
#[cfg(feature = "testing")]
pub(crate) unsafe extern "C-unwind" fn limits_assign_cb(_newval: *const c_char, extra: *mut c_void) {
    unsafe {
        let defs = pg::sift_crt_pg_defaults();
        let eff = pg::sift_crt_pg_effective();
        let count = pg::sift_crt_pg_limit_count() as usize;
        misc::sift_crt_limits_assign(
            sift_pg_base::guard::opt_slice(extra.cast(), count),
            sift_pg_base::guard::opt_slice(defs, count),
            sift_pg_base::guard::opt_slice_mut(eff, count),
        );
    }
}
pub(crate) unsafe extern "C" fn guard_exec_start(qd: *mut sift_pg_sys::pg::QueryDesc, ef: c_int) {
    unsafe {
        misc::sift_parallel_check_build();
        if let Some(f) = PREV_GUARD_START.with(Cell::get) {
            f(qd.cast(), ef);
        } else {
            standard_ExecutorStart(qd.cast(), ef);
        }
    }
}
pub(crate) unsafe extern "C" fn per_plan(es: *mut PgExplainState) {
    unsafe {
        if pg::sift_crt_pg_explain_state(es) != 0 {
            pg_global::result(|| misc::sift_crt_explain_print_refusals(&*es));
        }
    }
}
pub(crate) unsafe extern "C" fn per_node(ps: *mut c_void, es: *mut PgExplainState) {
    unsafe {
        if pg::sift_crt_pg_explain_state(es) != 0 {
            use sift_pg_sys::pg as sys_pg;
            let plan = (*ps.cast::<sys_pg::PlanState>()).plan;
            let idx = match (*plan).type_ {
                sys_pg::NodeTag::T_IndexScan => (*plan.cast::<sys_pg::IndexScan>()).indexid,
                sys_pg::NodeTag::T_IndexOnlyScan => (*plan.cast::<sys_pg::IndexOnlyScan>()).indexid,
                sys_pg::NodeTag::T_BitmapIndexScan => (*plan.cast::<sys_pg::BitmapIndexScan>()).indexid,
                _ => 0,
            };
            if idx != 0 {
                misc::sift_explain_index(es, idx);
            }
        }
    }
}
pub(crate) unsafe extern "C" fn entry_start(qd: *mut sift_pg_sys::pg::QueryDesc, ef: c_int) {
    unsafe {
        let enabled = sift_db_has_extension();
        let fp = if enabled { sift_r3_sift_hooks.start } else { sift_r3_before_hooks.start };
        if let Some(f) = fp {
            f(qd.cast(), ef);
        } else {
            standard_ExecutorStart(qd.cast(), ef);
        }
        if enabled {
            sift_pg_agg_plan::plan::fuse::scope::fuse_dependencies(PgRef::from_raw(qd.cast()));
        }
    }
}
pub(crate) unsafe extern "C" fn entry_finish(qd: *mut sift_pg_sys::pg::QueryDesc) {
    unsafe {
        let fp = if sift_db_has_extension() { sift_r3_sift_hooks.finish } else { sift_r3_before_hooks.finish };
        if let Some(f) = fp {
            f(qd.cast());
        } else {
            standard_ExecutorFinish(qd.cast());
        }
    }
}
pub(crate) unsafe extern "C-unwind" fn sr_stream_cb(
    _stream: *mut sift_pg_sys::pg::ReadStream,
    private_data: *mut c_void,
    per_buffer_data: *mut c_void,
) -> u32 {
    // SAFETY: `sr_stream_begin` gives the reader that owns the stream and a `u32` for each buffer.
    unsafe {
        let sr = &mut *private_data.cast::<crate::crt::reader::CStreamReader>();
        let Some(page) = crate::crt::reader::next_stream_page(sr) else {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        };
        if !per_buffer_data.is_null() {
            per_buffer_data.cast::<u32>().write_unaligned(page);
        }
        let mut hint = sr.pf_cur;
        let block = io_stream::sift_crt_sr_page_block(sr, page, &mut hint);
        sr.pf_cur = hint;
        block
    }
}
pub(crate) use super::cb_hooks::{
    forget_del_files, forget_sub_files, index_retire_begin, index_retire_xact, object_access,
};
