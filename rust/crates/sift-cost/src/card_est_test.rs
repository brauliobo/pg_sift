//! Pure-Rust harness for `sift._test_card_est` (`src/agg/ext.h`).
//!
//! Folds synthetic 4-column tables (3 int8 columns + 1 jsonb key-presence column)
//! into `CardStatsView`, parses the `;`-separated predicate specification, and
//! runs `card_estimate`.

use crate::card_est::card_estimate;
use crate::card_stats::{
    CARD_HIST_BUCKETS, CARD_MAX_PREDS, CARD_MCV_MAX, CSTAT_HAS_HIST, CSTAT_HAS_KEY_PRESENT,
    CSTAT_HAS_MCV, CSTAT_HAS_NDV, CSTAT_HAS_RANGE, CSTAT_HIST_REST, CZONE_KEY_ALL, CZONE_KEY_NONE,
    CardEst, CardMcv, CardPartition, CardPred, CardPredKind, CardQuery, CardScopeRoot,
    CardStatsView, CardZone, ColCardStats, SampleGranule, card_ndv,
};

const TEST_NCOLS: usize = 4;
const TEST_SAMPLE_MAX: usize = 64;

/// Output of `eval_card_est_test` matching the 8-column SQL return tuple.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CardEstTestResult {
    pub est_rows: f64,
    pub selectivity: f64,
    pub g_eff: f64,
    pub g_total: f64,
    pub confidence: f64,
    pub exact_zero: bool,
    pub used_scope_l2: bool,
    pub ndv_c1: f64,
}

fn fold_col(vals: &[i64], nulls: &[bool], col: u16) -> (ColCardStats, f64) {
    let n = vals.len();
    let mut cs = ColCardStats {
        col,
        total_rows: n as u64,
        avg_comp_bytes_row: 2.0,
        avg_dec_bytes_row: 8.0,
        ..ColCardStats::default()
    };
    let mut non_null = Vec::with_capacity(n);
    for i in 0..n {
        if nulls[i] {
            cs.null_rows += 1;
        } else {
            non_null.push(vals[i]);
        }
    }
    non_null.sort_unstable();
    let mut counts: Vec<(i64, i64)> = Vec::new();
    for &v in &non_null {
        if let Some(last) = counts.last_mut()
            && last.0 == v
        {
            last.1 += 1;
        } else {
            counts.push((v, 1));
        }
    }
    let nd = counts.len();
    if non_null.is_empty() {
        return (cs, nd as f64);
    }
    cs.flags = CSTAT_HAS_RANGE | CSTAT_HAS_NDV | CSTAT_HAS_MCV;
    cs.min_i64 = non_null[0];
    cs.max_i64 = non_null[non_null.len() - 1];
    cs.ndv_est = nd as f64;
    sift_host::sort::sort_unstable_by(&mut counts[..], &mut |a, b| {
        b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))
    });
    let n_mcv = nd.min(CARD_MCV_MAX);
    cs.mcvs.reserve(n_mcv);
    for &(v, cnt) in counts.iter().take(n_mcv) {
        cs.mcvs.push(CardMcv {
            val_or_hash: v as u64,
            freq: ((cnt as f64) / (n as f64)) as f32,
            flags: 0,
        });
    }
    let rest: Vec<i64> = non_null
        .into_iter()
        .filter(|&v| !cs.mcvs.iter().any(|m| (m.val_or_hash as i64) == v))
        .collect();
    let nr = rest.len();
    if nr >= CARD_HIST_BUCKETS {
        cs.flags |= CSTAT_HAS_HIST | CSTAT_HIST_REST;
        cs.hist_bounds.reserve(CARD_HIST_BUCKETS + 1);
        for b in 0..CARD_HIST_BUCKETS {
            cs.hist_bounds.push(rest[b * nr / CARD_HIST_BUCKETS]);
        }
        cs.hist_bounds.push(rest[nr - 1]);
    }
    (cs, nd as f64)
}

