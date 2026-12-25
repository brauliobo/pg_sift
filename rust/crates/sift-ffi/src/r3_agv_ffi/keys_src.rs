//! Cost calculations and key-sampling helpers for `dim_keys`, `unique_key`, and `source_rel`.

use core::ffi::c_int;

const KEYED_TUPLE_COST: f64 = 2.1;
const KEYED_SAMPLE_KEYS: c_int = 16;
const KEYED_SAMPLE_ENTRIES: f64 = 1024.0;

/// Computes sample parameters (`samples`, `limit`) for `sample_entries` in `dim_keys`.
///
/// # Safety
/// `samples_out` and `limit_out` must be writable.
pub unsafe extern "C" fn sift_rs_dim_sample_params(
    nkeys: c_int,
    cutoff: f64,
    samples_out: *mut c_int,
    limit_out: *mut f64,
) {
    let samples = nkeys.min(KEYED_SAMPLE_KEYS);
    let limit = if nkeys > 0 {
        KEYED_SAMPLE_ENTRIES.min(cutoff * f64::from(samples) / f64::from(nkeys))
    } else {
        0.0
    };
    // SAFETY: caller provides writable pointers.
    unsafe {
        *samples_out = samples;
        *limit_out = limit;
    }
}

/// Computes total index-path cost adjusted by cold-share for `dim_keys` (`key_path`).
pub extern "C" fn sift_rs_dim_key_path_cost(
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

/// Computes entry cutoff `tuples / KEYED_TUPLE_COST` for `sampled_key_path`.
pub extern "C" fn sift_rs_dim_sample_cutoff(tuples: f64) -> f64 {
    tuples / KEYED_TUPLE_COST
}

/// Adjusts `f_prune` and `rows` for `sift_agg_table_spec_cost` (`source_rel`).
///
/// # Safety
/// `f_prune_io` and `rows_io` must be writable.
pub unsafe extern "C" fn sift_rs_table_spec_prune_adjust(
    tuples: f64,
    granules: f64,
    join_range_share: f64,
    key_runs: c_int,
    key_share: f64,
    off_key_sel: f64,
    f_prune_io: *mut f64,
    rows_io: *mut f64,
) {
    // SAFETY: caller provides writable `f_prune_io` and `rows_io`.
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
