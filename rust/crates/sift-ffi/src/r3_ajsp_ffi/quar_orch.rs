//! Live C-ABI cutover for `src/core/quarantine/quarantine.c` orchestration
//! and `qset_host.c` reaping, backed by `sift-quarantine::{orch, shm_ops, fsm}`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_quarantine::QuarSkip;
use sift_quarantine::orch::{
    PersistWriteStep, SIFT_META_QUARANTINED, can_ask_persist, can_check_needs_mark,
    can_persist_before_write, plan_persist_before_write, skip_refuses_unique_write,
    skip_wants_sync_persist,
};

use crate::core_runtime::quarantine::{
    C_QUAR_REASON_LEN, CQuarEntry, CQuarKey, CQuarShmView, sift_rs_quar_ask_due,
    sift_rs_quar_cache_gen, sift_rs_quar_cache_has, sift_rs_quar_cache_refresh,
    sift_rs_quar_cost_estimate, sift_rs_quar_enqueue_ask, sift_rs_quar_find,
    sift_rs_quar_guard_decision, sift_rs_quar_local_confirmed, sift_rs_quar_local_persisted,
    sift_rs_quar_local_reason, sift_rs_quar_mark_persisted, sift_rs_quar_mark_unflaggable,
    sift_rs_quar_needs_mark, sift_rs_quar_persisting_get, sift_rs_quar_persisting_set,
    sift_rs_quar_publish, sift_rs_quar_reap, sift_rs_quar_record_local, sift_rs_quar_skip_local,
    sift_rs_quar_spill_has, sift_rs_quar_unpublished_get, sift_rs_quar_unpublished_set,
    sift_rs_quar_warn_due,
};
use crate::ffi_guard;
use crate::guard::host_try;

pub(crate) use super::quar_pg_entry::{
    quar_host_db_exists_try as sift_quar_host_db_exists_try, quar_host_env as sift_quar_host_env,
    quar_host_file_current_try as sift_quar_host_file_current_try,
    quar_host_flag_index_try as sift_quar_host_flag_index_try,
    quar_host_has_top_xid as sift_quar_host_has_top_xid,
    quar_host_hook_xact as sift_quar_host_hook_xact, quar_host_lock as sift_quar_host_lock,
    quar_host_meta_flagged_try as sift_quar_host_meta_flagged_try,
    quar_host_meta_info_try as sift_quar_host_meta_info_try,
    quar_host_on_corruption as sift_quar_host_on_corruption,
    quar_host_peek_try as sift_quar_host_peek_try,
    quar_host_pstrdup_try as sift_quar_host_pstrdup_try,
    quar_host_rel_info as sift_quar_host_rel_info,
    quar_host_spill_live_try as sift_quar_host_spill_live_try,
    quar_host_unlock as sift_quar_host_unlock, quar_host_view as sift_quar_host_view,
    quar_host_warn_skip_try as sift_quar_host_warn_skip_try,
    quar_host_worker_subject as sift_quar_host_worker_subject, sift_quar_is_sift_index,
    sift_quar_local, sift_quar_table,
};

unsafe fn rel_info(index: *mut c_void) -> (CQuarKey, u32, bool, bool, bool) {
    let mut key = CQuarKey::default();
    let (mut oid, mut is_temp, mut is_ready, mut is_unique) = (0u32, false, false, false);
    // SAFETY: reads relation descriptor fields.
    unsafe {
        sift_quar_host_rel_info(
            index,
            &mut key,
            &mut oid,
            &mut is_temp,
            &mut is_ready,
            &mut is_unique,
        );
    }
    (key, oid, is_temp, is_ready, is_unique)
}

unsafe fn env_info() -> (bool, bool, bool, i64) {
    let (mut rec, mut pm, mut par, mut now) = (false, false, false, 0i64);
    // SAFETY: reads backend globals and timestamp.
    unsafe { sift_quar_host_env(&mut rec, &mut pm, &mut par, &mut now) };
    (rec, pm, par, now)
}

pub(crate) unsafe fn shm_view_zero() -> CQuarShmView {
    CQuarShmView {
        index: ptr::null_mut(),
        nused: ptr::null_mut(),
        active_count: ptr::null_mut(),
        overflowed: ptr::null_mut(),
        generation: ptr::null_mut(),
        nspill: ptr::null_mut(),
        spill: ptr::null_mut(),
        entry: ptr::null_mut(),
        max_entries: 0,
    }
}

