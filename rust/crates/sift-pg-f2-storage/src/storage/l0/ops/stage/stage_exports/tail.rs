use super::*;
fn staged_delete(key: &RowKey, tid: u64, by: CStageBy) -> StagedDelete {
    StagedDelete::new(*key, tid, (by.xid, by.cid, by.sub))
}
pub unsafe fn sift_r3_stage_delete(st: &mut CTxnStage, key: &RowKey, tid: u64, by: CStageBy) -> Result<(), SiftError> {
    unsafe { add_delete_impl(st, staged_delete(key, tid, by)) }
}
pub unsafe fn sift_r3_stage_delete_update(
    st: &mut CTxnStage,
    key: &RowKey,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
) -> Result<(), SiftError> {
    unsafe { add_delete_impl(st, staged_delete(key, old_tid, by).replaced_by(new_tid)) }
}
pub unsafe fn sift_r3_stage_delete_spec_abort(st: &mut CTxnStage, key: &RowKey, tid: u64) -> Result<(), SiftError> {
    let by = CStageBy { xid: FROZEN_XID, cid: u32::MAX, sub: 0, ..CStageBy::default() };
    unsafe { sift_r3_stage_delete(st, key, tid, by) }
}
pub fn sift_r3_stage_cancel_tid(st: &mut CTxnStage, tid: u64) -> Result<bool, SiftError> {
    Ok(st.rows.drop_at(tid)?)
}
pub unsafe fn sift_r3_stage_find_insert(rel: &HostRel, tid: u64) -> Result<Option<(u32, u32)>, SiftError> {
    let Some(st) = (unsafe { stage_of(rel).as_mut() }) else { return Ok(None) };
    Ok(st.rows.version_at(tid)?)
}
pub unsafe fn sift_r3_stage_holds_in(rel: &HostRel, lo: u64, hi: u64) -> Result<bool, SiftError> {
    let Some(st) = (unsafe { stage_of(rel).as_mut() }) else { return Ok(false) };
    Ok(!st.updates.is_empty()
        || (st.host_pending > 0 && unsafe { sift_r3_stg_host_holds_in(st, lo, hi) })
        || st.rows.holds_in(lo, hi)?)
}
/// Marks the addresses that a row held back has; one with offset 0xFFFF stands for its whole page.
pub unsafe fn sift_r3_stage_rows_among(rel: &HostRel, tids: &[u64], held: &mut [bool]) -> Result<(), SiftError> {
    let Some(st) = (unsafe { stage_of(rel).as_mut() }) else { return Ok(()) };
    for (&tid, flag) in tids.iter().zip(&mut held[..tids.len()]) {
        let first = if tid & 0xFFFF == 0xFFFF { tid & !0xFFFF } else { tid };
        *flag |= st.rows.holds_in(first, tid)?;
    }
    Ok(())
}
pub unsafe fn sift_r3_stage_stream_dead(
    rel: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_del_stream(stage_of(rel).as_mut().map(|st| &mut st.dels), snap, emit) }
}
pub unsafe fn sift_r3_stage_dead<'a>(
    rel: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    cx: sift_pg_base::pg::McxtRef<'a>,
) -> Result<sift_pg_base::pg::PgVec<'a, u64>, SiftError> {
    let mut dead = sift_pg_base::pg::PgVec::new_in(cx);
    unsafe {
        sift_r3_stage_stream_dead(rel, snap, |ids| dead.extend_from_slice(ids))?;
    }
    Ok(dead)
}
pub unsafe fn sift_r3_stage_flush(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if !st.is_null() {
            sift_r3_stage_drain_updates(Some(rel), &mut *st)?;
            flush_stage_rows_impl(rel, &mut *st, false)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_flush_host_pending(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if !st.is_null() && (*st).host_pending > 0 { sift_r3_stage_flush(rel) } else { Ok(()) }
    }
}
pub unsafe fn sift_r3_stage_flush_with_deletes(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if st.is_null() { Ok(()) } else { flush_rows_and_deletes_impl(rel, &mut *st, false, true) }
    }
}
pub unsafe fn sift_r3_stage_flush_all() -> Result<(), SiftError> {
    unsafe {
        for mut stage in stages() {
            let st = stage.as_mut();
            let Some(rel) = open_stage_rel(st)? else {
                continue;
            };
            let done = flush_rows_and_deletes_impl(&rel, st, false, true);
            rel.keep_lock();
            done?;
        }
        Ok(())
    }
}
