//! C-ABI FFI for analytical cost, pricing, read, and cardinality helpers
//! backed by `sift-cost`.

use core::slice;

use sift_cost::{
    agg_scan_cost_exact, block_share_exact, cached_probe_cost_exact, card_modulo_groups,
    card_mstats_pg_fresh, card_real_pred_bound, card_rel_should_apply, card_shape_prune_factor,
    clause_share_exact, collate_ops_exact, dim_seq_cost_exact, dim_size_exceeds_fact,
    distinct_sort_cost, fetch_cost_exact, granule_new_share, group_spill_cost_exact,
    image_bytes_exact, in_test_ops_exact, key_pg_ndv, key_skew, key_top_excess, lookup_keys_guess,
    lookups_guess, native_btree_read_cost_exact, open_cost_exact, parts_open_cost_exact,
    pg_qual_rows_cost_exact, plan_cached_probe_cost_exact, preagg_scale_exact, rel_read_cost_exact,
    scale_discount_exact, scan_inputs_exact, tid_share_exact, topk_offset_cost,
    two_dim_floor_extra, two_shared_savings, var_clustered,
};
use sift_plan_ir::{PgColStatIr, PgCostParams};

use crate::agg::plan::abi::ir::SiftRsPgCostParams;
use crate::agg::plan::cost::model::SiftCostInputs;

#[inline]
unsafe fn read_params(p: *const SiftRsPgCostParams) -> PgCostParams {
    // SAFETY: caller passes null or a valid `SiftRsPgCostParams` pointer.
    unsafe { p.as_ref() }
        .copied()
        .map(PgCostParams::from)
        .unwrap_or_default()
}

/// Computes hash-group spill cost and required bytes (`src/agg/cost/spill.c`).
///
/// # Safety
/// `params` and `need_bytes_out` must be valid pointers or null.
pub unsafe extern "C" fn sift_rs_f6_group_spill_cost(
    nkeys: i32,
    naggs: i32,
    slot64_bytes: usize,
    acc_bytes: usize,
    eff_groups: f64,
    rows: f64,
    budget_bytes: f64,
    params: *const SiftRsPgCostParams,
    need_bytes_out: *mut f64,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    let (cost, need) = group_spill_cost_exact(
        nkeys,
        naggs,
        slot64_bytes,
        acc_bytes,
        eff_groups,
        rows,
        budget_bytes,
        &p,
    );
    // SAFETY: `need_bytes_out` is null-checked before writing.
    if let Some(out) = unsafe { need_bytes_out.as_mut() } {
        *out = need;
    }
    cost
}

/// Computes `sift_agg_scan_cost` (`src/agg/cost/cost.c`).
///
/// # Safety
/// Pointer parameters must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_agg_scan_cost(
    open: f64,
    qual_row: f64,
    tuples: f64,
    rows: f64,
    pages: f64,
    f_prune: f64,
    row_frac: f64,
    groups: f64,
    f_join: f64,
    ncols_read: i32,
    natts: i32,
    params: *const SiftRsPgCostParams,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    let pair = agg_scan_cost_exact(
        open, qual_row, tuples, rows, pages, f_prune, row_frac, groups, f_join, ncols_read, natts,
        &p,
    );
    // SAFETY: output pointers are null-checked before writing.
    if let Some(s) = unsafe { startup_out.as_mut() } {
        *s = pair.startup;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(t) = unsafe { total_out.as_mut() } {
        *t = pair.total;
    }
}

/// Computes `sift_agg_topk_offset_cost` (`src/agg/cost/cost.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_topk_offset_cost(
    n: f64,
    k: f64,
    page: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    topk_offset_cost(n, k, page, &p)
}

/// Computes single-aggregate distinct sort cost (`src/agg/cost/cost.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_distinct_sort_cost(
    group_rows: f64,
    filter_sel: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    distinct_sort_cost(group_rows, filter_sel, &p)
}

/// Computes open cost ops (`src/agg/cost/cost.c`).
pub extern "C" fn sift_rs_f6_open_cost(
    cached: bool,
    is_map_each: bool,
    cpu_operator_cost: f64,
) -> f64 {
    open_cost_exact(cached, is_map_each, cpu_operator_cost)
}

/// Computes `sift_agg_key_pg_ndv` (`src/agg/cost/cost.c`).
pub extern "C" fn sift_rs_f6_key_pg_ndv(stadistinct: f64, rows: f64) -> f64 {
    key_pg_ndv(stadistinct, rows)
}

/// Computes `sift_agg_two_shared_savings` (`src/agg/cost/cost.c`).
///
/// # Safety
/// `own_costs` must be valid for `n` elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_two_shared_savings(own_costs: *const f64, n: u32) -> f64 {
    if own_costs.is_null() || n <= 1 {
        return 0.0;
    }
    // SAFETY: caller guarantees `own_costs` points to `n` valid `f64` elements.
    let s = unsafe { slice::from_raw_parts(own_costs, n as usize) };
    two_shared_savings(s)
}