pub(crate) unsafe fn with_shm_lock<R>(
    q: *mut c_void,
    exclusive: bool,
    f: impl FnOnce(&CQuarShmView) -> R,
) -> R {
    // SAFETY: zero-init view filled by `sift_quar_host_lock`.
    let mut v = unsafe { shm_view_zero() };
    // SAFETY: acquires LWLock and fills view.
    unsafe { sift_quar_host_lock(q, exclusive, &mut v) };
    let res = f(&v);
    // SAFETY: releases LWLock.
    unsafe { sift_quar_host_unlock(q) };
    res
}

unsafe fn shared_flag(key: &CQuarKey, unflaggable: bool) -> bool {
    // SAFETY: fetches shared quarantine table pointer.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return false;
    }
    // SAFETY: reads entry flag under shared LWLock.
    unsafe {
        with_shm_lock(q, false, |v| {
            let idx = sift_rs_quar_find(v, key);
            if idx >= 0 {
                let ent = &*v.entry.add(idx as usize);
                if unflaggable {
                    ent.unflaggable
                } else {
                    ent.persisted
                }
            } else {
                false
            }
        })
    }
}

unsafe fn overlay_has_inner(index: *mut c_void) -> bool {
    // SAFETY: reads relation key.
    let (key, _, _, _, _) = unsafe { rel_info(index) };
    // SAFETY: checks backend-local confirmed quarantine slots.
    if unsafe { sift_rs_quar_local_confirmed(ptr::addr_of!(sift_quar_local).cast(), &key) } {
        return true;
    }
    // SAFETY: fetches shared quarantine table pointer.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return false;
    }
    // SAFETY: reads atomic counters locklessly via view.
    let mut v = unsafe { shm_view_zero() };
    // SAFETY: fills view pointers.
    unsafe { sift_quar_host_view(q, &mut v) };
    // SAFETY: `active_count`, `nspill`, `gen_num` are valid atomic pointers in `QuarShm`.
    let (act, nsp, cur_gen) = unsafe {
        (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.generation.cast::<AtomicU64>()).load(Ordering::Relaxed),
        )
    };
    if act == 0 && nsp == 0 {
        return false;
    }
    if cur_gen != sift_rs_quar_cache_gen() {
        // SAFETY: refreshes backend cache under shared LWLock.
        unsafe { with_shm_lock(q, false, |lv| sift_rs_quar_cache_refresh(lv)) };
    }
    // SAFETY: probes refreshed backend cache.
    unsafe { sift_rs_quar_cache_has(&key) }
}

unsafe fn ask_persist_inner(index: *mut c_void) {
    // SAFETY: reads backend env and relation info.
    let (in_rec, under_pm, is_par, _) = unsafe { env_info() };
    // SAFETY: reads relation info.
    let (key, oid, is_temp, _, _) = unsafe { rel_info(index) };
    if !can_ask_persist(in_rec, under_pm, is_par, is_temp) {
        return;
    }
    // SAFETY: obtains worker subject string and enqueues ask.
    let subj = unsafe { sift_quar_host_worker_subject(index) };
    // SAFETY: enqueues ask; hooks xact if newly queued.
    if unsafe { sift_rs_quar_enqueue_ask(oid, &key, subj) } {
        // SAFETY: registers xact callback.
        unsafe { sift_quar_host_hook_xact() };
    }
}

/// Direct C export: `sift_quar_is_spilled`.
///
/// # Safety
/// `index` must be a valid `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_is_spilled(index: *mut c_void) -> bool {
    // SAFETY: fetches shared quarantine table pointer.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return false;
    }
    // SAFETY: reads relation key.
    let (key, _, _, _, _) = unsafe { rel_info(index) };
    // SAFETY: checks spill under shared LWLock.
    unsafe { with_shm_lock(q, false, |v| sift_rs_quar_spill_has(v, &key)) }
}

/// Direct C export: `sift_quar_reap`.
///
/// # Safety
/// `gone` holds `n` entries; `q` may be null.
pub unsafe extern "C" fn sift_quar_reap(q: *mut c_void, gone: *const CQuarEntry, n: c_int) {
    let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
    if q.is_null() {
        // SAFETY: reaps backend-local entries only.
        unsafe { sift_rs_quar_reap(ptr::null(), local, gone, n) };
        return;
    }
    // SAFETY: reaps under exclusive LWLock.
    unsafe { with_shm_lock(q, true, |v| sift_rs_quar_reap(v, local, gone, n)) };
}

