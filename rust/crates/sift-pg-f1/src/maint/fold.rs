use super::fold_hooks::{
    sift_r3_dv_fold_marks, sift_r3_fold_begin, sift_r3_fold_clear, sift_r3_fold_committed, sift_r3_fold_due_marks,
    sift_r3_fold_due_probe, sift_r3_fold_due_set, sift_r3_fold_end, sift_r3_fold_item_dead, sift_r3_fold_keys,
    sift_r3_fold_next_marks, sift_r3_fold_spill, sift_r3_fold_unspill, sift_r3_fold_walked,
};
use core::ffi::c_void;
use core::ptr::null_mut;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostRel};
use sift_f1_col::fold_marks::{FoldHost, FoldKeys, LogMark, MarkSource, count_foldable, fold_pays, newest_record_xid};
use sift_host::SiftError;
struct TombstoneFold {
    st: *mut c_void,
    keys: *mut u64,
    space: u32,
}
impl TombstoneFold {
    fn load_keys(&mut self, space: u32) -> Result<(), SiftError> {
        self.keys = unsafe { sift_r3_fold_keys(self.st, space)? };
        Ok(())
    }
}
impl MarkSource for TombstoneFold {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        unsafe { sift_r3_fold_next_marks(self.st, out) }
    }
}
impl FoldHost for TombstoneFold {
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError> {
        unsafe { sift_r3_fold_item_dead(self.st, key) }
    }
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        Ok(unsafe { sift_r3_fold_committed(xid) })
    }
    fn keys(&mut self) -> &mut [u64] {
        unsafe { crate::guard::opt_slice_mut(self.keys, self.space as usize) }
    }
    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        self.load_keys(space)?;
        self.space = space;
        Ok(())
    }
    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe { sift_r3_fold_spill(self.st, n) }
    }
    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        self.unspill(0)
    }
    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe { sift_r3_fold_unspill(self.st, n) }
    }
}
fn fold_marks(index: *mut HostRel) -> Result<u64, SiftError> {
    unsafe {
        let Some((st, horizon, cap, space)) = sift_r3_fold_begin(index)? else {
            return Ok(0);
        };
        let mut fold = TombstoneFold { st, keys: null_mut(), space };
        fold.load_keys(0)?;
        let mut set = FoldKeys::collect(&mut fold, horizon, cap)?;
        sift_r3_fold_walked(st.cast(), set.newest)?;
        let mut dropped = false;
        while let Some(n) = set.next_batch(&mut fold)? {
            sift_r3_fold_clear(st.cast(), n)?;
            dropped = true;
        }
        sift_r3_fold_end(st.cast(), dropped)
    }
}
fn fold_due(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let (log, state, foldable, foldable_dv, rows, paid) = sift_r3_fold_due_probe(index)?;
        if state != 2 {
            return Ok(state == 1);
        }
        if !fold_pays(paid, foldable, foldable_dv, rows) {
            return Ok(false);
        }
        #[cfg(feature = "testing")]
        super::SIFT_COL_FOLD_COUNTS.fetch_add(1, Ordering::Relaxed);
        let (mut marks, horizon) = sift_r3_fold_due_marks(log)?;
        let (foldable, foldable_dv) = count_foldable(&mut marks, horizon)?;
        let due = foldable + foldable_dv > 0 && fold_pays(paid, foldable, foldable_dv, rows);
        sift_r3_fold_due_set(log, foldable, foldable_dv, due);
        Ok(due)
    }
}
fn dv_fold(index: *mut HostRel, log: *mut HostF1Log, horizon: u32) -> Result<u64, SiftError> {
    let Some(mut marks) = (unsafe { sift_r3_dv_fold_marks(log)? }) else {
        return Ok(0);
    };
    let newest = newest_record_xid(&mut marks, horizon, |xid| Ok(unsafe { sift_r3_fold_committed(xid) }))?;
    if newest != 0 { super::ops::dv_fold_exec_impl(index, log, horizon, newest) } else { Ok(0) }
}
pub unsafe fn sift_rs_col_fold_marks(index: *mut HostRel, out_rem: *mut u64) -> Result<(), SiftError> {
    unsafe { *out_rem = fold_marks(index)? };
    Ok(())
}
pub unsafe fn sift_rs_col_fold_due(index: *mut HostRel, out_due: *mut bool) -> Result<(), SiftError> {
    unsafe { *out_due = fold_due(index)? };
    Ok(())
}
pub unsafe fn sift_rs_col_dv_fold(
    index: *mut HostRel,
    log: *mut HostF1Log,
    horizon: u32,
    out_cleared: *mut u64,
) -> Result<(), SiftError> {
    unsafe { *out_cleared = dv_fold(index, log, horizon)? };
    Ok(())
}
