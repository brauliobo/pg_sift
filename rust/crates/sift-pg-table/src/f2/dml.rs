use crate::common::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, XACT_EVENT_ABORT,
    XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_PRE_COMMIT, XACT_EVENT_PRE_COMMIT, raise_pg_err,
};
use core::cell::RefCell;
use core::ffi::c_int;
use sift_pg_base::pg::RelFields;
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
        Self { touched: Vec::new(), xact_epoch: 1, last_epoch: 0, last_rel: 0, last_sub: 0, cb_registered: false }
    }
}
impl TidTrackState {
    /// Ends the tracking of the transaction and hands out what it touched.
    fn reset(&mut self) -> Vec<TidTouched> {
        self.xact_epoch = self.xact_epoch.wrapping_add(1);
        self.last_sub = 0;
        core::mem::take(&mut self.touched)
    }
}
sift_pg_base::pg_backend_local! {
    static TID_TRK: RefCell<TidTrackState> = RefCell::new(TidTrackState::default());
}
use crate::am::vm_clear_orphan::{sift_tbl_vm_orphan_ensure, sift_tbl_vm_orphan_note_ensured};
use crate::leaf::dml::dml_register_tid_cbs;
pub fn sift_rs_dml_tid_xact_end(event: c_int) {
    if event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PARALLEL_PRE_COMMIT {
        return;
    }
    let touched = TID_TRK.with(|c| c.borrow_mut().reset());
    if event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT {
        touched.iter().for_each(|t| sift_tbl_vm_orphan_note_ensured(t.relid));
    }
}
pub fn sift_rs_dml_tid_exit() {
    let touched = TID_TRK.with(|c| c.borrow_mut().reset());
    touched.iter().for_each(|t| sift_tbl_vm_orphan_note_ensured(t.relid));
}
pub fn sift_rs_dml_tid_subxact_end(event: c_int, my_sub: u32, parent_sub: u32) {
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    let aborted = TID_TRK.with(|c| {
        let mut st = c.borrow_mut();
        let mut aborted = Vec::new();
        for t in st.touched.iter_mut().filter(|t| t.subid >= my_sub) {
            if event == SUBXACT_EVENT_ABORT_SUB {
                aborted.push(t.relid);
            }
            t.subid = parent_sub;
        }
        st.last_sub = 0;
        aborted
    });
    aborted.into_iter().for_each(sift_tbl_vm_orphan_note_ensured);
}
pub fn sift_tbl_tid_written(relid: u32) -> bool {
    TID_TRK.with(|c| c.borrow().touched.iter().any(|t| t.relid == relid))
}
pub(crate) fn tid_touch_rs(relid: u32, sub: u32, is_temp: bool, vm_rmgr: bool) -> u64 {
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
        unsafe { dml_register_tid_cbs() };
    }
    if need_ensure {
        sift_tbl_vm_orphan_ensure(relid);
    }
    epoch
}
pub(crate) fn vblocks_exhausted_err(rel: &sift_abi::HostRel) -> sift_host::SiftError {
    let rname = rel.name();
    let maxb = u32::MAX - 1;
    raise_pg_err(
        TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
        &format!("sift_table \"{rname}\" has used all its virtual blocks"),
        Some(&format!("A virtual block is never used twice and a table has at most {maxb} of them.")),
        Some("Copy the rows into a new table."),
    )
}