/// Direct C export: `sift_quar_publish`.
///
/// # Safety
/// `q` may be null or a valid `QuarShm`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_publish(q: *mut c_void) {
    if q.is_null() || !sift_rs_quar_unpublished_get() {
        return;
    }
    // SAFETY: checks recovery state.
    let (in_rec, _, _, _) = unsafe { env_info() };
    let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
    // SAFETY: publishes under exclusive LWLock.
    let still = unsafe { with_shm_lock(q, true, |v| sift_rs_quar_publish(v, local, in_rec)) };
    sift_rs_quar_unpublished_set(still);
}

/// Direct C export: `sift_damage_prepare`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_damage_prepare() {
    // SAFETY: checks `sift_on_corruption` and publishes pending local entries.
    if unsafe { sift_quar_host_on_corruption() } == 1 {
        // SAFETY: publishes to shared quarantine table.
        unsafe { sift_quar_publish(sift_quar_table()) };
    }
}

/// Direct C export: `sift_index_known_out`.
///
/// # Safety
/// `index` must be a valid `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_known_out(index: *mut c_void) -> bool {
    // SAFETY: checks overlay.
    unsafe { overlay_has_inner(index) }
}

/// Direct C export: `sift_index_out`.
///
/// # Safety
/// `index` must be a valid `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_out(index: *mut c_void, meta_flags: u32) -> bool {
    // SAFETY: checks overlay and guard decision.
    let known = unsafe { overlay_has_inner(index) };
    sift_rs_quar_guard_decision(
        known,
        (meta_flags & SIFT_META_QUARANTINED) != 0,
        QuarSkip::Scan as u32,
    ) != 0
}

/// Direct C export: `sift_quarantine_planned`.
///
/// # Safety
/// `index` must be a valid `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_planned(index: *mut c_void) {
    // SAFETY: fetches shared table.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return;
    }
    // SAFETY: reads atomic counters.
    let mut v = unsafe { shm_view_zero() };
    // SAFETY: fills view pointers.
    unsafe { sift_quar_host_view(q, &mut v) };
    // SAFETY: reads atomic active/spill counts.
    let (act, nsp) = unsafe {
        (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
        )
    };
    if act == 0 && nsp == 0 {
        return;
    }
    // SAFETY: reads relation key.
    let (key, _, _, _, _) = unsafe { rel_info(index) };
    // SAFETY: checks needs_mark under shared LWLock.
    let unflagged = unsafe { with_shm_lock(q, false, |lv| sift_rs_quar_needs_mark(lv, &key)) };
    if unflagged {
        // SAFETY: schedules background mark.
        unsafe { ask_persist_inner(index) };
    }
}

/// Helper called from C `quarantine_xact` / `dispatch_ask`.
///
/// # Safety
/// `key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_ask_due_locked(key: *const CQuarKey) -> bool {
    // SAFETY: fetches shared table.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return true;
    }
    // SAFETY: reads current timestamp.
    let (_, _, _, now_us) = unsafe { env_info() };
    // SAFETY: updates ask timestamp under exclusive LWLock.
    unsafe { with_shm_lock(q, true, |v| sift_rs_quar_ask_due(v, key, now_us)) }
}

/// Helper called from C `quarantine.c` to mark unflaggable under exclusive lock.
///
/// # Safety
/// `key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_mark_unflaggable_locked(key: *const CQuarKey) {
    // SAFETY: fetches shared table.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return;
    }
    // SAFETY: marks entry unflaggable under exclusive LWLock.
    unsafe { with_shm_lock(q, true, |v| sift_rs_quar_mark_unflaggable(v, key)) };
}

