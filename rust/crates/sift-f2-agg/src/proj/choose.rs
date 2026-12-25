//! Sorted projection selection and cost model (`src/col/f2/agg/proj/proj.{h,c}`).

use sift_f2_derived::{
    PartDesc, ProjColumn, ProjKey, ProjPartServe, ProjServe, ProjSpec, ProjWhy, proj_spec_uses,
};

/// Predicate shape seen by the sorted projection chooser (`SiftAggPredOp`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ProjPredOp {
    Eq = 0,
    Range = 1,
    In = 2,
    Ne = 3,
}

/// One predicate in a row query (`SiftAggProjPred`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjQueryPred {
    pub leaf: i16,
    pub op: ProjPredOp,
    pub nvals: usize,
    pub sel: f64,
}

/// Row query descriptor for projection selection (`SiftAggProjQuery`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjQuery {
    pub preds: Vec<ProjQueryPred>,
    pub order: Vec<ProjKey>,
    pub limit: Option<u64>,
    pub read_leaves: Vec<i16>,
}

/// Planner five-cost tuple (`SiftAggProjCost`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjCostModel {
    pub seq_page: f64,
    pub random_page: f64,
    pub cpu_tuple: f64,
    pub cpu_operator: f64,
    pub cpu_index_tuple: f64,
}

impl Default for ProjCostModel {
    fn default() -> Self {
        Self {
            seq_page: 1.0,
            random_page: 4.0,
            cpu_tuple: 0.01,
            cpu_operator: 0.0025,
            cpu_index_tuple: 0.005,
        }
    }
}

/// How well a sort order serves a query (`SiftAggSortUse`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SortUse {
    pub prefix: usize,
    pub prefix_sel: f64,
    pub order_matched: bool,
    pub backward: bool,
    pub in_merge: bool,
    pub in_key_idx: Option<usize>,
}

impl Default for SortUse {
    fn default() -> Self {
        Self {
            prefix: 0,
            prefix_sel: 1.0,
            order_matched: false,
            backward: false,
            in_merge: false,
            in_key_idx: None,
        }
    }
}

/// Computes leading predicate prefix & `ORDER BY` alignment for `order` (`sift_agg_sort_use`).
pub fn compute_sort_use(order: &ProjSpec, q: &ProjQuery) -> SortUse {
    let mut out = SortUse::default();
    let mut eq_or_in_prefix = 0usize;
    let mut used_in = false;

    for (idx, key) in order.keys.iter().enumerate() {
        let eq = q
            .preds
            .iter()
            .find(|p| p.leaf == key.leaf && p.op == ProjPredOp::Eq);
        if let Some(p) = eq {
            out.prefix += 1;
            out.prefix_sel *= p.sel.clamp(1e-6, 1.0);
            eq_or_in_prefix += 1;
            continue;
        }
        let in_p = q
            .preds
            .iter()
            .find(|p| p.leaf == key.leaf && p.op == ProjPredOp::In && p.nvals > 0);
        if let Some(p) = in_p
            && !used_in
        {
            used_in = true;
            out.prefix += 1;
            out.prefix_sel *= p.sel.clamp(1e-6, 1.0);
            out.in_merge = true;
            out.in_key_idx = Some(idx);
            eq_or_in_prefix += 1;
            continue;
        }
        let rng = q
            .preds
            .iter()
            .find(|p| p.leaf == key.leaf && p.op == ProjPredOp::Range);
        if let Some(p) = rng {
            out.prefix += 1;
            out.prefix_sel *= p.sel.clamp(1e-6, 1.0);
        }
        break;
    }

    if q.order.is_empty() {
        return out;
    }

    // Check forward or backward ORDER BY match starting after equality/IN prefix.
    for backward in [false, true] {
        let mut ord_pos = 0usize;
        let mut ok = true;
        for (k_idx, ok_key) in order.keys.iter().enumerate() {
            if ord_pos >= q.order.len() {
                break;
            }
            let want = q.order[ord_pos];
            // Equality-bound leading keys are constant and may be skipped.
            if k_idx < eq_or_in_prefix && ok_key.leaf != want.leaf {
                continue;
            }
            let eff_desc = if backward { !ok_key.desc } else { ok_key.desc };
            let eff_nf = if backward {
                !ok_key.nulls_first
            } else {
                ok_key.nulls_first
            };
            if ok_key.leaf == want.leaf && eff_desc == want.desc && eff_nf == want.nulls_first {
                ord_pos += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && ord_pos == q.order.len() {
            out.order_matched = true;
            out.backward = backward;
            break;
        }
    }

    // `in_merge` only stays active when an ORDER BY follows the IN key.
    if out.in_merge && !out.order_matched {
        out.in_merge = false;
        out.in_key_idx = None;
    }
    out
}

/// Candidate projection paired with per-base-part serving verdicts (`SiftAggProjCand`).
#[derive(Clone, Debug)]
pub struct ProjCandidate<'a> {
    pub spec: &'a ProjSpec,
    pub serve: &'a [ProjPartServe],
}

/// Winning projection choice (`SiftAggProjChoice`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProjChoice {
    pub cand_idx: Option<usize>,
    pub cost: f64,
    pub base_cost: f64,
    pub served_parts: usize,
    pub fallback_reasons: Vec<(ProjWhy, usize)>,
}

