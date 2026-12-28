//! Safe BM25 planner cost estimation, parallel worker admission, keyed scan
//! costing, pushdown-gate window search, and count scan costing drained from
//! `src/bm25/planner/path.c` into `#![forbid(unsafe_code)]` Rust.

use crate::planner_math::POSTING_CPU_FRACTION;
use crate::{SIFT_BLK_PAGES, SIFT_SB_PAGES, SIFT_SB_SHIFT};

const SCORE_BLOCK_MULT: f64 = 170.0;
const SCORED_BLOCK_SHARE: f64 = 0.4;
const UNKNOWN_QUERY_SEL: f64 = 0.1;
const TIED_BOUND_MATCHES: f64 = 3000.0;
const PAR_MIN_TUPLES: f64 = 250_000.0;
const PAR_MIN_SBS: i64 = 8;
const PAR_RANK_MIN_DOCS: f64 = 16_384.0;
const PAR_COUNT_MIN_DOCS: f64 = 200_000.0;
const PAR_COUNT_MIN_DIRTY: f64 = 16_384.0;
const KEYED_GROWTH: f64 = 16.0;
const GATE_STEP: f64 = 4.0;
const GATE_REFINE: usize = 6;
const GATE_OPEN: f64 = 0.25;
const GATE_CLOSE: f64 = 1.0;

pub const MODE_RANKED: i32 = 1;
pub const MODE_COUNT: i32 = 2;

/// Corpus-aware fallback selectivity for parameterized (generic-plan) BM25 queries.
#[must_use]
pub fn generic_query_sel(
    has_stats: bool,
    ndocs_u: u64,
    sum_dl_u: u64,
    seg_bytes: u64,
    nqueries: i32,
) -> f64 {
    if !has_stats {
        return UNKNOWN_QUERY_SEL;
    }
    let ndocs = ndocs_u as f64;
    let sum_dl = sum_dl_u as f64;
    let avgdl = sum_dl / ndocs;
    let bpt = if seg_bytes > 0 {
        (seg_bytes as f64) / sum_dl
    } else {
        2.0
    };
    let bpt_scale = (bpt / 2.0).clamp(0.5, 4.0);
    let est_vocab = (12.0 * sum_dl.sqrt() * bpt_scale).max(16.0);
    let mut sel = ((avgdl / est_vocab).sqrt() * 1.1).clamp(0.08, 0.25);
    for _ in 1..nqueries {
        sel = (sel * sel.sqrt()).max(0.005);
    }
    sel
}

#[derive(Debug)]
pub struct ScanCostDocsMathArgs {
    pub docs_in: f64,
    pub rel_rows: f64,
    pub rel_tuples: f64,
    pub rel_pages: f64,
    pub fetched_pages: f64,
    pub random_cost: f64,
    pub seq_cost: f64,
    pub fetch_cost: f64,
    pub qual_cost: f64,
}
/// Computes `(clamped_docs, page_cost, tuple_cost)` from fetched-page estimate.
#[must_use]
pub fn scan_cost_docs_math(
    ScanCostDocsMathArgs {
        docs_in,
        rel_rows,
        rel_tuples,
        rel_pages,
        fetched_pages,
        random_cost,
        seq_cost,
        fetch_cost,
        qual_cost,
    }: ScanCostDocsMathArgs,
) -> (f64, f64, f64) {
    let pages = rel_pages.max(1.0);
    let mut docs = docs_in.max(rel_rows).min(rel_tuples.max(1.0));
    let fetched = fetched_pages.min(pages);
    let page = random_cost - (random_cost - seq_cost) * (fetched / pages).sqrt();
    docs = docs.max(1.0);
    let tuple = fetch_cost + qual_cost + fetched / docs * page;
    (docs, page, tuple)
}

#[inline]
#[must_use]
pub(crate) fn rank_verified(cands: f64, pass: f64, k: i64) -> f64 {
    if k > 0 {
        let kf = k as f64;
        (kf / pass * (1.0 + ((cands * pass / kf).max(1.0)).ln())).min(cands)
    } else {
        cands
    }
}

#[inline]
#[must_use]
pub fn bounds_tie(rel_pages: f64, docs: f64) -> f64 {
    let per_sb = docs * (SIFT_SB_PAGES as f64) / rel_pages.max(1.0) / TIED_BOUND_MATCHES;
    1.0 - (-per_sb * per_sb).exp()
}

