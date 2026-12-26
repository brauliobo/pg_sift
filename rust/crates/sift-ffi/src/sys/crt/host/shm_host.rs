//! Rust orchestration for SHM host adapters (`src/host_pg/shm_host.c`).

use super::{
    OP_SHM_CHECK_INT, OP_SHM_COMB_APPLY_TRY, OP_SHM_EPOCH_HOLD, OP_SHM_LEASE_GROW_TRY,
    OP_SHM_POSTWAL_FAULT, OP_SHM_RETHROW_ED, OP_SHM_TEST_EPOCH_LEAVE, OP_SHM_TEST_EPOCH_STATS,
    Q_MCXT_DELETE, Q_SHM_COMB_BACKOFF, Q_SHM_COMB_GATHER, Q_SHM_COMB_QINIT, Q_SHM_COMB_QVIEW,
    Q_SHM_COMB_REG_EXIT, Q_SHM_COMB_WAIT, Q_SHM_COMB_WAIT_DONE, Q_SHM_DHASH_ATTACH,
    Q_SHM_DHASH_CTRL_INIT, Q_SHM_DHASH_CTRL_V, Q_SHM_DHASH_SH_V, Q_SHM_DSA_DETACH,
    Q_SHM_EPOCH_ATTACH, Q_SHM_EPOCH_INFO, Q_SHM_EPOCH_REL_LOC, Q_SHM_EPOCH_VIEW,
    Q_SHM_EPOCH_XACT_TOUCH, Q_SHM_HOLD_INT, Q_SHM_INT_PEND, Q_SHM_LEASE_CLAIM_LK,
    Q_SHM_LEASE_FILL_EXIT, Q_SHM_LEASE_NSLOTS, Q_SHM_LEASE_REG, Q_SHM_LEASE_RET_PAUSE,
    Q_SHM_LEASE_RET_PTR, Q_SHM_LEASE_SLOT_AT, Q_SHM_LEASE_SLOT_V, Q_SHM_LOC_HASH, Q_SHM_LWLOCK_TRY,
    Q_SHM_MY_PROCNO, Q_SHM_RES_INT, Q_SHM_RET_INIT, Q_SHM_RET_OVF_ATTACH, Q_SHM_RET_SHARD,
    Q_SHM_RET_VIEW, Q_SHM_TID_DYN_AREA, Q_SHM_TID_DYN_NOTE, Q_SHM_TID_DYN_READY,
    Q_SHM_TID_DYN_SH_V, Q_SHM_TID_IDX_V, Q_SHM_TID_REG, Q_SHM_TID_TBL_V, Q_SHM_USLEEP10,
    Q_SHM_WAKE, Q_SHM_XACT_TRACK, crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_void,
    set_invariant, sift_r3_host_now_us, sift_r3_host_recovery_in_progress,
    sift_shm_host_backoff_no_cfi,
};
use crate::f2::storage::common::pg_rs_call_out;
use crate::sys::crt::pg_rs_call;
use crate::sys::shm::shm_combiner::{
    CCombArena, CCombHdr, CCombOps, CCombQueueView, sift_rs_comb_lead_exit, sift_rs_comb_submit,
};
use crate::sys::shm::shm_dhash::{CDHashCtrlView, CDHashLocal, CDHashShardView};
use crate::sys::shm::shm_lease::{
    CLeaseSlotView, sift_rs_lease_fill_exit, sift_rs_lease_grow_commit, sift_rs_lease_take_step,
};
use crate::sys::shm::shm_manifest_epoch::{
    CBackendReaderView, CStructEpochStats, sift_rs_struct_epoch_advance,
    sift_rs_struct_epoch_clear, sift_rs_struct_epoch_enter, sift_rs_struct_epoch_floor,
    sift_rs_struct_epoch_leave,
};
use crate::sys::shm::shm_retired::CRetiredPoolsView;
use crate::sys::shm::shm_tid::{
    CTidDynShardView, CTidIdxView, CTidTableView, sift_rs_shm_tid_lease_floor,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

// =========================================================================
// 2. SHM host adapters & direct C-ABI entrypoints (`shm_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) unsafe fn sift_shm_host_loc_hash(loc: *const RelFileLocator) -> u32 {
    unsafe { crt_q(Q_SHM_LOC_HASH, loc.cast(), ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_my_procno() -> i32 {
    unsafe { crt_q(Q_SHM_MY_PROCNO, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_now() -> i64 {
    unsafe { sift_r3_host_now_us() }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_xact_track_file(loc: *const RelFileLocator) {
    unsafe {
        crt_q(Q_SHM_XACT_TRACK, loc.cast(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lwlock_try(lock: *mut c_void) -> bool {
    unsafe { crt_q_bool(Q_SHM_LWLOCK_TRY, lock, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_dsa_detach(area: *mut c_void) {
    unsafe {
        crt_q(Q_SHM_DSA_DETACH, area, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_mcxt_delete(cx: *mut c_void) {
    unsafe {
        crt_q(Q_MCXT_DELETE, cx, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_wake(procno: i32) {
    unsafe {
        crt_q(Q_SHM_WAKE, ptr::null(), ptr::null(), i64::from(procno));
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_hold_interrupts() {
    unsafe {
        crt_q(Q_SHM_HOLD_INT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_resume_interrupts() {
    unsafe {
        crt_q(Q_SHM_RES_INT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_interrupts_pending() -> bool {
    unsafe { crt_q_bool(Q_SHM_INT_PEND, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_wait() {
    unsafe {
        crt_q(Q_SHM_COMB_WAIT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_wait_done() {
    unsafe {
        crt_q(Q_SHM_COMB_WAIT_DONE, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_backoff(tries: i32) {
    unsafe {
        crt_q(
            Q_SHM_COMB_BACKOFF,
            ptr::null(),
            ptr::null(),
            i64::from(tries),
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_usleep_10() {
    unsafe {
        crt_q(Q_SHM_USLEEP10, ptr::null(), ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_tid_lease_floor(
    locator: *const RelFileLocator,
    next_vblock: u64,
    floor: *mut u64,
) -> bool {
    loop {
        let mut interrupted = false;
        let ok =
            unsafe { sift_rs_shm_tid_lease_floor(locator, next_vblock, floor, &mut interrupted) };
        if !interrupted {
            return ok;
        }
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_SHM_CHECK_INT, &[], &[], &[], eb)
            })
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_registry() -> *mut c_void {
    unsafe { crt_q_ptr(Q_SHM_TID_REG, ptr::null(), ptr::null(), 0) }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_manifest_test_postwal_fault() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_SHM_POSTWAL_FAULT, &[], &[], &[], eb)
        })
    };
}

// ---- Structural reader epochs ----

#[inline]
pub(crate) unsafe fn sift_shm_host_epoch_reader_view(
    epochs_raw: *mut c_void,
    idx: i32,
    out: *mut CBackendReaderView,
) {
    unsafe {
        crt_q(Q_SHM_EPOCH_VIEW, epochs_raw, out.cast(), i64::from(idx));
    }
}

#[repr(C)]
pub(crate) struct CEpochInfo {
    pub(crate) tbl: *mut c_void,
    pub(crate) mine_idx: i32,
    pub(crate) max_backends: i32,
    pub(crate) clock: *const AtomicU64,
    pub(crate) stats: *mut CStructEpochStats,
}

#[inline]
unsafe fn epoch_info() -> CEpochInfo {
    let mut info = CEpochInfo {
        tbl: ptr::null_mut(),
        mine_idx: -1,
        max_backends: 0,
        clock: ptr::null(),
        stats: ptr::null_mut(),
    };
    unsafe {
        crt_q(Q_SHM_EPOCH_INFO, (&raw mut info).cast(), ptr::null(), 0);
    }
    info
}

#[inline]
unsafe fn mine_epoch_view(info: &CEpochInfo) -> CBackendReaderView {
    let mut v = CBackendReaderView {
        lock: ptr::null_mut(),
        count: ptr::null_mut(),
        used: ptr::null_mut(),
        wide: ptr::null_mut(),
        wide_epoch: ptr::null_mut(),
        slots: ptr::null_mut(),
    };
    unsafe { sift_shm_host_epoch_reader_view(info.tbl, info.mine_idx, &mut v) };
    v
}

pub(crate) unsafe extern "C" fn sift_crt_struct_epoch_clear() {
    let info = unsafe { epoch_info() };
    if !info.tbl.is_null() && info.mine_idx >= 0 {
        let v = unsafe { mine_epoch_view(&info) };
        unsafe { sift_rs_struct_epoch_clear(&v) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_attach() -> bool {
    unsafe { crt_q_bool(Q_SHM_EPOCH_ATTACH, ptr::null(), ptr::null(), 0) }
}

#[inline]
unsafe fn rel_locator(rel: *mut c_void) -> RelFileLocator {
    let mut loc = RelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    unsafe {
        crt_q(Q_SHM_EPOCH_REL_LOC, rel, (&raw mut loc).cast(), 0);
    }
    loc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_enter(rel: *mut c_void) -> bool {
    unsafe {
        if sift_r3_host_recovery_in_progress() || !sift_struct_epoch_attach() {
            return false;
        }
        let info = epoch_info();
        if info.tbl.is_null() || info.mine_idx < 0 {
            return false;
        }
        let v = mine_epoch_view(&info);
        let loc = rel_locator(rel);
        let mut touch = false;
        let ok = sift_rs_struct_epoch_enter(&v, info.clock, info.stats, &loc, &mut touch);
        if touch {
            crt_q(Q_SHM_EPOCH_XACT_TOUCH, ptr::null(), ptr::null(), 0);
        }
        ok
    }
}

pub(crate) unsafe extern "C" fn sift_crt_struct_epoch_leave_loc(loc: *const RelFileLocator) {
    let info = unsafe { epoch_info() };
    let v = unsafe { mine_epoch_view(&info) };
    if !unsafe { sift_rs_struct_epoch_leave(&v, loc) } {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_invariant(eb, "structural read ends on a registered file")
            });
        }
    }
}

pub(crate) unsafe fn sift_crt_struct_epoch_release_hold(loc: *const RelFileLocator) {
    let info = unsafe { epoch_info() };
    if info.tbl.is_null() || info.mine_idx < 0 {
        return;
    }
    let v = unsafe { mine_epoch_view(&info) };
    if unsafe { (*v.count).load(core::sync::atomic::Ordering::Relaxed) } != 0 {
        unsafe { sift_crt_struct_epoch_leave_loc(loc) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_leave(rel: *mut c_void) {
    let loc = unsafe { rel_locator(rel) };
    unsafe { sift_crt_struct_epoch_leave_loc(&loc) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_hold(rel: *mut c_void, owner: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            crt_ret_bool(OP_SHM_EPOCH_HOLD, &[rel, owner], &[], &[], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_advance(persisted: u64) -> u64 {
    let info = unsafe { epoch_info() };
    unsafe { sift_rs_struct_epoch_advance(info.clock, persisted) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_floor(rel: *mut c_void) -> u64 {
    let info = unsafe { epoch_info() };
    let loc = unsafe { rel_locator(rel) };
    unsafe { sift_rs_struct_epoch_floor(info.tbl, info.max_backends, &loc, info.stats) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_test_f2_epoch_leave(
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_SHM_TEST_EPOCH_LEAVE, &[], &[u64::from(relid)], &[], err) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_test_f2_epoch_stats(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_SHM_TEST_EPOCH_STATS, &[fcinfo], &[], &[], err) } {
        Ok(a) => {
            unsafe { *out_datum = a.ret as usize };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

// ---- Tier filecache & quota DSM helpers (moved from `core_rt_pg_ext.c`) ----

#[repr(C)]
struct CFcShardHost {
    lock: [u8; 16],
    clock: u64,
    total_entries: u32,
    pad: u32,
    total_bytes: u64,
    slots: [u8; 256 * 72],
}

#[repr(C)]
struct CFcShmHost {
    magic: u32,
    pad: u32,
    cache_gen: core::sync::atomic::AtomicU64,
    dir_lock: [u8; 16],
    dirs: [u8; 32 * 512],
    shards: [CFcShardHost; 32],
}

#[repr(C)]
struct CFcShmViewOut {
    cache_gen: *mut c_void,
    dir_lock: *mut c_void,
    dirs: *mut c_void,
    shard_lock: [*mut c_void; 32],
    shard_clock: [*mut c_void; 32],
    shard_entries: [*mut c_void; 32],
    shard_bytes: [*mut c_void; 32],
    shard_slots: [*mut c_void; 32],
}

#[repr(C)]
struct CTierQuotaHost {
    lock: u8,
    slots: [u8; 32 * 24],
}

static FC_TRANCHE_ID: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

std::thread_local! {
    static FC_SHM_HOST: core::cell::Cell<*mut CFcShmHost> = const { core::cell::Cell::new(ptr::null_mut()) };
    static FC_SHM_FAILED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static TIER_QUOTA_HOST: core::cell::Cell<*mut CTierQuotaHost> = const { core::cell::Cell::new(ptr::null_mut()) };
}

unsafe extern "C" fn fc_shm_host_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: initializes `CFcShmHost` magic, cache_gen, and 33 LWLocks.
    unsafe {
        let s = &mut *ptr.cast::<CFcShmHost>();
        ptr::write_bytes(s, 0, 1);
        s.magic = 0x5346_4644;
        s.cache_gen.store(1, core::sync::atomic::Ordering::Relaxed);
        let tr = FC_TRANCHE_ID.load(core::sync::atomic::Ordering::Relaxed);
        super::pg_syms::LWLockInitialize((&raw mut s.dir_lock).cast(), tr);
        for sh in &mut s.shards {
            super::pg_syms::LWLockInitialize((&raw mut sh.lock).cast(), tr);
        }
    }
}

unsafe extern "C" fn tier_quota_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes `CTierQuotaHost` and initializes spinlock.
    unsafe {
        let q = &mut *ptr.cast::<CTierQuotaHost>();
        ptr::write_bytes(q, 0, 1);
        super::sift_crt_leaf_query(200, (&raw mut q.lock).cast(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_fc_shm_host_get(out_raw: *mut c_void) -> bool {
    let mut host = FC_SHM_HOST.with(core::cell::Cell::get);
    if host.is_null() && !FC_SHM_FAILED.with(core::cell::Cell::get) {
        if FC_TRANCHE_ID.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            // SAFETY: allocates shared LWLock tranche ID.
            let tr =
                unsafe { super::pg_syms::sift_tranche_shared(c"sift_tier_filecache".as_ptr()) };
            FC_TRANCHE_ID.store(tr, core::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: joins or creates `sift_tier_filecache` DSM segment.
        host = unsafe {
            super::pg_syms::sift_dsm_try(
                c"sift_tier_filecache".as_ptr(),
                core::mem::size_of::<CFcShmHost>(),
                fc_shm_host_init,
            )
            .cast()
        };
        if host.is_null() {
            FC_SHM_FAILED.with(|c| c.set(true));
        } else {
            FC_SHM_HOST.with(|c| c.set(host));
        }
    }
    if host.is_null() {
        return false;
    }
    // SAFETY: populates caller's `CFcShmView`.
    unsafe {
        let h = &mut *host;
        let out = &mut *out_raw.cast::<CFcShmViewOut>();
        out.cache_gen = (&raw mut h.cache_gen).cast();
        out.dir_lock = (&raw mut h.dir_lock).cast();
        out.dirs = h.dirs.as_mut_ptr().cast();
        for i in 0..32usize {
            out.shard_lock[i] = (&raw mut h.shards[i].lock).cast();
            out.shard_clock[i] = (&raw mut h.shards[i].clock).cast();
            out.shard_entries[i] = (&raw mut h.shards[i].total_entries).cast();
            out.shard_bytes[i] = (&raw mut h.shards[i].total_bytes).cast();
            out.shard_slots[i] = h.shards[i].slots.as_mut_ptr().cast();
        }
    }
    true
}

pub(crate) unsafe fn sift_tier_quota_dsm_get(
    lock_out: *mut *mut c_void,
    slots_out: *mut *mut c_void,
) -> bool {
    let mut qt = TIER_QUOTA_HOST.with(core::cell::Cell::get);
    if qt.is_null() {
        // SAFETY: joins or creates `sift_tier_quota_1` DSM segment.
        qt = unsafe {
            super::pg_syms::sift_dsm_try(
                c"sift_tier_quota_1".as_ptr(),
                core::mem::size_of::<CTierQuotaHost>(),
                tier_quota_dsm_init,
            )
            .cast()
        };
        if qt.is_null() {
            return false;
        }
        TIER_QUOTA_HOST.with(|c| c.set(qt));
    }
    // SAFETY: writes valid lock and slots pointers to caller out params.
    unsafe {
        *lock_out = (&raw mut (*qt).lock).cast();
        *slots_out = (*qt).slots.as_mut_ptr().cast();
    }
    true
}

// ---- DSA hash table ----

#[inline]
pub(crate) unsafe fn sift_shm_host_dhash_ctrl_view(ctrl: *mut c_void, out: *mut CDHashCtrlView) {
    unsafe {
        crt_q(Q_SHM_DHASH_CTRL_V, ctrl, out.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_dhash_shard_view(
    ctrl: *mut c_void,
    s: u32,
    out: *mut CDHashShardView,
) {
    unsafe {
        crt_q(Q_SHM_DHASH_SH_V, ctrl, out.cast(), i64::from(s));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_ctrl_init(
    ctrl: *mut c_void,
    tranche: c_int,
    key_size: u32,
    val_size: u32,
) {
    let sizes = (u64::from(key_size) << 32) | u64::from(val_size);
    unsafe {
        crt_q(
            Q_SHM_DHASH_CTRL_INIT,
            ctrl,
            (&raw const sizes).cast(),
            i64::from(tranche),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_attach(
    loc: *mut c_void,
    ctrl: *mut c_void,
    create: bool,
    ctx_name: *const c_char,
) -> bool {
    let pair = [ctrl, ctx_name.cast_mut().cast()];
    unsafe {
        crt_q_bool(
            Q_SHM_DHASH_ATTACH,
            loc,
            pair.as_ptr().cast(),
            i64::from(create),
        )
    }
}

// ---- Flat combiner ----

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_qview(q: *mut c_void, out: *mut CCombQueueView) {
    unsafe {
        crt_q(Q_SHM_COMB_QVIEW, q, out.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_gather(a: *const CCombArena, q: *mut c_void) {
    unsafe {
        crt_q(Q_SHM_COMB_GATHER, a.cast(), q, 0);
    }
}

pub(crate) unsafe fn sift_shm_host_comb_apply_try(
    apply: unsafe extern "C" fn(*mut c_void, *const *mut CCombHdr, u32),
    ctx: *mut c_void,
    batch: *const *mut CCombHdr,
    nb: u32,
    saved_err: *mut *mut c_void,
) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    match unsafe {
        crt_call(
            OP_SHM_COMB_APPLY_TRY,
            &[
                apply as *mut c_void,
                ctx,
                batch.cast_mut().cast(),
                saved_err.cast(),
            ],
            &[u64::from(nb)],
            &[],
            &mut eb,
        )
    } {
        Ok(a) => a.ret != 0,
        Err(_) => false,
    }
}

pub(crate) extern "C" fn sift_crt_comb_lead_exit() {
    sift_rs_comb_lead_exit();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_comb_queue_init(q: *mut c_void, tranche_id: c_int) {
    unsafe {
        crt_q(Q_SHM_COMB_QINIT, q, ptr::null(), i64::from(tranche_id));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_comb_submit(
    a: *const CCombArena,
    q: *mut c_void,
    ops: *const CCombOps,
    ctx: *mut c_void,
    req: *mut CCombHdr,
    used: usize,
) {
    unsafe {
        crt_q(Q_SHM_COMB_REG_EXIT, ptr::null(), ptr::null(), 0);
    }
    let mut force_lead = false;
    loop {
        let mut err_ptr: *mut c_void = ptr::null_mut();
        let rc =
            unsafe { sift_rs_comb_submit(a, q, ops, ctx, req, used, force_lead, &mut err_ptr) };
        if rc == 0 {
            return;
        }
        if rc == 1 {
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crt_void(OP_SHM_RETHROW_ED, &[err_ptr], &[], &[], eb)
                });
            }
            return;
        }
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_SHM_CHECK_INT, &[], &[], &[], eb)
            })
        };
        force_lead = true;
    }
}

// ---- Retired pools, leases, and dynamic TID leases ----

#[inline]
pub(crate) unsafe fn sift_shm_host_retired_view(pools: *mut c_void, out: *mut CRetiredPoolsView) {
    unsafe {
        crt_q(Q_SHM_RET_VIEW, pools, out.cast(), 0);
    }
}

pub(crate) unsafe fn sift_shm_host_retired_shard(
    pools: *mut c_void,
    sh: u32,
    lock: *mut *mut c_void,
    seq: *mut *mut u32,
) {
    let mut ptrs = [ptr::null_mut::<c_void>(); 2];
    unsafe {
        crt_q(
            Q_SHM_RET_SHARD,
            pools,
            ptrs.as_mut_ptr().cast(),
            i64::from(sh),
        );
        *lock = ptrs[0];
        *seq = ptrs[1].cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_retired_ovf_attach(
    pools: *mut c_void,
    create: bool,
) -> *mut CDHashLocal {
    unsafe { crt_q_ptr(Q_SHM_RET_OVF_ATTACH, pools, ptr::null(), i64::from(create)).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_retired_pool_init(pools: *mut c_void, tranche: c_int) {
    unsafe {
        crt_q(Q_SHM_RET_INIT, pools, ptr::null(), i64::from(tranche));
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_registry() -> *mut c_void {
    unsafe { crt_q_ptr(Q_SHM_LEASE_REG, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_nslots(t: *mut c_void) -> u32 {
    unsafe { crt_q(Q_SHM_LEASE_NSLOTS, t, ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_slot_at(t: *mut c_void, idx: u32) -> *mut c_void {
    unsafe { crt_q_ptr(Q_SHM_LEASE_SLOT_AT, t, ptr::null(), i64::from(idx)) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_slot_view(slot: *mut c_void, out: *mut CLeaseSlotView) {
    unsafe {
        crt_q(Q_SHM_LEASE_SLOT_V, slot, out.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_claim_lock(t: *mut c_void, sh: u32) -> *mut c_void {
    unsafe { crt_q_ptr(Q_SHM_LEASE_CLAIM_LK, t, ptr::null(), i64::from(sh)) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_retired_ptr(t: *mut c_void) -> *mut c_void {
    unsafe { crt_q_ptr(Q_SHM_LEASE_RET_PTR, t, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_ensure_fill_exit() {
    unsafe {
        crt_q(Q_SHM_LEASE_FILL_EXIT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_retire_pause() {
    unsafe {
        crt_q(Q_SHM_LEASE_RET_PAUSE, ptr::null(), ptr::null(), 0);
    }
}

pub(crate) extern "C" fn sift_crt_lease_fill_exit() {
    sift_rs_lease_fill_exit();
}

pub type SiftLeaseGrowFn = unsafe extern "C" fn(*mut c_void, u64, *mut u64) -> u64;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lease_take(
    kind: u32,
    loc: *const RelFileLocator,
    n: u64,
    min: u64,
    grow: SiftLeaseGrowFn,
    arg: *mut c_void,
    got: *mut u64,
) -> u64 {
    const SIFT_LEASE_GEN_CHUNK: u64 = 1024;
    const SIFT_LEASE_VBLOCK_CHUNK: u64 = 4096;
    let chunk = if kind == 0 {
        SIFT_LEASE_GEN_CHUNK
    } else {
        SIFT_LEASE_VBLOCK_CHUNK
    };
    let mut spins = 0u32;
    loop {
        let mut first = 0u64;
        let mut g = 0u64;
        let mut seq = 0u64;
        let mut slot: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            sift_rs_lease_take_step(kind, loc, n, min, &mut first, &mut g, &mut slot, &mut seq)
        };
        if rc == 0 {
            unsafe { *got = g };
            return first;
        }
        if rc == 1 {
            let mut out_first = 0u64;
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    match crt_call(
                        OP_SHM_LEASE_GROW_TRY,
                        &[grow as *mut c_void, arg, ptr::null_mut()],
                        &[n],
                        &[0],
                        eb,
                    ) {
                        Ok(a) => {
                            out_first = a.ret;
                            g = a.u[1];
                            SiftStatus::Ok
                        }
                        Err(st) => st,
                    }
                });
                *got = g;
            }
            return out_first;
        }
        if rc == 3 {
            let mut out_first = 0u64;
            let want = chunk.max(n);
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    match crt_call(
                        OP_SHM_LEASE_GROW_TRY,
                        &[grow as *mut c_void, arg, slot],
                        &[want],
                        &[1],
                        eb,
                    ) {
                        Ok(a) => {
                            out_first = a.ret;
                            g = a.u[1];
                            SiftStatus::Ok
                        }
                        Err(st) => st,
                    }
                });
                if sift_rs_lease_grow_commit(kind, slot, min, out_first, g) {
                    *got = g;
                    return out_first;
                }
            }
        }
        unsafe {
            sift_shm_host_backoff_no_cfi(&mut spins);
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_SHM_CHECK_INT, &[], &[], &[], eb)
            });
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_table_view(out: *mut CTidTableView) -> bool {
    unsafe { crt_q_bool(Q_SHM_TID_TBL_V, out.cast(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_idx_view(out: *mut CTidIdxView) -> bool {
    unsafe { crt_q_bool(Q_SHM_TID_IDX_V, out.cast(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_ready() -> bool {
    unsafe { crt_q_bool(Q_SHM_TID_DYN_READY, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_area(create: bool) -> *mut c_void {
    unsafe {
        crt_q_ptr(
            Q_SHM_TID_DYN_AREA,
            ptr::null(),
            ptr::null(),
            i64::from(create),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_shard_view(sh: u32, out: *mut CTidDynShardView) {
    unsafe {
        crt_q(Q_SHM_TID_DYN_SH_V, out.cast(), ptr::null(), i64::from(sh));
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_note_bytes(a: *mut c_void) {
    unsafe {
        crt_q(Q_SHM_TID_DYN_NOTE, a, ptr::null(), 0);
    }
}
