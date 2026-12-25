//! Thin C-ABI FFI shim for `src/table/f2/col_delta/epq.c` ack state.
//!
//! All EvalPlanQual acknowledgement and nested `ModifyTable` scope state lives
//! in `#![forbid(unsafe_code)]` `sift_table_f2::col_delta::epq::EpqState`.

use core::cell::RefCell;

use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::{EpqAckLast, EpqState};

/// C-ABI mirror of `SiftColDeltaLast` (`src/core/f2/col_delta/col_delta.h`, 12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaLast {
    pub found: bool,
    pub xid: u32,
    pub cid: u32,
}

const _: () = {
    assert!(core::mem::size_of::<CSiftColDeltaLast>() == 12);
    assert!(core::mem::offset_of!(CSiftColDeltaLast, xid) == 4);
    assert!(core::mem::offset_of!(CSiftColDeltaLast, cid) == 8);
};

impl From<CSiftColDeltaLast> for EpqAckLast {
    #[inline]
    fn from(v: CSiftColDeltaLast) -> Self {
        Self {
            found: v.found,
            xid: v.xid,
            cid: v.cid,
        }
    }
}

thread_local! {
    static EPQ: RefCell<EpqState> = RefCell::new(EpqState::default());
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_epq_ack_scope_id() -> u64 {
    EPQ.with(|cell| cell.borrow().current_scope())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_reset_xact() {
    EPQ.with(|cell| cell.borrow_mut().reset_xact());
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_alloc() -> u64 {
    EPQ.with(|cell| cell.borrow_mut().alloc_scope())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_enter(scope_id: u64) -> u64 {
    EPQ.with(|cell| cell.borrow_mut().enter_scope(scope_id))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_leave(scope_id: u64, prev_scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().leave_scope(scope_id, prev_scope_id));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_clear(scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().clear_scope(scope_id));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_gone(scope_id: u64, prev_scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().scope_gone(scope_id, prev_scope_id));
}

/// Records an EPQ acknowledgement for `(loc, tid, cid)` in the active scope.
///
/// # Safety
/// `loc` and `seen` must be valid pointers.
pub unsafe extern "C" fn sift_rs_epq_ack_record(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    seen: *const CSiftColDeltaLast,
) -> bool {
    // SAFETY: caller guarantees `loc` and `seen` are valid when non-null.
    let (Some(&l), Some(&s)) = (unsafe { (loc.as_ref(), seen.as_ref()) }) else {
        return false;
    };
    EPQ.with(|cell| cell.borrow_mut().record(l, tid, cid, s.into()))
}

/// Returns true if `(loc, tid, cid)` in the current scope was acknowledged for `last`.
///
/// # Safety
/// `loc` and `last` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_matches(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
) -> bool {
    // SAFETY: caller guarantees `loc` and `last` are valid when non-null.
    let (Some(&l), Some(&la)) = (unsafe { (loc.as_ref(), last.as_ref()) }) else {
        return false;
    };
    EPQ.with(|cell| cell.borrow().matches(l, tid, cid, la.into()))
}

fn drop_ack_entry(loc: *const RelFileLocator, tid: u64, cid: u32, unscoped: bool) {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    let Some(&l) = (unsafe { loc.as_ref() }) else {
        return;
    };
    EPQ.with(|cell| cell.borrow_mut().drop_ack(l, tid, cid, unscoped));
}

/// Drops the EPQ acknowledgement for `(loc, tid, cid)` in the current scope.
///
/// # Safety
/// `loc` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_drop(loc: *const RelFileLocator, tid: u64, cid: u32) {
    drop_ack_entry(loc, tid, cid, false);
}

/// Drops the unscoped (`scope_id == 0`) EPQ acknowledgement for `(loc, tid, cid)`.
///
/// # Safety
/// `loc` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_drop_unscoped(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
) {
    drop_ack_entry(loc, tid, cid, true);
}