#[must_use]
pub(crate) fn rank_verified_after(
    cands: f64,
    pass: f64,
    k: i64,
    fe_start: f64,
    fe_span: f64,
    mut ties: f64,
) -> f64 {
    if k <= 0 {
        return cands;
    }
    let kf = k as f64;
    let in_heap_order = cands * fe_start
        + rank_verified(cands * fe_span, (pass / fe_span).min(1.0), k)
        + cands * (1.0 - fe_start - fe_span).max(0.0) * (kf / (cands * pass).max(1.0)).min(1.0);
    ties *= 1.0 - fe_span;
    ties * in_heap_order + (1.0 - ties) * rank_verified(cands, pass, k)
}

#[inline]
#[must_use]
pub(crate) fn blocks_with_match(rel_pages: f64, matches: f64, span: f64) -> f64 {
    let blocks = (rel_pages / (SIFT_BLK_PAGES as f64)).ceil().max(1.0) * span.max(1e-9);
    blocks * (1.0 - (-matches / blocks).exp())
}

#[inline]
#[must_use]
pub(crate) fn blocks_scored(rel_pages: f64, blocks: f64, matches: f64) -> f64 {
    let ties = bounds_tie(rel_pages, matches);
    blocks * (ties + (1.0 - ties) * SCORED_BLOCK_SHARE)
}

#[derive(Debug)]
pub struct ScanWorkersAdmitArgs {
    pub rel_pages: f64,
    pub rel_tuples: f64,
    pub rel_allvisfrac: f64,
    pub rel_parallel_workers: i32,
    pub computed_workers: i32,
    pub idx_known: bool,
    pub idx_cost: f64,
    pub idx_dict_cost: f64,
    pub docs: f64,
    pub tuple_cost: f64,
    pub parallel_setup_cost: f64,
    pub mode: i32,
    pub k: i64,
}
/// Evaluates `parallel_pays` and caps `computed_workers` for a scan candidate.
#[must_use]
pub fn scan_workers_admit(
    ScanWorkersAdmitArgs {
        rel_pages,
        rel_tuples,
        rel_allvisfrac,
        rel_parallel_workers,
        computed_workers,
        idx_known,
        idx_cost,
        idx_dict_cost,
        docs,
        tuple_cost,
        parallel_setup_cost,
        mode,
        k,
    }: ScanWorkersAdmitArgs,
) -> i32 {
    let sbs = ((rel_pages as i64) + (SIFT_SB_PAGES as i64) - 1) >> SIFT_SB_SHIFT;
    let mut nworkers = computed_workers;
    if rel_parallel_workers == -1 {
        let shared = (if idx_known {
            idx_cost - idx_dict_cost
        } else {
            0.0
        }) + docs * tuple_cost;
        let pays = rel_tuples >= PAR_MIN_TUPLES
            && shared >= 2.0 * parallel_setup_cost
            && if mode == MODE_COUNT {
                docs >= PAR_COUNT_MIN_DOCS || (1.0 - rel_allvisfrac) * docs >= PAR_COUNT_MIN_DIRTY
            } else {
                k <= 0 || docs >= PAR_RANK_MIN_DOCS
            };
        if sbs < PAR_MIN_SBS || !pays {
            return 0;
        }
        nworkers = nworkers.min((sbs - 1) as i32);
    }
    nworkers.max(0)
}

/// Inputs for computing `scan_path` startup and total costs.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScanPathCostIn {
    pub mode: i32,
    pub k: i64,
    pub push: bool,
    pub nworkers: i32,
    pub divisor: f64,
    pub rel_pages: f64,
    pub rel_rows: f64,
    pub idx_known: bool,
    pub idx_cost: f64,
    pub idx_dict_cost: f64,
    pub docs: f64,
    pub tuple_cost: f64,
    pub pass: f64,
    pub has_attr_or_semi: bool,
    pub attr_sel: f64,
    pub fe_sel: f64,
    pub fe_cost: f64,
    pub fe_start: f64,
    pub fe_span: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
}

