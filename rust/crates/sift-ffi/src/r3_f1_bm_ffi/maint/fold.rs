//! PG host of `sift_f1_col::fold_marks`: the fold of the tombstone log (`sift_col_fold_marks`, `sift_col_fold_due`)
//! and the pass of VACUUM over its deletion records (`sift_col_dv_fold`), over the primitives of
//! `src/col/f1/maint/pg_maint.c`.

use core::ffi::{c_int, c_void};
use core::ptr::null_mut;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::{
    FoldHost, FoldKeys, LogMark, MarkSource, count_foldable, fold_pays, newest_record_xid,
};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::check_host_st;

unsafe extern "C" {
    fn sift_r3_marks_next(
        marks: *mut c_void,
        out: *mut LogMark,
        max: u32,
        out_n: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_marks_end(marks: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_committed(xid: u32, out: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_begin(
        index: *mut c_void,
        out: *mut *mut c_void,
        horizon: *mut u32,
        cap: *mut u32,
        space: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_keys(
        st: *mut c_void,
        space: u32,
        out: *mut *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_item_dead(
        st: *mut c_void,
        key: u64,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_spill(st: *mut c_void, n: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_unspill(st: *mut c_void, n: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_walked(st: *mut c_void, newest: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_clear(st: *mut c_void, n: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_fold_end(
        st: *mut c_void,
        dropped: bool,
        out_removed: *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_due_probe(
        index: *mut c_void,
        log: *mut *mut c_void,
        state: *mut c_int,
        foldable: *mut u64,
        foldable_dv: *mut u64,
        rows: *mut u64,
        paid: *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_due_marks(
        log: *mut c_void,
        out: *mut *mut c_void,
        horizon: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_fold_due_set(
        log: *mut c_void,
        foldable: u64,
        foldable_dv: u64,
        due: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_fold_marks(
        log: *mut c_void,
        out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Runs a primitive of `pg_maint.c` and hands its error on.
fn host(call: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    check_host_st(call(&mut eb), &eb)
}

/// An open `R3Marks` or `R3Fold` of `pg_maint.c` (the marks are the first member of the fold).
struct Marks(*mut c_void);

impl MarkSource for Marks {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        let mut n = 0u32;
        // SAFETY: `self.0` is an open mark source and `out` has room for `out.len()` marks.
        host(|eb| unsafe {
            sift_r3_marks_next(self.0, out.as_mut_ptr(), out.len() as u32, &mut n, eb)
        })?;
        Ok(n as usize)
    }
}

fn committed(xid: u32) -> Result<bool, SiftError> {
    let mut out = false;
    // SAFETY: `out` is a valid local.
    host(|eb| unsafe { sift_r3_fold_committed(xid, &mut out, eb) })?;
    Ok(out)
}

struct Fold {
    st: Marks,
    keys: *mut u64,
    space: u32,
}

impl Fold {
    fn load_keys(&mut self, space: u32) -> Result<(), SiftError> {
        // SAFETY: `self.st.0` is the open fold.
        host(|eb| unsafe { sift_r3_fold_keys(self.st.0, space, &mut self.keys, eb) })
    }
}

impl MarkSource for Fold {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        self.st.marks(out)
    }
}

impl FoldHost for Fold {
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError> {
        let mut out = false;
        // SAFETY: `self.st.0` is the open fold.
        host(|eb| unsafe { sift_r3_fold_item_dead(self.st.0, key, &mut out, eb) })?;
        Ok(out)
    }

    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        committed(xid)
    }

    fn keys(&mut self) -> &mut [u64] {
        // SAFETY: the fold's buffer holds `space` keys; it moves only in `grow_keys`, which reloads the pointer.
        unsafe { core::slice::from_raw_parts_mut(self.keys, self.space as usize) }
    }

    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        self.load_keys(space)?;
        self.space = space;
        Ok(())
    }

    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        // SAFETY: `self.st.0` is the open fold and `n` keys of its buffer are set.
        host(|eb| unsafe { sift_r3_fold_spill(self.st.0, n, eb) })
    }

    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        self.unspill(0)
    }

    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        // SAFETY: `self.st.0` is the open fold with a temporary file.
        host(|eb| unsafe { sift_r3_fold_unspill(self.st.0, n, eb) })
    }
}

/// Clears the marks no snapshot can miss from the segments; returns the entries removed.
fn fold_marks(index: *mut c_void) -> Result<u64, SiftError> {
    let (mut st, mut horizon, mut cap, mut space) = (null_mut(), 0, 0, 0);
    // SAFETY: `index` is a live index relation; the out parameters are valid locals.
    host(|eb| unsafe {
        sift_r3_fold_begin(index, &mut st, &mut horizon, &mut cap, &mut space, eb)
    })?;
    if st.is_null() {
        return Ok(0);
    }
    let mut fold = Fold {
        st: Marks(st),
        keys: null_mut(),
        space,
    };
    fold.load_keys(0)?;
    let mut set = FoldKeys::collect(&mut fold, horizon, cap)?;
    // SAFETY: `st` is the open fold whose walk is done.
    host(|eb| unsafe { sift_r3_fold_walked(st, set.newest, eb) })?;
    let mut dropped = false;
    while let Some(n) = set.next_batch(&mut fold)? {
        // SAFETY: the first `n` keys of the fold's buffer are sorted and distinct.
        host(|eb| unsafe { sift_r3_fold_clear(st, n, eb) })?;
        dropped = true;
    }
    let mut removed = 0;
    // SAFETY: `st` is the open fold; this ends it.
    host(|eb| unsafe { sift_r3_fold_end(st, dropped, &mut removed, eb) })?;
    Ok(removed)
}

/// Have the reads paid half of what a fold of the foldable marks costs?
fn fold_due(index: *mut c_void) -> Result<bool, SiftError> {
    let (mut state, mut foldable, mut foldable_dv, mut rows, mut paid) = (0, 0, 0, 0, 0);
    let mut log = null_mut();
    // SAFETY: `index` is a live index relation; the out parameters are valid locals.
    host(|eb| unsafe {
        sift_r3_fold_due_probe(
            index,
            &mut log,
            &mut state,
            &mut foldable,
            &mut foldable_dv,
            &mut rows,
            &mut paid,
            eb,
        )
    })?;
    if state != 2 {
        return Ok(state == 1);
    }
    if !fold_pays(paid, foldable, foldable_dv, rows) {
        return Ok(false);
    }
    #[cfg(feature = "testing")]
    super::sift_col_fold_counts.fetch_add(1, Ordering::Relaxed);
    let (mut marks, mut horizon) = (null_mut(), 0);
    // SAFETY: `log` is the tombstone log of the index (`state == 2`).
    host(|eb| unsafe { sift_r3_fold_due_marks(log, &mut marks, &mut horizon, eb) })?;
    let (foldable, foldable_dv) = count_foldable(&mut Marks(marks), horizon)?;
    // SAFETY: `marks` is open; this ends it.
    host(|eb| unsafe { sift_r3_marks_end(marks, eb) })?;
    let due = foldable + foldable_dv > 0 && fold_pays(paid, foldable, foldable_dv, rows);
    // SAFETY: `log` is the tombstone log of the index.
    host(|eb| unsafe { sift_r3_fold_due_set(log, foldable, foldable_dv, due, eb) })?;
    Ok(due)
}

/// Clears the rows of the committed deletion records older than `horizon`; returns how many.
fn dv_fold(index: *mut c_void, log: *mut c_void, horizon: u32) -> Result<u64, SiftError> {
    let mut marks = null_mut();
    // SAFETY: `log` is the index's tombstone log.
    host(|eb| unsafe { sift_r3_dv_fold_marks(log, &mut marks, eb) })?;
    if marks.is_null() {
        return Ok(0);
    }
    let newest = newest_record_xid(&mut Marks(marks), horizon, committed)?;
    // SAFETY: `marks` is open; this ends it.
    host(|eb| unsafe { sift_r3_marks_end(marks, eb) })?;
    let mut cleared = 0;
    if newest != 0 {
        cleared = super::ops::dv_fold_exec_impl(index, log, horizon, newest)?;
    }
    Ok(cleared)
}

/// # Safety
/// `index`, `out_rem`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_fold_marks(
    index: *mut c_void,
    out_rem: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let removed = fold_marks(index)?;
        // SAFETY: `out_rem` is valid.
        unsafe { *out_rem = removed };
        Ok::<(), SiftError>(())
    })
}

/// # Safety
/// `index`, `out_due`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_fold_due(
    index: *mut c_void,
    out_due: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let due = fold_due(index)?;
        // SAFETY: `out_due` is valid.
        unsafe { *out_due = due };
        Ok::<(), SiftError>(())
    })
}

/// # Safety
/// `index`, `log`, `out_cleared`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dv_fold(
    index: *mut c_void,
    log: *mut c_void,
    horizon: u32,
    out_cleared: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let cleared = dv_fold(index, log, horizon)?;
        // SAFETY: `out_cleared` is valid.
        unsafe { *out_cleared = cleared };
        Ok::<(), SiftError>(())
    })
}
