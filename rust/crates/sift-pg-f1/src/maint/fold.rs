use super::fold_hooks::{
    SiftR3FoldDueProbeArgs, sift_r3_dv_fold_marks, sift_r3_fold_begin, sift_r3_fold_clear,
    sift_r3_fold_committed, sift_r3_fold_due_marks, sift_r3_fold_due_probe, sift_r3_fold_due_set,
    sift_r3_fold_end, sift_r3_fold_item_dead, sift_r3_fold_keys, sift_r3_fold_spill,
    sift_r3_fold_unspill, sift_r3_fold_walked, sift_r3_marks_end, sift_r3_marks_next,
};
use crate::common::check_host_st;
use core::ffi::c_void;
use core::ptr::null_mut;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::{
    FoldHost, FoldKeys, LogMark, MarkSource, count_foldable, fold_pays, newest_record_xid,
};
use sift_host::SiftError;
fn host(call: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    check_host_st(call(&mut eb), &eb)
}
struct Marks(*mut c_void);
impl MarkSource for Marks {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        let mut n = 0u32;
        host(|eb| unsafe {
            sift_r3_marks_next(
                self.0.cast(),
                out.as_mut_ptr(),
                out.len() as u32,
                &mut n,
                eb,
            )
        })?;
        Ok(n as usize)
    }
}
fn committed(xid: u32) -> Result<bool, SiftError> {
    let mut out = false;
    host(|eb| unsafe { sift_r3_fold_committed(xid, &mut out, eb) })?;
    Ok(out)
}
struct TombstoneFold {
    st: Marks,
    keys: *mut u64,
    space: u32,
}
impl TombstoneFold {
    fn load_keys(&mut self, space: u32) -> Result<(), SiftError> {
        host(|eb| unsafe { sift_r3_fold_keys(self.st.0.cast(), space, &mut self.keys, eb) })
    }
}
impl MarkSource for TombstoneFold {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        self.st.marks(out)
    }
}
impl FoldHost for TombstoneFold {
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError> {
        let mut out = false;
        host(|eb| unsafe { sift_r3_fold_item_dead(self.st.0.cast(), key, &mut out, eb) })?;
        Ok(out)
    }
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        committed(xid)
    }
    fn keys(&mut self) -> &mut [u64] {
        unsafe { core::slice::from_raw_parts_mut(self.keys, self.space as usize) }
    }
    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        self.load_keys(space)?;
        self.space = space;
        Ok(())
    }
    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        host(|eb| unsafe { sift_r3_fold_spill(self.st.0.cast(), n, eb) })
    }
    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        self.unspill(0)
    }
    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        host(|eb| unsafe { sift_r3_fold_unspill(self.st.0.cast(), n, eb) })
    }
}
fn fold_marks(index: *mut HostRel) -> Result<u64, SiftError> {
    unsafe {
        let (mut st, mut horizon, mut cap, mut space) = (null_mut(), 0, 0, 0);
        host(|eb| sift_r3_fold_begin(index, &mut st, &mut horizon, &mut cap, &mut space, eb))?;
        if st.is_null() {
            return Ok(0);
        }
        let mut fold = TombstoneFold {
            st: Marks(st),
            keys: null_mut(),
            space,
        };
        fold.load_keys(0)?;
        let mut set = FoldKeys::collect(&mut fold, horizon, cap)?;
        host(|eb| sift_r3_fold_walked(st.cast(), set.newest, eb))?;
        let mut dropped = false;
        while let Some(n) = set.next_batch(&mut fold)? {
            host(|eb| sift_r3_fold_clear(st.cast(), n, eb))?;
            dropped = true;
        }
        let mut removed = 0;
        host(|eb| sift_r3_fold_end(st.cast(), dropped, &mut removed, eb))?;
        Ok(removed)
    }
}
fn fold_due(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let (mut state, mut foldable, mut foldable_dv, mut rows, mut paid) = (0, 0, 0, 0, 0);
        let mut log = null_mut();
        host(|eb| {
            sift_r3_fold_due_probe(SiftR3FoldDueProbeArgs {
                index,
                log_out: &mut log,
                state: &mut state,
                foldable: &mut foldable,
                foldable_dv: &mut foldable_dv,
                rows: &mut rows,
                paid: &mut paid,
                eb,
            })
        })?;
        if state != 2 {
            return Ok(state == 1);
        }
        if !fold_pays(paid, foldable, foldable_dv, rows) {
            return Ok(false);
        }
        #[cfg(feature = "testing")]
        super::SIFT_COL_FOLD_COUNTS.fetch_add(1, Ordering::Relaxed);
        let (mut marks, mut horizon) = (null_mut(), 0);
        host(|eb| sift_r3_fold_due_marks(log, &mut marks, &mut horizon, eb))?;
        let (foldable, foldable_dv) = count_foldable(&mut Marks(marks), horizon)?;
        host(|eb| sift_r3_marks_end(marks.cast(), eb))?;
        let due = foldable + foldable_dv > 0 && fold_pays(paid, foldable, foldable_dv, rows);
        host(|eb| sift_r3_fold_due_set(log, foldable, foldable_dv, due, eb))?;
        Ok(due)
    }
}
fn dv_fold(index: *mut HostRel, log: *mut HostF1Log, horizon: u32) -> Result<u64, SiftError> {
    let mut marks = null_mut();
    host(|eb| unsafe { sift_r3_dv_fold_marks(log, &mut marks, eb) })?;
    if marks.is_null() {
        return Ok(0);
    }
    let newest = newest_record_xid(&mut Marks(marks), horizon, committed)?;
    host(|eb| unsafe { sift_r3_marks_end(marks.cast(), eb) })?;
    let mut cleared = 0;
    if newest != 0 {
        cleared = super::ops::dv_fold_exec_impl(index, log, horizon, newest)?;
    }
    Ok(cleared)
}
pub unsafe fn sift_rs_col_fold_marks(
    index: *mut HostRel,
    out_rem: *mut u64,
) -> Result<(), SiftError> {
    let removed = fold_marks(index)?;
    unsafe { *out_rem = removed };
    Ok::<(), SiftError>(())
}
pub unsafe fn sift_rs_col_fold_due(
    index: *mut HostRel,
    out_due: *mut bool,
) -> Result<(), SiftError> {
    let due = fold_due(index)?;
    unsafe { *out_due = due };
    Ok::<(), SiftError>(())
}
pub unsafe fn sift_rs_col_dv_fold(
    index: *mut HostRel,
    log: *mut HostF1Log,
    horizon: u32,
    out_cleared: *mut u64,
) -> Result<(), SiftError> {
    let cleared = dv_fold(index, log, horizon)?;
    unsafe { *out_cleared = cleared };
    Ok::<(), SiftError>(())
}
