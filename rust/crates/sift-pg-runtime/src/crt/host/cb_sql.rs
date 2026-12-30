use super::pg;
use super::pg_syms::{
    ExecStartHook, ObjectAccessHook, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT,
    XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE, sift_db_has_extension,
    sift_r3_before_hooks, sift_r3_sift_hooks, standard_ExecutorFinish, standard_ExecutorStart,
};
use super::{io_stream, memory_transactions};
#[cfg(feature = "testing")]
use super::{par, shm, worker_par};
use super::{prog_sql, prog_sql_emit};
use crate::crt::host::{misc, shm_budget, sql, sql_inspect};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgExplainState, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::group::argext::{SIFT_ARG_MAX, SIFT_ARG_MIN};
use sift_pg_base::pg::frame::global as pg_global;
sift_pg_base::pg_backend_local! {
    pub(crate) static PREV_GUARD_START: Cell<Option<ExecStartHook>> = const { Cell::new(None) };
    pub(crate) static PREV_OA_HOOK: Cell<Option<ObjectAccessHook>> = const { Cell::new(None) };
}
#[repr(C)]
struct CWorkerExtra {
    db: u32,
    kind: c_int,
    slot: c_int,
    claim: u64,
}
pub(crate) unsafe extern "C" fn sift_crt_start_worker(
    p0: *const c_void,
) -> crate::crt::worker::CWorkerMainFn {
    let ex = unsafe { &*p0.cast::<CWorkerExtra>() };
    let f = crate::crt::worker::sift_rs_r3_worker_get_main(ex.kind);
    crate::crt::worker::sift_rs_r3_worker_started(ex.slot, ex.claim, ex.kind);
    f
}
pub(crate) unsafe extern "C" fn sift_crt_worker_connected(p0: *const c_char, p1: *const c_char) {
    sift_pg_base::ffi_catch_or!((), unsafe {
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
pub(crate) unsafe extern "C" fn sift_crt_rescan_relation(
    relid: u32,
    is_derived: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::write_res(
            err,
            crate::crt::host::leaf::op::rescan_one_body(relid, is_derived),
        )
    }
}
pub(crate) unsafe extern "C" fn sift_crt_status_candidate(
    candidate: *mut c_void,
    row: *mut c_void,
    emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *emit = false;
        match crate::csys::sql_status::sift_rs_status_one(&*candidate.cast(), row.cast(), &mut *err)
        {
            Ok(should_emit) => {
                *emit = should_emit;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[inline]
unsafe fn fc_relid(fc: *mut u8) -> u32 {
    unsafe { pg::sift_crt_pg_arg(fc.cast_const().cast(), 0) as u32 }
}
#[inline]
unsafe fn fc_opt_relid(fc: *mut u8) -> (bool, u32) {
    unsafe {
        let isnull = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0;
        (isnull, if isnull { 0 } else { fc_relid(fc) })
    }
}
macro_rules! sql_entry {
    ($name:ident, |$fc:ident, $d:ident, $n:ident, $err:ident| $body:expr) => {
        #[unsafe(no_mangle)]
        pub(crate) unsafe extern "C" fn $name(
            $fc: *mut c_void,
            $d: &mut usize,
            $n: &mut bool,
            $err: *mut SiftErrBuf,
        ) -> SiftStatus {
            $body
        }
    };
}
sql_entry!(sift_resource_usage_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, prog_sql_emit::sift_crt_resource_usage(fc.cast()))
});
sql_entry!(sift_resource_bounds_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, prog_sql::sift_crt_resource_bounds(fc.cast()))
});
sql_entry!(sift_progress_rows_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, prog_sql_emit::sift_crt_progress_rows(fc.cast()))
});
sql_entry!(
    sift_scope_refresh_as_owner_entry,
    |fc, _d, _n, err| unsafe {
        super::write_res(err, misc::sift_crt_scope_refresh_as_owner(fc.cast()))
    }
);
sql_entry!(sift_in_follow_refresh_entry, |_fc, d, _n, _err| {
    *d = usize::from(misc::sift_crt_in_follow_refresh());
    SiftStatus::Ok
});
sql_entry!(sift_check_raise_entry, |fc, _d, _n, err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0) as u32;
    let heapall = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) != 0;
    crate::crt::errctx_extlock::sift_rs_r3_check_relation(
        ptr::null_mut(),
        relid,
        heapall,
        &mut *err,
    )
});
sql_entry!(sift_check_one_entry, |fc, _d, _n, err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0) as u32;
    let heapall = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) != 0;
    let max_p = pg::sift_crt_pg_arg(fc.cast_const().cast(), 2) as i32;
    memory_transactions::sift_crt_check_one(fc.cast(), relid, heapall, max_p, err)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_progress_frames_entry, |fc, d, _n, err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0) as u32;
    let count = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as i32;
    super::write_out_res(
        d,
        err,
        prog_sql_emit::sift_crt_test_progress_frames(relid, count).map(usize::from),
    )
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_limits_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, misc::sift_crt_test_limits(fc.cast()))
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_xact_dispatches_entry, |_fc, d, _n, _err| {
    *d = worker_par::sift_crt_dispatch_count() as usize;
    SiftStatus::Ok
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_plan_work_entry, |_fc, d, _n, err| unsafe {
    let w = super::pg_syms::sift_r3_last_work;
    let s = std::format!(
        "{},{},{},{},{},{}\0",
        w.joins,
        w.specs,
        w.legs,
        w.btrees,
        w.lateral_copies,
        w.plan_passes
    );
    super::write_out_res(
        d,
        err,
        pg::sift_crt_pg_cstring_text(s.as_ptr().cast_mut().cast()),
    )
});
sql_entry!(sift_may_inspect_sql_entry, |fc, d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    super::write_out_res(
        d,
        err,
        sql_inspect::sift_crt_may_inspect_sql(isnull, relid, false).map(usize::from),
    )
});
sql_entry!(sift_may_inspect_outer_entry, |fc, d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    super::write_out_res(
        d,
        err,
        sql_inspect::sift_crt_may_inspect_sql(isnull, relid, true).map(usize::from),
    )
});
sql_entry!(sift_require_owner_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    super::write_res(err, sql_inspect::sift_crt_require_owner(isnull, relid))
});
sql_entry!(sift_require_select_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    super::write_res(err, sql_inspect::sift_crt_require_select(isnull, relid))
});
sql_entry!(sift_argmax_trans_entry, |fc, d, n, err| unsafe {
    super::write_res(
        err,
        sql_inspect::sift_crt_argext_trans(fc.cast(), SIFT_ARG_MAX).map(|opt| {
            *n = opt.is_none();
            *d = opt.unwrap_or(0);
        }),
    )
});
sql_entry!(sift_argmin_trans_entry, |fc, d, n, err| unsafe {
    super::write_res(
        err,
        sql_inspect::sift_crt_argext_trans(fc.cast(), SIFT_ARG_MIN).map(|opt| {
            *n = opt.is_none();
            *d = opt.unwrap_or(0);
        }),
    )
});
sql_entry!(sift_argmax_combine_entry, |fc, d, n, err| unsafe {
    super::write_res(
        err,
        sql_inspect::sift_crt_argext_combine(fc.cast(), SIFT_ARG_MAX).map(|opt| {
            *n = opt.is_none();
            *d = opt.unwrap_or(0);
        }),
    )
});
sql_entry!(sift_argmin_combine_entry, |fc, d, n, err| unsafe {
    super::write_res(
        err,
        sql_inspect::sift_crt_argext_combine(fc.cast(), SIFT_ARG_MIN).map(|opt| {
            *n = opt.is_none();
            *d = opt.unwrap_or(0);
        }),
    )
});
sql_entry!(sift_argext_serial_entry, |fc, d, _n, err| unsafe {
    super::write_out_res(d, err, sql_inspect::sift_crt_argext_serial(fc.cast()))
});
sql_entry!(sift_argext_deserial_entry, |fc, d, _n, err| unsafe {
    super::write_out_res(d, err, sql_inspect::sift_crt_argext_deserial(fc.cast()))
});
sql_entry!(sift_argext_final_entry, |fc, d, n, err| unsafe {
    super::write_res(
        err,
        sql_inspect::sift_crt_argext_final(fc.cast()).map(|opt| {
            *n = opt.is_none();
            if let Some(v) = opt {
                *d = v;
            }
        }),
    )
});
sql_entry!(sift_tokenize_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, sql_inspect::sift_crt_tokenize(fc.cast()))
});
sql_entry!(sift_index_format_entry, |fc, d, _n, err| unsafe {
    sql::sift_crt_index_format(fc.cast(), fc_relid(fc.cast()), &mut *err)
        .map(|v| *d = v)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_parts_entry, |fc, _d, _n, err| unsafe {
    sql::sift_crt_parts(fc.cast(), fc_relid(fc.cast()), &mut *err)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_space_entry, |fc, _d, _n, err| unsafe {
    sql::sift_crt_space(fc.cast(), fc_relid(fc.cast()), &mut *err)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_maintain_entry, |fc, _d, _n, err| unsafe {
    sql::sift_crt_maintain(fc.cast(), fc_relid(fc.cast()), &mut *err)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_status_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    sql::sift_crt_status(fc.cast(), !isnull, relid, false, &mut *err)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_status_health_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc.cast());
    sql::sift_crt_status(fc.cast(), !isnull, relid, true, &mut *err)
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(sift_derived_lag_entry, |fc, d, n, err| unsafe {
    *d = 0;
    *n = true;
    crate::csys::sql_status::sift_rs_derived_lag(fc_relid(fc.cast()), &mut *err)
        .map(|opt| {
            if let Some(v) = opt {
                *d = v;
                *n = false;
            }
        })
        .err()
        .unwrap_or(SiftStatus::Ok)
});
sql_entry!(
    sift_table_options_unapplied_entry,
    |fc, d, _n, err| unsafe {
        crate::csys::sql_status::sift_rs_table_options_unapplied(fc_relid(fc.cast()), &mut *err)
            .map(|ok| *d = usize::from(ok))
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
);
sql_entry!(sift_l0_backlog_due_entry, |fc, d, _n, err| unsafe {
    crate::csys::sql_status::sift_rs_l0_backlog_due(fc_relid(fc.cast()), &mut *err)
        .map(|ok| *d = usize::from(ok))
        .err()
        .unwrap_or(SiftStatus::Ok)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_f2_epoch_leave_entry, |fc, _d, _n, err| unsafe {
    super::write_res(err, shm::sift_crt_test_f2_epoch_leave(fc_relid(fc.cast())))
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_f2_epoch_stats_entry, |fc, d, _n, err| unsafe {
    super::write_out_res(d, err, shm::sift_crt_test_f2_epoch_stats(fc.cast()))
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_par_pool_idle_entry, |_fc, d, _n, _err| {
    *d = usize::from(par::sift_crt_test_par_pool_idle());
    SiftStatus::Ok
});
pub(crate) unsafe extern "C" fn cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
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
pub(crate) unsafe extern "C" fn cache_assign_cb(
    newval: c_int,
    extra: *mut sift_abi::handles::GucExtra,
) {
    unsafe {
        let explicit = !extra.is_null() && *extra.cast::<bool>();
        pg_global::call(|eb| {
            crate::crt::cachebudget_evict::sift_rs_r3_cache_assign(newval, explicit, eb)
        });
    }
}
pub(crate) unsafe extern "C" fn prog_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::progress::sift_rs_r3_progress_exit();
}
pub(crate) unsafe extern "C" fn prog_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        crate::crt::progress::sift_rs_r3_progress_xact_end(matches!(
            ev,
            XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT
        ));
    }
}
pub(crate) unsafe extern "C" fn prog_subxact_cb(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        crate::crt::progress::sift_rs_r3_progress_subxact(
            ev == SUBXACT_EVENT_ABORT_SUB,
            sub,
            parent,
        );
    }
}
pub(crate) unsafe extern "C" fn hor_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        crate::crt::horizon::sift_rs_r3_horizon_xact_end();
    }
}
pub(crate) unsafe extern "C" fn hor_subxact_cb(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        crate::crt::horizon::sift_rs_r3_horizon_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
    }
}
pub(crate) unsafe extern "C" fn xact_entry(ev: c_int, _arg: *mut c_void) {
    let is_end = matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PREPARE
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    );
    let is_pre_end = matches!(ev, XACT_EVENT_PRE_COMMIT | XACT_EVENT_PRE_PREPARE);
    crate::crt::dispatch::sift_rs_r3_dispatch_xact(ev, is_end, is_pre_end);
}
pub(crate) unsafe extern "C" fn subxact_entry(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    crate::crt::dispatch::sift_rs_r3_dispatch_subxact(ev, sub, parent);
}
pub(crate) unsafe extern "C" fn syscache_cb(_arg: usize, cacheid: c_int, hashval: u32) {
    crate::crt::dispatch::sift_rs_r3_dispatch_syscache(cacheid, hashval);
}
pub(crate) unsafe extern "C" fn worker_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::worker::sift_rs_r3_worker_release_self();
    #[cfg(feature = "testing")]
    crate::crt::worker::release_held_slots();
}
pub(crate) unsafe extern "C" fn par_members_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::parbuild::sift_rs_r3_par_members_exit();
}
pub(crate) unsafe extern "C" fn shm_budget_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        shm_budget::sift_crt_shm_budget_xact_end();
    }
}
pub(crate) unsafe extern "C" fn shm_max_mem_assign_cb(
    newval: c_int,
    _extra: *mut sift_abi::handles::GucExtra,
) {
    shm_budget::sift_crt_shm_max_mem_assign(newval);
}
pub(crate) unsafe extern "C" fn comb_lead_exit_cb(_code: c_int, _arg: usize) {
    crate::shm::combiner::sift_rs_comb_lead_exit();
}
pub(crate) unsafe extern "C" fn lease_fill_exit_cb(_code: c_int, _arg: usize) {
    crate::shm::lease::sift_rs_lease_fill_exit();
}
pub(crate) unsafe extern "C" fn par_pool_exit_cb(_code: c_int, _arg: usize) {
    crate::csys::par_pool::sift_rs_par_pool_before_shmem_exit();
}
pub(crate) unsafe extern "C" fn par_pool_proc_exit_cb(_code: c_int, _arg: usize) {
    crate::csys::par_pool::sift_rs_par_pool_proc_exit();
}
pub(crate) unsafe extern "C" fn par_pool_fork_cb() {
    crate::csys::par_pool::sift_rs_par_pool_fork_child();
}
#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn census_exit_cb(_code: c_int, _arg: usize) {
    let has_top = unsafe { !super::pg_syms::TopMemoryContext.is_null() };
    crate::crt::memcensus_limits::sift_rs_r3_census_at_exit(has_top);
}
#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn limits_assign_cb(
    _newval: *const c_char,
    extra: *mut sift_abi::handles::GucExtra,
) {
    unsafe {
        let defs = pg::sift_crt_pg_defaults() as usize as *const i64;
        let eff = pg::sift_crt_pg_effective() as usize as *mut i64;
        let count = pg::sift_crt_pg_limit_count() as usize;
        misc::sift_crt_limits_assign(extra.cast(), defs, eff, count);
    }
}
pub(crate) unsafe extern "C" fn guard_exec_start(qd: *mut sift_abi::handles::QueryDesc, ef: c_int) {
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
            pg_global::result(|| misc::sift_crt_explain_print_refusals(es));
        }
    }
}
pub(crate) unsafe extern "C" fn per_node(ps: *mut c_void, es: *mut PgExplainState) {
    unsafe {
        if pg::sift_crt_pg_explain_state(es) != 0 {
            let idx = pg::sift_crt_pg_plan_index(ps.cast_const().cast()) as u32;
            if idx != 0 {
                misc::sift_explain_index(es, idx);
            }
        }
    }
}
pub(crate) unsafe extern "C" fn entry_start(qd: *mut sift_abi::handles::QueryDesc, ef: c_int) {
    unsafe {
        let enabled = sift_db_has_extension();
        let fp = if enabled {
            sift_r3_sift_hooks.start
        } else {
            sift_r3_before_hooks.start
        };
        if let Some(f) = fp {
            f(qd.cast(), ef);
        } else {
            standard_ExecutorStart(qd.cast(), ef);
        }
        if enabled {
            sift_pg_agg_plan::plan::fuse::scope::fuse_dependencies(qd.cast());
        }
    }
}
pub(crate) unsafe extern "C" fn entry_finish(qd: *mut sift_abi::handles::QueryDesc) {
    unsafe {
        let fp = if sift_db_has_extension() {
            sift_r3_sift_hooks.finish
        } else {
            sift_r3_before_hooks.finish
        };
        if let Some(f) = fp {
            f(qd.cast());
        } else {
            standard_ExecutorFinish(qd.cast());
        }
    }
}
pub(crate) unsafe extern "C" fn sr_stream_cb(
    _stream: *mut c_void,
    private_data: *mut c_void,
    per_buffer_data: *mut c_void,
) -> u32 {
    unsafe {
        let sr = &mut *private_data.cast::<super::pg_syms::CSiftStreamReader>();
        let page = sr.pf_page;
        if page >= sr.pf_end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        sr.pf_page = page + 1;
        if !per_buffer_data.is_null() {
            per_buffer_data.cast::<u32>().write_unaligned(page);
        }
        io_stream::sift_crt_sr_page_block(sr.cast_const_sr(), page, &raw mut sr.pf_cur)
    }
}
trait SrPtrHelper {
    fn cast_const_sr(&self) -> *const crate::crt::reader::CStreamReader;
}
impl SrPtrHelper for super::pg_syms::CSiftStreamReader {
    fn cast_const_sr(&self) -> *const crate::crt::reader::CStreamReader {
        (self as *const Self).cast()
    }
}
pub(crate) use super::cb_hooks::{
    forget_del_files, forget_sub_files, index_retire_begin, index_retire_xact, object_access,
};