/// Computes `(rows, startup_cost, total_cost)` for `scan_path`.
#[must_use]
pub fn compute_scan_path_costs(inp: &ScanPathCostIn) -> (f64, f64, f64) {
    let score_block_cost = SCORE_BLOCK_MULT * inp.cpu_operator_cost;
    let mut dict = if inp.nworkers > 0 && inp.idx_known {
        inp.idx_dict_cost
    } else {
        0.0
    };
    let mut postings = if inp.idx_known {
        inp.idx_cost - dict
    } else {
        0.0
    };
    let mut verify = inp.docs * inp.tuple_cost;
    let mut fe_sel = inp.fe_sel;
    if inp.mode == MODE_RANKED {
        let pass = inp.pass;
        if inp.push {
            fe_sel = fe_sel.max(pass);
            dict += inp.fe_cost;
            verify = rank_verified(inp.docs * fe_sel, pass / fe_sel, inp.k) * inp.tuple_cost;
            postings += blocks_scored(
                inp.rel_pages,
                blocks_with_match(inp.rel_pages, inp.docs * fe_sel, inp.fe_span),
                inp.docs * fe_sel,
            ) * score_block_cost;
        } else {
            let eff = if inp.has_attr_or_semi {
                inp.attr_sel
            } else {
                1.0
            };
            verify = rank_verified_after(
                inp.docs * eff,
                pass,
                inp.k,
                inp.fe_start,
                inp.fe_span,
                bounds_tie(inp.rel_pages, inp.docs),
            ) * inp.tuple_cost;
            postings += blocks_scored(
                inp.rel_pages,
                blocks_with_match(inp.rel_pages, inp.docs, 1.0),
                inp.docs,
            ) * score_block_cost;
        }
    }
    let limited = inp.mode == MODE_RANKED && inp.k > 0;
    let startup = dict + (postings + if limited { verify } else { 0.0 }) / inp.divisor;
    let total = if limited {
        let sel_f = if inp.push {
            fe_sel
        } else if inp.has_attr_or_semi {
            inp.attr_sel
        } else {
            1.0
        };
        (dict + (postings + inp.docs * sel_f * inp.tuple_cost) / inp.divisor).max(startup)
    } else {
        startup + verify / inp.divisor
    };
    (inp.rel_rows / inp.divisor, startup, total)
}

#[inline]
fn pick_cost_val(
    k: i64,
    nworkers: i32,
    startup: f64,
    total: f64,
    rows: f64,
    cpu_tuple_cost: f64,
) -> f64 {
    if k > 0 && nworkers == 0 {
        startup + rows * cpu_tuple_cost
    } else {
        total
    }
}

fn refine_edge(
    ratio_at: &mut impl FnMut(f64) -> f64,
    limit: f64,
    mut below: f64,
    mut above: f64,
) -> f64 {
    for _ in 0..GATE_REFINE {
        let mid = (below * above).sqrt();
        if ratio_at(mid) < limit {
            below = mid;
        } else {
            above = mid;
        }
    }
    below
}

/// Computes `push_window` (`[from, to]`) using a callback supplying `(docs, tuple_cost)`
/// for a candidate match count `docs`.
pub fn compute_push_window<F>(
    base: &ScanPathCostIn,
    rel_tuples: f64,
    mut cost_for_docs: F,
) -> Option<(f64, f64)>
where
    F: FnMut(f64) -> (f64, f64),
{
    let mut ratio_at = |docs: f64| -> f64 {
        let (clamped_docs, tuple_cost) = cost_for_docs(docs);
        let mut p_in = *base;
        p_in.mode = MODE_RANKED;
        p_in.nworkers = 0;
        p_in.divisor = 1.0;
        p_in.docs = clamped_docs;
        p_in.tuple_cost = tuple_cost;
        p_in.push = true;
        let (r_p, s_p, t_p) = compute_scan_path_costs(&p_in);
        let cp = pick_cost_val(p_in.k, 0, s_p, t_p, r_p, p_in.cpu_tuple_cost);
        p_in.push = false;
        let (r_n, s_n, t_n) = compute_scan_path_costs(&p_in);
        let cn = pick_cost_val(p_in.k, 0, s_n, t_n, r_n, p_in.cpu_tuple_cost);
        cp / cn.max(1e-9)
    };

    let top = rel_tuples.max(1.0);
    let mut prev = 0.0;
    let mut first = 0.0;
    let mut from = 0.0;
    let mut docs = 1.0;
    loop {
        let ratio = ratio_at(docs);
        if first == 0.0 && ratio < GATE_OPEN {
            first = docs;
            from = if prev > 0.0 {
                refine_edge(&mut ratio_at, GATE_OPEN, first, prev)
            } else {
                0.0
            };
        } else if first > 0.0 && ratio >= GATE_CLOSE {
            let to = refine_edge(&mut ratio_at, GATE_CLOSE, prev, docs);
            return Some((from, to));
        }
        if docs >= top {
            break;
        }
        prev = docs;
        docs = (docs * GATE_STEP).min(top);
    }
    if first > 0.0 {
        Some((from, f64::INFINITY))
    } else {
        None
    }
}

