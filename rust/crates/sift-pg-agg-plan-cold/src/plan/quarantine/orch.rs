use crate::hooks::{
    quar_describe_local, quar_enqueue_ask, quar_local_confirmed, quar_local_persisted, quar_local_reason, quar_reap,
    quar_skip_local, sift_rs_quar_guard_decision, sift_rs_quar_persisting_get, sift_rs_quar_persisting_set,
    sift_rs_quar_record_local, sift_rs_quar_unpublished_get, sift_rs_quar_unpublished_set, sift_rs_quar_warn_due,
    sift_worker_subject,
};
use crate::plan::quarantine::pg::{
    quar_host_flag_index_try, quar_host_hook_xact, quar_host_meta_flagged_try, quar_host_meta_info_try,
    quar_host_pstrdup_try, quar_host_warn_skip_try,
};
use crate::plan::quarantine::pg_entry::{
    pg_try, quar_host_env, quar_host_on_corruption, quar_host_peek, quar_host_rel_info, quar_table, sift_quar_entries,
    sift_quar_is_sift_index,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::quarantine::{C_QUAR_REASON_LEN, CQuarEntry, QuarKey};
use sift_quarantine::QuarSkip;
use sift_quarantine::orch::{
    PersistWriteStep, SIFT_META_QUARANTINED, can_ask_persist, can_check_needs_mark, can_persist_before_write,
    plan_persist_before_write, skip_refuses_unique_write, skip_wants_sync_persist,
};
use sift_quarantine::shm::quarantine_cost_estimate;
#[derive(Debug, Default)]
pub(crate) struct QuarIndexInfo {
    pub key: QuarKey,
    oid: u32,
    is_temp: bool,
    is_ready: bool,
    is_unique: bool,
}
#[derive(Debug, Default)]
struct Session {
    in_recovery: bool,
    under_postmaster: bool,
    is_parallel: bool,
    now_us: i64,
}
pub(crate) fn rel_info(index: &HostRel) -> QuarIndexInfo {
    let mut info = QuarIndexInfo::default();
    // SAFETY: only reads the open relation.
    unsafe {
        quar_host_rel_info(
            ptr::from_ref(index).cast_mut(),
            &mut info.key,
            &mut info.oid,
            &mut info.is_temp,
            &mut info.is_ready,
            &mut info.is_unique,
        );
    }
    info
}
fn session() -> Session {
    let mut session = Session::default();
    // SAFETY: reads globals of the server on the backend thread.
    unsafe {
        quar_host_env(
            &mut session.in_recovery,
            &mut session.under_postmaster,
            &mut session.is_parallel,
            &mut session.now_us,
        );
    }
    session
}
fn is_sift_index(index: &HostRel) -> bool {
    // SAFETY: only reads the open relation.
    unsafe { sift_quar_is_sift_index(ptr::from_ref(index).cast_mut()) }
}
pub(crate) fn shared_entry(key: QuarKey) -> Result<Option<CQuarEntry>, SiftError> {
    Ok(quar_table()?.and_then(|table| table.read().find(key, sift_quar_entries()).copied()))
}
fn is_out_of_service(index: &HostRel) -> Result<bool, SiftError> {
    let key = rel_info(index).key;
    Ok(quar_local_confirmed(key) || quar_table()?.is_some_and(|table| table.is_out_of_service(key, sift_quar_entries)))
}
/// Lets a worker write the mark into the index when the transaction has ended.
///
/// # Safety
/// PostgreSQL can raise an error.
pub(crate) unsafe fn ask_persist(index: &HostRel) {
    let (info, session) = (rel_info(index), session());
    if !can_ask_persist(session.in_recovery, session.under_postmaster, session.is_parallel, info.is_temp) {
        return;
    }
    // SAFETY: the relation is open, and the subject is text or null.
    unsafe {
        let subject = sift_pg_base::cstr::cstr_lossy(sift_worker_subject(ptr::from_ref(index).cast_mut())).into_owned();
        if quar_enqueue_ask(info.oid, info.key, subject) {
            quar_host_hook_xact();
        }
    }
}
pub fn sift_quar_is_spilled(index: &HostRel) -> Result<bool, SiftError> {
    Ok(quar_table()?.is_some_and(|table| table.read().is_spilled(rel_info(index).key)))
}
pub fn sift_quar_reap(gone: &[CQuarEntry]) -> Result<(), SiftError> {
    quar_reap(quar_table()?, gone);
    Ok(())
}
pub fn sift_quar_publish() -> Result<(), SiftError> {
    if let Some(table) = quar_table()?
        && sift_rs_quar_unpublished_get()
    {
        table.publish_local(session().in_recovery, sift_quar_entries());
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_damage_prepare() {
    if quar_host_on_corruption() == 1 {
        pg_try(sift_quar_publish);
    }
}
pub unsafe extern "C" fn sift_index_known_out(index: *mut HostRel) -> bool {
    pg_try(|| is_out_of_service(unsafe { &*index }))
}
pub unsafe extern "C" fn sift_index_out(index: *mut HostRel, meta_flags: u32) -> bool {
    let known = unsafe { sift_index_known_out(index) };
    sift_rs_quar_guard_decision(known, (meta_flags & SIFT_META_QUARANTINED) != 0, QuarSkip::Scan as u32) != 0
}
pub unsafe extern "C" fn sift_quarantine_planned(index: *mut HostRel) {
    let index = unsafe { &*index };
    pg_try(|| {
        if let Some(table) = quar_table()?.filter(|table| !table.counters.is_empty())
            && table.read().needs_mark(rel_info(index).key, i64::MAX, sift_quar_entries())
        {
            unsafe { ask_persist(index) };
        }
        Ok(())
    });
}
pub fn sift_rs_quar_ask_due_locked(key: &QuarKey) -> Result<bool, SiftError> {
    let now_us = session().now_us;
    Ok(quar_table()?.is_none_or(|table| table.write().ask_mark(*key, now_us, sift_quar_entries())))
}
pub fn sift_rs_quar_mark_unflaggable_locked(key: &QuarKey) -> Result<(), SiftError> {
    if let Some(table) = quar_table()? {
        table.write().mark_unflaggable(*key, sift_quar_entries());
    }
    Ok(())
}
pub unsafe fn sift_rs_quar_orch_needs_mark(index: *mut HostRel, out: &mut bool) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    let info = rel_info(rel);
    *out = can_check_needs_mark(is_sift_index(rel), session().in_recovery, info.is_temp)
        && quar_table()?.is_some_and(|table| table.read().needs_mark(info.key, i64::MAX, sift_quar_entries()))
        && unsafe { quar_host_peek(index) }?.1 & SIFT_META_QUARANTINED == 0;
    Ok(())
}
pub unsafe fn sift_rs_quar_orch_is_quarantined(index: *mut HostRel, out: &mut bool) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    *out = is_sift_index(rel)
        && rel_info(rel).is_ready
        && (is_out_of_service(rel)? || unsafe { quar_host_meta_flagged_try(index, false) }?);
    Ok(())
}
pub unsafe fn sift_rs_quar_orch_cost(
    index: *mut HostRel,
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
) -> Result<bool, SiftError> {
    let mut is_out = false;
    unsafe {
        sift_rs_quar_orch_is_quarantined(index, &mut is_out)?;
        if is_out {
            sift_quarantine_planned(index);
            (*startup, *total, *selectivity, *correlation, *pages) = quarantine_cost_estimate(index_pages);
        }
    }
    Ok(is_out)
}
pub unsafe fn sift_rs_quar_orch_reason(index: *mut HostRel, out: &mut *mut c_char) -> Result<(), SiftError> {
    let key = rel_info(unsafe { &*index }).key;
    let is_text = |reason: &[u8; C_QUAR_REASON_LEN]| reason[0] != 0;
    let mut reason = quar_local_reason(key).filter(is_text);
    if reason.is_none() && quar_table()?.is_some_and(|table| table.counters.active.load(Ordering::Relaxed) != 0) {
        reason = shared_entry(key)?.map(|entry| entry.reason).filter(is_text);
    }
    let mut text = reason.unwrap_or([0; C_QUAR_REASON_LEN]);
    if reason.is_none() {
        unsafe { quar_host_meta_info_try(index, &mut 0, text.as_mut_ptr().cast(), text.len()) }?;
    }
    text[C_QUAR_REASON_LEN - 1] = 0;
    *out = if is_text(&text) { unsafe { quar_host_pstrdup_try(text.as_ptr().cast()) }? } else { ptr::null_mut() };
    Ok(())
}
pub unsafe fn sift_rs_quar_orch_mark_persisted(index: *mut HostRel) -> Result<(), SiftError> {
    let Some(table) = quar_table()? else { return Ok(()) };
    let (mut code, mut reason): (c_int, _) = (0, [0u8; C_QUAR_REASON_LEN]);
    let has_info = unsafe { quar_host_meta_info_try(index, &mut code, reason.as_mut_ptr().cast(), reason.len()) }?;
    let (info, now_us) = (rel_info(unsafe { &*index }), session().now_us);
    let cause = has_info.then_some((code, &reason));
    table.write().mark_persisted((info.key, info.oid), now_us, cause, sift_quar_entries(), &table.counters);
    Ok(())
}
unsafe fn persist_before_write(index: *mut HostRel) -> Result<bool, SiftError> {
    let (info, session) = (rel_info(unsafe { &*index }), session());
    let (persisted, unflaggable) = shared_entry(info.key)?.map_or((false, false), |e| (e.persisted, e.unflaggable));
    if persisted {
        return Ok(true);
    }
    let is_persisting = sift_rs_quar_persisting_get();
    let Session { in_recovery, is_parallel, .. } = session;
    if !can_persist_before_write(false, is_persisting, in_recovery, is_parallel, info.is_temp, unflaggable) {
        return Ok(false);
    }
    let (status, flags, on_write) = unsafe { quar_host_peek(index) }?;
    match plan_persist_before_write(status, flags, on_write) {
        PersistWriteStep::AlreadyFlagged => unsafe { sift_rs_quar_orch_mark_persisted(index) }?,
        PersistWriteStep::Skip => return Ok(false),
        PersistWriteStep::FlagNow => {
            sift_rs_quar_persisting_set(true);
            let flagged = unsafe { quar_host_flag_index_try(index, 1, &info.key) };
            sift_rs_quar_persisting_set(false);
            flagged?;
        }
    }
    Ok(true)
}
pub unsafe fn sift_rs_quar_orch_skip(index: *mut HostRel, kind: u32, do_warn: bool) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    let (QuarIndexInfo { key, oid, is_unique, .. }, now_us) = (rel_info(rel), session().now_us);
    let skip = QuarSkip::from_code(kind);
    let persisted = skip == QuarSkip::Write
        && (!skip_wants_sync_persist(skip, quar_local_persisted(key)) || unsafe { persist_before_write(index) }?);
    if quar_skip_local(key, oid, now_us, skip, persisted) {
        let (mut code, mut reason) = (0, [0u8; C_QUAR_REASON_LEN]);
        unsafe { quar_host_meta_info_try(index, &mut code, reason.as_mut_ptr().cast(), reason.len()) }?;
        quar_describe_local(key, code, reason);
        if !persisted && !shared_entry(key)?.is_some_and(|entry| entry.persisted) {
            unsafe { ask_persist(rel) };
        }
    }
    sift_rs_quar_unpublished_set(true);
    quar_host_hook_xact();
    let refuses = skip_refuses_unique_write(skip, is_unique);
    if do_warn && (refuses || sift_rs_quar_warn_due(oid, now_us)) {
        unsafe { quar_host_warn_skip_try(index, kind, refuses) }?;
    }
    Ok(())
}
pub unsafe fn sift_rs_quar_orch_mark(index: *mut HostRel) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    let key = rel_info(rel).key;
    if !is_sift_index(rel)
        || !(is_out_of_service(rel)? || sift_quar_is_spilled(rel)?)
        || shared_entry(key)?.is_some_and(|entry| entry.unflaggable)
    {
        return Ok(());
    }
    unsafe { quar_host_flag_index_try(index, 2, &key) }
}
pub unsafe fn sift_rs_quar_orch_for_crash(index: *mut HostRel, reason: *const c_char) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    if !is_sift_index(rel) {
        return Ok(());
    }
    let info = rel_info(rel);
    let mut damage = CQuarEntry { detections: 1, ..CQuarEntry::confirmed(info.key, info.oid, session().now_us) };
    let text = unsafe { sift_pg_base::cstr::cstr_bytes(reason) };
    let len = text.len().min(C_QUAR_REASON_LEN - 1);
    damage.reason[..len].copy_from_slice(&text[..len]);
    sift_rs_quar_record_local(damage, false);
    sift_rs_quar_unpublished_set(true);
    sift_quar_publish()?;
    unsafe { sift_rs_quar_orch_mark(index) }
}
pub unsafe fn sift_rs_quar_orch_should_skip_run(
    index: *mut HostRel,
    kind: u32,
    should_skip: &mut bool,
) -> Result<(), SiftError> {
    let rel = unsafe { &*index };
    *should_skip = is_sift_index(rel) && rel_info(rel).is_ready && {
        let is_out = is_out_of_service(rel)?;
        sift_rs_quar_guard_decision(is_out, unsafe { quar_host_meta_flagged_try(index, true) }?, kind) == 1
    };
    Ok(())
}