/// Computes extra unindexed dimension floor cost (`src/agg/cost/cost.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_two_dim_floor_extra(
    parent_pages: f64,
    parent_tuples: f64,
    child_total: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    two_dim_floor_extra(parent_pages, parent_tuples, child_total, &p)
}

/// Computes `sift_agg_lookup_keys_guess` (`src/agg/cost/lookup_guess.c`).
pub extern "C" fn sift_rs_f6_lookup_keys_guess(
    has_stat: bool,
    is_default: bool,
    ndistinct: f64,
    lookup_rows: f64,
    lookup_counted: bool,
    has_corr_cap: bool,
    corr_cap: f64,
) -> f64 {
    let stat = if has_stat {
        Some(PgColStatIr {
            is_default,
            ndistinct,
            ..PgColStatIr::default()
        })
    } else {
        None
    };
    let cap = if has_corr_cap { Some(corr_cap) } else { None };
    lookup_keys_guess(stat.as_ref(), lookup_rows, lookup_counted, cap)
}

/// Computes `sift_agg_lookups_guess` (`src/agg/cost/lookup_guess.c`).
///
/// # Safety
/// `atts` and `per_dim` must point to `n` valid elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_lookups_guess(
    atts: *const i16,
    per_dim: *const f64,
    n: u32,
    fact_rows: f64,
    input_rows: f64,
) -> f64 {
    if atts.is_null() || per_dim.is_null() || n == 0 {
        return 1.0;
    }
    // SAFETY: caller guarantees `atts` and `per_dim` have `n` elements.
    let a = unsafe { slice::from_raw_parts(atts, n as usize) };
    // SAFETY: caller guarantees `per_dim` has `n` elements.
    let g = unsafe { slice::from_raw_parts(per_dim, n as usize) };
    lookups_guess(a, g, fact_rows, input_rows)
}

/// Computes `sift_agg_key_skew` (`src/agg/cost/price.c`).
///
/// # Safety
/// `mcv_freqs` must point to `n_mcv` valid `f32` elements when `n_mcv > 0`.
pub unsafe extern "C" fn sift_rs_f6_key_skew(
    ndistinct: f64,
    null_frac: f64,
    mcv_freqs: *const f32,
    n_mcv: u32,
) -> f64 {
    if mcv_freqs.is_null() || n_mcv == 0 {
        return 1.0;
    }
    // SAFETY: caller guarantees `mcv_freqs` has `n_mcv` elements.
    let raw = unsafe { slice::from_raw_parts(mcv_freqs, n_mcv as usize) };
    let stat = PgColStatIr {
        is_default: false,
        ndistinct,
        null_frac,
        mcv_freqs: raw.iter().map(|&f| f64::from(f)).collect(),
        ..PgColStatIr::default()
    };
    key_skew(&stat)
}

/// Computes `sift_agg_key_top_excess` (`src/agg/cost/price.c`).
///
/// # Safety
/// `mcv_freqs` must point to `n_mcv` valid `f32` elements when `n_mcv > 0`.
pub unsafe extern "C" fn sift_rs_f6_key_top_excess(
    ndistinct: f64,
    null_frac: f64,
    mcv_freqs: *const f32,
    n_mcv: u32,
    keys: f64,
    share: f64,
) -> f64 {
    if mcv_freqs.is_null() || n_mcv == 0 {
        return 0.0;
    }
    // SAFETY: caller guarantees `mcv_freqs` has `n_mcv` elements.
    let raw = unsafe { slice::from_raw_parts(mcv_freqs, n_mcv as usize) };
    let stat = PgColStatIr {
        is_default: false,
        ndistinct,
        null_frac,
        mcv_freqs: raw.iter().map(|&f| f64::from(f)).collect(),
        ..PgColStatIr::default()
    };
    key_top_excess(&stat, keys, share)
}

/// Computes `sift_agg_var_clustered` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_var_clustered(corr: f64, is_lead: bool) -> f64 {
    var_clustered(corr, is_lead)
}

/// Computes `clause_share` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_clause_share(sel: f64, corr: f64, granule_rows: f64) -> f64 {
    clause_share_exact(sel, corr, granule_rows)
}

/// Computes `tid_share` (`src/agg/cost/price.c`).
///
/// # Safety
/// `tid_mins` and `tid_maxs` must point to `n` valid elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_tid_share(
    tid_mins: *const u64,
    tid_maxs: *const u64,
    n: u32,
    lo: u64,
    hi: u64,
) -> f64 {
    if tid_mins.is_null() || tid_maxs.is_null() || n == 0 {
        return -1.0;
    }
    // SAFETY: caller guarantees `tid_mins` and `tid_maxs` have `n` elements.
    let mins = unsafe { slice::from_raw_parts(tid_mins, n as usize) };
    // SAFETY: caller guarantees `tid_maxs` has `n` elements.
    let maxs = unsafe { slice::from_raw_parts(tid_maxs, n as usize) };
    tid_share_exact(mins, maxs, lo, hi)
}

