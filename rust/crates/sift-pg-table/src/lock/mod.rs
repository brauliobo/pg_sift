pub mod api;
pub mod esc;
pub mod esc_ops;
pub mod held;
pub mod mxid;
pub mod row;
pub mod spec;
pub mod spill;
pub mod tier1;
pub mod tier1_settle;
pub mod tier1_xact;
pub mod touched;
#[inline]
pub(super) fn cur_xid() -> u32 {
    unsafe { sift_pg_sys::pg::GetCurrentTransactionId() }
}
#[inline]
pub(super) fn cur_subxid() -> u32 {
    sift_pg_sys::pg::GetCurrentSubTransactionId()
}
#[inline]
pub(super) fn is_cur_xid(xid: u32) -> bool {
    sift_pg_sys::pg::TransactionIdIsCurrentTransactionId(xid)
}
#[inline]
pub(super) fn mx_free(m: &mut crate::common::CSiftMxMembers) {
    unsafe { crate::leaf::lock::mx_free(m) }
}
