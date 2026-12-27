use crate::plan::common::{c_slice, c_slice_mut};
use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::plan::group_distinct_u64::SiftRsDistinctU64;
pub use sift_planner::distinct_u64::{
    DU64_FIRST_CAP, DistinctU64Core, SiftDuPair, SiftDuStats, dedup_into, du64_mix, du64_pair_hash,
    rehash_entries,
};
pub unsafe extern "C" fn sift_du64_dedup_slice(
    tab: *mut u64,
    cap: u64,
    vals: *const u64,
    n: u32,
) -> u32 {
    let (tab_s, val_s) = unsafe { (c_slice_mut(tab, cap as usize), c_slice(vals, n as usize)) };
    dedup_into(
        tab_s,
        val_s,
        |&v| v == 0,
        |&v| v == 0,
        |a, b| a == b,
        |&v| du64_mix(v) as usize,
        |_| {},
    )
}
pub unsafe extern "C" fn sift_du64_rehash(dst: *mut u64, dcap: u64, src: *const u64, scap: u64) {
    let (d, s) = unsafe { (c_slice_mut(dst, dcap as usize), c_slice(src, scap as usize)) };
    rehash_entries(d, s, |&v| v == 0, |&v| du64_mix(v));
}
pub unsafe extern "C" fn sift_du64g_rehash(
    dst: *mut SiftDuPair,
    dcap: u64,
    src: *const SiftDuPair,
    scap: u64,
) {
    let (d, s) = unsafe { (c_slice_mut(dst, dcap as usize), c_slice(src, scap as usize)) };
    rehash_entries(d, s, |e| e.gid1 == 0, |e| du64_pair_hash(e.val, e.gid1 - 1));
}
pub unsafe extern "C" fn sift_du64g_dedup_bucket(
    tab: *mut SiftDuPair,
    cap: u64,
    p: *mut SiftDuPair,
    n: u32,
) -> u32 {
    let (tab_s, p_s) = unsafe { (c_slice_mut(tab, cap as usize), c_slice_mut(p, n as usize)) };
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
pub extern "C" fn sift_rs_du64_create(budget_bytes: u64) -> *mut SiftRsDistinctU64 {
    Box::into_raw(Box::new(SiftRsDistinctU64(DistinctU64Core::new(
        budget_bytes,
    ))))
}
pub unsafe extern "C" fn sift_rs_du64_drop(d: *mut c_void) {
    if !d.is_null() {
        unsafe { drop(Box::from_raw(d.cast::<SiftRsDistinctU64>())) };
    }
}
pub unsafe extern "C" fn sift_rs_du64_add(
    d: *mut SiftRsDistinctU64,
    vals: *const u64,
    n: u32,
) -> u32 {
    unsafe {
        let (Some(set), s) = (d.as_mut(), c_slice(vals, n as usize)) else {
            return 0;
        };
        set.0.add_batch(s)
    }
}
pub unsafe extern "C" fn sift_rs_du64_count(d: *const SiftRsDistinctU64) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |s| s.0.count())
}
pub unsafe extern "C" fn sift_rs_du64_bytes(d: *const SiftRsDistinctU64) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes())
}
pub unsafe extern "C" fn sift_rs_du64_bytes_after(d: *const SiftRsDistinctU64, more: u32) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes_after(more))
}
pub unsafe extern "C" fn sift_rs_du64_iter_next(
    d: *const SiftRsDistinctU64,
    cursor: *mut u64,
    val_out: *mut u64,
) -> bool {
    unsafe {
        let (Some(set), Some(cur), Some(out)) = (d.as_ref(), cursor.as_mut(), val_out.as_mut())
        else {
            return false;
        };
        if let Some(v) = set.0.iter_next(cur) {
            *out = v;
            true
        } else {
            false
        }
    }
}
