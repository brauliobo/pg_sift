//! Live C-ABI cutover for `src/table/f2/bulk_ins.c` and `src/table/f2/dml.c`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::{R3_ERR_PROGRAM_LIMIT_EXCEEDED, cstr_str, raise_pg_err};
use crate::r3_tbl2_ffi::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PRE_COMMIT,
};

const XACT_EVENT_PARALLEL_PRE_COMMIT: c_int = 6;

#[derive(Copy, Clone, Debug)]
struct TidTouched {
    relid: u32,
    subid: u32,
}

#[derive(Debug)]
struct TidTrackState {
    touched: Vec<TidTouched>,
    xact_epoch: u64,
    last_epoch: u64,
    last_rel: u32,
    last_sub: u32,
    cb_registered: bool,
}

impl Default for TidTrackState {
    fn default() -> Self {
        Self {
            touched: Vec::new(),
            xact_epoch: 1,
            last_epoch: 0,
            last_rel: 0,
            last_sub: 0,
            cb_registered: false,
        }
    }
}

impl TidTrackState {
    fn reset(&mut self) {
        let _ = core::mem::take(&mut self.touched);
        self.xact_epoch = self.xact_epoch.wrapping_add(1);
        self.last_sub = 0;
    }
}

thread_local! {
    static TID_TRK: RefCell<TidTrackState> = RefCell::new(TidTrackState::default());
}

use crate::flip4_table_f2::vm_clear_orphan::{
    sift_tbl_vm_orphan_ensure, sift_tbl_vm_orphan_note_ensured,
};

use crate::r3_tbl2_ffi::pg_leaf::dml::{
    bi_bulk_insert_try as sift_r3_bi_bulk_insert_try,
    bi_stage_bulk_try as sift_r3_bi_stage_bulk_try, dml_bulk_add_try as sift_r3_dml_bulk_add_try,
    dml_bulk_begin_try as sift_r3_dml_bulk_begin_try, dml_bulk_end_try as sift_r3_dml_bulk_end_try,
    dml_complete_spec_try as sift_r3_dml_complete_spec_try,
    dml_fetch_row_scoped_try as sift_r3_dml_fetch_row_scoped_try,
    dml_finish_bulk_try as sift_r3_dml_finish_bulk_try,
    dml_insert_spec_try as sift_r3_dml_insert_spec_try,
    dml_multi_insert_try as sift_r3_dml_multi_insert_try,
    dml_publish_staged_try as sift_r3_dml_publish_staged_try,
    dml_register_tid_cbs as sift_r3_dml_register_tid_cbs,
    dml_tid_ensure_try as sift_r3_dml_tid_ensure_try, dml_tid_next_try as sift_r3_dml_tid_next_try,
    dml_tuple_delete_try as sift_r3_dml_tuple_delete_try,
    dml_tuple_insert_try as sift_r3_dml_tuple_insert_try,
    dml_tuple_update_try as sift_r3_dml_tuple_update_try,
};

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Xact callback for TID orphan tracking.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dml_tid_xact_end(event: c_int) {
    TID_TRK.with(|c| {
        let mut st = c.borrow_mut();
        if event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT {
            for t in &st.touched {
                sift_tbl_vm_orphan_note_ensured(t.relid);
            }
        }
        if event != XACT_EVENT_PRE_COMMIT && event != XACT_EVENT_PARALLEL_PRE_COMMIT {
            st.reset();
        }
    });
}

/// Process exit callback for TID orphan tracking.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dml_tid_exit() {
    TID_TRK.with(|c| {
        let mut st = c.borrow_mut();
        for t in &st.touched {
            sift_tbl_vm_orphan_note_ensured(t.relid);
        }
        st.reset();
    });
}

/// Subxact callback for TID orphan tracking.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dml_tid_subxact_end(event: c_int, my_sub: u32, parent_sub: u32) {
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    TID_TRK.with(|c| {
        let mut st = c.borrow_mut();
        for t in &mut st.touched {
            if t.subid >= my_sub {
                if event == SUBXACT_EVENT_ABORT_SUB {
                    sift_tbl_vm_orphan_note_ensured(t.relid);
                }
                t.subid = parent_sub;
            }
        }
        st.last_sub = 0;
    });
}

/// Entrypoint for `sift_tbl_tid_written`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_tid_written(relid: u32) -> bool {
    TID_TRK.with(|c| c.borrow().touched.iter().any(|t| t.relid == relid))
}

fn tid_touch_rs(relid: u32, sub: u32, is_temp: bool, vm_rmgr: bool) -> u64 {
    if is_temp || !vm_rmgr {
        return TID_TRK.with(|c| c.borrow().xact_epoch);
    }
    let (need_reg, need_ensure, epoch) = TID_TRK.with(|c| {
        let mut st = c.borrow_mut();
        if st.last_epoch == st.xact_epoch && st.last_sub == sub && st.last_rel == relid {
            return (false, false, st.xact_epoch);
        }
        let need_reg = !st.cb_registered;
        if need_reg {
            st.cb_registered = true;
        }
        st.last_epoch = st.xact_epoch;
        st.last_rel = relid;
        st.last_sub = sub;
        for t in &mut st.touched {
            if t.relid == relid {
                if sub > t.subid {
                    t.subid = sub;
                }
                return (need_reg, false, st.xact_epoch);
            }
        }
        st.touched.push(TidTouched { relid, subid: sub });
        (need_reg, true, st.xact_epoch)
    });
    if need_reg {
        // SAFETY: registers xact/subxact/exit callbacks once.
        unsafe { sift_r3_dml_register_tid_cbs() };
    }
    if need_ensure {
        sift_tbl_vm_orphan_ensure(relid);
    }
    epoch
}

