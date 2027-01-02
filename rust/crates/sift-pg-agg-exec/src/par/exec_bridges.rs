use sift_agg_exec::par::exec::{UnitZoneEntry, reduce_unit_zones, sort_and_reindex_stream_units};
pub fn sift_rs_par_reduce_unit_zones(zones: &[UnitZoneEntry], desc: bool, nulls_first: bool) -> Option<i64> {
    reduce_unit_zones(zones, desc, nulls_first)
}
pub fn sift_rs_par_sort_stream_units(src: &[u8], dst: &mut [u8], stride: usize, nrefs: u64, desc: bool) {
    let n = nrefs as usize;
    let total = n.saturating_mul(stride);
    if total == 0 {
        return;
    }
    sort_and_reindex_stream_units(&src[..total], &mut dst[..total], stride, n, desc);
}