/// FFI entrypoint for `sift_quarantine_needs_mark`.
///
/// # Safety
/// `index`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_needs_mark(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: inspects relation and recovery state.
        let is_sift = unsafe { sift_quar_is_sift_index(index) };
        // SAFETY: reads env and relation info.
        let (in_rec, _, _, _) = unsafe { env_info() };
        // SAFETY: reads relation info.
        let (key, _, is_temp, _, _) = unsafe { rel_info(index) };
        let mut res = false;
        if can_check_needs_mark(is_sift, in_rec, is_temp) {
            // SAFETY: fetches shared table.
            let q = unsafe { sift_quar_table() };
            if !q.is_null() {
                // SAFETY: checks needs_mark under shared LWLock.
                let needs =
                    unsafe { with_shm_lock(q, false, |v| sift_rs_quar_needs_mark(v, &key)) };
                if needs {
                    let (mut st, mut flags, mut on_write) = (0u32, 0u32, false);
                    host_try(|eb| {
                        // SAFETY: peeks metapage format flags.
                        unsafe {
                            sift_quar_host_peek_try(index, &mut st, &mut flags, &mut on_write, eb)
                        }
                    })?;
                    res = (flags & SIFT_META_QUARANTINED) == 0;
                }
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = res;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_index_quarantined`.
///
/// # Safety
/// `index`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_is_quarantined(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks relation kind/AM and indisready.
        let is_sift = unsafe { sift_quar_is_sift_index(index) };
        // SAFETY: reads relation flags.
        let (_, _, _, is_ready, _) = unsafe { rel_info(index) };
        let mut res = false;
        if is_sift && is_ready {
            // SAFETY: checks fast overlay first.
            if unsafe { overlay_has_inner(index) } {
                res = true;
            } else {
                host_try(|eb| {
                    // SAFETY: checks relcache flag memo.
                    unsafe { sift_quar_host_meta_flagged_try(index, false, &mut res, eb) }
                })?;
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = res;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_quarantine_cost`.
///
/// # Safety
/// Output pointers and `index` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_quar_orch_cost(
    index: *mut c_void,
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut is_q = false;
    // SAFETY: checks quarantined status under ffi_guard.
    crate::try_status!(unsafe { sift_rs_quar_orch_is_quarantined(index, &mut is_q, err) });
    if is_q {
        // SAFETY: schedules mark if needed and writes high cost estimates.
        unsafe {
            sift_quarantine_planned(index);
            sift_rs_quar_cost_estimate(
                index_pages,
                startup,
                total,
                selectivity,
                correlation,
                pages,
            );
        }
    }
    // SAFETY: `out` is writable.
    if let Some(o) = unsafe { out.as_mut() } {
        *o = is_q;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_quarantine_reason`.
///
/// # Safety
/// `index`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_reason(
    index: *mut c_void,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads relation key.
        let (key, _, _, _, _) = unsafe { rel_info(index) };
        let mut buf = [0u8; C_QUAR_REASON_LEN];
        // SAFETY: probes backend-local quarantine entries.
        let _ = unsafe {
            sift_rs_quar_local_reason(
                ptr::addr_of!(sift_quar_local).cast(),
                &key,
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if buf[0] == 0 {
            // SAFETY: fetches shared table.
            let q = unsafe { sift_quar_table() };
            if !q.is_null() {
                // SAFETY: reads active count.
                let mut v = unsafe { shm_view_zero() };
                // SAFETY: fills view pointers.
                unsafe { sift_quar_host_view(q, &mut v) };
                // SAFETY: reads atomic active count.
                let act = unsafe { (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed) };
                if act != 0 {
                    // SAFETY: copies reason from shared entry under shared LWLock.
                    unsafe {
                        with_shm_lock(q, false, |lv| {
                            let idx = sift_rs_quar_find(lv, &key);
                            if idx >= 0 {
                                let ent = &*lv.entry.add(idx as usize);
                                buf.copy_from_slice(&ent.reason);
                                buf[C_QUAR_REASON_LEN - 1] = 0;
                            }
                        });
                    }
                }
            }
        }
        if buf[0] == 0 {
            let mut has = false;
            host_try(|eb| {
                // SAFETY: reads reason from metapage if present.
                unsafe {
                    sift_quar_host_meta_info_try(
                        index,
                        ptr::null_mut(),
                        buf.as_mut_ptr().cast(),
                        buf.len(),
                        &mut has,
                        eb,
                    )
                }
            })?;
        }
        let mut p: *mut c_char = ptr::null_mut();
        if buf[0] != 0 {
            host_try(|eb| {
                // SAFETY: `buf` is NUL-terminated; pstrdups in CurrentMemoryContext.
                unsafe { sift_quar_host_pstrdup_try(buf.as_ptr().cast(), &mut p, eb) }
            })?;
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = p;
        }
        Ok(())
    })
}

unsafe fn mark_persisted_inner(index: *mut c_void) -> Result<(), sift_host::SiftError> {
    // SAFETY: fetches shared table.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return Ok(());
    }
    let mut code: c_int = 0;
    let mut reason = [0u8; C_QUAR_REASON_LEN];
    let mut has_info = false;
    host_try(|eb| {
        // SAFETY: reads metapage quarantine metadata.
        unsafe {
            sift_quar_host_meta_info_try(
                index,
                &mut code,
                reason.as_mut_ptr().cast(),
                reason.len(),
                &mut has_info,
                eb,
            )
        }
    })?;
    // SAFETY: reads relation info and timestamp.
    let (key, oid, _, _, _) = unsafe { rel_info(index) };
    // SAFETY: reads current timestamp.
    let (_, _, _, now_us) = unsafe { env_info() };
    // SAFETY: updates persisted state under exclusive LWLock.
    unsafe {
        with_shm_lock(q, true, |v| {
            sift_rs_quar_mark_persisted(
                v,
                &key,
                oid,
                now_us,
                has_info,
                code,
                reason.as_ptr().cast(),
            );
        });
    }
    Ok(())
}

/// FFI helper for `mark_persisted` called from `flag_index`.
///
/// # Safety
/// `index` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_orch_mark_persisted(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: marks index persisted in QuarShm.
        unsafe { mark_persisted_inner(index) }
    })
}

unsafe fn persist_before_write_inner(
    index: *mut c_void,
    key: &CQuarKey,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: checks shared persisted flag.
    if unsafe { shared_flag(key, false) } {
        return Ok(true);
    }
    // SAFETY: reads env, relation info, and unflaggable flag.
    let (in_rec, _, is_par, _) = unsafe { env_info() };
    // SAFETY: reads relation info.
    let (_, _, is_temp, _, _) = unsafe { rel_info(index) };
    // SAFETY: checks shared unflaggable flag.
    let unflag = unsafe { shared_flag(key, true) };
    if !can_persist_before_write(
        false,
        sift_rs_quar_persisting_get(),
        in_rec,
        is_par,
        is_temp,
        unflag,
    ) {
        return Ok(false);
    }
    let (mut status, mut flags, mut on_write) = (0u32, 0u32, false);
    host_try(|eb| {
        // SAFETY: peeks Block 0 format and quarantine_on_write capability.
        unsafe { sift_quar_host_peek_try(index, &mut status, &mut flags, &mut on_write, eb) }
    })?;
    match plan_persist_before_write(status, flags, on_write) {
        PersistWriteStep::AlreadyFlagged => {
            // SAFETY: updates shm persisted flag.
            unsafe { mark_persisted_inner(index)? };
            Ok(true)
        }
        PersistWriteStep::Skip => Ok(false),
        PersistWriteStep::FlagNow => {
            sift_rs_quar_persisting_set(true);
            let res = host_try(|eb| {
                // SAFETY: flags metapage; marks unflaggable on damage error (mode 1 = is_damaged).
                unsafe { sift_quar_host_flag_index_try(index, 1, key, eb) }
            });
            sift_rs_quar_persisting_set(false);
            res?;
            Ok(true)
        }
    }
}

/// FFI entrypoint for `sift_quarantine_skip` (+ optional `warn_skipped`).
///
/// # Safety
/// `index` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_orch_skip(
    index: *mut c_void,
    kind: u32,
    do_warn: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let qkind = match kind {
            0 => QuarSkip::Write,
            1 => QuarSkip::Vacuum,
            _ => QuarSkip::Scan,
        };
        // SAFETY: reads relation info and timestamp.
        let (key, oid, _, _, is_unique) = unsafe { rel_info(index) };
        // SAFETY: reads current timestamp.
        let (_, _, _, now_us) = unsafe { env_info() };
        let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
        // SAFETY: checks local persisted status.
        let loc_pers = unsafe { sift_rs_quar_local_persisted(local, &key) };
        let persisted = if matches!(qkind, QuarSkip::Write) {
            if skip_wants_sync_persist(qkind, loc_pers) {
                // SAFETY: attempts synchronous metapage flagging before write skip.
                unsafe { persist_before_write_inner(index, &key)? }
            } else {
                true
            }
        } else {
            false
        };
        let mut slot_idx: i32 = -1;
        // SAFETY: records skip counter in local slot.
        let newly_created = unsafe {
            sift_rs_quar_skip_local(local, &key, oid, now_us, kind, persisted, &mut slot_idx)
        };
        if newly_created && slot_idx >= 0 {
            // SAFETY: `slot_idx < 8` points to a valid `sift_quar_local` entry.
            let ent = unsafe { &mut *local.add(slot_idx as usize) };
            let mut has = false;
            host_try(|eb| {
                // SAFETY: populates error code and reason from metapage if present.
                unsafe {
                    sift_quar_host_meta_info_try(
                        index,
                        &mut ent.sqlerrcode,
                        ent.reason.as_mut_ptr().cast(),
                        ent.reason.len(),
                        &mut has,
                        eb,
                    )
                }
            })?;
            // SAFETY: checks shared persisted flag.
            if !persisted && !unsafe { shared_flag(&key, false) } {
                // SAFETY: schedules background mark.
                unsafe { ask_persist_inner(index) };
            }
        }
        sift_rs_quar_unpublished_set(true);
        // SAFETY: hooks xact callback.
        unsafe { sift_quar_host_hook_xact() };
        if do_warn {
            if skip_refuses_unique_write(qkind, is_unique) {
                host_try(|eb| {
                    // SAFETY: raises ERROR refusing write on quarantined unique index.
                    unsafe { sift_quar_host_warn_skip_try(index, kind, true, eb) }
                })?;
            } else if sift_rs_quar_warn_due(oid, now_us) {
                host_try(|eb| {
                    // SAFETY: emits rate-limited WARNING.
                    unsafe { sift_quar_host_warn_skip_try(index, kind, false, eb) }
                })?;
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_quarantine_mark`.
///
/// # Safety
/// `index` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_mark(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks relation kind and quarantine presence.
        let is_sift = unsafe { sift_quar_is_sift_index(index) };
        // SAFETY: checks overlay.
        let known = unsafe { overlay_has_inner(index) };
        // SAFETY: checks spill list.
        let spilled = unsafe { sift_quar_is_spilled(index) };
        if !is_sift || (!known && !spilled) {
            return Ok(());
        }
        // SAFETY: reads relation key.
        let (key, _, _, _, _) = unsafe { rel_info(index) };
        // SAFETY: skips if already marked unflaggable.
        if unsafe { shared_flag(&key, true) } {
            return Ok(());
        }
        host_try(|eb| {
            // SAFETY: flags metapage; marks unflaggable if damage error caught (mode 2 = consume).
            unsafe { sift_quar_host_flag_index_try(index, 2, &key, eb) }
        })
    })
}