/// Picks the best sort projection by order match & predicate prefix (`sift_agg_proj_pick_sort`).
pub fn pick_sort_projection(
    specs: &[&ProjSpec],
    cols: &[ProjColumn],
    q: &ProjQuery,
) -> Option<usize> {
    let mut best: Option<(usize, SortUse)> = None;
    for (idx, spec) in specs.iter().enumerate() {
        let uses = proj_spec_uses(spec, cols);
        let covers_read = q.read_leaves.iter().all(|&l| {
            usize::try_from(l)
                .ok()
                .is_some_and(|u| u < uses.len() && uses[u])
        });
        if !covers_read {
            continue;
        }
        let u = compute_sort_use(spec, q);
        if !q.order.is_empty() && !u.order_matched {
            continue;
        }
        if !u.order_matched && u.prefix == 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, bu)) => {
                (u.order_matched, u.prefix, !u.in_merge)
                    > (bu.order_matched, bu.prefix, !bu.in_merge)
            }
        };
        if better {
            best = Some((idx, u));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Compares base scan cost vs every candidate projection (`sift_agg_proj_choose`).
pub fn choose_projection(
    q: &ProjQuery,
    cost: &ProjCostModel,
    base_order: Option<&ProjSpec>,
    base_parts: &[PartDesc],
    cols: &[ProjColumn],
    candidates: &[ProjCandidate<'_>],
) -> ProjChoice {
    let total_rows: f64 = base_parts.iter().map(|p| p.nrows as f64).sum();
    let total_pages: f64 = base_parts
        .iter()
        .map(|p| (p.nbytes as f64 / 8192.0).max(1.0))
        .sum();

    let base_use = base_order.map_or_else(SortUse::default, |o| compute_sort_use(o, q));
    let base_cost = estimate_source_cost(total_rows, total_pages, &base_use, q, cost);

    let mut best = ProjChoice {
        cand_idx: None,
        cost: base_cost,
        base_cost,
        served_parts: 0,
        fallback_reasons: Vec::new(),
    };

    for (ci, cand) in candidates.iter().enumerate() {
        let uses = proj_spec_uses(cand.spec, cols);
        let covers_read = q.read_leaves.iter().all(|&l| {
            usize::try_from(l)
                .ok()
                .is_some_and(|u| u < uses.len() && uses[u])
        });
        if !covers_read {
            continue;
        }
        let su = compute_sort_use(cand.spec, q);
        let mut served_rows = 0.0;
        let mut served_pages = 0.0;
        let mut fb_rows = 0.0;
        let mut fb_pages = 0.0;
        let mut served_parts = 0usize;
        let mut reasons: Vec<(ProjWhy, usize)> = Vec::new();

        for (pi, part) in base_parts.iter().enumerate() {
            let sv = cand.serve.get(pi).copied().unwrap_or(ProjPartServe {
                serve: ProjServe::Base,
                why: ProjWhy::NoLink,
                proj_gen: 0,
            });
            let pr = part.nrows as f64;
            let pp = (part.nbytes as f64 / 8192.0).max(1.0);
            if matches!(sv.serve, ProjServe::Exact | ProjServe::Overlay) {
                served_parts += 1;
                served_rows += pr;
                served_pages += pp;
            } else {
                fb_rows += pr;
                fb_pages += pp;
                if let Some(entry) = reasons.iter_mut().find(|(w, _)| *w == sv.why) {
                    entry.1 += 1;
                } else {
                    reasons.push((sv.why, 1));
                }
            }
        }
        if served_parts == 0 {
            continue;
        }

        let proj_cost = estimate_source_cost(served_rows, served_pages, &su, q, cost)
            + estimate_source_cost(fb_rows, fb_pages, &base_use, q, cost);
        if proj_cost < best.cost {
            best = ProjChoice {
                cand_idx: Some(ci),
                cost: proj_cost,
                base_cost,
                served_parts,
                fallback_reasons: reasons,
            };
        }
    }

    best
}

fn estimate_source_cost(
    rows: f64,
    pages: f64,
    su: &SortUse,
    q: &ProjQuery,
    c: &ProjCostModel,
) -> f64 {
    if rows <= 0.0 {
        return 0.0;
    }
    let scanned_frac = if su.prefix > 0 { su.prefix_sel } else { 1.0 };
    let mut scan_rows = (rows * scanned_frac).max(1.0);
    if su.order_matched
        && let Some(lim) = q.limit
    {
        scan_rows = scan_rows.min((lim as f64).max(1.0) * 1.25);
    }
    let io_cost = pages * scanned_frac * c.seq_page;
    let cpu_cost = scan_rows * (c.cpu_tuple + c.cpu_operator);
    let sort_cost = if !q.order.is_empty() && !su.order_matched {
        scan_rows * scan_rows.max(2.0).log2() * c.cpu_operator
    } else {
        0.0
    };
    io_cost + cpu_cost + sort_cost
}
