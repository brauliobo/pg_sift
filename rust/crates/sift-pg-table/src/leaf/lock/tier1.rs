use super::*;
use sift_pg_base::pg::RelFields;
/* ---- Fast-intent host hooks ---- */
fn fi_gucs() -> crate::leaf::RowlockGucs {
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
pub fn lrow_ctid_moved_parts(ctid: CItemPointerData) -> bool {
    ctid.bi_hi == 0xFFFF && ctid.bi_lo == 0xFFFF && ctid.ip_posid == 0xFFFD
}
pub fn lrow_isolation_xact_snap() -> Result<bool, SiftError> {
    crate::leaf::lock_in_recovery()
}
pub fn lrow_cur_xid_try(out: &mut u32) -> Result<(), sift_host::SiftError> {
    *out = crate::leaf::lock_cur_xid()?;
    Ok(())
}
pub unsafe fn lrow_stage_flush_try(rel: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_flush(rel) }
}
pub unsafe fn lrow_state_and_res_try(
    rel: &sift_abi::HostRel,
    tid: u64,
    initial: Option<&crate::types::CSiftF2Loc>,
    cid: u32,
    tmfd: &mut TM_FailureData,
) -> Result<(u64, c_int), sift_host::SiftError> {
    let rs = unsafe { row_state_at_inner(rel, tid, initial) }?;
    let result = sift_row_state_result(&rs, cid, tmfd, tid);
    sift_f2_pg_point(c"sift-lock-row-read")?;
    Ok((rs.part_id, result))
}
pub unsafe fn lrow_part_count_try(rel: &sift_abi::HostRel, out: &mut u32) -> Result<(), sift_host::SiftError> {
    let n = unsafe { row_part_count_inner(rel)? };
    *out = n;
    Ok(())
}
pub fn lrow_2pc_probe_try(
    rel: &sift_abi::HostRel,
    dbid: u32,
    relid: u32,
    tid: u64,
    mode: c_int,
    tmfd: &mut TM_FailureData,
) -> Result<c_int, sift_host::SiftError> {
    if sift_esc_prepared_locks_possible(rel)? { lock_2pc_probe(dbid, relid, tid, mode, tmfd) } else { Ok(TM_OK) }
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
            sift_mx_lowered_try(&members, cur, keep_mode, &mut *out, &mut *eb)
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
pub fn lrow_xact_wait_try(
    xmax: u32,
    rel: &sift_abi::HostRel,
    wf: CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    crate::leaf::lock_xact_wait_tuple(rel, xmax, wf.to_u64())
}
pub unsafe fn lrow_fetch_and_ack_try(
    rel: &sift_abi::HostRel,
    cur: CItemPointerData,
    snap: &sift_abi::HostSnap,
    slot: &sift_abi::HostSlot,
    cid: u32,
    at_latest: bool,
    flags: u8,
) -> Result<(), sift_host::SiftError> {
    let pk = cur.to_u64();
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
fn top_fxid_from_result(top: Result<u64, SiftError>, xid: u32) -> Result<u64, SiftError> {
    Ok(xid_fxid_at(top?, xid))
}
pub fn t1_cur_fxid() -> Result<u64, SiftError> {
    crate::leaf::lock_cur_fxid()
}
pub fn t1_top_fxid_at(xid: u32) -> Result<u64, SiftError> {
    top_fxid_from_result(crate::leaf::lock_top_xid(), xid)
}
pub fn t1_xact_xmin() -> Result<u32, SiftError> {
    crate::leaf::lock_xact_xmin()
}
pub(crate) fn vm_oldest_xmin_fxid(rel: Option<&sift_abi::HostRel>) -> Result<u64, SiftError> {
    let old = crate::leaf::vm_oldest_xid(rel)?;
    // SAFETY: reads the next full transaction ID from PostgreSQL shared memory.
    Ok(unsafe { xid_fxid_at(sift_r3_host_read_next_fxid(), old as u32) })
}
pub fn t1_oldest_needed() -> Result<u64, SiftError> {
    vm_oldest_xmin_fxid(None)
}
#[test]
fn rowlock_fxid_lookup_errors_are_propagated() {
    assert!(top_fxid_from_result(Err(SiftError::canceled()), 42).is_err());
}
pub fn t1_spin_backoff(spins: &mut u32) -> Result<(), sift_host::SiftError> {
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
pub fn t1_point_prepare_rows() -> Result<(), SiftError> {
    sift_f2_pg_point(c"sift-rowlock-prepare-rows")
}
/* ---- Escalation helpers ---- */
pub fn log_warning(text: String) {
    if let Ok(msg) = std::ffi::CString::new(text) {
        unsafe { sift_tbl_f2_pg_log(19, msg.as_ptr()) };
    }
}
pub fn esc_reset_txn_cx() {
    if let Some(cx) = ESC_TXN_CX.take() {
        unsafe { sift_shm_host_mcxt_delete(cx.as_ptr().cast()) };
    }
}
pub fn esc_rel_ids(rel: &sift_abi::HostRel) -> (RelFileLocator, u32, u32) {
    let cloc = crate::leaf::file_locator(rel);
    let lr = rel.lock_id();
    (RelFileLocator { spc_oid: cloc.spc_oid, db_oid: cloc.db_oid, rel_number: cloc.rel_number }, lr.dbId, lr.relId)
}
pub fn esc_max_prepared() -> c_int {
    fi_gucs().prepared as c_int
}
pub fn esc_max_locks_per_xact() -> c_int {
    (fi_gucs().prepared >> 32) as c_int
}
pub fn esc_backend_cache_kb() -> c_int {
    fi_gucs().cache as c_int
}
pub fn esc_temp_file_limit() -> c_int {
    (fi_gucs().cache >> 32) as c_int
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
