//! Rust orchestration for SHM host adapters (`src/host_pg/shm_host.c`).

use crate::crt::host::pg;
use crate::crt::host::set_invariant;
use crate::crt::host::sift_r3_host_now_us;
use crate::crt::host::sift_r3_host_recovery_in_progress;
use crate::crt::host::sift_shm_host_backoff_no_cfi;
use crate::crt::pg_rs_call;
use crate::shm::combiner::CCombArena;
use crate::shm::combiner::CCombHdr;
use crate::shm::combiner::CCombOps;
use crate::shm::combiner::CCombQueueView;
use crate::shm::combiner::sift_rs_comb_lead_exit;
use crate::shm::combiner::sift_rs_comb_submit;
use crate::shm::dhash::CDHashCtrlView;
use crate::shm::dhash::CDHashLocal;
use crate::shm::dhash::CDHashShardView;
use crate::shm::lease::CLeaseSlotView;
use crate::shm::lease::sift_rs_lease_fill_exit;
use crate::shm::lease::sift_rs_lease_grow_commit;
use crate::shm::lease::sift_rs_lease_take_step;
use crate::shm::manifest_epoch::CBackendReaderView;
use crate::shm::manifest_epoch::CStructEpochStats;
use crate::shm::manifest_epoch::sift_rs_struct_epoch_advance;
use crate::shm::manifest_epoch::sift_rs_struct_epoch_clear;
use crate::shm::manifest_epoch::sift_rs_struct_epoch_enter;
use crate::shm::manifest_epoch::sift_rs_struct_epoch_floor;
use crate::shm::manifest_epoch::sift_rs_struct_epoch_leave;
use crate::shm::retired::CRetiredPoolsView;
use crate::shm::tid::CTidDynShardView;
use crate::shm::tid::CTidIdxView;
use crate::shm::tid::CTidTableView;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::{HostRel, PgErrorData, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
use sift_shm::RelFileLocator;

// =========================================================================
// 2. SHM host adapters & direct C-ABI entrypoints (`shm_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) unsafe fn sift_shm_host_loc_hash(loc: *const RelFileLocator) -> u32 {
    unsafe { crate::crt::host::leaf::queries::shm_loc_hash(loc.cast()) as u32 }
}

#[inline]
pub(crate) fn sift_shm_host_my_procno() -> i32 {
    unsafe { crate::crt::host::pg_syms::MyProcNumber }
}

#[inline]
pub(crate) fn sift_shm_host_now() -> i64 {
    unsafe { sift_r3_host_now_us() }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_xact_track_file(loc: *const RelFileLocator) {
    unsafe { crate::crt::host::leaf::queries::shm_xact_track(loc.cast()) };
}

#[inline]
pub unsafe fn sift_shm_host_lwlock_try(lock: *mut c_void) -> bool {
    unsafe { crate::crt::host::leaf::queries::shm_lwlock_try(lock) != 0 }
}

#[inline]
pub unsafe fn sift_shm_host_dsa_detach(area: *mut sift_abi::PgDsaArea) {
    unsafe { crate::crt::host::leaf::queries::shm_dsa_detach(area.cast()) };
}

#[inline]
pub unsafe fn sift_shm_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::crt::host::leaf::q::mcxt_delete(cx) };
}

#[inline]
pub(crate) fn sift_shm_host_wake(procno: i32) {
    unsafe { crate::crt::host::pg::sift_crt_pg_set_latch(procno) };
}

#[inline]
pub(crate) fn sift_shm_host_hold_interrupts() {
    unsafe { pg::sift_crt_pg_hold_interrupts() };
}

#[inline]
pub(crate) fn sift_shm_host_resume_interrupts() {
    unsafe { pg::sift_crt_pg_resume_interrupts() };
}

#[inline]
pub(crate) fn sift_shm_host_interrupts_pending() -> bool {
    unsafe { pg::sift_crt_pg_interrupts() != 0 }
}