#[derive(Debug)]
pub struct ComputeKeyedPathCostsArgs {
    pub tuple_fraction: f64,
    pub k: i64,
    pub nkeys: i32,
    pub rel_pages: f64,
    pub idx_cost: f64,
    pub docs: f64,
    pub tuple_cost: f64,
    pub work_mem_kb: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
}
/// Computes `keyed_path` fit check and `(startup_cost, total_cost)`.
/// Returns `None` when the held rows do not fit `work_mem`.
#[must_use]
pub fn compute_keyed_path_costs(
    ComputeKeyedPathCostsArgs {
        tuple_fraction,
        k,
        nkeys,
        rel_pages,
        idx_cost,
        docs,
        tuple_cost,
        work_mem_kb,
        cpu_operator_cost,
        cpu_tuple_cost,
    }: ComputeKeyedPathCostsArgs,
) -> Option<(f64, f64)> {
    let held = (if k > 0 {
        k as f64
    } else {
        (if tuple_fraction >= 1.0 {
            tuple_fraction
        } else {
            tuple_fraction * docs
        })
        .max(1.0)
    })
    .min(docs);
    let keyed_row_bytes = (2 * (32 + nkeys * 9) + 2 * 8 + 64) as f64;
    if held * keyed_row_bytes > work_mem_kb * 1024.0 {
        return None;
    }
    let score_block_cost = SCORE_BLOCK_MULT * cpu_operator_cost;
    let rounds = 1.0 + ((docs / held).max(1.0).ln() / KEYED_GROWTH.ln()).ceil();
    let nk = f64::from(nkeys);
    let pass = idx_cost
        + docs * (tuple_cost + nk * cpu_operator_cost)
        + held * (docs / held + 1.0).ln() * (held + 2.0).log2() * nk * cpu_operator_cost;
    let rank_cost = |rows: f64| -> f64 {
        blocks_with_match(rel_pages, rows, 1.0) * score_block_cost
            + rows
                * (2.0 * tuple_cost + cpu_tuple_cost + (rows + 2.0).log2() * nk * cpu_operator_cost)
    };
    Some((pass + rank_cost(held), rounds * pass + rank_cost(docs)))
}

#[derive(Debug)]
pub struct ComputeCountPathCostsArgs {
    pub nworkers: i32,
    pub divisor: f64,
    pub idx_known: bool,
    pub idx_cost: f64,
    pub idx_dict_cost: f64,
    pub docs: f64,
    pub page_cost: f64,
    pub input_pages: f64,
    pub input_allvisfrac: f64,
    pub is_sift_table: bool,
    pub table_vet_ops: f64,
    pub has_attr: bool,
    pub attr_sel: f64,
    pub ngroup_cols: i32,
    pub groups: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
}
/// Computes `(startup_cost, total_cost)` for `count_path`.
#[must_use]
pub fn compute_count_path_costs(
    ComputeCountPathCostsArgs {
        nworkers,
        divisor,
        idx_known,
        idx_cost,
        idx_dict_cost,
        docs,
        page_cost,
        input_pages,
        input_allvisfrac,
        is_sift_table,
        table_vet_ops,
        has_attr,
        attr_sel,
        ngroup_cols,
        groups,
        cpu_operator_cost,
        cpu_tuple_cost,
    }: ComputeCountPathCostsArgs,
) -> (f64, f64) {
    let dict = if nworkers > 0 && idx_known {
        idx_dict_cost
    } else {
        0.0
    };
    let vet = if is_sift_table {
        docs * table_vet_ops * cpu_operator_cost
    } else {
        docs.min(input_pages.max(1.0)) * page_cost + docs * cpu_tuple_cost
    };
    let mut shared = (if idx_known { idx_cost - dict } else { 0.0 })
        + (if has_attr {
            attr_sel
        } else {
            1.0 - input_allvisfrac
        }) * vet
        + docs * cpu_operator_cost * POSTING_CPU_FRACTION;
    if ngroup_cols > 0 {
        shared += docs * f64::from(ngroup_cols + 1) * cpu_operator_cost * 0.25;
    }
    let startup = dict + shared / divisor;
    let total = startup + groups * cpu_tuple_cost;
    (startup, total)
}