/// Computes `block_share` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_block_share(
    nblocks: f64,
    lo: u64,
    hi: u64,
    has_lead_att: bool,
    granule_rows: f64,
) -> f64 {
    block_share_exact(nblocks, lo, hi, has_lead_att, granule_rows)
}

/// Computes `image_bytes` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_image_bytes(
    stadistinct: f64,
    stawidth: f64,
    total_live_rows: f64,
    total_granules: f64,
) -> f64 {
    image_bytes_exact(stadistinct, stawidth, total_live_rows, total_granules)
}

/// Computes `granule_new_share` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_granule_new_share(ndv: f64, granule_rows: f64) -> f64 {
    granule_new_share(ndv, granule_rows)
}

/// Computes `in_test_ops` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_in_test_ops(
    n: f64,
    has_col: bool,
    min_i64: i64,
    max_i64: i64,
    zone_overlap_ratio: f64,
    total_granules: f64,
) -> f64 {
    in_test_ops_exact(
        n,
        has_col,
        min_i64,
        max_i64,
        zone_overlap_ratio,
        total_granules,
    )
}

/// Computes `open_parts_cost` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_parts_open_cost(
    base: f64,
    parts: f64,
    table_rows: f64,
    granule_rows: f64,
    cpu_operator_cost: f64,
) -> f64 {
    parts_open_cost_exact(base, parts, table_rows, granule_rows, cpu_operator_cost)
}

/// Computes `preagg_scale` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_preagg_scale(answered: f64, g_cells: f64, g_rows: f64) -> f64 {
    preagg_scale_exact(answered, g_cells, g_rows)
}

/// Computes `scan_inputs` (`src/agg/cost/price.c`).
///
/// # Safety
/// `params` and `out` must be valid pointers or null.
pub unsafe extern "C" fn sift_rs_f6_scan_inputs(
    table_rows: f64,
    f_prune: f64,
    surv: f64,
    filter_row: f64,
    measure_row: f64,
    filter_io_row: f64,
    measure_io_row: f64,
    pages: f64,
    params: *const SiftRsPgCostParams,
    out: *mut SiftCostInputs,
) {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    let ci = scan_inputs_exact(
        table_rows,
        f_prune,
        surv,
        filter_row,
        measure_row,
        filter_io_row,
        measure_io_row,
        pages,
        &p,
    );
    // SAFETY: `out` is null-checked before writing.
    if let Some(dst) = unsafe { out.as_mut() } {
        *dst = SiftCostInputs {
            g_eff: ci.g_eff,
            b_dec: ci.b_dec,
            b_io: ci.b_io,
            n_groups: ci.n_groups,
            f_join: ci.f_join,
            r_bw_cpu: ci.r_bw_cpu,
            f_cold: ci.f_cold,
            n_ship: ci.n_ship,
            qual_row: ci.qual_row,
        };
    }
}

/// Computes `pg_qual_rows_cost` (`src/agg/cost/price.c`).
pub extern "C" fn sift_rs_f6_pg_qual_rows_cost(
    sel: f64,
    pg_sel: f64,
    ops: f64,
    cpu_operator_cost: f64,
) -> f64 {
    pg_qual_rows_cost_exact(sel, pg_sel, ops, cpu_operator_cost)
}

/// Computes `sift_agg_fetch_cost` (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_fetch_cost(
    is_table: bool,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    fetch_cost_exact(is_table, &p)
}

/// Computes `sift_agg_rel_read_cost` (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_rel_read_cost(
    pages: f64,
    spc_seq: f64,
    restrict_startup: f64,
    tuples: f64,
    restrict_per_tuple: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    rel_read_cost_exact(
        pages,
        spc_seq,
        restrict_startup,
        tuples,
        restrict_per_tuple,
        &p,
    )
}

/// Computes `scale_discount` (`src/agg/cost/read.c`).
pub extern "C" fn sift_rs_f6_scale_discount(total: f64, sum: f64, disc: f64) -> f64 {
    scale_discount_exact(total, sum, disc)
}

/// Computes `collate_ops` (`src/agg/cost/read.c`).
pub extern "C" fn sift_rs_f6_collate_ops(non_c_coll: bool, tuples: f64) -> f64 {
    collate_ops_exact(non_c_coll, tuples)
}

/// Computes `cached_probe_cost` (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_cached_probe_cost(
    pages: f64,
    rows: f64,
    descents: f64,
    raw_cost: f64,
    extra_ops: f64,
    per_row_qual: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    cached_probe_cost_exact(pages, rows, descents, raw_cost, extra_ops, per_row_qual, &p)
}

