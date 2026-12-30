use crate::hooks::{
    core_clear_saved_err, core_ereport, core_ereport_err, guc_enum, host_alloc_in,
    sift_cache_lru_enter, sift_cache_lru_find, sift_cache_lru_touch, sift_errctx_scope,
    sift_may_inspect_rel, sift_rs_quar_consume_damage, sift_rs_quar_drain_asks,
    sift_rs_quar_enqueue_ask, sift_rs_quar_find, sift_rs_quar_guard_decision,
    sift_rs_quar_is_damaged, sift_rs_quar_note_damage, sift_rs_quar_persisting_get,
    sift_rs_quar_persisting_set, sift_rs_quar_record_local, sift_rs_quar_unpublished_set,
    sift_worker_subject, sift_xact_touch,
};
use crate::plan::maint::entry::sift_index_quarantined;
use crate::plan::quarantine::orch::{
    sift_index_known_out, sift_quar_is_spilled, sift_quar_publish, sift_rs_quar_ask_due_locked,
    sift_rs_quar_mark_unflaggable_locked, sift_rs_quar_orch_mark_persisted, sift_rs_quar_orch_skip,
};
use crate::plan::quarantine::pg_entry::{
    CFlagForget, CFlagMemo, GetCurrentTimestamp, IsTransactionState, IsUnderPostmaster,
    LocalExecuteInvalidationMessage, MyDatabaseId, ON_CORRUPTION_OPTS, QUAR_XACT_HOOKED,
    RecoveryInProgress, RelationClose, RelationIdGetRelation, SIFT_META_QUARANTINED, flags_lru_ptr,
    is_parallel_worker, pg_try, quar_host_lock, quar_host_unlock, rel_fields, sift_on_corruption,
    sift_quar_is_sift_index, sift_quar_local, sift_quar_table, unpack_sql_state,
};
use crate::plan::quarantine::sql::sift_rs_quar_collect_and_reap;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_agg_abi::sys::crt_entry::{
    ERRCODE_FEATURE_NOT_SUPP, ERRCODE_SERIALIZATION_FAIL, EntryResultSet, entry_pg_meta_format,
    entry_pg_quarantine_info, entry_pg_quarantine_mark, entry_pg_quarantine_worker,
};
use sift_pg_agg_abi::sys_common::ERRCODE_OBJECT_NOT_IN_PREREQ;
use sift_pg_base::abi::consts::{PG_ERROR, PG_LOG, PG_WARNING};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_core::sys::runtime::quarantine::{C_QUAR_REASON_LEN, CQuarEntry, CQuarKey};
use sift_quarantine::QUAR_ENTRIES;
use std::ffi::CString;
pub unsafe fn quar_host_meta_flagged_try(
    index: *mut HostRel,
    live_now: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if !live_now {
            let rf = rel_fields(index);
            let relid = rf.oid;
            let lru = flags_lru_ptr();
            let existing = sift_cache_lru_find(lru, (&raw const relid).cast());
            if let Some(memo) = sift_pg_base::opt_ref(existing.cast::<CFlagMemo>()) {
                sift_cache_lru_touch(lru, existing);
                return Ok(memo.flagged);
            }
            let (_, flags, _, _) = entry_pg_meta_format(index, false)?;
            let flagged = (flags & SIFT_META_QUARANTINED) != 0;
            let entry = sift_cache_lru_enter(lru, (&raw const relid).cast());
            if let Some(memo) = sift_pg_base::opt_mut(entry.cast::<CFlagMemo>()) {
                memo.flagged = flagged;
            }
            let rd_indexcxt = rf.index_cxt;
            let f = host_alloc_in(
                rd_indexcxt.cast(),
                core::mem::size_of::<CFlagForget>(),
                core::mem::align_of::<CFlagForget>(),
                false,
            )
            .cast::<CFlagForget>();
            if let Some(forget) = sift_pg_base::opt_mut(f) {
                forget.cb.arg = f.cast();
                forget.cb.next = ptr::null_mut();
                forget.index = relid;
                entry_pg_quarantine_worker(3, 0, rd_indexcxt.cast(), f.cast(), 0)?;
            }
            return Ok(flagged);
        }
        let (_, _, _, live_flags) = entry_pg_meta_format(index, true)?;
        Ok((live_flags & SIFT_META_QUARANTINED) != 0)
    }
}
pub unsafe fn quar_host_meta_info_try(
    index: *mut HostRel,
    code_out: &mut c_int,
    reason_out: *mut c_char,
    cap: usize,
) -> Result<bool, SiftError> {
    unsafe {
        let (found, code) = entry_pg_quarantine_info(index, reason_out, cap as u64)?;
        *code_out = code;
        Ok(found)
    }
}
unsafe fn flag_index_core(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let mut code = 0i32;
        let mut reason = [0u8; C_QUAR_REASON_LEN];
        let q = sift_quar_table();
        if !q.is_null() {
            let rf = rel_fields(index);
            let key = CQuarKey {
                db: rf.db,
                spc: rf.spc,
                rel: rf.rel,
            };
            let mut v = crate::plan::quarantine::orch::shm_view_zero();
            quar_host_lock(q.cast(), false, &mut v);
            let idx = sift_rs_quar_find(&v, &key);
            let entries = sift_pg_base::guard::opt_slice(v.entry, v.max_entries.max(0) as usize);
            if let Some(ent) = usize::try_from(idx).ok().and_then(|i| entries.get(i)) {
                code = ent.sqlerrcode;
                let n = ent.reason.len().min(reason.len() - 1);
                for i in 0..n {
                    reason[i] = ent.reason[i];
                    if reason[i] == 0 {
                        break;
                    }
                }
            }
            quar_host_unlock(q.cast());
        }
        entry_pg_quarantine_mark(index, code, reason.as_mut_ptr().cast())?;
        sift_rs_quar_orch_mark_persisted(index)
    }
}
pub unsafe fn quar_host_flag_index_try(
    index: *mut HostRel,
    damage_mode: c_int,
    key: *const CQuarKey,
) -> Result<(), SiftError> {
    unsafe {
        let res = flag_index_core(index);
        if res.is_err() {
            let (sqlcode, _) = core_clear_saved_err(false);
            let is_dmg = (damage_mode == 1 && sift_rs_quar_is_damaged(sqlcode))
                || (damage_mode == 2 && sift_rs_quar_consume_damage(sqlcode));
            if is_dmg {
                sift_rs_quar_mark_unflaggable_locked(key);
            }
        }
        res
    }
}
unsafe extern "C" fn dispatch_ask_cb(
    index_oid: u32,
    file: *const CQuarKey,
    subject: *const c_char,
) {
    unsafe {
        if sift_rs_quar_ask_due_locked(file) {
            let _ = pg_try(|| {
                entry_pg_quarantine_worker(
                    1,
                    index_oid,
                    subject.cast::<sift_abi::PgNode>().cast_mut(),
                    ptr::null_mut(),
                    0,
                )
            });
        }
    }
}
pub unsafe fn quarantine_xact_rs() {
    unsafe {
        sift_quar_publish(sift_quar_table().cast());
        sift_rs_quar_drain_asks(Some(dispatch_ask_cb));
    }
}
pub unsafe fn quar_host_hook_xact() {
    sift_xact_touch();
    if !QUAR_XACT_HOOKED.get() {
        let _ = pg_try(|| unsafe {
            entry_pg_quarantine_worker(0, 0, ptr::null_mut(), ptr::null_mut(), 0)
        });
        QUAR_XACT_HOOKED.set(true);
    }
}
unsafe fn index_ident_str(index: *mut HostRel) -> String {
    unsafe {
        let p1 = entry_pg_quarantine_worker(2, 0, index.cast(), ptr::null_mut(), 0)
            .map_or(ptr::null_mut(), |r| r.p1);
        if p1.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p1.cast()).to_string_lossy().into_owned()
        }
    }
}
unsafe fn quar_ereport_idx(level: i32, msg_s: String, hint_s: String) -> Result<(), SiftError> {
    let msg = CString::new(msg_s).unwrap_or_default();
    let hint = CString::new(hint_s).unwrap_or_default();
    unsafe {
        host_result!(core_ereport_err(
            level,
            ERRCODE_OBJECT_NOT_IN_PREREQ,
            &msg,
            Some(&hint),
            None,
        ))
    }
}
pub unsafe fn quar_host_warn_skip_try(
    index: *mut HostRel,
    kind: u32,
    is_error: bool,
) -> Result<(), SiftError> {
    unsafe {
        let rf = rel_fields(index);
        let nm = sift_pg_base::cstr::cstr_lossy(rf.name.cast());
        let ident = index_ident_str(index);
        if is_error {
            quar_ereport_idx(
                PG_ERROR,
                format!(
                    "sift unique index \"{nm}\" is quarantined; writes cannot be accepted without enforcing uniqueness"
                ),
                format!("REINDEX INDEX {ident} puts it back in service."),
            )
        } else {
            let act = if kind == 0 {
                "the write was not indexed"
            } else {
                "VACUUM skipped it"
            };
            quar_ereport_idx(
                PG_WARNING,
                format!("sift index \"{nm}\" is quarantined; {act}"),
                format!(
                    "Queries and maintenance run without it. REINDEX INDEX {ident} puts it back in service."
                ),
            )
        }
    }
}
pub unsafe fn quar_host_pstrdup_try(src: *const c_char) -> Result<*mut c_char, SiftError> {
    unsafe {
        let bytes = sift_pg_base::cstr::cstr_bytes_with_nul(src);
        let p = host_alloc_in(ptr::null_mut(), bytes.len(), 1, false);
        if p.is_null() {
            return Err(SiftError::oom("out of memory", ""));
        }
        sift_pg_base::guard::write_slice(p.cast::<u8>(), bytes.as_ref());
        Ok(p.cast())
    }
}
pub unsafe fn sift_quarantine_define_gucs() {
    unsafe {
        guc_enum(
            c"sift.on_corruption",
            c"What a sift index does when it finds its own damage: quarantine (leave service, queries run on the heap) or error.",
            Some(c"quarantine records the damage, raises the error once, and takes the index out of service: statements plan without it and give the answers of the plain plans, writes and VACUUM skip it with a warning, until REINDEX rebuilds it. error only raises the damage and records nothing (the behaviour before 5.0): an index that is out of service stays out of service until REINDEX, whatever this says."),
            &raw mut sift_on_corruption,
            1,
            ON_CORRUPTION_OPTS.as_ptr(),
            5,
        );
    }
}
pub unsafe fn quarantine_rows_srf(fcinfo: *mut HostCallInfo) {
    unsafe {
        pg_global::result(|| {
            let mut r = EntryResultSet {
                i32s_0: 0,
                p0: fcinfo.cast(),
                ..Default::default()
            };
            host_result!(r.call())?;
            let mut copy = vec![CQuarEntry::default(); QUAR_ENTRIES];
            let mut live: c_int = 0;
            sift_rs_quar_collect_and_reap(MyDatabaseId, copy.as_mut_ptr(), &mut live)?;
            let mk_text = |s: *const c_char| -> Result<u64, SiftError> {
                let mut tr = EntryResultSet {
                    i32s_0: 2,
                    p0: s.cast::<core::ffi::c_void>().cast_mut(),
                    ..Default::default()
                };
                host_result!(tr.call())?;
                Ok(tr.u64s_0)
            };
            for e in &copy[..live.max(0) as usize] {
                if !sift_may_inspect_rel(e.indexoid) {
                    continue;
                }
                let mut vals: [u64; 11] = [
                    u64::from(e.indexoid),
                    u64::from(e.file.rel),
                    e.detected_at as u64,
                    u64::from(e.confirmed),
                    u64::from(e.persisted),
                    mk_text(unpack_sql_state(e.sqlerrcode))?,
                    mk_text(e.reason.as_ptr().cast())?,
                    u64::from(e.detections),
                    e.skipped_writes,
                    e.skipped_vacuums,
                    e.refused_scans,
                ];
                let mut nulls = [false; 11];
                let mut pr = EntryResultSet {
                    i32s_0: 1,
                    p0: fcinfo.cast(),
                    p1: vals.as_mut_ptr().cast(),
                    p2: nulls.as_mut_ptr().cast(),
                    ..Default::default()
                };
                host_result!(pr.call())?;
            }
            Ok(())
        });
    }
}
pub unsafe fn meta_quarantined_rs(indexoid: u32) -> bool {
    unsafe {
        let rel =
            pg_try(|| entry_pg_quarantine_worker(5, indexoid, ptr::null_mut(), ptr::null_mut(), 0))
                .p1;
        if rel.is_null() {
            return false;
        }
        let mut flagged = false;
        if sift_quar_is_sift_index(rel.cast()) {
            let (_, flags, _, _) = pg_try(|| entry_pg_meta_format(rel.cast(), false));
            flagged = (flags & SIFT_META_QUARANTINED) != 0;
        }
        let _ = pg_try(|| entry_pg_quarantine_worker(6, 0, rel, ptr::null_mut(), 0));
        flagged
    }
}
#[cfg(feature = "testing")]
pub unsafe fn test_quarantine_active_rs(fcinfo: *mut HostCallInfo) -> u64 {
    let q = unsafe { sift_quar_table() };
    let mut here = 0i32;
    let mut matches = true;
    if !q.is_null() {
        let mut v = crate::plan::quarantine::orch::shm_view_zero();
        unsafe {
            quar_host_lock(q.cast(), false, &mut v);
            crate::plan::quarantine::sql::sift_rs_quar_active_audit(
                &v,
                MyDatabaseId,
                &mut here,
                &mut matches,
            );
            quar_host_unlock(q.cast());
        }
    }
    let mut vals = [here as u32 as u64, u64::from(matches)];
    let mut nulls = [false; 2];
    unsafe {
        crate::plan::quarantine::pg_entry::sift_result_row(
            fcinfo,
            vals.as_mut_ptr(),
            nulls.as_mut_ptr(),
        )
    }
}
pub unsafe fn quarantine_main_rs(main_arg: u64) {
    unsafe {
        let mut errctx = [0u64; 8];
        let indexoid = pg_try(|| {
            entry_pg_quarantine_worker(7, 0, errctx.as_mut_ptr().cast(), ptr::null_mut(), main_arg)
        })
        .u32_val;
        sift_rs_quar_persisting_set(true);
        let index =
            pg_try(|| entry_pg_quarantine_worker(8, indexoid, ptr::null_mut(), ptr::null_mut(), 0))
                .p0;
        let mut unflaggable = false;
        if !index.is_null() {
            if sift_quar_is_sift_index(index.cast())
                && (sift_index_known_out(index.cast()) || sift_quar_is_spilled(index.cast()))
            {
                let rf = rel_fields(index.cast());
                let file = CQuarKey {
                    db: rf.db,
                    spc: rf.spc,
                    rel: rf.rel,
                };
                let name_bytes = sift_pg_base::cstr::cstr_bytes(rf.name.cast());
                let mut name_buf = [0u8; 64];
                let name_len = name_bytes.len().min(name_buf.len());
                name_buf[..name_len].copy_from_slice(&name_bytes[..name_len]);
                if let Err(e) = flag_index_core(index.cast()) {
                    let (sqlcode, _) = core_clear_saved_err(false);
                    if !sift_rs_quar_consume_damage(sqlcode) {
                        pg_result(index.cast(), || Err(e));
                        return;
                    }
                    let mut eb = sift_abi::SiftErrBuf::default();
                    e.write_to_buf(&mut eb);
                    drop(e);
                    let _ = core_clear_saved_err(true);
                    let _ = pg_try(|| {
                        entry_pg_quarantine_worker(10, 0, ptr::null_mut(), ptr::null_mut(), 0)
                    });
                    sift_rs_quar_mark_unflaggable_locked(&file);
                    let log_unflaggable = || {
                        let name = String::from_utf8_lossy(&name_buf[..name_len]);
                        let why = if eb.detail_len > 0 {
                            String::from_utf8_lossy(&eb.detail[..eb.detail_len as usize])
                        } else {
                            String::from_utf8_lossy(&eb.msg[..eb.msg_len as usize])
                        };
                        let msg = sift_pg_base::cstr::cstring_lossy(format!(
                            "sift index \"{name}\" is out of service in the registry of the server only"
                        ));
                        let det = sift_pg_base::cstr::cstring_lossy(format!(
                            "Its metapage cannot be flagged: {why}"
                        ));
                        core_ereport(
                            PG_LOG,
                            0,
                            &msg,
                            Some(c"A restart forgets it until the damage is read again. REINDEX INDEX puts the index back in service."),
                            Some(&det),
                        );
                    };
                    log_unflaggable();
                    unflaggable = true;
                }
            }
            if !unflaggable {
                let _ = pg_try(|| entry_pg_quarantine_worker(9, 0, index, ptr::null_mut(), 0));
            }
        } else {
            let _ =
                pg_try(|| entry_pg_quarantine_worker(9, 0, ptr::null_mut(), ptr::null_mut(), 0));
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_damage_report(index: *mut HostRel) -> c_int {
    unsafe {
        let mut scope = 0u32;
        let mut diagnostic = false;
        let scoped = sift_errctx_scope(&mut scope, &mut diagnostic);
        if sift_on_corruption != 1 || diagnostic {
            return 0;
        }
        let rel = if index.is_null() {
            if !scoped || !IsTransactionState() {
                return 0;
            }
            let r = RelationIdGetRelation(scope);
            if r.is_null() {
                return 0;
            }
            r
        } else {
            index.cast()
        };
        if sift_quar_is_sift_index(rel.cast()) {
            let rf = rel_fields(rel.cast());
            let mut rec = CQuarEntry {
                used: true,
                indexoid: rf.oid,
                detected_at: GetCurrentTimestamp(),
                detections: 1,
                ..Default::default()
            };
            rec.file = CQuarKey {
                db: rf.db,
                spc: rf.spc,
                rel: rf.rel,
            };
            rec.sqlerrcode = pg_try(|| {
                entry_pg_quarantine_worker(
                    4,
                    0,
                    rec.reason.as_mut_ptr().cast(),
                    ptr::null_mut(),
                    rec.reason.len() as u64,
                )
            })
            .i32_val;
            if rec.sqlerrcode != ERRCODE_FEATURE_NOT_SUPP
                && rec.sqlerrcode != ERRCODE_OBJECT_NOT_IN_PREREQ
            {
                sift_rs_quar_note_damage(rec.sqlerrcode);
                if !sift_rs_quar_persisting_get() {
                    let was_out = sift_index_known_out(rel.cast());
                    sift_rs_quar_record_local(
                        (&raw mut sift_quar_local).cast(),
                        &mut rec,
                        RecoveryInProgress(),
                    );
                    sift_rs_quar_unpublished_set(true);
                    sift_quar_publish(sift_quar_table().cast());
                    if !was_out && sift_index_known_out(rel.cast()) {
                        let nm = sift_pg_base::cstr::cstr_lossy(rf.name.cast());
                        let ss = sift_pg_base::cstr::cstr_lossy(unpack_sql_state(rec.sqlerrcode));
                        let rsn = CStr::from_ptr(rec.reason.as_ptr().cast()).to_string_lossy();
                        let msg = CString::new(format!(
                            "sift index \"{nm}\" is out of service after damage"
                        ))
                        .unwrap_or_default();
                        let det = CString::new(format!("First cause, SQLSTATE {ss}: {rsn}"))
                            .unwrap_or_default();
                        core_ereport(PG_LOG, 0, &msg, None, Some(&det));
                    }
                    if !RecoveryInProgress()
                        && IsUnderPostmaster
                        && !is_parallel_worker()
                        && !rf.is_temp
                        && sift_rs_quar_enqueue_ask(
                            rf.oid,
                            &rec.file,
                            sift_worker_subject(rel.cast()),
                        )
                    {
                        quar_host_hook_xact();
                    }
                }
            }
        }
        if rel != index.cast() {
            RelationClose(rel.cast());
        }
        0
    }
}
pub unsafe extern "C" fn sift_damage_caught(e: *const sift_abi::PgErrorData) -> bool {
    if e.is_null() {
        return false;
    }
    let sqlerrcode = unsafe { sift_pg_sys::pg_errdata_sqlerrcode(e.cast()) };
    sift_rs_quar_consume_damage(sqlerrcode)
}
pub unsafe fn sift_quarantine_require(index: *mut HostRel, what: *const c_char) {
    unsafe {
        if sift_index_quarantined(index) {
            pg_global::call(|err| {
                let rf = rel_fields(index);
                let nm = sift_pg_base::cstr::cstr_lossy(rf.name.cast());
                let wh = sift_pg_base::cstr::cstr_lossy(what);
                let ident = index_ident_str(index);
                let msg = CString::new(format!(
                    "sift index \"{nm}\" is quarantined; {wh} has no result without it"
                ))
                .unwrap_or_default();
                let hint = CString::new(format!("REINDEX INDEX {ident} puts it back in service."))
                    .unwrap_or_default();
                core_ereport_err(
                    PG_ERROR,
                    ERRCODE_OBJECT_NOT_IN_PREREQ,
                    &msg,
                    Some(&hint),
                    None,
                    err,
                )
            });
        }
    }
}
pub unsafe extern "C" fn sift_quarantine_net(index: *mut HostRel, meta_flags: u32) {
    unsafe {
        let dec = sift_rs_quar_guard_decision(
            sift_index_known_out(index),
            (meta_flags & SIFT_META_QUARANTINED) != 0,
            2,
        );
        if dec != 2 {
            return;
        }
        pg_result(index, || sift_rs_quar_orch_skip(index, 2, false));
        let rf = rel_fields(index);
        #[repr(C)]
        struct SharedInvalRelcacheMsg {
            id: i8,
            _pad: [u8; 3],
            db_id: u32,
            rel_id: u32,
            _pad2: u32,
        }
        let mut msg = SharedInvalRelcacheMsg {
            id: -2,
            _pad: [0; 3],
            db_id: MyDatabaseId,
            rel_id: rf.oid,
            _pad2: 0,
        };
        LocalExecuteInvalidationMessage((&raw mut msg).cast());
        msg.rel_id = rf.heap_oid;
        LocalExecuteInvalidationMessage((&raw mut msg).cast());
        pg_global::call(|err| {
            let nm = sift_pg_base::cstr::cstr_lossy(rf.name.cast());
            let ident = index_ident_str(index);
            let (m, h) = (
                format!(
                    "sift index \"{nm}\" is out of service; the statement must be planned again"
                ),
                format!(
                    "Run the statement again: it is planned without the index. REINDEX INDEX {ident} puts it back in service."
                ),
            );
            let (msg_s, hint) = (
                CString::new(m).unwrap_or_default(),
                CString::new(h).unwrap_or_default(),
            );
            core_ereport_err(
                PG_ERROR,
                ERRCODE_SERIALIZATION_FAIL,
                &msg_s,
                Some(&hint),
                None,
                err,
            )
        });
    }
}
