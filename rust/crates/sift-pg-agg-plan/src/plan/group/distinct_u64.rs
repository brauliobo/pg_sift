use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::plan::group_distinct_u64::SiftRsDistinctU64;
pub use sift_planner::distinct_u64::{
    DU64_FIRST_CAP, DistinctU64Core, SiftDuPair, SiftDuStats, dedup_into, du64_mix, du64_pair_hash, rehash_entries,
};
pub fn sift_du64_dedup_slice(tab_s: &mut [u64], val_s: &[u64]) -> u32 {
    dedup_into(tab_s, val_s, |&v| v == 0, |&v| v == 0, |a, b| a == b, |&v| du64_mix(v) as usize, |_| {})
}
pub fn sift_du64_rehash(d: &mut [u64], s: &[u64]) {
    rehash_entries(d, s, |&v| v == 0, |&v| du64_mix(v));
}
pub fn sift_du64g_rehash(d: &mut [SiftDuPair], s: &[SiftDuPair]) {
    rehash_entries(d, s, |e| e.gid1 == 0, |e| du64_pair_hash(e.val, e.gid1 - 1));
}
pub fn sift_du64g_dedup_bucket(tab_s: &mut [SiftDuPair], p_s: &mut [SiftDuPair]) -> u32 {
    if tab_s.is_empty() || p_s.is_empty() {
        return 0;
    }
    let mut kept = Vec::with_capacity(p_s.len());
    let out = dedup_into(
        tab_s,
        p_s,
        |_| false,
        |e| e.gid1 == 0,
        |a, b| a.val == b.val && a.gid1 == b.gid1,
        |e| e.h32 as usize,
        |&e| kept.push(e),
    );
    p_s[..kept.len()].copy_from_slice(&kept);
    out
}
pub fn sift_rs_du64_create(budget_bytes: u64) -> Box<SiftRsDistinctU64> {
    Box::new(SiftRsDistinctU64(DistinctU64Core::new(budget_bytes)))
}
pub unsafe extern "C" fn sift_rs_du64_drop(d: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(d.cast::<SiftRsDistinctU64>()) };
}