fn fold_zone(
    cols: [&[i64]; 3],
    nulls: [&[bool]; 3],
    doc_null: &[bool],
    present: &[bool],
    c: usize,
    from: usize,
    to: usize,
) -> CardZone {
    if c == 3 {
        let mut all = true;
        let mut none = true;
        let mut nnull = 0u32;
        for i in from..to {
            if doc_null[i] {
                nnull += 1;
            } else {
                all &= present[i];
                none &= !present[i];
            }
        }
        let flags = (if none { CZONE_KEY_NONE } else { 0 })
            | (if all && nnull == 0 { CZONE_KEY_ALL } else { 0 });
        return CardZone {
            min: 0,
            max: 0,
            nnull,
            flags,
        };
    }
    let mut z = CardZone {
        min: i64::MAX,
        max: i64::MIN,
        nnull: 0,
        flags: 0,
    };
    for i in from..to {
        if nulls[c][i] {
            z.nnull += 1;
        } else {
            z.min = z.min.min(cols[c][i]);
            z.max = z.max.max(cols[c][i]);
        }
    }
    z
}

fn parse_i64_prefix(s: &str) -> i64 {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    s[start..i].parse::<i64>().unwrap_or(0)
}

fn parse_list(s: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for part in s.split(',') {
        if out.len() >= 64 || part.is_empty() {
            break;
        }
        out.push(parse_i64_prefix(part) as u64);
    }
    out
}

fn parse_pred(
    text: &str,
    q: &mut CardQuery,
    cs: &mut [ColCardStats],
) -> Result<Option<CardPred>, String> {
    let toks: Vec<&str> = text.split_ascii_whitespace().collect();
    if toks.is_empty() {
        return Err(format!("unknown predicate \"{text}\""));
    }
    let col = toks[0];
    let op = toks.get(1).copied().unwrap_or("");
    if col == "stats" && toks.len() >= 5 {
        let idx = op
            .as_bytes()
            .get(1)
            .copied()
            .unwrap_or(b'0')
            .wrapping_sub(b'0') as usize;
        if let Some(st) = cs.get_mut(idx) {
            st.ndv_est = toks[2].parse::<f64>().unwrap_or(0.0);
            st.min_i64 = parse_i64_prefix(toks[3]);
            st.max_i64 = parse_i64_prefix(toks[4]);
        }
        return Ok(None);
    }
    if col == "win" && toks.len() >= 3 {
        q.has_window = true;
        q.win_lo = parse_i64_prefix(op);
        q.win_hi = parse_i64_prefix(toks[2]);
        return Ok(None);
    }
    let col_idx = if col == "doc" {
        3u16
    } else {
        col.as_bytes()
            .get(1)
            .copied()
            .unwrap_or(b'0')
            .wrapping_sub(b'0') as u16
    };
    let mut p = CardPred {
        col: col_idx,
        ..CardPred::default()
    };
    match op {
        "isnull" => p.kind = CardPredKind::IsNull,
        "notnull" => p.kind = CardPredKind::IsNotNull,
        "exists" => p.kind = CardPredKind::KeyExists,
        "absent" => p.kind = CardPredKind::KeyAbsent,
        "=" | "in" | "scope" if toks.len() >= 3 => {
            p.kind = match op {
                "=" => CardPredKind::Eq,
                "in" => CardPredKind::In,
                _ => CardPredKind::ScopeIn,
            };
            p.unknown_len = p.kind == CardPredKind::In && toks[2] == "$";
            if !p.unknown_len {
                p.vals = parse_list(toks[2]);
            }
        }
        ">=" | "<=" | "between" => {
            let need = if op == "between" { 4 } else { 3 };
            if toks.len() < need {
                return Err(format!("unknown predicate \"{text}\""));
            }
            p.kind = CardPredKind::Range;
            if op != "<=" {
                p.has_lo = true;
                p.lo = parse_i64_prefix(toks[2]);
            }
            if op != ">=" {
                p.has_hi = true;
                p.hi = parse_i64_prefix(toks[need - 1]);
            }
        }
        _ => return Err(format!("unknown predicate \"{text}\"")),
    }
    Ok(Some(p))
}

