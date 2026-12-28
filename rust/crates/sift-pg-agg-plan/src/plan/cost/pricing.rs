use crate::plan::abi::ir::SiftRsPgCostParams;
use core::slice;
use sift_cost::{
    AggScanCostExactArgs, GroupSpillCostExactArgs, agg_scan_cost_exact, block_share_exact,
    card_modulo_groups, card_mstats_pg_fresh, card_real_pred_bound, card_rel_should_apply,
    card_shape_prune_factor, clause_share_exact, dim_size_exceeds_fact, group_spill_cost_exact,
    in_test_ops_exact, key_pg_ndv, key_skew, key_top_excess, lookup_keys_guess, lookups_guess,
    parts_open_cost_exact, preagg_scale_exact, tid_share_exact, two_shared_savings,
};
use sift_plan_ir::{PgColStatIr, PgCostParams};
#[inline]
unsafe fn read_params(p: *const SiftRsPgCostParams) -> PgCostParams {
    unsafe { p.as_ref() }
        .copied()
        .map(PgCostParams::from)
        .unwrap_or_default()
}
#[derive(Debug)]
pub struct SiftRsF6GroupSpillCostArgs {
    pub nkeys: i32,
    pub naggs: i32,
    pub slot64_bytes: usize,
    pub acc_bytes: usize,
    pub eff_groups: f64,
    pub rows: f64,
    pub budget_bytes: f64,
    pub params: *const SiftRsPgCostParams,
    pub need_bytes_out: *mut f64,
}
pub unsafe fn sift_rs_f6_group_spill_cost(
    SiftRsF6GroupSpillCostArgs {
        nkeys,
        naggs,
        slot64_bytes,
        acc_bytes,
        eff_groups,
        rows,
        budget_bytes,
        params,
        need_bytes_out,
    }: SiftRsF6GroupSpillCostArgs,
) -> f64 {
    unsafe {
        let p = read_params(params);
        let (cost, need) = group_spill_cost_exact(GroupSpillCostExactArgs {
            nkeys,
            naggs,
            slot64_bytes,
            acc_bytes,
            eff_groups,
            rows,
            budget_bytes,
            params: &p,
        });
        if let Some(out) = need_bytes_out.as_mut() {
            *out = need;
        }
        cost
    }
}
#[derive(Debug)]
pub struct SiftRsF6AggScanCostArgs {
    pub open: f64,
    pub qual_row: f64,
    pub tuples: f64,
    pub rows: f64,
    pub pages: f64,
    pub f_prune: f64,
    pub row_frac: f64,
    pub groups: f64,
    pub f_join: f64,
    pub ncols_read: i32,
    pub natts: i32,
    pub params: *const SiftRsPgCostParams,
    pub startup_out: *mut f64,
    pub total_out: *mut f64,
}
pub unsafe fn sift_rs_f6_agg_scan_cost(
    SiftRsF6AggScanCostArgs {
        open,
        qual_row,
        tuples,
        rows,
        pages,
        f_prune,
        row_frac,
        groups,
        f_join,
        ncols_read,
        natts,
        params,
        startup_out,
        total_out,
    }: SiftRsF6AggScanCostArgs,
) {
    unsafe {
        let p = read_params(params);
        let pair = agg_scan_cost_exact(AggScanCostExactArgs {
            open,
            qual_row,
            tuples,
            rows,
            pages,
            f_prune,
            row_frac,
            groups,
            f_join,
            ncols_read,
            natts,
            params: &p,
        });
        if let Some(s) = startup_out.as_mut() {
            *s = pair.startup;
        }
        if let Some(t) = total_out.as_mut() {
            *t = pair.total;
        }
    }
}
pub fn sift_rs_f6_key_pg_ndv(stadistinct: f64, rows: f64) -> f64 {
    key_pg_ndv(stadistinct, rows)
}
pub unsafe fn sift_rs_f6_two_shared_savings(own_costs: *const f64, n: u32) -> f64 {
    if own_costs.is_null() || n <= 1 {
        return 0.0;
    }
    let s = unsafe { slice::from_raw_parts(own_costs, n as usize) };
    two_shared_savings(s)
}
pub fn sift_rs_f6_lookup_keys_guess(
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
pub fn sift_rs_f6_lookups_guess(
    atts: &[i16],
    per_dim: &[f64],
    n: u32,
    fact_rows: f64,
    input_rows: f64,
) -> f64 {
    if atts.is_empty() || per_dim.is_empty() || n == 0 {
        return 1.0;
    }
    let (a, g) = (atts, per_dim);
    lookups_guess(a, g, fact_rows, input_rows)
}
pub unsafe fn sift_rs_f6_key_skew(
    ndistinct: f64,
    null_frac: f64,
    mcv_freqs: *const f32,
    n_mcv: u32,
) -> f64 {
    if mcv_freqs.is_null() || n_mcv == 0 {
        return 1.0;
    }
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
pub unsafe fn sift_rs_f6_key_top_excess(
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
pub fn sift_rs_f6_clause_share(sel: f64, corr: f64, granule_rows: f64) -> f64 {
    clause_share_exact(sel, corr, granule_rows)
}
pub fn sift_rs_f6_tid_share(tid_mins: &[u64], tid_maxs: &[u64], n: u32, lo: u64, hi: u64) -> f64 {
    if tid_mins.is_empty() || tid_maxs.is_empty() || n == 0 {
        return -1.0;
    }
    let (mins, maxs) = (tid_mins, tid_maxs);
    tid_share_exact(mins, maxs, lo, hi)
}
pub fn sift_rs_f6_block_share(
    nblocks: f64,
    lo: u64,
    hi: u64,
    has_lead_att: bool,
    granule_rows: f64,
) -> f64 {
    block_share_exact(nblocks, lo, hi, has_lead_att, granule_rows)
}
pub fn sift_rs_f6_in_test_ops(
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
pub fn sift_rs_f6_parts_open_cost(
    base: f64,
    parts: f64,
    table_rows: f64,
    granule_rows: f64,
    cpu_operator_cost: f64,
) -> f64 {
    parts_open_cost_exact(base, parts, table_rows, granule_rows, cpu_operator_cost)
}
pub fn sift_rs_f6_preagg_scale(answered: f64, g_cells: f64, g_rows: f64) -> f64 {
    preagg_scale_exact(answered, g_cells, g_rows)
}
pub fn sift_rs_f6_dim_size_exceeds_fact(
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
pub unsafe fn sift_rs_f6_card_real_pred_bound(
    c: f64,
    op_code: u8,
    swapped: bool,
    adj_op_out: *mut u8,
    bound_out: *mut i64,
    swapped_out: *mut bool,
) -> bool {
    unsafe {
        let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, swapped) else {
            return false;
        };
        if let Some(o) = adj_op_out.as_mut() {
            *o = adj_op;
        }
        if let Some(b) = bound_out.as_mut() {
            *b = bound;
        }
        if let Some(f) = swapped_out.as_mut() {
            *f = keep_flip;
        }
        true
    }
}
pub fn sift_rs_f6_card_rel_should_apply(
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
pub fn sift_rs_f6_card_shape_prune_factor(
    sel: f64,
    zone_overlap_ratio: f64,
    total_granules: f64,
) -> f64 {
    card_shape_prune_factor(sel, zone_overlap_ratio, total_granules)
}
pub fn sift_rs_f6_card_modulo_groups(
    values: f64,
    rows: f64,
    has_range: bool,
    min_i64: i64,
    divisor: i64,
) -> f64 {
    card_modulo_groups(values, rows, has_range, min_i64, divisor)
}
pub fn sift_rs_f6_card_mstats_pg_fresh(
    rel_tuples: f64,
    total_live_rows: u64,
    d_est: &[f64],
    pg_est: &[f64],
    n: u32,
) -> bool {
    if d_est.is_empty() || pg_est.is_empty() || n == 0 {
        return false;
    }
    let (d, p) = (d_est, pg_est);
    card_mstats_pg_fresh(rel_tuples, total_live_rows, d, p)
}
