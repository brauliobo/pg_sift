use core::ffi::c_int;
const KEYED_TUPLE_COST: f64 = 2.1;
const KEYED_SAMPLE_KEYS: c_int = 16;
const KEYED_SAMPLE_ENTRIES: f64 = 1024.0;
pub fn sift_rs_dim_sample_params(
    nkeys: c_int,
    cutoff: f64,
    samples_out: &mut c_int,
    limit_out: &mut f64,
) {
    let samples = nkeys.min(KEYED_SAMPLE_KEYS);
    let limit = if nkeys > 0 {
        KEYED_SAMPLE_ENTRIES.min(cutoff * f64::from(samples) / f64::from(nkeys))
    } else {
        0.0
    };

    *samples_out = samples;
    *limit_out = limit;
}
pub fn sift_rs_dim_key_path_cost(
    startup: f64,
    orig_total: f64,
    entries: f64,
    cpu_tuple_cost: f64,
    baserestrict_per_tuple: f64,
    cold: f64,
) -> f64 {
    let cpu = entries * (KEYED_TUPLE_COST * cpu_tuple_cost + baserestrict_per_tuple);
    startup + cpu + cold * (orig_total - startup - cpu).max(0.0)
}
pub fn sift_rs_dim_sample_cutoff(tuples: f64) -> f64 {
    tuples / KEYED_TUPLE_COST
}
#[derive(Debug)]
pub struct SiftRsTableSpecPruneAdjustArgs {
    pub tuples: f64,
    pub granules: f64,
    pub join_range_share: f64,
    pub key_runs: c_int,
    pub key_share: f64,
    pub off_key_sel: f64,
    pub f_prune_io: *mut f64,
    pub rows_io: *mut f64,
}
pub unsafe fn sift_rs_table_spec_prune_adjust(
    SiftRsTableSpecPruneAdjustArgs {
        tuples,
        granules,
        join_range_share,
        key_runs,
        key_share,
        off_key_sel,
        f_prune_io,
        rows_io,
    }: SiftRsTableSpecPruneAdjustArgs,
) {
    let (fp, rows) = unsafe { (&mut *f_prune_io, &mut *rows_io) };
    if join_range_share < 1.0 {
        *fp = (*fp).min(join_range_share);
        *rows = (*rows).min((*fp * tuples).max(1.0));
    }
    if key_runs > 0 {
        let kr_share = (key_share + f64::from(key_runs) / granules).min(1.0);
        *fp = (*fp).min(kr_share);
        *rows = (*rows).min((key_share * off_key_sel * tuples).max(1.0));
    }
}
