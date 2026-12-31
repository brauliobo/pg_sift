use sift_agg_exec::par::exec::{UnitZoneEntry, reduce_unit_zones, sort_and_reindex_stream_units};
pub unsafe fn sift_rs_par_reduce_unit_zones(
    zones: &[UnitZoneEntry],

    desc: bool,
    nulls_first: bool,
    best_out: *mut i64,
) -> bool {
    unsafe {
        let entries = zones;
        let Some(best) = reduce_unit_zones(entries, desc, nulls_first) else {
            return false;
        };
        sift_pg_base::guard::write_opt(best_out, best);
        true
    }
}
pub unsafe fn sift_rs_par_sort_stream_units(src: *const u8, dst: *mut u8, stride: usize, nrefs: u64, desc: bool) {
    let n = nrefs as usize;
    let total = n.saturating_mul(stride);
    if src.is_null() || dst.is_null() || total == 0 {
        return;
    }
    let (s, d) = unsafe { (crate::guard::opt_slice(src, total), crate::guard::opt_slice_mut(dst, total)) };
    sort_and_reindex_stream_units(s, d, stride, n, desc);
}
