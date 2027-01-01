use super::fold_hooks::{Fold, FoldDue, due_marks, dv_marks, fold_due_probe};
use super::maintenance_dispatch::committed;
use super::maintenance_hooks::DvWalkState;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostRel};
use sift_f1_col::fold_marks::{FoldKeys, count_foldable, fold_pays, newest_record_xid};
use sift_host::SiftError;
unsafe fn fold_marks(index: &HostRel) -> Result<u64, SiftError> {
    let Some((mut fold, horizon, most)) = (unsafe { Fold::begin(index)? }) else {
        return Ok(0);
    };
    let mut set = FoldKeys::collect(&mut *fold, horizon, most)?;
    fold.end_walk(set.newest)?;
    let mut cleared = false;
    while let Some(n) = set.next_batch(&mut *fold)? {
        fold.clear(n)?;
        cleared = true;
    }
    fold.end(cleared)
}
unsafe fn fold_due(index: &HostRel) -> Result<bool, SiftError> {
    let (log, foldable, foldable_dv, rows, paid) = match unsafe { fold_due_probe(index)? } {
        FoldDue::No => return Ok(false),
        FoldDue::Yes => return Ok(true),
        FoldDue::Maybe { log, foldable, foldable_dv, rows, paid } => (log, foldable, foldable_dv, rows, paid),
    };
    if !fold_pays(paid, foldable, foldable_dv, rows) {
        return Ok(false);
    }
    #[cfg(feature = "testing")]
    super::SIFT_COL_FOLD_COUNTS.fetch_add(1, Ordering::Relaxed);
    let (mut marks, horizon) = unsafe { due_marks(&*log.cast())? };
    let (foldable, foldable_dv) = count_foldable(&mut marks, horizon)?;
    let due = foldable + foldable_dv > 0 && fold_pays(paid, foldable, foldable_dv, rows);
    unsafe { crate::leaf::pg::fold_due(log, foldable, foldable_dv, due) };
    Ok(due)
}
unsafe fn dv_fold(index: &HostRel, log: *mut HostF1Log, horizon: u32) -> Result<u64, SiftError> {
    let Some(mut marks) = (unsafe { dv_marks(&*log.cast())? }) else {
        return Ok(0);
    };
    let newest = newest_record_xid(&mut marks, horizon, |xid| Ok(committed(xid)))?;
    if newest != 0 { unsafe { DvWalkState::fold(index, log, horizon, newest) } } else { Ok(0) }
}
pub unsafe fn sift_rs_col_fold_marks(index: *mut HostRel, out_rem: *mut u64) -> Result<(), SiftError> {
    unsafe { *out_rem = fold_marks(&*index)? };
    Ok(())
}
pub unsafe fn sift_rs_col_fold_due(index: *mut HostRel, out_due: *mut bool) -> Result<(), SiftError> {
    unsafe { *out_due = fold_due(&*index)? };
    Ok(())
}
pub unsafe fn sift_rs_col_dv_fold(
    index: &HostRel,
    log: *mut HostF1Log,
    horizon: u32,
    out_cleared: *mut u64,
) -> Result<(), SiftError> {
    unsafe { *out_cleared = dv_fold(&*index.as_ptr(), log, horizon)? };
    Ok(())
}