/// Computes `native_btree_read_cost` (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_native_btree_read_cost(
    best: f64,
    rows: f64,
    rel_pages: f64,
    pages_fetched: f64,
    spc_random: f64,
    extra_ops: f64,
    per_row_qual: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    native_btree_read_cost_exact(
        best,
        rows,
        rel_pages,
        pages_fetched,
        spc_random,
        extra_ops,
        per_row_qual,
        &p,
    )
}

/// Checks whether a dimension exceeds the fact size threshold (`src/agg/cost/read.c`).
pub extern "C" fn sift_rs_f6_dim_size_exceeds_fact(
    rel_pages: f64,
    rel_tuples: f64,
    fact_pages: f64,
    fact_tuples: f64,
    rel_scannable: bool,
) -> bool {
    dim_size_exceeds_fact(
        rel_pages,
        rel_tuples,
        fact_pages,
        fact_tuples,
        rel_scannable,
    )
}

/// Computes discounted sequential-scan dimension price (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_dim_seq_cost(
    total_cost: f64,
    startup_cost: f64,
    tuples: f64,
    per_tuple: f64,
    pages: f64,
    spc_seq: f64,
    div: f64,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    dim_seq_cost_exact(
        total_cost,
        startup_cost,
        tuples,
        per_tuple,
        pages,
        spc_seq,
        div,
        &p,
    )
}

/// Computes finished-plan cached probe run cost (`src/agg/cost/read.c`).
///
/// # Safety
/// `params` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_plan_cached_probe_cost(
    pages: f64,
    fetch_rows: f64,
    scan_total: f64,
    per_row_qual: f64,
    reltuples: f64,
    spc_random: f64,
    is_wrapped: bool,
    params: *const SiftRsPgCostParams,
) -> f64 {
    // SAFETY: `params` is checked inside `read_params`.
    let p = unsafe { read_params(params) };
    plan_cached_probe_cost_exact(
        pages,
        fetch_rows,
        scan_total,
        per_row_qual,
        reltuples,
        spc_random,
        is_wrapped,
        &p,
    )
}

/// Converts a float/numeric comparison against an integer leaf (`src/agg/cost/card.c`).
///
/// # Safety
/// Output pointers must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_card_real_pred_bound(
    c: f64,
    op_code: u8,
    flipped: bool,
    adj_op_out: *mut u8,
    bound_out: *mut i64,
    flipped_out: *mut bool,
) -> bool {
    let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, flipped) else {
        return false;
    };
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { adj_op_out.as_mut() } {
        *o = adj_op;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(b) = unsafe { bound_out.as_mut() } {
        *b = bound;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(f) = unsafe { flipped_out.as_mut() } {
        *f = keep_flip;
    }
    true
}

/// Checks whether a card estimate should replace `rel->rows` (`src/agg/cost/card.c`).
pub extern "C" fn sift_rs_f6_card_rel_should_apply(
    confidence: f64,
    exact_zero: bool,
    rel_tuples: f64,
    npreds: u32,
    rel_rows: f64,
    est_rows: f64,
) -> bool {
    card_rel_should_apply(
        confidence, exact_zero, rel_tuples, npreds, rel_rows, est_rows,
    )
}

/// Computes shape-based granule prune factor (`src/agg/cost/card.c`).
pub extern "C" fn sift_rs_f6_card_shape_prune_factor(
    sel: f64,
    zone_overlap_ratio: f64,
    total_granules: f64,
) -> f64 {
    card_shape_prune_factor(sel, zone_overlap_ratio, total_granules)
}

/// Computes modulo-key distinct groups cap (`src/agg/cost/card.c`).
pub extern "C" fn sift_rs_f6_card_modulo_groups(
    values: f64,
    rows: f64,
    has_range: bool,
    min_i64: i64,
    divisor: i64,
) -> f64 {
    card_modulo_groups(values, rows, has_range, min_i64, divisor)
}

/// Checks whether PG statistics are fresh enough for multi-key groups (`src/agg/cost/card.c`).
///
/// # Safety
/// `d_est` and `pg_est` must point to `n` valid elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_card_mstats_pg_fresh(
    rel_tuples: f64,
    total_live_rows: u64,
    d_est: *const f64,
    pg_est: *const f64,
    n: u32,
) -> bool {
    if d_est.is_null() || pg_est.is_null() || n == 0 {
        return false;
    }
    // SAFETY: caller guarantees `d_est` has `n` elements.
    let d = unsafe { slice::from_raw_parts(d_est, n as usize) };
    // SAFETY: caller guarantees `pg_est` has `n` elements.
    let p = unsafe { slice::from_raw_parts(pg_est, n as usize) };
    card_mstats_pg_fresh(rel_tuples, total_live_rows, d, p)
}
