use crate::abi::consts::{SIG_BLOCK, SIG_SETMASK};
use crate::col::compress::{sift_colz_thread_fini, sift_colz_thread_init};
use crate::crt::host::cb_sql::{par_pool_exit_cb, par_pool_fork_cb, par_pool_proc_exit_cb};
use crate::crt::host::leaf::queries::type_align;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    on_proc_exit, pgWalUsage, pthread_atfork,
    pthread_sigmask, relation_close, sift_dsm_try, sigdelset, sigfillset,
};
use crate::crt::host::shm_budget;
use crate::csys::{par_pool, sql_api};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::HostRel;
use sift_pg_agg_plan_cold::plan::maint::inspect;
use sift_pg_col::host::types;
use sift_pg_sys::pg::{InterruptHoldoffCount, ProcDiePending, QueryCancelHoldoffCount, QueryCancelPending};
sift_pg_base::pg_backend_local! {
    static PAR_LEASE: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
    static PAR_EXIT_REG: Cell<bool> = const { Cell::new(false) };
}
/// The new table is zeroed, and that is how the counters start.
extern "C" fn par_lease_init(_table: *mut c_void, _arg: *mut c_void) {}
pub(crate) fn sql_rel_am(rel: &HostRel) -> u32 {
    let mut raw = [0u32; 20];
    // SAFETY: the relation is open, and the record is writable.
    unsafe { pg::sift_crt_pg_relation_info(rel.as_ptr().cast(), raw.as_mut_ptr().cast()) };
    raw[3]
}
/// The time, and the bytes of WAL that this backend has written.
pub(crate) fn sql_now_and_wal() -> (i64, u64) {
    // SAFETY: only this backend writes its counters.
    unsafe { (crate::crt::host::sift_r3_host_now_us(), pgWalUsage.wal_bytes) }
}
/// A finished step of `sift.maintain()`.
pub(crate) struct MaintObs<'a> {
    pub(crate) relid: u32,
    pub(crate) eff_step: u32,
    pub(crate) start_ts: i64,
    pub(crate) wal_delta: u64,
    pub(crate) duration_ms: u64,
    pub(crate) res: &'a sql_api::CMaintainResult,
}
pub(crate) fn sql_note_maint_obs(o: &MaintObs<'_>) {
    // SAFETY: notes a finished step in shared memory from the backend thread.
    unsafe {
        let r = o.res;
        let db = crate::crt::host::pg_syms::MyDatabaseId;
        if !r.busy {
            inspect::sift_maint_rel_obs_note_run(db, o.relid, o.wal_delta, o.duration_ms, 0, 0, 5);
        }
        inspect::sift_maint_history_note_step(
            sift_pg_agg_plan_cold::plan::maint::inspect::SiftMaintHistoryNoteStepArgs {
                db,
                rel: o.relid,
                kind: 14,
                tier: 1,
                step: o.eff_step,
                trigger: 5,
                flags: 3,
                started_at: o.start_ts,
                bytes_written: 0,
                wal_bytes: o.wal_delta as i64,
                blocks_before: r.blocks_before,
                blocks_after: r.blocks_after,
                shrink_blocked: r.shrink_blocked,
                sqlstate: 0,
            },
        );
    }
}
pub(crate) fn sql_api_close(r: &mut sql_api::CApiRel, lock: c_int) {
    if !r.rel.is_null() {
        // SAFETY: the record owns one open of the relation.
        unsafe { relation_close(r.rel, lock) };
        r.rel = ptr::null_mut();
    }
}
pub(crate) fn par_lease_get() -> *mut u8 {
    unsafe {
        if !PAR_LEASE_TRIED.with(Cell::get) {
            PAR_LEASE_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try(
                c"sift_par_helpers_2".as_ptr(),
                mem::size_of::<par_pool::CParLease>() + 128,
                par_lease_init,
            );
            if !raw.is_null() {
                PAR_LEASE.with(|c| c.set(type_align(128, raw.cast())));
            }
        }
        PAR_LEASE.with(Cell::get)
    }
}
pub(crate) fn par_lease_clear() -> u64 {
    PAR_LEASE.with(|c| c.set(ptr::null_mut()));
    PAR_LEASE_TRIED.with(|c| c.set(false));
    0
}
pub(crate) fn par_pool_reg_exit() -> u64 {
    unsafe {
        if !PAR_EXIT_REG.with(Cell::get) {
            PAR_EXIT_REG.with(|c| c.set(true));
            shm_budget::sift_shm_register_before_exit(par_pool_exit_cb, 0);
            on_proc_exit(par_pool_proc_exit_cb, 0);
            let _ = pthread_atfork(None, None, Some(par_pool_fork_cb));
        }
        0
    }
}
pub(crate) fn par_colz_init() -> u64 {
    sift_colz_thread_init();
    0
}
pub(crate) fn par_colz_fini() -> u64 {
    sift_colz_thread_fini();
    0
}
pub(crate) fn par_should_cancel() -> u64 {
    unsafe {
        u64::from(
            InterruptHoldoffCount == 0
                && (ProcDiePending != 0 || (QueryCancelPending != 0 && QueryCancelHoldoffCount == 0)),
        )
    }
}
pub(crate) unsafe fn par_sigmask_push(p0: *mut u8, i0: i64) -> u64 {
    unsafe {
        if (i0 as usize) < 128 {
            return 0;
        }
        let mut full = [0u8; 128];
        if sigfillset(full.as_mut_ptr().cast()) != 0 {
            return 0;
        }
        let fault_sigs: [c_int; 7] =
            if cfg!(target_os = "macos") { [4, 5, 6, 8, 10, 11, 12] } else { [4, 5, 6, 7, 8, 11, 31] };
        for sig in fault_sigs {
            let _ = sigdelset(full.as_mut_ptr().cast(), sig);
        }
        u64::from(pthread_sigmask(SIG_BLOCK, full.as_ptr().cast(), p0.cast()) == 0)
    }
}
pub(crate) unsafe fn par_sigmask_pop(p0: *const u8) -> u64 {
    unsafe {
        let _ = pthread_sigmask(SIG_SETMASK, p0.cast(), ptr::null_mut());
        0
    }
}
pub(crate) unsafe fn par_arena_init(p0: *mut u8, p1: *mut u8, sz: &[usize; 3]) {
    unsafe {
        use types::CArena;
        let arenas = p0.cast::<CArena>();
        let slab = p1;
        *arenas = CArena { base: slab, cap: sz[0], used: 0, high_water: 0 };
        *arenas.add(1) = CArena { base: slab.add(sz[0]), cap: sz[1], used: 0, high_water: 0 };
        *arenas.add(2) = CArena { base: slab.add(sz[0] + sz[1]), cap: sz[2], used: 0, high_water: 0 };
    }
}