fn vblocks_exhausted_err(rel: *mut c_void) -> sift_host::SiftError {
    // SAFETY: returns relation name and `MaxBlockNumber`.
    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
    let maxb = u32::MAX - 1;
    raise_pg_err(
        R3_ERR_PROGRAM_LIMIT_EXCEEDED,
        &format!("sift_table \"{rname}\" has used all its virtual blocks"),
        Some(&format!(
            "A virtual block is never used twice and a table has at most {maxb} of them."
        )),
        Some("Copy the rows into a new table."),
    )
}

/// Entrypoint for `sift_tbl_f2_stage_bulk`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_stage_bulk(
    rel: *mut c_void,
    store: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: configures bulk stage flush threshold inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_bi_stage_bulk_try(rel, store, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_bulk_insert`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_bulk_insert(
    rel: *mut c_void,
    store: *mut c_void,
    slots: *mut *mut c_void,
    nslots: c_int,
    cid: u32,
    frozen: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: packs and stages batch in 64-row chunks inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_bi_bulk_insert_try(rel, store, slots, nslots, cid, frozen, eb)
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tid_next`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tid_next(
    rel: *mut c_void,
    relid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store: *mut c_void,
    tid: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let epoch = tid_touch_rs(relid, sub, is_temp, vm_rmgr);
        let mut exhausted = false;
        // SAFETY: allocates next virtual TID from pool/lease inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_dml_tid_next_try(rel, store, tid, epoch, &mut exhausted, eb)
        })?;
        if exhausted {
            return Err(vblocks_exhausted_err(rel));
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tid_ensure`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tid_ensure(
    rel: *mut c_void,
    relid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store: *mut c_void,
    nrows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let epoch = tid_touch_rs(relid, sub, is_temp, vm_rmgr);
        let mut exhausted = false;
        crate::guard::host_try(|eb| {
            // SAFETY: reserves TID vblocks inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_tid_ensure_try(rel, store, nrows, epoch, &mut exhausted, eb) }
        })?;
        if exhausted {
            return Err(vblocks_exhausted_err(rel));
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_publish_staged`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_publish_staged(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    by: *const c_void,
    token: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: announces staged TID or flushes stage inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_publish_staged_try(rel, store, tid, by, token, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_insert`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_insert(
    rel: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    options: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: stages and logs single tuple insert inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_tuple_insert_try(rel, slot, cid, options, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_multi_insert`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_multi_insert(
    rel: *mut c_void,
    slots: *mut *mut c_void,
    nslots: c_int,
    cid: u32,
    options: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: executes multi_insert inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_multi_insert_try(rel, slots, nslots, cid, options, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_finish_bulk_insert`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_finish_bulk_insert(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: flushes and discards stage inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_finish_bulk_try(rel, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_insert_speculative`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_insert_speculative(
    rel: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    token: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: stages speculative insert inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_insert_spec_try(rel, slot, cid, token, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_complete_speculative`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_complete_speculative(
    rel: *mut c_void,
    slot: *mut c_void,
    succeeded: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: completes or cancels speculative insert inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_complete_spec_try(rel, slot, succeeded, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_fetch_row_scoped`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_fetch_row_scoped(
    rel: *mut c_void,
    tid: *mut c_void,
    snap: *mut c_void,
    slot: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: fetches row in scoped context inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_fetch_row_scoped_try(rel, tid, snap, slot, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_delete`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_delete(
    rel: *mut c_void,
    tid: *mut c_void,
    cid: u32,
    snap: *mut c_void,
    cross: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    moving: bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: executes tuple delete inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_dml_tuple_delete_try(
                    rel, tid, cid, snap, cross, wait, tmfd, moving, out, eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_update`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_update(
    rel: *mut c_void,
    otid: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    snap: *mut c_void,
    cross: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    lockmode: *mut c_int,
    upd_idx: *mut c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: executes tuple update inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_dml_tuple_update_try(
                    rel, otid, slot, cid, snap, cross, wait, tmfd, lockmode, upd_idx, out, eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_bulk_begin`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_bulk_begin(
    b: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: initializes rewrite bulk handle inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_bulk_begin_try(b, rel, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_bulk_add`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_bulk_add(
    b: *mut c_void,
    slot: *mut c_void,
    xmin: u32,
    cmin: u32,
    tid: *mut c_void,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: stages one rewrite version inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_bulk_add_try(b, slot, xmin, cmin, tid, key, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_bulk_end`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_bulk_end(b: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: flushes and discards rewrite stage inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_dml_bulk_end_try(b, eb) }
        })?;
        Ok(())
    })
}
