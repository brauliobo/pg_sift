pub use crate::types::CSiftColDeltaLast;
use core::cell::RefCell;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::{EpqAckLast, EpqState};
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
pub fn sift_epq_ack_scope_id() -> u64 {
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
pub fn sift_rs_epq_scope_enter(scope_id: u64) -> u64 {
    EPQ.with(|cell| cell.borrow_mut().enter_scope(scope_id))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_epq_scope_leave(scope_id: u64, prev_scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().leave_scope(scope_id, prev_scope_id));
}
pub fn sift_rs_epq_scope_clear(scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().clear_scope(scope_id));
}
pub fn sift_rs_epq_scope_gone(scope_id: u64, prev_scope_id: u64) {
    EPQ.with(|cell| cell.borrow_mut().scope_gone(scope_id, prev_scope_id));
}
pub unsafe extern "C" fn sift_rs_epq_ack_record(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    seen: *const CSiftColDeltaLast,
) -> bool {
    let (Some(&l), Some(&s)) = (unsafe { (loc.as_ref(), seen.as_ref()) }) else {
        return false;
    };
    EPQ.with(|cell| cell.borrow_mut().record(l, tid, cid, s.into()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_matches(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
) -> bool {
    let (Some(&l), Some(&la)) = (unsafe { (loc.as_ref(), last.as_ref()) }) else {
        return false;
    };
    EPQ.with(|cell| cell.borrow().matches(l, tid, cid, la.into()))
}
fn drop_ack_entry(loc: *const RelFileLocator, tid: u64, cid: u32, unscoped: bool) {
    let Some(&l) = (unsafe { loc.as_ref() }) else {
        return;
    };
    EPQ.with(|cell| cell.borrow_mut().drop_ack(l, tid, cid, unscoped));
}
pub unsafe fn sift_epq_ack_drop(loc: *const RelFileLocator, tid: u64, cid: u32) {
    drop_ack_entry(loc, tid, cid, false);
}
pub fn sift_epq_ack_drop_unscoped(loc: &RelFileLocator, tid: u64, cid: u32) {
    drop_ack_entry(loc, tid, cid, true);
}