/// FFI entrypoint for `sift_quarantine_for_crash`.
///
/// # Safety
/// `index`, `reason`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_for_crash(
    index: *mut c_void,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks relation kind.
        if !unsafe { sift_quar_is_sift_index(index) } {
            return Ok(());
        }
        // SAFETY: reads relation info and timestamp.
        let (key, oid, _, _, _) = unsafe { rel_info(index) };
        // SAFETY: reads current timestamp.
        let (_, _, _, now_us) = unsafe { env_info() };
        let mut rec = CQuarEntry {
            used: true,
            confirmed: true,
            file: key,
            indexoid: oid,
            detected_at: now_us,
            detections: 1,
            ..CQuarEntry::default()
        };
        if !reason.is_null() {
            // SAFETY: `reason` is NUL-terminated C string.
            let bytes = unsafe { core::ffi::CStr::from_ptr(reason) }.to_bytes();
            let n = bytes.len().min(C_QUAR_REASON_LEN - 1);
            rec.reason[..n].copy_from_slice(&bytes[..n]);
            rec.reason[n] = 0;
        }
        let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
        // SAFETY: records confirmed local entry and publishes immediately.
        unsafe {
            sift_rs_quar_record_local(local, &mut rec, false);
            sift_rs_quar_unpublished_set(true);
            sift_quar_publish(sift_quar_table());
        }
        host_try(|eb| {
            // SAFETY: flags metapage in caller's transaction.
            unsafe { sift_rs_quar_orch_mark(index, eb) }
        })
    })
}

/// FFI entrypoint for `sift_quarantine_run` guard check.
///
/// # Safety
/// `index`, `should_skip_out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_quar_orch_should_skip_run(
    index: *mut c_void,
    kind: u32,
    should_skip_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks relation kind and readiness.
        let is_sift = unsafe { sift_quar_is_sift_index(index) };
        // SAFETY: reads relation readiness.
        let (_, _, _, is_ready, _) = unsafe { rel_info(index) };
        let mut skip = false;
        if is_sift && is_ready {
            // SAFETY: checks overlay.
            let known = unsafe { overlay_has_inner(index) };
            let mut live_flag = false;
            host_try(|eb| {
                // SAFETY: reads live metapage flag.
                unsafe { sift_quar_host_meta_flagged_try(index, true, &mut live_flag, eb) }
            })?;
            skip = sift_rs_quar_guard_decision(known, live_flag, kind) == 1;
        }
        // SAFETY: `should_skip_out` is writable.
        if let Some(o) = unsafe { should_skip_out.as_mut() } {
            *o = skip;
        }
        Ok(())
    })
}