#[derive(Debug)]
pub struct EvalCardEstTestArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub cols: [&'a0 [i64]; 3],
    pub nulls: [&'a1 [bool]; 3],
    pub doc_null: &'a2 [bool],
    pub present: &'a3 [bool],
    pub pred_text: &'a4 str,
    pub granule_rows: i32,
    pub granules_per_part: i32,
    pub sample_want: i32,
}
/// Evaluates `sift._test_card_est` entirely in safe Rust.
pub fn eval_card_est_test(
    EvalCardEstTestArgs {
        cols,
        nulls,
        doc_null,
        present,
        pred_text,
        granule_rows,
        granules_per_part,
        sample_want,
    }: EvalCardEstTestArgs<'_, '_, '_, '_, '_>,
) -> Result<CardEstTestResult, String> {
    let n = cols[0].len();
    let mut cs = Vec::with_capacity(TEST_NCOLS);
    let mut distinct = [0.0f64; 3];
    for c in 0..3 {
        let (st, nd) = fold_col(cols[c], nulls[c], c as u16);
        cs.push(st);
        distinct[c] = nd;
    }
    let mut doc_cs = ColCardStats {
        col: 3,
        total_rows: n as u64,
        flags: CSTAT_HAS_KEY_PRESENT,
        ..ColCardStats::default()
    };
    for i in 0..n {
        if doc_null[i] {
            doc_cs.null_rows += 1;
        } else if present[i] {
            doc_cs.key_present_rows += 1;
        }
    }
    cs.push(doc_cs);

    let gr = granule_rows.max(1) as usize;
    let gpp = granules_per_part.max(1) as usize;
    let g_total = (n + gr - 1) / gr;
    let nparts = if g_total == 0 {
        0
    } else {
        (g_total + gpp - 1) / gpp
    };
    let mut parts = Vec::with_capacity(nparts);
    for p in 0..nparts {
        let from = p * gpp * gr;
        let to = n.min((p + 1) * gpp * gr);
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for i in from..to {
            if !nulls[0][i] {
                lo = lo.min(cols[0][i]);
                hi = hi.max(cols[0][i]);
            }
        }
        parts.push(CardPartition {
            rows: (to - from) as u64,
            lo,
            hi,
        });
    }

    let ns = if sample_want <= 0 {
        0
    } else {
        g_total.min((sample_want as usize).min(TEST_SAMPLE_MAX))
    };
    let mut sample = Vec::with_capacity(ns);
    let mut sample_zones = vec![CardZone::default(); TEST_NCOLS * ns];
    let mut sum_rows: i64 = 0;
    for k in 0..ns {
        let g = (2 * k + 1) * g_total / (2 * ns);
        let from = g * gr;
        let to = n.min(from + gr);
        sum_rows += (to - from) as i64;
        sample.push(SampleGranule {
            part_idx: (g / gpp) as u32,
            nrows: (to - from) as u16,
            weight: 0.0,
            tid_min: 0,
            tid_max: 0,
        });
        for c in 0..TEST_NCOLS {
            sample_zones[c * ns + k] = fold_zone(cols, nulls, doc_null, present, c, from, to);
        }
    }
    if sum_rows > 0 {
        let w = ((n as f64) / (sum_rows as f64)) as f32;
        for sg in &mut sample {
            sg.weight = w;
        }
    }

    let mut keys: Vec<i64> = (0..n)
        .filter(|&i| !nulls[0][i])
        .map(|i| cols[0][i])
        .collect();
    keys.sort_unstable();
    let mut scope: Vec<CardScopeRoot> = Vec::new();
    for k in keys {
        if k == i64::MIN {
            continue;
        }
        if let Some(last) = scope.last_mut()
            && last.key == k
        {
            last.nrows += 1;
        } else {
            scope.push(CardScopeRoot { key: k, nrows: 1 });
        }
    }

    let mut q = CardQuery {
        lead_col: Some(0),
        ..CardQuery::default()
    };
    for tok in pred_text.split(';') {
        if tok.is_empty() {
            continue;
        }
        if q.preds.len() >= CARD_MAX_PREDS {
            break;
        }
        if let Some(p) = parse_pred(tok, &mut q, &mut cs)? {
            q.preds.push(p);
        }
    }

    let sv = CardStatsView {
        total_live_rows: n as u64,
        total_granules: g_total as u64,
        cols: cs,
        parts,
        sample,
        sample_zones,
        scope,
        ..CardStatsView::default()
    };
    let est: CardEst = card_estimate(&sv, &q);
    Ok(CardEstTestResult {
        est_rows: est.est_rows,
        selectivity: est.selectivity,
        g_eff: est.g_eff,
        g_total: est.g_total,
        confidence: est.confidence,
        exact_zero: est.exact_zero,
        used_scope_l2: est.used_scope_l2,
        ndv_c1: card_ndv(distinct[1], n as f64, est.est_rows),
    })
}
