use crate::hooks::{
    quar_describe_local, quar_enqueue_ask, quar_local_confirmed, quar_local_persisted, quar_local_reason, quar_reap,
    quar_skip_local, sift_rs_quar_guard_decision, sift_rs_quar_persisting_get, sift_rs_quar_persisting_set,
    sift_rs_quar_record_local, sift_rs_quar_unpublished_get, sift_rs_quar_unpublished_set, sift_rs_quar_warn_due,
    sift_worker_subject,
};
use crate::plan::quarantine::pg::{
    c_text, quar_host_flag_index_try, quar_host_hook_xact, quar_host_meta_flagged_try, quar_host_pstrdup_try,
    quar_host_warn_skip_try,
};
use crate::plan::quarantine::pg_entry::{
    current_timestamp, entry_pg_quarantine_info, in_recovery, is_parallel_worker, pg_try, quar_host_on_corruption,
    quar_host_peek, quar_table, sift_quar_entries, sift_quar_is_sift_index, under_postmaster,
};
use core::ffi::{CStr, c_char};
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
struct Session {
    in_recovery: bool,
    under_postmaster: bool,
    is_parallel: bool,
    now_us: i64,
}
pub(crate) fn rel_info(index: &HostRel) -> QuarIndexInfo {
    use sift_pg_base::pg::RelFields as _;
    let loc = index.locator();
    let ix = index.index();
    QuarIndexInfo {
        key: QuarKey { db: loc.db_oid, spc: loc.spc_oid, rel: loc.rel_number },
        oid: index.oid(),
        is_temp: index.is_temporary(),
        is_ready: ix.is_some_and(|i| i.ready),
        is_unique: ix.is_some_and(|i| i.unique),
    }
}
fn session() -> Session {
    Session {
        in_recovery: in_recovery(),
        under_postmaster: under_postmaster(),
        is_parallel: is_parallel_worker(),
        now_us: current_timestamp(),
    }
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
        let subject = sift_pg_base::cstr::cstr_lossy(sift_worker_subject(index.as_ptr())).into_owned();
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
    // SAFETY: C passes an open relation.
    known_out(unsafe { &*index })
}
pub(crate) fn known_out(index: &HostRel) -> bool {
    pg_try(|| is_out_of_service(index))
}
pub unsafe extern "C" fn sift_index_out(index: *mut HostRel, meta_flags: u32) -> bool {
    // SAFETY: C passes an open relation.
    let known = known_out(unsafe { &*index });
    sift_rs_quar_guard_decision(known, (meta_flags & SIFT_META_QUARANTINED) != 0, QuarSkip::Scan as u32) != 0
}
pub unsafe extern "C" fn sift_quarantine_planned(index: *mut HostRel) {
    // SAFETY: C passes an open relation.
    planned(unsafe { &*index });
}
fn planned(index: &HostRel) {
    pg_try(|| {
        if let Some(table) = quar_table()?.filter(|table| !table.counters.is_empty())
            && table.read().needs_mark(rel_info(index).key, i64::MAX, sift_quar_entries())
        {
            // SAFETY: a server error inside leaves no state of this frame half done.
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
pub fn sift_rs_quar_orch_needs_mark(index: &HostRel) -> Result<bool, SiftError> {
    let info = rel_info(index);
    Ok(can_check_needs_mark(sift_quar_is_sift_index(index), session().in_recovery, info.is_temp)
        && quar_table()?.is_some_and(|table| table.read().needs_mark(info.key, i64::MAX, sift_quar_entries()))
        && quar_host_peek(index)?.1 & SIFT_META_QUARANTINED == 0)
}
pub fn sift_rs_quar_orch_is_quarantined(index: &HostRel) -> Result<bool, SiftError> {
    Ok(sift_quar_is_sift_index(index)
        && rel_info(index).is_ready
        && (is_out_of_service(index)? || quar_host_meta_flagged_try(index, false)?))
}
/// The cost estimate of an index that is out of service, `None` while it is in service.
pub fn sift_rs_quar_orch_cost(
    index: &HostRel,
    index_pages: f64,
) -> Result<Option<(f64, f64, f64, f64, f64)>, SiftError> {
    if !sift_rs_quar_orch_is_quarantined(index)? {
        return Ok(None);
    }
    planned(index);
    Ok(Some(quarantine_cost_estimate(index_pages)))
}
/// The first cause of the damage as a string in the current memory context, or null.
pub fn sift_rs_quar_orch_reason(index: &HostRel) -> Result<*mut c_char, SiftError> {
    let key = rel_info(index).key;
    let is_text = |reason: &[u8; C_QUAR_REASON_LEN]| reason[0] != 0;
    let mut reason = quar_local_reason(key).filter(is_text);
    if reason.is_none() && quar_table()?.is_some_and(|table| table.counters.active.load(Ordering::Relaxed) != 0) {
        reason = shared_entry(key)?.map(|entry| entry.reason).filter(is_text);
    }
    let mut text = reason.unwrap_or([0; C_QUAR_REASON_LEN]);
    if reason.is_none() {
        entry_pg_quarantine_info(index, &mut text)?;
    }
    text[C_QUAR_REASON_LEN - 1] = 0;
    if !is_text(&text) {
        return Ok(ptr::null_mut());
    }
    quar_host_pstrdup_try(c_text(&text))
}
pub fn sift_rs_quar_orch_mark_persisted(index: &HostRel) -> Result<(), SiftError> {
    let Some(table) = quar_table()? else { return Ok(()) };
    let mut reason = [0u8; C_QUAR_REASON_LEN];
    let (has_info, code) = entry_pg_quarantine_info(index, &mut reason)?;
    let (info, now_us) = (rel_info(index), session().now_us);
    let cause = has_info.then_some((code, &reason));
    table.write().mark_persisted((info.key, info.oid), now_us, cause, sift_quar_entries(), &table.counters);
    Ok(())
}
fn persist_before_write(index: &HostRel) -> Result<bool, SiftError> {
    let (info, session) = (rel_info(index), session());
    let (persisted, unflaggable) = shared_entry(info.key)?.map_or((false, false), |e| (e.persisted, e.unflaggable));
    if persisted {
        return Ok(true);
    }
    let is_persisting = sift_rs_quar_persisting_get();
    let Session { in_recovery, is_parallel, .. } = session;
    if !can_persist_before_write(false, is_persisting, in_recovery, is_parallel, info.is_temp, unflaggable) {
        return Ok(false);
    }
    let (status, flags, on_write) = quar_host_peek(index)?;
    match plan_persist_before_write(status, flags, on_write) {
        PersistWriteStep::AlreadyFlagged => sift_rs_quar_orch_mark_persisted(index)?,
        PersistWriteStep::Skip => return Ok(false),
        PersistWriteStep::FlagNow => {
            sift_rs_quar_persisting_set(true);
            let flagged = quar_host_flag_index_try(index, 1, &info.key);
            sift_rs_quar_persisting_set(false);
            flagged?;
        }
    }
    Ok(true)
}
pub fn sift_rs_quar_orch_skip(index: &HostRel, kind: u32, do_warn: bool) -> Result<(), SiftError> {
    let (QuarIndexInfo { key, oid, is_unique, .. }, now_us) = (rel_info(index), session().now_us);
    let skip = QuarSkip::from_code(kind);
    let persisted = skip == QuarSkip::Write
        && (!skip_wants_sync_persist(skip, quar_local_persisted(key)) || persist_before_write(index)?);
    if quar_skip_local(key, oid, now_us, skip, persisted) {
        let mut reason = [0u8; C_QUAR_REASON_LEN];
        let (_, code) = entry_pg_quarantine_info(index, &mut reason)?;
        quar_describe_local(key, code, reason);
        if !persisted && !shared_entry(key)?.is_some_and(|entry| entry.persisted) {
            // SAFETY: a server error inside leaves no state of this frame half done.
            unsafe { ask_persist(index) };
        }
    }
    sift_rs_quar_unpublished_set(true);
    quar_host_hook_xact();
    let refuses = skip_refuses_unique_write(skip, is_unique);
    if do_warn && (refuses || sift_rs_quar_warn_due(oid, now_us)) {
        quar_host_warn_skip_try(index, kind, refuses)?;
    }
    Ok(())
}
pub fn sift_rs_quar_orch_mark(index: &HostRel) -> Result<(), SiftError> {
    let key = rel_info(index).key;
    if !sift_quar_is_sift_index(index)
        || !(is_out_of_service(index)? || sift_quar_is_spilled(index)?)
        || shared_entry(key)?.is_some_and(|entry| entry.unflaggable)
    {
        return Ok(());
    }
    quar_host_flag_index_try(index, 2, &key)
}
pub fn sift_rs_quar_orch_for_crash(index: &HostRel, reason: &CStr) -> Result<(), SiftError> {
    if !sift_quar_is_sift_index(index) {
        return Ok(());
    }
    let info = rel_info(index);
    let mut damage = CQuarEntry { detections: 1, ..CQuarEntry::confirmed(info.key, info.oid, session().now_us) };
    let text = reason.to_bytes();
    let len = text.len().min(C_QUAR_REASON_LEN - 1);
    damage.reason[..len].copy_from_slice(&text[..len]);
    sift_rs_quar_record_local(damage, false);
    sift_rs_quar_unpublished_set(true);
    sift_quar_publish()?;
    sift_rs_quar_orch_mark(index)
}
pub fn sift_rs_quar_orch_should_skip_run(index: &HostRel, kind: u32) -> Result<bool, SiftError> {
    if !sift_quar_is_sift_index(index) || !rel_info(index).is_ready {
        return Ok(false);
    }
    let is_out = is_out_of_service(index)?;
    Ok(sift_rs_quar_guard_decision(is_out, quar_host_meta_flagged_try(index, true)?, kind) == 1)
}
