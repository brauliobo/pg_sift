//! Live C-ABI cutover for `src/table/f2/bulk_ins.c` and `src/table/f2/dml.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use crate::common::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
    XACT_EVENT_ABORT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PRE_COMMIT, cstr_str, raise_pg_err,
};

use crate::common::XACT_EVENT_PARALLEL_PRE_COMMIT;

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

use crate::am::vm_clear_orphan::{sift_tbl_vm_orphan_ensure, sift_tbl_vm_orphan_note_ensured};

use crate::leaf::dml::dml_register_tid_cbs;
use crate::leaf::dml::dml_tid_ensure_try;
use crate::leaf::dml::dml_tid_next_try;

/// Xact callback for TID orphan tracking.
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
pub fn sift_tbl_tid_written(relid: u32) -> bool {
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
        unsafe { dml_register_tid_cbs() };
    }
    if need_ensure {
        sift_tbl_vm_orphan_ensure(relid);
    }
    epoch
}

fn vblocks_exhausted_err(rel: *mut sift_abi::HostRel) -> sift_host::SiftError {
    // SAFETY: returns relation name and `MaxBlockNumber`.
    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
    let maxb = u32::MAX - 1;
    raise_pg_err(
        TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
        &format!("sift_table \"{rname}\" has used all its virtual blocks"),
        Some(&format!(
            "A virtual block is never used twice and a table has at most {maxb} of them."
        )),
        Some("Copy the rows into a new table."),
    )
}

/// Entrypoint for `sift_tbl_f2_tid_next`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_tid_next(
    rel: *mut sift_abi::HostRel,
    relid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store: *mut crate::types::CSiftF2Store,
    tid: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let epoch = tid_touch_rs(relid, sub, is_temp, vm_rmgr);
    let mut exhausted = false;
    // SAFETY: allocates next virtual TID from pool/lease inside `SIFT_HOST_TRY`.
    unsafe { dml_tid_next_try(rel, store, tid, epoch, &mut exhausted) }?;
    if exhausted {
        return Err(vblocks_exhausted_err(rel));
    }
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_tid_ensure`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_tid_ensure(
    rel: *mut sift_abi::HostRel,
    relid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store: *mut crate::types::CSiftF2Store,
    nrows: u64,
) -> Result<(), sift_host::SiftError> {
    let epoch = tid_touch_rs(relid, sub, is_temp, vm_rmgr);
    let mut exhausted = false;
    unsafe { dml_tid_ensure_try(rel, store, nrows, epoch, &mut exhausted) }?;
    if exhausted {
        return Err(vblocks_exhausted_err(rel));
    }
    Ok(())
}
