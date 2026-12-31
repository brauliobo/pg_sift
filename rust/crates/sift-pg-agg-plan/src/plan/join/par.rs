use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_planner::join::exec::{jpar_buf_append, jpar_buf_cap, jpar_next_rec, jpar_worker_budget};
pub fn sift_rs_jpar_buf_append(
    buf: &mut [u8],
    used: &mut u64,
    count: &mut u64,
    key: &[u8],
    key_null: bool,
    payload: &[u8],
) -> bool {
    jpar_buf_append(buf, used, count, key, key_null, payload)
}
pub fn sift_rs_jpar_next_rec<'a>(buf: &'a [u8], off: &mut u64) -> Option<(&'a [u8], bool, &'a [u8])> {
    let rec = jpar_next_rec(buf, off)?;
    let key = buf.get(rec.key_off..rec.key_off + rec.klen as usize)?;
    let pay = buf.get(rec.pay_off..rec.pay_off + rec.plen as usize)?;
    Some((key, rec.key_null, pay))
}
pub fn sift_rs_jpar_atomic_max_u64(dst: &AtomicU64, val: u64) {
    let _ = dst.fetch_max(val, Ordering::AcqRel);
}
pub fn sift_rs_jpar_atomic_max_u32(dst: &AtomicU32, val: u32) {
    let _ = dst.fetch_max(val, Ordering::AcqRel);
}
pub fn sift_rs_jpar_worker_budget(total_budget: u64, nparticipants: u32) -> u64 {
    jpar_worker_budget(total_budget, nparticipants)
}
pub fn sift_rs_jpar_buf_cap(est_build_bytes: u64, total_budget: u64, nparticipants: u32) -> u64 {
    jpar_buf_cap(est_build_bytes, total_budget, nparticipants)
}
