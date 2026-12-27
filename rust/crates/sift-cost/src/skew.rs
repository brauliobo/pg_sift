//! Key skew (`nd * sum(freq^2)`), top-excess, lookup geometric-mean guess,
//! clustered correlation pruning, and `QueryIr -> CardQuery` lowering.

use sift_plan_ir::PgColStatIr;

pub(crate) const CORR_CLUSTERED: f64 = 0.7;

/// Computes key skew `max(nd * sum(freq^2), 1.0)` including uniform tail
/// (`sift_agg_key_skew` in `src/agg/cost/price.c`).
pub fn key_skew(stat: &PgColStatIr) -> f64 {
    if stat.is_default || stat.mcv_freqs.is_empty() || stat.ndistinct <= 0.0 {
        return 1.0;
    }
    let nd = stat.ndistinct;
    let mut left = (1.0 - stat.null_frac).max(0.0);
    let mut sq = 0.0;
    for &f in &stat.mcv_freqs {
        sq += f * f;
        left -= f;
    }
    let n_mcv = stat.mcv_freqs.len() as f64;
    if left > 0.0 && nd > n_mcv {
        sq += left * left / (nd - n_mcv);
    }
    (nd * sq).max(1.0)
}

/// Computes excess mass held by the top `keys` distinct values over a uniform
/// `share` (`sift_agg_key_top_excess`).
pub fn key_top_excess(stat: &PgColStatIr, keys: f64, share: f64) -> f64 {
    if keys <= 0.0 || stat.is_default || stat.mcv_freqs.is_empty() || stat.ndistinct <= 0.0 {
        return 0.0;
    }
    let nd = stat.ndistinct;
    let mut left = (1.0 - stat.null_frac).max(0.0);
    let mean = left * share.min(1.0);
    let mut top = 0.0;
    for (i, &f) in stat.mcv_freqs.iter().enumerate() {
        top += f * (keys - (i as f64)).clamp(0.0, 1.0);
        left -= f;
    }
    let n_mcv = stat.mcv_freqs.len() as f64;
    if keys > n_mcv && left > 0.0 && nd > n_mcv {
        top += left * (keys - n_mcv).min(nd - n_mcv) / (nd - n_mcv);
    }
    (top - mean).max(0.0)
}

/// Geometric-mean key-count multiplier for an uncounted or correlated-join lookup
/// (`sift_agg_lookup_keys_guess` in `src/agg/cost/lookup_guess.c`).
pub fn lookup_keys_guess(
    fact_col_stat: Option<&PgColStatIr>,
    lookup_rows: f64,
    lookup_counted: bool,
    correlated_join_cap: Option<f64>,
) -> f64 {
    let rows = lookup_rows.max(1.0);
    let corr_under = correlated_join_cap.is_some_and(|cap| cap > rows);
    if !corr_under && lookup_counted {
        return 1.0;
    }
    let Some(st) = fact_col_stat.filter(|s| !s.is_default && s.ndistinct > 0.0) else {
        return match correlated_join_cap {
            Some(cap) if corr_under => cap / rows,
            _ => 1.0,
        };
    };
    let mut est = (st.ndistinct * rows).max(1.0).sqrt();
    if let Some(cap) = correlated_join_cap
        && corr_under
    {
        est = est.min(cap);
    }
    (est / rows).max(1.0)
}

/// Combined lookup multiplier across multiple star dimensions, taking max per
/// shared fact attribute and capping by `fact_rows / input_rows` (`sift_agg_lookups_guess`).
pub fn lookups_guess(
    fact_atts: &[i16],
    per_dim_guess: &[f64],
    fact_rows: f64,
    input_rows: f64,
) -> f64 {
    let mut factor = 1.0;
    for (d, &att) in fact_atts.iter().enumerate() {
        let mut most = per_dim_guess.get(d).copied().unwrap_or(1.0);
        let mut first = true;
        for (e, &other_att) in fact_atts.iter().enumerate() {
            if e != d && other_att == att {
                if e < d {
                    first = false;
                }
                most = most.max(per_dim_guess.get(e).copied().unwrap_or(1.0));
            }
        }
        if first {
            factor *= most;
        }
    }
    factor.min((fact_rows / input_rows.max(1.0)).max(1.0))
}

/// Linear cluster weight in `[0, 1]` from `|correlation|` above `0.7` (`sift_agg_var_clustered`).
#[inline]
pub fn var_clustered(correlation: f64, is_lead_att: bool) -> f64 {
    if is_lead_att {
        return 1.0;
    }
    ((correlation.abs() - CORR_CLUSTERED) / (1.0 - CORR_CLUSTERED)).clamp(0.0, 1.0)
}