#[inline]
pub(crate) fn sift_shm_host_comb_wait() {
    unsafe { pg::sift_crt_pg_shm_wait() };
}

#[inline]
pub(crate) fn sift_shm_host_comb_wait_done() {
    unsafe { pg::sift_crt_pg_shm_wait_done() };
}

#[inline]
pub(crate) fn sift_shm_host_comb_backoff(tries: i32) {
    unsafe { crate::crt::host::pg::sift_crt_pg_backoff(tries) };
}

#[inline]
pub(crate) fn sift_shm_host_usleep_10() {
    unsafe { crate::crt::host::pg_syms::pg_usleep(10) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_registry() -> *mut c_void {
    crate::crt::host::leaf::queries::shm_tid_reg() as usize as *mut c_void
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_manifest_test_postwal_fault() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_postwal_fault(eb)) };
}

// ---- Structural reader epochs ----

#[inline]
pub(crate) unsafe fn sift_shm_host_epoch_reader_view(
    epochs_raw: *mut c_void,
    idx: i32,
    out: *mut CBackendReaderView,
) {
    unsafe {
        crate::crt::host::leaf::queries::shm_epoch_view(epochs_raw, out.cast(), i64::from(idx))
    };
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
fn epoch_info() -> CEpochInfo {
    let mut info = CEpochInfo {
        tbl: ptr::null_mut(),
        mine_idx: -1,
        max_backends: 0,
        clock: ptr::null(),
        stats: ptr::null_mut(),
    };
    unsafe { crate::crt::host::leaf::queries::shm_epoch_info((&raw mut info).cast()) };
    info
}

#[inline]
fn mine_epoch_view(info: &CEpochInfo) -> CBackendReaderView {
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

pub(crate) fn sift_crt_struct_epoch_clear() {
    let info = epoch_info();
    if !info.tbl.is_null() && info.mine_idx >= 0 {
        let v = mine_epoch_view(&info);
        unsafe { sift_rs_struct_epoch_clear(&v) };
    }
}

pub unsafe fn sift_struct_epoch_attach() -> bool {
    crate::crt::host::leaf::queries::shm_epoch_attach() != 0
}

#[inline]
unsafe fn rel_locator(rel: *mut HostRel) -> RelFileLocator {
    let mut loc = RelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    unsafe {
        crate::crt::host::leaf::queries::shm_epoch_rel_loc(rel.cast(), (&raw mut loc).cast())
    };
    loc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_enter(rel: *mut HostRel) -> bool {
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
            crate::crt::host::leaf::queries::shm_epoch_xact_touch();
        }
        ok
    }
}

pub(crate) unsafe fn sift_crt_struct_epoch_leave_loc(loc: *const RelFileLocator) {
    let info = epoch_info();
    let v = mine_epoch_view(&info);
    if !unsafe { sift_rs_struct_epoch_leave(&v, loc) } {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_invariant(eb, "structural read ends on a registered file")
            });
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_struct_epoch_release_hold(loc: *const RelFileLocator) {
    let info = epoch_info();
    if info.tbl.is_null() || info.mine_idx < 0 {
        return;
    }
    let v = mine_epoch_view(&info);
    if unsafe { (*v.count).load(core::sync::atomic::Ordering::Relaxed) } != 0 {
        unsafe { sift_crt_struct_epoch_leave_loc(loc) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_leave(rel: *mut HostRel) {
    let loc = unsafe { rel_locator(rel) };
    unsafe { sift_crt_struct_epoch_leave_loc(&loc) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_hold(rel: *mut HostRel, owner: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            crate::crt::host::return_value(out, |result| {
                pg::sift_crt_pg_epoch_hold(rel.cast(), owner, result, eb)
            })
        })
    }
}

pub unsafe fn sift_struct_epoch_advance(persisted: u64) -> u64 {
    let info = epoch_info();
    unsafe { sift_rs_struct_epoch_advance(info.clock, persisted) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_epoch_floor(rel: *mut HostRel) -> u64 {
    let info = epoch_info();
    let loc = unsafe { rel_locator(rel) };
    unsafe { sift_rs_struct_epoch_floor(info.tbl, info.max_backends, &loc, info.stats) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_f2_epoch_leave(relid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::crt::host::leaf::actions::shm_test_epoch_leave(u64::from(relid), err) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_f2_epoch_stats(
    fcinfo: *mut sift_abi::HostCallInfo,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = epoch_info();
    let active = if info.mine_idx >= 0 {
        let view = mine_epoch_view(&info);
        unsafe { (*view.count).load(core::sync::atomic::Ordering::Relaxed) }
    } else {
        0
    };
    let s = unsafe { &*info.stats };
    let mut vals = [
        u64::from(active),
        s.registrations,
        s.samples,
        s.checked,
        s.conflicts,
        s.reader_blocked,
        s.replay_blocked,
        s.meta_locks,
        s.overflows,
    ];
    match unsafe {
        crate::crt::host::outputs(|(result_ret,)| {
            crate::crt::host::leaf::actions::shm_test_epoch_stats(
                fcinfo.cast(),
                &mut vals,
                result_ret,
                err,
            )
        })
    } {
        Ok((result_ret,)) => {
            unsafe { *out_datum = result_ret as usize };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

// ---- Tier filecache & quota DSM helpers (moved from `core_rt_pg_sql.c`) ----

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
        crate::crt::host::pg_syms::LWLockInitialize((&raw mut s.dir_lock).cast(), tr);
        for sh in &mut s.shards {
            crate::crt::host::pg_syms::LWLockInitialize((&raw mut sh.lock).cast(), tr);
        }
    }
}

unsafe extern "C" fn tier_quota_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes `CTierQuotaHost` and initializes spinlock.
    unsafe {
        let q = &mut *ptr.cast::<CTierQuotaHost>();
        ptr::write_bytes(q, 0, 1);
        pg::sift_crt_pg_spin_init((&raw mut q.lock).cast());
    }
}

pub unsafe fn sift_fc_shm_host_get(out_raw: *mut c_void) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut host = FC_SHM_HOST.with(core::cell::Cell::get);
        if host.is_null() && !FC_SHM_FAILED.with(core::cell::Cell::get) {
            if FC_TRANCHE_ID.load(core::sync::atomic::Ordering::Relaxed) == 0 {
                let tr =
                    crate::crt::host::pg_syms::sift_tranche_shared(c"sift_tier_filecache".as_ptr());
                FC_TRANCHE_ID.store(tr, core::sync::atomic::Ordering::Relaxed);
            }
            host = crate::crt::host::pg_syms::sift_dsm_try(
                c"sift_tier_filecache".as_ptr(),
                core::mem::size_of::<CFcShmHost>(),
                fc_shm_host_init,
            )
            .cast();
            if host.is_null() {
                FC_SHM_FAILED.with(|c| c.set(true));
            } else {
                FC_SHM_HOST.with(|c| c.set(host));
            }
        }
        if host.is_null() {
            return false;
        }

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

        true
    }
}

pub unsafe fn sift_tier_quota_dsm_get(
    lock_out: *mut *mut c_void,
    slots_out: *mut *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut qt = TIER_QUOTA_HOST.with(core::cell::Cell::get);
        if qt.is_null() {
            qt = crate::crt::host::pg_syms::sift_dsm_try(
                c"sift_tier_quota_1".as_ptr(),
                core::mem::size_of::<CTierQuotaHost>(),
                tier_quota_dsm_init,
            )
            .cast();
            if qt.is_null() {
                return false;
            }
            TIER_QUOTA_HOST.with(|c| c.set(qt));
        }

        *lock_out = (&raw mut (*qt).lock).cast();
        *slots_out = (*qt).slots.as_mut_ptr().cast();

        true
    }
}

// ---- DSA hash table ----

#[inline]
pub(crate) unsafe fn sift_shm_host_dhash_ctrl_view(ctrl: *mut c_void, out: *mut CDHashCtrlView) {
    unsafe { crate::crt::host::leaf::queries::shm_dhash_ctrl_v(ctrl, out.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_shm_host_dhash_shard_view(
    ctrl: *mut c_void,
    s: u32,
    out: *mut CDHashShardView,
) {
    unsafe { crate::crt::host::leaf::queries::shm_dhash_sh_v(ctrl, out.cast(), i64::from(s)) };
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
        crate::crt::host::leaf::queries::shm_dhash_ctrl_init(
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
        crate::crt::host::leaf::queries::shm_dhash_attach(
            loc,
            pair.as_ptr().cast(),
            i64::from(create),
        ) != 0
    }
}

// ---- Flat combiner ----

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_qview(q: *mut c_void, out: *mut CCombQueueView) {
    unsafe { crate::crt::host::leaf::queries::shm_comb_qview(q, out.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_shm_host_comb_gather(_a: *const CCombArena, q: *mut c_void) {
    unsafe { crate::crt::host::leaf::queries::shm_comb_gather(_a, q) };
}

pub(crate) unsafe fn sift_shm_host_comb_apply_try(
    apply: unsafe extern "C" fn(*mut c_void, *const *mut CCombHdr, u32),
    ctx: *mut c_void,
    batch: *const *mut CCombHdr,
    nb: u32,
    saved_err: *mut *mut PgErrorData,
) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    match unsafe {
        crate::crt::host::outputs(|(result_ret,)| {
            crate::crt::host::pg::sift_crt_pg_apply_batch(
                apply as *mut c_void,
                ctx,
                batch.cast_mut().cast(),
                u64::from(nb),
                saved_err,
                result_ret,
                &mut eb,
            )
        })
    } {
        Ok((result_ret,)) => result_ret != 0,
        Err(_) => false,
    }
}

pub(crate) fn sift_crt_comb_lead_exit() {
    sift_rs_comb_lead_exit();
}

pub unsafe fn sift_comb_queue_init(q: *mut c_void, tranche_id: c_int) {
    unsafe { crate::crt::host::leaf::queries::shm_comb_qinit(q, i64::from(tranche_id)) };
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        crate::crt::host::leaf::queries::shm_comb_reg_exit();

        let mut force_lead = false;
        loop {
            let mut err_ptr = ptr::null_mut();
            let rc = sift_rs_comb_submit(a, q, ops, ctx, req, used, force_lead, &mut err_ptr);
            if rc == 0 {
                return;
            }
            if rc == 1 {
                pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_rethrow(err_ptr, eb));

                return;
            }
            pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_check_interrupts(eb));
            force_lead = true;
        }
    }
}

// ---- Retired pools, leases, and dynamic TID leases ----

#[inline]
pub(crate) unsafe fn sift_shm_host_retired_view(pools: *mut c_void, out: *mut CRetiredPoolsView) {
    unsafe { crate::crt::host::leaf::queries::shm_ret_view(pools, out.cast()) };
}

pub(crate) unsafe fn sift_shm_host_retired_shard(
    pools: *mut c_void,
    sh: u32,
    lock: &mut *mut c_void,
    seq: &mut *mut u32,
) {
    let mut ptrs = [ptr::null_mut::<c_void>(); 2];
    unsafe {
        crate::crt::host::leaf::queries::shm_ret_shard(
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
    unsafe {
        (crate::crt::host::leaf::queries::shm_ret_ovf_attach(pools, i64::from(create)) as usize
            as *mut c_void)
            .cast()
    }
}

#[inline]
pub(crate) fn sift_shm_host_lease_registry() -> *mut c_void {
    crate::crt::host::leaf::queries::shm_lease_reg() as usize as *mut c_void
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_nslots(t: *mut c_void) -> u32 {
    unsafe { crate::crt::host::leaf::queries::shm_lease_nslots(t) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_slot_at(t: *mut c_void, idx: u32) -> *mut c_void {
    unsafe {
        crate::crt::host::leaf::queries::shm_lease_slot_at(t, i64::from(idx)) as usize
            as *mut c_void
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_slot_view(slot: *mut c_void, out: *mut CLeaseSlotView) {
    unsafe { crate::crt::host::leaf::queries::shm_lease_slot_v(slot, out.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_claim_lock(t: *mut c_void, sh: u32) -> *mut c_void {
    unsafe {
        crate::crt::host::leaf::queries::shm_lease_claim_lk(t, i64::from(sh)) as usize
            as *mut c_void
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_lease_retired_ptr(t: *mut c_void) -> *mut c_void {
    unsafe { crate::crt::host::leaf::queries::shm_lease_ret_ptr(t) as usize as *mut c_void }
}

#[inline]
pub(crate) fn sift_shm_host_lease_ensure_fill_exit() {
    crate::crt::host::leaf::queries::shm_lease_fill_exit();
}

#[inline]
pub(crate) fn sift_shm_host_lease_retire_pause() {
    crate::crt::host::leaf::queries::shm_lease_ret_pause();
}

pub(crate) fn sift_crt_lease_fill_exit() {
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
            let mut slot = ptr::null_mut();
            let rc =
                sift_rs_lease_take_step(kind, loc, n, min, &mut first, &mut g, &mut slot, &mut seq);
            if rc == 0 {
                *got = g;
                return first;
            }
            if rc == 1 {
                let mut out_first = 0u64;

                pg_rs_call(ptr::null_mut(), |eb| {
                    match crate::crt::host::outputs(|(result_ret, result_u1)| {
                        crate::crt::host::leaf::actions::shm_lease_grow_try(
                            grow as *mut c_void,
                            arg,
                            ptr::null_mut(),
                            n,
                            0,
                            result_ret,
                            result_u1,
                            eb,
                        )
                    }) {
                        Ok((result_ret, result_u1)) => {
                            out_first = result_ret;
                            g = result_u1;
                            SiftStatus::Ok
                        }
                        Err(st) => st,
                    }
                });
                *got = g;

                return out_first;
            }
            if rc == 3 {
                let mut out_first = 0u64;
                let want = chunk.max(n);

                pg_rs_call(ptr::null_mut(), |eb| {
                    match crate::crt::host::outputs(|(result_ret, result_u1)| {
                        crate::crt::host::leaf::actions::shm_lease_grow_try(
                            grow as *mut c_void,
                            arg,
                            slot,
                            want,
                            1,
                            result_ret,
                            result_u1,
                            eb,
                        )
                    }) {
                        Ok((result_ret, result_u1)) => {
                            out_first = result_ret;
                            g = result_u1;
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

            sift_shm_host_backoff_no_cfi(&mut spins);
            pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_check_interrupts(eb));
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_table_view(out: *mut CTidTableView) -> bool {
    unsafe { crate::crt::host::leaf::queries::shm_tid_tbl_v(out.cast()) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_idx_view(out: *mut CTidIdxView) -> bool {
    unsafe { crate::crt::host::leaf::queries::shm_tid_idx_v(out.cast()) != 0 }
}

#[inline]
pub(crate) fn sift_shm_host_tid_dyn_ready() -> bool {
    crate::crt::host::leaf::queries::shm_tid_dyn_ready() != 0
}

#[inline]
pub(crate) fn sift_shm_host_tid_dyn_area(create: bool) -> *mut c_void {
    crate::crt::host::leaf::queries::shm_tid_dyn_area(i64::from(create)) as usize as *mut c_void
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_shard_view(sh: u32, out: *mut CTidDynShardView) {
    unsafe { crate::crt::host::leaf::queries::shm_tid_dyn_sh_v(out.cast(), i64::from(sh)) };
}

#[inline]
pub(crate) unsafe fn sift_shm_host_tid_dyn_note_bytes(a: *mut c_void) {
    unsafe { crate::crt::host::leaf::queries::shm_tid_dyn_note(a) };
}
