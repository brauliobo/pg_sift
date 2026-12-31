use crate::crt::host::cb_sql::comb_lead_exit_cb;
use crate::crt::host::{pg, sift_r3_host_now_us, sift_r3_host_recovery_in_progress};
use crate::crt::host::{pg_syms, shm_budget};
use crate::shm::combiner::{CCombArena, CCombHdr, CCombOps, CombQueue, sift_rs_comb_submit};
use crate::shm::manifest_epoch::{CStructEpochStats, epoch_table, mapped_epoch_table, touch_xact};
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostRel, PgErrorData};
use sift_f2_tier::fc_shm::TierQuota;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_shm::RelFileLocator;
super::host_fns! { unsafe
    pub fn sift_shm_host_lwlock_try(lock: *mut u8) -> bool => super::pg_syms::LWLockConditionalAcquire(lock.cast(), 0);
    pub fn sift_shm_host_dsa_detach(area: *mut sift_abi::PgDsaArea) => { super::pg_syms::dsa_detach(area.cast()); };
    pub fn sift_shm_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx) => { super::pg_syms::MemoryContextDelete(cx); };
}
super::host_fns! {
    pub(crate) fn sift_shm_host_my_procno() -> i32 => unsafe { sift_pg_sys::pg::MyProcNumber };
    pub(crate) fn sift_shm_host_now() -> i64 => unsafe { sift_r3_host_now_us() };
    pub(crate) fn sift_shm_host_wake(procno: i32) => { unsafe { crate::crt::host::pg::sift_crt_pg_set_latch(procno) }; };
    pub(crate) fn sift_shm_host_hold_interrupts() => { unsafe { pg::sift_crt_pg_hold_interrupts() }; };
    pub(crate) fn sift_shm_host_resume_interrupts() => { unsafe { pg::sift_crt_pg_resume_interrupts() }; };
    pub(crate) fn sift_shm_host_interrupts_pending() -> bool => unsafe { pg::sift_crt_pg_interrupts() != 0 };
    pub(crate) fn sift_shm_host_comb_wait() => { unsafe { pg::sift_crt_pg_shm_wait() }; };
    pub(crate) fn sift_shm_host_comb_wait_done() => { unsafe { pg::sift_crt_pg_shm_wait_done() }; };
    pub(crate) fn sift_shm_host_comb_backoff(tries: i32) => { unsafe { crate::crt::host::pg::sift_crt_pg_backoff(tries) }; };
    pub(crate) fn sift_shm_host_usleep_10() => { unsafe { pg_syms::pg_usleep(10) }; };
}
#[inline]
pub(crate) fn loc_hash(loc: &RelFileLocator) -> u32 {
    // SAFETY: a locator is 12 bytes without padding.
    unsafe { pg_syms::hash_bytes(ptr::from_ref(loc).cast(), size_of::<RelFileLocator>() as c_int) }
}
/// Remembers a relation file that this transaction may still drop.
pub(crate) fn track_file(loc: &RelFileLocator) {
    // SAFETY: both locator types have the same three fields.
    unsafe { crate::crt::ops_inspect::sift_xact_track_file(ptr::from_ref(loc).cast()) };
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_shm_manifest_test_postwal_fault() {
    unsafe { pg_global::result(|| pg::sift_crt_pg_postwal_fault()) };
}

pub fn sift_struct_epoch_attach() -> Result<bool, SiftError> {
    Ok(epoch_table()?.is_some())
}

#[inline]
unsafe fn rel_locator(rel: *mut HostRel) -> RelFileLocator {
    // SAFETY: caller passes an open relation.
    let loc = unsafe { (&*rel).locator() };
    RelFileLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
}

pub unsafe extern "C" fn sift_struct_epoch_enter(rel: *mut HostRel) -> bool {
    let attach = |attached: &mut bool| {
        *attached = sift_struct_epoch_attach()?;
        Ok(())
    };
    // SAFETY: called on the backend thread with an open `rel`.
    unsafe {
        if sift_r3_host_recovery_in_progress() || !pg_global::result_out(false, attach) {
            return false;
        }
        let Some(table) = mapped_epoch_table() else {
            return false;
        };
        let stats = &mut *pg::sift_crt_pg_epoch_stats().cast::<CStructEpochStats>();
        let Some(touch) = table.enter(rel_locator(rel), stats) else {
            return false;
        };
        if touch {
            touch_xact();
        }
        true
    }
}

pub(crate) unsafe fn sift_crt_struct_epoch_leave_loc(loc: *const RelFileLocator) {
    // SAFETY: caller passes a live locator.
    let ok = mapped_epoch_table().is_some_and(|table| table.leave(unsafe { *loc }));
    if !ok {
        unsafe { pg_global::result(|| Err(SiftError::invariant("structural read ends on a registered file"))) };
    }
}

pub(crate) unsafe extern "C" fn sift_crt_struct_epoch_release_hold(loc: *const RelFileLocator) {
    if mapped_epoch_table().is_some_and(|table| table.active_count() != 0) {
        // SAFETY: caller passes a live locator.
        unsafe { sift_crt_struct_epoch_leave_loc(loc) };
    }
}

pub unsafe extern "C" fn sift_struct_epoch_leave(rel: *mut HostRel) {
    // SAFETY: caller passes an open relation.
    let loc = unsafe { rel_locator(rel) };
    unsafe { sift_crt_struct_epoch_leave_loc(&loc) };
}

pub unsafe extern "C" fn sift_struct_epoch_hold(rel: *mut HostRel, owner: *mut sift_abi::HostMemCtx) -> bool {
    unsafe {
        pg_result_out(rel, false, |out| {
            *out = pg::sift_crt_pg_epoch_hold(rel.cast(), owner.cast())? != 0;
            Ok(())
        })
    }
}

pub unsafe fn sift_struct_epoch_advance(persisted: u64) -> u64 {
    mapped_epoch_table().map_or_else(|| persisted.wrapping_add(1), |table| table.advance(persisted))
}

pub unsafe fn sift_struct_epoch_floor(rel: *mut HostRel) -> u64 {
    let Some(table) = mapped_epoch_table() else {
        return 0;
    };
    // SAFETY: called on the backend thread with an open `rel`.
    unsafe {
        let stats = &mut *pg::sift_crt_pg_epoch_stats().cast::<CStructEpochStats>();
        table.floor(rel_locator(rel), stats)
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_f2_epoch_leave(relid: u32) -> Result<(), SiftError> {
    unsafe { crate::crt::host::leaf::actions::shm_test_epoch_leave(u64::from(relid)) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_f2_epoch_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    let active = mapped_epoch_table().map_or(0, |table| table.active_count());
    // SAFETY: process-local C stats struct on the backend thread.
    let s = unsafe { &*pg::sift_crt_pg_epoch_stats().cast::<CStructEpochStats>() };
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
    Ok(unsafe { crate::crt::host::leaf::actions::shm_test_epoch_stats(fcinfo.cast(), &mut vals)? } as usize)
}
sift_pg_base::pg_backend_local! {
    static TIER_QUOTA_HOST: core::cell::Cell<*mut TierQuota> = const { core::cell::Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn tier_quota_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let q = &mut *ptr.cast::<TierQuota>();
        sift_pg_base::zero::zero_slice(q, 1);
        pg::sift_crt_pg_spin_init((&raw mut q.lock).cast());
    }
}
/// The quotas of the tier caches, or null when shared memory has no room for them.
pub fn sift_tier_quota() -> *mut TierQuota {
    let mut quota = TIER_QUOTA_HOST.with(core::cell::Cell::get);
    if quota.is_null() {
        let (name, bytes) = (c"sift_tier_quota_1".as_ptr(), mem::size_of::<TierQuota>());
        // SAFETY: the name ends with a zero byte, and the function fills in a block of this size.
        quota = unsafe { pg_syms::sift_dsm_try(name, bytes, tier_quota_dsm_init) }.cast();
        TIER_QUOTA_HOST.with(|c| c.set(quota));
    }
    quota
}
#[inline]
pub(crate) unsafe fn sift_shm_host_comb_apply_try(
    apply: unsafe extern "C" fn(*mut c_void, *const *mut CCombHdr, u32),
    ctx: *mut u8,
    batch: *const *mut CCombHdr,
    nb: u32,
    saved_err: *mut *mut PgErrorData,
) -> bool {
    unsafe {
        crate::crt::host::pg::sift_crt_pg_apply_batch(
            (apply as *mut u8).cast(),
            ctx.cast(),
            crate::ffi_ptr(batch),
            u64::from(nb),
            saved_err,
        )
        .map_or(false, |v| v != 0)
    }
}
pub unsafe fn sift_comb_queue_init(q: *mut u8, tranche_id: c_int) {
    unsafe { CombQueue::init(q.cast(), tranche_id) };
}
pub unsafe extern "C" fn sift_comb_submit(
    a: *const CCombArena,
    q: *mut c_void,
    ops: *const CCombOps,
    ctx: *mut c_void,
    req: *mut CCombHdr,
    used: usize,
) {
    unsafe {
        shm_budget::sift_shm_register_before_exit(comb_lead_exit_cb, 0);
        let q = &*q.cast::<CombQueue>();
        let mut force_lead = false;
        loop {
            let mut err_ptr = ptr::null_mut();
            let rc = sift_rs_comb_submit(a, q, &*ops, ctx, req, used, force_lead, &mut err_ptr);
            if rc == 0 {
                return;
            }
            if rc == 1 {
                pg_global::result(|| pg::sift_crt_pg_rethrow(err_ptr));
                return;
            }
            pg_global::result(|| pg::sift_crt_pg_check_interrupts());
            force_lead = true;
        }
    }
}
