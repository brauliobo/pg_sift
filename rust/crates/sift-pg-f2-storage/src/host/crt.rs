use super::*;
use core::ffi::c_void;
use sift_f2_tier::fc_shm::{QUOTA_SLOTS, QuotaSlot};
pub type TierQuota = sift_pg_base::pg::shmem::SpinLock<[QuotaSlot; QUOTA_SLOTS]>;
const _: () = assert!(size_of::<TierQuota>() == 8 + 24 * QUOTA_SLOTS);
fn host() -> &'static CrtHost {
    &super::host().crt
}
sift_pg_base::host_table! {
CrtHost;
rs_unsafe fn sift_cache_cx_bytes(cx: *mut sift_abi::HostMemCtx) -> usize;
c_safe fn sift_cache_limit_bytes() -> usize;
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
c_safe fn sift_cache_scan_bytes() -> usize;
c_safe fn sift_cache_tick() -> u64;
c_safe fn sift_cache_used_in_xact(tick: u64) -> bool;
rs_unsafe fn sift_rs_r3_cache_commit(out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_discard_all(err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
rs_unsafe fn sift_rs_r3_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent_in: *mut sift_abi::HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_resync_context(cx: *mut sift_abi::HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
c_safe fn sift_subxact_callback(fn_ptr: CSubXactCb, arg: *mut c_void);
c_safe fn sift_xact_callback(fn_ptr: CXactCb, arg: *mut c_void) -> i32;
c_safe fn sift_xact_touch();
c_unsafe fn sift_progress_build(rel: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, phase: *const c_char);
c_safe fn sift_progress_build_end();
c_safe fn sift_par_divisor(nworkers: i32) -> f64;
c_unsafe fn sift_errctx_pop(ctx: *mut sift_pg_base::abi::engine::CErrCtx);
c_unsafe fn sift_errctx_push(ctx: *mut sift_pg_base::abi::engine::CErrCtx, relid: u32);
c_unsafe fn sift_extension_release(rel: *mut sift_abi::HostRel);
c_unsafe fn sift_horizon_read_unguard(index: *mut sift_abi::HostRel, guarded: bool);
c_unsafe fn sift_horizon_vacuum_read_end(index: *mut sift_abi::HostRel);
rs_unsafe fn sift_horizon_vacuum_reading(index: *mut sift_abi::HostRel) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_horizon_vacuum_reading_other(
    index: *mut sift_abi::HostRel,
) -> Result<Option<u64>, sift_host::SiftError>;
rs_unsafe fn sift_rs_r3_horizon_vac_acquire(
    index: *mut sift_abi::HostRel,
    pin_existing: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_safe fn sift_standby_feedback_horizon() -> sift_pg_core::sys::common::CFullTransactionId;
c_safe fn sift_standby_replay_floor() -> u64;
c_unsafe fn sift_cache_adopt(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_cache_commit() -> bool;
c_unsafe fn sift_cache_create_context(name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_cache_create_context_in(parent: *mut sift_abi::HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_cache_resync_context(cx: *mut sift_abi::HostMemCtx);
rs_unsafe fn sift_cache_retire_context(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_cache_room(need: usize) -> bool;
c_unsafe fn sift_meta_is_f2(rel: *mut sift_abi::HostRel) -> bool;
c_unsafe fn sift_meta_resolve_minor(rel: *mut sift_abi::HostRel) -> u16;
c_unsafe fn sift_wait(w: u32, ms: i64);
c_unsafe fn sift_wal_snapshot_conflict(index: *mut sift_abi::HostRel, blk: u32, horizon: u64) -> bool;
c_unsafe fn sift_horizon(index: *mut sift_abi::HostRel) -> sift_pg_core::sys::common::CFullTransactionId;
c_unsafe fn sift_horizon_vacuum_read_begin(index: *mut sift_abi::HostRel);
rs_unsafe fn sift_mc_init(mc: *mut u8, tranche_id: c_int);
c_unsafe fn sift_part_append_counter(
    loc: *const sift_abi::ffi::CRelFileLocator,
    part_id: u32,
) -> *mut core::sync::atomic::AtomicU64;
c_unsafe fn sift_part_appends(loc: *const sift_abi::ffi::CRelFileLocator, part_id: u32) -> u64;
c_unsafe fn sift_part_cd_append_counter(
    loc: *const sift_abi::ffi::CRelFileLocator,
    part_id: u32,
) -> *mut core::sync::atomic::AtomicU64;
rs_unsafe fn sift_part_cd_appends(loc: *const sift_abi::ffi::CRelFileLocator, part_id: u32) -> u64;
c_unsafe fn sift_shm_register_before_exit(func: unsafe extern "C" fn(i32, usize), arg: usize);
c_unsafe fn sift_index_ident(index: *mut sift_abi::HostRel) -> *const c_char;
c_unsafe fn sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_mem_allocset_exact_create(parent: *mut sift_abi::HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
rs_unsafe fn sift_r3_host_maint_ring() -> *mut c_void;
c_safe fn sift_shm_is_exiting() -> bool;
rs_unsafe fn sift_comb_queue_init(q: *mut u8, tranche_id: c_int);
rs_safe fn sift_tier_index() -> Result<Option<&'static crate::storage::tier::index::TierIndex>, sift_host::SiftError>;
c_unsafe fn sift_shm_dhash_attach(loc: *mut sift_abi::handles::SiftShmDHashLocal, ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, create: bool, ctx_name: *const c_char) -> bool;
c_unsafe fn sift_shm_dhash_ctrl_init(ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, tranche: c_int, key_size: u32, val_size: u32);
rs_unsafe fn sift_struct_epoch_advance(persisted: u64) -> u64;
rs_safe fn sift_struct_epoch_attach() -> Result<bool, sift_host::SiftError>;
c_unsafe fn sift_struct_epoch_enter(rel: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_struct_epoch_floor(rel: *mut sift_abi::HostRel) -> u64;
c_unsafe fn sift_struct_epoch_leave(rel: *mut sift_abi::HostRel);
rs_safe fn sift_tier_quota() -> *mut TierQuota;
c_unsafe fn sift_try_index_open_nowait(relid: u32, lock: c_int, busy: *mut bool) -> *mut sift_abi::HostRel;
c_unsafe fn sift_par_end(ldr: *mut sift_abi::HostParallelLeader);
c_unsafe fn sift_par_enter(concurrent: bool) -> *mut sift_abi::HostParallelLeader;
c_unsafe fn sift_par_launch(
    ldr: *mut sift_abi::HostParallelLeader,
    what: *const c_char,
    index: *mut sift_abi::HostRel,
    nworkers: c_int,
    phase: *mut sift_pg_base::abi::engine::CParMember,
) -> bool;
c_unsafe fn sift_par_launch_workers(ldr: *mut sift_abi::HostParallelLeader) -> c_int;
c_unsafe fn sift_par_setup(
    ldr: *mut sift_abi::HostParallelLeader,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut sift_abi::HostSnap,
) -> bool;
rs_unsafe fn sift_par_stop(ldr: *mut sift_abi::HostParallelLeader);
rs_unsafe fn sift_par_terminate(ldr: *mut sift_abi::HostParallelLeader);
c_unsafe fn sift_par_wait(ldr: *mut sift_abi::HostParallelLeader);
c_unsafe fn sift_par_worker_begin(w: *mut sift_abi::handles::SiftParWorker, toc: *mut c_void);
c_unsafe fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker);
c_unsafe fn sift_tranche_shared(name: *const c_char) -> c_int;
rs_safe fn sift_maint_set_slice_kb(kb: i32) -> i32;
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
c_unsafe fn sift_mem_delete_release(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_mem_reset_release(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_mem_end(t: *mut sift_pg_base::abi::engine::CMemTracker);
c_unsafe fn sift_mem_init_sub(
    t: *mut sift_pg_base::abi::engine::CMemTracker,
    name: *const c_char,
    cx: *mut sift_abi::HostMemCtx,
    owns_cx: bool,
    slice_bytes: usize,
);
c_safe fn sift_mem_maint_kb() -> i32;
c_unsafe fn sift_mem_pressure(t: *mut sift_pg_base::abi::engine::CMemTracker, exact: bool) -> i32;
c_safe fn sift_mem_release_os(freed_bytes: usize);
c_safe fn sift_mem_trim_if_free(min_free_bytes: usize);
c_safe fn sift_mem_trim_os();
c_unsafe fn sift_mem_used(t: *mut sift_pg_base::abi::engine::CMemTracker) -> usize;
rs_unsafe fn sift_rs_r3_mem_init(
    t: *mut sift_pg_base::abi::engine::CMemTracker,
    name: *const c_char,
    parent_cx: *mut sift_abi::HostMemCtx,
    create_child: bool,
    cls: i32,
    nparticipants: i32,
    noperators: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_meta_memo_inval(rel: *mut sift_abi::HostRel);
rs_unsafe fn sift_rs_r3_meta_resolve_minor(
    rel: *mut sift_abi::HostRel,
    out_minor: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_par_barrier_finish(m: *mut sift_pg_base::abi::engine::CParMember);
c_unsafe fn sift_par_barrier_init(b: *mut sift_abi::handles::SiftParBarrier);
c_unsafe fn sift_par_barrier_await(m: *mut sift_pg_base::abi::engine::CParMember, np: c_int, ev: u32);
c_unsafe fn sift_par_barrier_lead(m: *mut sift_pg_base::abi::engine::CParMember, ev: u32);
c_unsafe fn sift_par_barrier_arrive(m: *mut sift_pg_base::abi::engine::CParMember, ev: u32) -> bool;
c_unsafe fn sift_par_barrier_join(m: *mut sift_pg_base::abi::engine::CParMember, b: *mut sift_abi::handles::SiftParBarrier, pcxt: *mut sift_pg_sys::pg::ParallelContext);
c_unsafe fn sift_par_barrier_leave(m: *mut sift_pg_base::abi::engine::CParMember);
c_unsafe fn sift_part_shard_stripe(locator: *const sift_abi::ffi::CRelFileLocator, part_id: u64, shard: u32) -> u32;
c_unsafe fn sift_progress_begin(index: *mut sift_abi::HostRel, job: i32) -> bool;
c_safe fn sift_progress_build_count(done: u64, total: u64);
c_safe fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64);
c_unsafe fn sift_progress_build_phase(phase: *const c_char, total: u64);
c_safe fn sift_progress_build_rows(rows: u32);
c_safe fn sift_progress_build_unit();
c_safe fn sift_progress_end(began: bool);
c_safe fn sift_progress_page();
c_unsafe fn sift_progress_phase(index: *mut sift_abi::HostRel, phase: *const c_char);
rs_unsafe fn sift_progress_phase_total(_index: *mut sift_abi::HostRel, phase: *const c_char, total: u64);
c_safe fn sift_progress_requests(count: u64);
rs_safe fn sift_progress_spill(spilling: bool);
rs_safe fn sift_progress_step(done: i64, bytes: u64);
#[cfg(feature = "testing")]
rs_safe fn sift_maint_enq_name(res: u32) -> *const c_char;
c_safe fn sift_worker_paced() -> bool;
rs_safe fn sift_worker_should_yield(db: u32) -> bool;
c_unsafe fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut sift_abi::HostSnap);
c_unsafe fn sift_xid_cache_status(c: *mut CXidCache, xid: u32) -> i32;
c_unsafe fn sift_xid_horizon_init(c: *mut CXidHorizonCache, horizon: sift_pg_core::sys::common::CFullTransactionId);
c_unsafe fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32;
}
