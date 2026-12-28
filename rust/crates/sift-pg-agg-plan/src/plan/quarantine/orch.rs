use crate::hooks::{
    sift_rs_quar_ask_due, sift_rs_quar_cache_gen, sift_rs_quar_cache_has,
    sift_rs_quar_cache_refresh, sift_rs_quar_cost_estimate, sift_rs_quar_enqueue_ask,
    sift_rs_quar_find, sift_rs_quar_guard_decision, sift_rs_quar_local_confirmed,
    sift_rs_quar_local_persisted, sift_rs_quar_local_reason, sift_rs_quar_mark_persisted,
    sift_rs_quar_mark_unflaggable, sift_rs_quar_needs_mark, sift_rs_quar_persisting_get,
    sift_rs_quar_persisting_set, sift_rs_quar_publish, sift_rs_quar_reap,
    sift_rs_quar_record_local, sift_rs_quar_skip_local, sift_rs_quar_spill_has,
    sift_rs_quar_unpublished_get, sift_rs_quar_unpublished_set, sift_rs_quar_warn_due,
};
pub use crate::plan::quarantine::pg::{
    quar_host_flag_index_try as sift_quar_host_flag_index_try,
    quar_host_hook_xact as sift_quar_host_hook_xact,
    quar_host_meta_flagged_try as sift_quar_host_meta_flagged_try,
    quar_host_meta_info_try as sift_quar_host_meta_info_try,
    quar_host_pstrdup_try as sift_quar_host_pstrdup_try,
    quar_host_warn_skip_try as sift_quar_host_warn_skip_try,
};
pub use crate::plan::quarantine::pg_entry::{
    quar_host_db_exists_try as sift_quar_host_db_exists_try, quar_host_env as sift_quar_host_env,
    quar_host_file_current_try as sift_quar_host_file_current_try,
    quar_host_has_top_xid as sift_quar_host_has_top_xid, quar_host_lock as sift_quar_host_lock,
    quar_host_on_corruption as sift_quar_host_on_corruption,
    quar_host_peek_try as sift_quar_host_peek_try, quar_host_rel_info as sift_quar_host_rel_info,
    quar_host_spill_live_try as sift_quar_host_spill_live_try,
    quar_host_unlock as sift_quar_host_unlock, quar_host_view as sift_quar_host_view,
    quar_host_worker_subject as sift_quar_host_worker_subject, sift_quar_is_sift_index,
    sift_quar_local, sift_quar_table,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_core::sys::runtime::quarantine::{
    C_QUAR_REASON_LEN, CQuarEntry, CQuarKey, CQuarShmView,
};
use sift_quarantine::QuarSkip;
use sift_quarantine::orch::{
    PersistWriteStep, SIFT_META_QUARANTINED, can_ask_persist, can_check_needs_mark,
    can_persist_before_write, plan_persist_before_write, skip_refuses_unique_write,
    skip_wants_sync_persist,
};
unsafe fn rel_info(index: *mut HostRel) -> (CQuarKey, u32, bool, bool, bool) {
    let mut key = CQuarKey::default();
    let (mut oid, mut is_temp, mut is_ready, mut is_unique) = (0u32, false, false, false);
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
fn env_info() -> (bool, bool, bool, i64) {
    let (mut rec, mut pm, mut par, mut now) = (false, false, false, 0i64);
    unsafe { sift_quar_host_env(&mut rec, &mut pm, &mut par, &mut now) };
    (rec, pm, par, now)
}
pub fn shm_view_zero() -> CQuarShmView {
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
pub unsafe fn with_shm_lock<R>(
    q: *mut sift_abi::PgNode,
    exclusive: bool,
    f: impl FnOnce(&CQuarShmView) -> R,
) -> R {
    unsafe {
        let mut v = shm_view_zero();
        sift_quar_host_lock(q, exclusive, &mut v);
        let res = f(&v);
        sift_quar_host_unlock(q);
        res
    }
}
fn shared_flag(key: &CQuarKey, unflaggable: bool) -> bool {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return false;
        }
        with_shm_lock(q.cast(), false, |v| {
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
unsafe fn overlay_has_inner(index: *mut HostRel) -> bool {
    unsafe {
        let (key, _, _, _, _) = rel_info(index);
        if sift_rs_quar_local_confirmed(ptr::addr_of!(sift_quar_local).cast(), &key) {
            return true;
        }
        let q = sift_quar_table();
        if q.is_null() {
            return false;
        }
        let mut v = shm_view_zero();
        sift_quar_host_view(q.cast(), &mut v);
        let (act, nsp, cur_gen) = (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.generation.cast::<AtomicU64>()).load(Ordering::Relaxed),
        );
        if act == 0 && nsp == 0 {
            return false;
        }
        if cur_gen != sift_rs_quar_cache_gen() {
            with_shm_lock(q.cast(), false, |lv| sift_rs_quar_cache_refresh(lv));
        }
        sift_rs_quar_cache_has(&key)
    }
}
unsafe fn ask_persist_inner(index: *mut HostRel) {
    unsafe {
        let (in_rec, under_pm, is_par, _) = env_info();
        let (key, oid, is_temp, _, _) = rel_info(index);
        if !can_ask_persist(in_rec, under_pm, is_par, is_temp) {
            return;
        }
        let subj = sift_quar_host_worker_subject(index);
        if sift_rs_quar_enqueue_ask(oid, &key, subj) {
            sift_quar_host_hook_xact();
        }
    }
}
pub unsafe fn sift_quar_is_spilled(index: *mut HostRel) -> bool {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return false;
        }
        let (key, _, _, _, _) = rel_info(index);
        with_shm_lock(q.cast(), false, |v| sift_rs_quar_spill_has(v, &key))
    }
}
pub unsafe fn sift_quar_reap(q: *mut sift_abi::PgNode, gone: *const CQuarEntry, n: c_int) {
    unsafe {
        let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
        if q.is_null() {
            sift_rs_quar_reap(ptr::null(), local, opt_slice(gone, n as usize), n);
            return;
        }
        with_shm_lock(q, true, |v| {
            sift_rs_quar_reap(v, local, opt_slice(gone, n as usize), n)
        });
    }
}
pub unsafe fn sift_quar_publish(q: *mut sift_abi::PgNode) {
    if q.is_null() || !sift_rs_quar_unpublished_get() {
        return;
    }
    let (in_rec, _, _, _) = env_info();
    let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
    let still = unsafe { with_shm_lock(q, true, |v| sift_rs_quar_publish(v, local, in_rec)) };
    sift_rs_quar_unpublished_set(still);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_damage_prepare() {
    if sift_quar_host_on_corruption() == 1 {
        unsafe { sift_quar_publish(sift_quar_table().cast()) };
    }
}
pub unsafe extern "C" fn sift_index_known_out(index: *mut HostRel) -> bool {
    unsafe { overlay_has_inner(index) }
}
pub unsafe extern "C" fn sift_index_out(index: *mut HostRel, meta_flags: u32) -> bool {
    let known = unsafe { overlay_has_inner(index) };
    sift_rs_quar_guard_decision(
        known,
        (meta_flags & SIFT_META_QUARANTINED) != 0,
        QuarSkip::Scan as u32,
    ) != 0
}
pub unsafe extern "C" fn sift_quarantine_planned(index: *mut HostRel) {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return;
        }
        let mut v = shm_view_zero();
        sift_quar_host_view(q.cast(), &mut v);
        let (act, nsp) = (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
        );
        if act == 0 && nsp == 0 {
            return;
        }
        let (key, _, _, _, _) = rel_info(index);
        let unflagged = with_shm_lock(q.cast(), false, |lv| sift_rs_quar_needs_mark(lv, &key));
        if unflagged {
            ask_persist_inner(index);
        }
    }
}
pub unsafe fn sift_rs_quar_ask_due_locked(key: *const CQuarKey) -> bool {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return true;
        }
        let (_, _, _, now_us) = env_info();
        with_shm_lock(q.cast(), true, |v| sift_rs_quar_ask_due(v, key, now_us))
    }
}
pub unsafe fn sift_rs_quar_mark_unflaggable_locked(key: *const CQuarKey) {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return;
        }
        with_shm_lock(q.cast(), true, |v| sift_rs_quar_mark_unflaggable(v, key));
    }
}
pub unsafe fn sift_rs_quar_orch_needs_mark(
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let is_sift = sift_quar_is_sift_index(index.cast());
        let (in_rec, _, _, _) = env_info();
        let (key, _, is_temp, _, _) = rel_info(index);
        let mut res = false;
        if can_check_needs_mark(is_sift, in_rec, is_temp) {
            let q = sift_quar_table();
            if !q.is_null() {
                let needs = with_shm_lock(q.cast(), false, |v| sift_rs_quar_needs_mark(v, &key));
                if needs {
                    let (_st, flags, _on_write) = sift_pg_base::guard::host_out(
                        (0u32, 0u32, false),
                        |(st, flags, on_write), eb| {
                            sift_quar_host_peek_try(index, st, flags, on_write, eb)
                        },
                    )?;
                    res = (flags & SIFT_META_QUARANTINED) == 0;
                }
            }
        }
        if let Some(o) = out.as_mut() {
            *o = res;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_quar_orch_is_quarantined(
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let is_sift = sift_quar_is_sift_index(index.cast());
        let (_, _, _, is_ready, _) = rel_info(index);
        let mut res = false;
        if is_sift && is_ready {
            if overlay_has_inner(index) {
                res = true;
            } else {
                host_result!(sift_quar_host_meta_flagged_try(index, false, &mut res))?;
            }
        }
        if let Some(o) = out.as_mut() {
            *o = res;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsQuarOrchCostArgs<'a0> {
    pub index: *mut HostRel,
    pub index_pages: f64,
    pub startup: *mut f64,
    pub total: *mut f64,
    pub selectivity: *mut f64,
    pub correlation: *mut f64,
    pub pages: *mut f64,
    pub out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_quar_orch_cost(
    SiftRsQuarOrchCostArgs {
        index,
        index_pages,
        startup,
        total,
        selectivity,
        correlation,
        pages,
        out,
        err,
    }: SiftRsQuarOrchCostArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut is_q = false;
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_quar_orch_is_quarantined(index, &mut is_q)
        }));
        if is_q {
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
        if let Some(o) = out.as_mut() {
            *o = is_q;
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_quar_orch_reason(
    index: *mut HostRel,
    out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (key, _, _, _, _) = rel_info(index);
        let mut buf = [0u8; C_QUAR_REASON_LEN];
        let _ = sift_rs_quar_local_reason(
            ptr::addr_of!(sift_quar_local).cast(),
            &key,
            buf.as_mut_ptr(),
            buf.len(),
        );
        if buf[0] == 0 {
            let q = sift_quar_table();
            if !q.is_null() {
                let mut v = shm_view_zero();
                sift_quar_host_view(q.cast(), &mut v);
                let act = (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed);
                if act != 0 {
                    with_shm_lock(q.cast(), false, |lv| {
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
        if buf[0] == 0 {
            let _has = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_quar_host_meta_info_try(
                    index,
                    &mut 0,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    output,
                    eb,
                )
            })?;
        }
        let mut p = ptr::null_mut();
        if buf[0] != 0 {
            host_result!(sift_quar_host_pstrdup_try(buf.as_ptr().cast(), &mut p))?;
        }
        if let Some(o) = out.as_mut() {
            *o = p;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_quar_orch_mark_persisted(
    index: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let q = sift_quar_table();
        if q.is_null() {
            return Ok(());
        }
        let mut code: c_int = 0;
        let mut reason = [0u8; C_QUAR_REASON_LEN];
        let has_info = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_quar_host_meta_info_try(
                index,
                &mut code,
                reason.as_mut_ptr().cast(),
                reason.len(),
                output,
                eb,
            )
        })?;
        let (key, oid, _, _, _) = rel_info(index);
        let (_, _, _, now_us) = env_info();
        with_shm_lock(q.cast(), true, |v| {
            sift_rs_quar_mark_persisted(v, &key, oid, now_us, has_info, code, reason.as_ptr());
        });
        Ok(())
    }
}
unsafe fn persist_before_write_inner(
    index: *mut HostRel,
    key: &CQuarKey,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if shared_flag(key, false) {
            return Ok(true);
        }
        let (in_rec, _, is_par, _) = env_info();
        let (_, _, is_temp, _, _) = rel_info(index);
        let unflag = shared_flag(key, true);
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
        let (status, flags, on_write) =
            sift_pg_base::guard::host_out((0u32, 0u32, false), |(status, flags, on_write), eb| {
                sift_quar_host_peek_try(index, status, flags, on_write, eb)
            })?;
        match plan_persist_before_write(status, flags, on_write) {
            PersistWriteStep::AlreadyFlagged => {
                sift_rs_quar_orch_mark_persisted(index)?;
                Ok(true)
            }
            PersistWriteStep::Skip => Ok(false),
            PersistWriteStep::FlagNow => {
                sift_rs_quar_persisting_set(true);
                let res = sift_pg_base::host_result!(sift_quar_host_flag_index_try(index, 1, key));
                sift_rs_quar_persisting_set(false);
                res?;
                Ok(true)
            }
        }
    }
}
pub unsafe fn sift_rs_quar_orch_skip(
    index: *mut HostRel,
    kind: u32,
    do_warn: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let qkind = match kind {
            0 => QuarSkip::Write,
            1 => QuarSkip::Vacuum,
            _ => QuarSkip::Scan,
        };
        let (key, oid, _, _, is_unique) = rel_info(index);
        let (_, _, _, now_us) = env_info();
        let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
        let loc_pers = sift_rs_quar_local_persisted(local, &key);
        let persisted = if matches!(qkind, QuarSkip::Write) {
            if skip_wants_sync_persist(qkind, loc_pers) {
                persist_before_write_inner(index, &key)?
            } else {
                true
            }
        } else {
            false
        };
        let mut slot_idx = -1i32;
        let newly_created =
            sift_rs_quar_skip_local(local, &key, oid, now_us, kind, persisted, &mut slot_idx);
        if newly_created && slot_idx >= 0 {
            let ent = &mut *local.add(slot_idx as usize);
            sift_pg_base::guard::host_out(false, |output, eb| {
                sift_quar_host_meta_info_try(
                    index,
                    &mut ent.sqlerrcode,
                    ent.reason.as_mut_ptr().cast(),
                    ent.reason.len(),
                    output,
                    eb,
                )
            })?;
            if !persisted && !shared_flag(&key, false) {
                ask_persist_inner(index);
            }
        }
        sift_rs_quar_unpublished_set(true);
        sift_quar_host_hook_xact();
        if do_warn {
            if skip_refuses_unique_write(qkind, is_unique) {
                host_result!(sift_quar_host_warn_skip_try(index, kind, true))?;
            } else if sift_rs_quar_warn_due(oid, now_us) {
                host_result!(sift_quar_host_warn_skip_try(index, kind, false))?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_quar_orch_mark(index: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        let is_sift = sift_quar_is_sift_index(index.cast());
        let known = overlay_has_inner(index);
        let spilled = sift_quar_is_spilled(index);
        if !is_sift || (!known && !spilled) {
            return Ok(());
        }
        let (key, _, _, _, _) = rel_info(index);
        if shared_flag(&key, true) {
            return Ok(());
        }
        host_result!(sift_quar_host_flag_index_try(index, 2, &key))
    }
}
pub unsafe fn sift_rs_quar_orch_for_crash(
    index: *mut HostRel,
    reason: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !sift_quar_is_sift_index(index.cast()) {
            return Ok(());
        }
        let (key, oid, _, _, _) = rel_info(index);
        let (_, _, _, now_us) = env_info();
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
            let bytes = core::ffi::CStr::from_ptr(reason).to_bytes();
            let n = bytes.len().min(C_QUAR_REASON_LEN - 1);
            rec.reason[..n].copy_from_slice(&bytes[..n]);
            rec.reason[n] = 0;
        }
        let local = ptr::addr_of_mut!(sift_quar_local).cast::<CQuarEntry>();
        sift_rs_quar_record_local(local, &mut rec, false);
        sift_rs_quar_unpublished_set(true);
        sift_quar_publish(sift_quar_table().cast());
        sift_rs_quar_orch_mark(index)
    }
}
pub unsafe fn sift_rs_quar_orch_should_skip_run(
    index: *mut HostRel,
    kind: u32,
    should_skip_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let is_sift = sift_quar_is_sift_index(index.cast());
        let (_, _, _, is_ready, _) = rel_info(index);
        let mut skip = false;
        if is_sift && is_ready {
            let known = overlay_has_inner(index);
            let live_flag = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_quar_host_meta_flagged_try(index, true, output, eb)
            })?;
            skip = sift_rs_quar_guard_decision(known, live_flag, kind) == 1;
        }
        if let Some(o) = should_skip_out.as_mut() {
            *o = skip;
        }
        Ok(())
    }
}
