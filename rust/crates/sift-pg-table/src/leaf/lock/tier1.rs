use super::*;
use core::ffi::c_void;
use sift_pg_base::pg::RelFields;
/* ---- Fast-intent host hooks ---- */
fn fi_gucs() -> CSiftF2PgIo {
    crate::leaf::lock_rowlock_gucs()
}
pub fn fi_get_top_xid() -> Result<u32, sift_host::SiftError> {
    crate::leaf::lock_top_xid().map(|u| u as u32)
}
pub fn fi_xid_is_current(xid: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(xid) } & 1) != 0
}
pub fn fi_xid_in_progress(xid: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(xid) } & 2) != 0
}
pub fn fi_intent_conflicts(want: CEscModes, held_mode: u32) -> bool {
    let (hr, hk) = match held_mode {
        0 => (1, 0),
        1 => (2, 0),
        2 => (3, 0),
        _ => (3, 3),
    };
    lock_modes_conflict(want.row, hr) || lock_modes_conflict(want.key, hk)
}
pub fn fi_coarse_conflicts(want: CEscModes, held_mode: u32) -> bool {
    let (hr, hk) = match held_mode {
        0 => (1, 5),
        1 => (5, 0),
        2 => (7, 0),
        _ => (8, 0),
    };
    lock_modes_conflict(want.row, hr) || lock_modes_conflict(want.key, hk)
}
/* ---- Lock-row helpers ---- */
pub fn lrow_ctid_moved_parts(ctid: CItemPointer) -> bool {
    ctid.blkid_hi == 0xFFFF && ctid.blkid_lo == 0xFFFF && ctid.posid == 0xFFFD
}
pub fn lrow_isolation_xact_snap() -> bool {
    crate::leaf::lock_in_recovery()
}
pub fn lrow_cur_xid_try(out: &mut u32) -> Result<(), sift_host::SiftError> {
    *out = crate::leaf::lock_cur_xid()?;
    Ok(())
}
pub fn lrow_latest_snap_try(out: &mut *mut c_void) -> Result<(), sift_host::SiftError> {
    *out = crate::leaf::lock_latest_snap()?.cast();
    Ok(())
}
pub unsafe fn lrow_stage_flush_try(rel: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_flush(rel.as_ptr()) }
}
pub unsafe fn lrow_state_and_res_try(
    rel: &sift_abi::HostRel,
    tid: u64,
    initial: *const c_void,
    cid: u32,
    tmfd: &mut CTmFailureData,
    part_id: &mut u64,
    res: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rs = row_state_at_inner(rel, tid, initial)?;
        *part_id = rs.part_id;
        *res = sift_row_state_result(&rs, cid, tmfd, tid);
        sift_f2_pg_point(c"sift-lock-row-read".as_ptr());
        Ok(())
    }
}
pub unsafe fn lrow_part_count_try(rel: &sift_abi::HostRel, out: &mut u32) -> Result<(), sift_host::SiftError> {
    let n = unsafe { row_part_count_inner(rel)? };
    *out = n;
    Ok(())
}
pub unsafe fn lrow_2pc_probe_try(
    rel: &sift_abi::HostRel,
    dbid: u32,
    relid: u32,
    tid: u64,
    mode: c_int,
    tmfd: &mut CTmFailureData,
    res: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = if sift_esc_prepared_locks_possible(rel.as_ptr())? {
            lock_2pc_probe(dbid, relid, tid, mode, tmfd)?
        } else {
            TM_OK
        };
        *res = r;
        Ok(())
    }
}
pub unsafe fn lrow_locked_result_try(
    rel: &sift_abi::HostRel,
    tid: u64,
    cid: u32,
    raised: bool,
    delta_snap: *mut c_void,
    tmfd: &mut CTmFailureData,
    locked: *mut c_void,
) -> Result<c_int, sift_host::SiftError> {
    unsafe { row_locked_result_inner(rel, tid, cid, raised, delta_snap, tmfd, locked) }
}
pub unsafe fn lrow_drop_overflow_try(
    rel: &sift_abi::HostRel,
    tid: u64,
    keep_mode: c_int,
) -> Result<(), sift_host::SiftError> {
    let loc = t1_rel_loc(rel);
    let k = RowLockKey { locator: loc, pad: 0, tid: tid & SIFT_PD_TID_MASK };
    let Some(rows) = rowlock_table_attach(true)? else {
        return Ok(());
    };
    let mut members: CSiftMxMembers = sift_pg_base::zero::FromZeros::new_zeroed();
    let grow = rows.grow_lock(stripe_of(&k)).lock();
    let run = (|| -> Result<(), SiftError> {
        let mx = SharedEntry::of_row(rel, tid)?.map_or(0, |entry| entry.overflow_mxid);
        if mx != 0 {
            unsafe { mx_read_try(&mut members, mx) }?;
        }
        let mut cur = 0u32;
        lrow_cur_xid_try(&mut cur)?;
        let lowered = sift_pg_base::guard::host_out(0u32, |out, eb| unsafe {
            sift_mx_lowered_try(&members, cur, keep_mode, out, eb)
        })?;
        if lowered != mx {
            if let Some(mut entry) = ExclusiveEntry::of_row(rel, tid)?
                && entry.overflow_mxid == mx
            {
                entry.overflow_mxid = lowered;
            }
        }
        Ok(())
    })();
    unsafe { mx_free(&mut members) };
    drop(grow);
    run
}
pub unsafe fn lrow_xact_wait_try(
    xmax: u32,
    rel: &sift_abi::HostRel,
    wf: CItemPointer,
) -> Result<(), sift_host::SiftError> {
    crate::leaf::lock_xact_wait_tuple(rel, xmax, citem_to_tid(wf))
}
pub unsafe fn lrow_fetch_and_ack_try(
    rel: &sift_abi::HostRel,
    cur: CItemPointer,
    snap: &sift_abi::HostSnap,
    slot: &sift_abi::HostSlot,
    cid: u32,
    at_latest: bool,
    flags: u8,
) -> Result<(), sift_host::SiftError> {
    let pk = citem_to_tid(cur);
    let snap_any = snapshot_any()?;
    let found = unsafe { sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, snap_any, slot) }?;
    if !found {
        return Err(SiftError::invariant("a locked row of table is gone"));
    }
    crate::leaf::ser_op(rel, crate::leaf::Serializable::Page(snap, pk))?;
    if at_latest
        && (flags & TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS) == 0
        && unsafe { row_delta_ack_inner(rel, pk, cid)? }
        && sift_epq_ack_scope_id() == 0
    {
        let loc = t1_rel_loc(rel);
        unsafe { sift_f2_slot_note_epq_ack(slot, loc, pk, cid) };
    }
    let info = slot_inspect(slot);
    slot_set_tid(slot, pk, info.table_oid);
    Ok(())
}
pub fn t1_rel_loc(rel: &sift_abi::HostRel) -> RelFileLocator {
    let loc = crate::leaf::file_locator(rel);
    RelFileLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
}
pub fn t1_cur_fxid() -> u64 {
    crate::leaf::lock_cur_fxid().unwrap_or(0)
}
pub fn t1_top_fxid_at(xid: u32) -> u64 {
    xid_fxid_at(crate::leaf::lock_top_xid().unwrap_or(0), xid)
}
pub fn t1_xact_xmin() -> u32 {
    crate::leaf::lock_xact_xmin()
}
pub(crate) fn vm_oldest_xmin_fxid(rel: Option<&sift_abi::HostRel>) -> u64 {
    let old = crate::leaf::vm_oldest_xid(rel).unwrap_or(0);
    unsafe { xid_fxid_at(sift_r3_host_read_next_fxid(), old as u32) }
}
pub fn t1_oldest_needed() -> u64 {
    vm_oldest_xmin_fxid(None)
}
pub unsafe fn t1_spin_backoff(spins: *mut u32) -> Result<(), sift_host::SiftError> {
    sift_pg_base::pg::check_interrupts()?;
    unsafe {
        let n = *spins;
        sift_shm_host_backoff_no_cfi(spins);
        if n >= 10 {
            std::thread::sleep(core::time::Duration::from_micros(10));
        }
    }
    Ok(())
}
pub const fn t1_spec_range_key(lo: u64) -> u64 {
    lo | 0xFFFF
}
pub fn t1_point_prepare_rows() {
    unsafe { sift_f2_pg_point(c"sift-rowlock-prepare-rows".as_ptr()) };
}
/* ---- Escalation helpers ---- */
pub fn log_warning(text: String) {
    if let Ok(msg) = std::ffi::CString::new(text) {
        unsafe { sift_tbl_f2_pg_log(19, msg.as_ptr()) };
    }
}
pub fn esc_reset_txn_cx() {
    let cx = ESC_TXN_CX.replace(ptr::null_mut());
    if !cx.is_null() {
        unsafe { sift_shm_host_mcxt_delete(cx.cast()) };
    }
}
pub unsafe fn esc_rel_ids(rel: &sift_abi::HostRel, loc: *mut RelFileLocator, db: &mut u32, rid: &mut u32) {
    let cloc = crate::leaf::file_locator(rel);
    let lr = rel.lock_id();
    unsafe {
        *loc = RelFileLocator { spc_oid: cloc.spc_oid, db_oid: cloc.db_oid, rel_number: cloc.rel_number };
        *db = lr.dbId;
        *rid = lr.relId;
    }
}
pub fn esc_max_prepared() -> c_int {
    fi_gucs().u2 as c_int
}
pub fn esc_max_locks_per_xact() -> c_int {
    (fi_gucs().u2 >> 32) as c_int
}
pub fn esc_backend_cache_kb() -> c_int {
    fi_gucs().i0 as c_int
}
pub fn esc_temp_file_limit() -> c_int {
    (fi_gucs().i0 >> 32) as c_int
}
pub fn esc_page_lock_try(
    db: u32,
    r: u32,
    blk: u32,
    mode: c_int,
    dw: bool,
    acq: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *acq = crate::leaf::lock_page_acquire(db, r, blk, mode, dw)?;
    Ok(())
}
pub fn esc_page_unlock(db: u32, r: u32, blk: u32, mode: c_int) {
    crate::leaf::lock_page_release(db, r, blk, mode);
}
pub fn esc_xact_wait_try(xid: u32) -> Result<(), sift_host::SiftError> {
    crate::leaf::lock_xact_wait(xid)
}
