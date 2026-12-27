//! Col <-> BM25 hybrid scan direction chooser (`src/agg/hybrid/hybrid.{h,c}`).

pub const SIFT_HYB_WIN: f64 = 0.9;
pub const SIFT_HYB_HEAP_ROW: f64 = 0.135;
pub const SIFT_HYB_TABLE_ROW: f64 = 0.2;
pub const SIFT_TIDB_POINT_MAX: f64 = 256.0;
pub(crate) const SIFT_BLK_PAGES: f64 = 16.0;

const HYB_F2_ROW: f64 = 0.002;
const HYB_BRIDGE_ADD: f64 = 0.005;
const HYB_A_KEPT: f64 = 0.015;
const HYB_POSTING: f64 = 0.003;
const HYB_SCORE: f64 = 0.05;
const HYB_SCORE_BLOCK: f64 = 0.9;
const HYB_TABLE_ROW: f64 = 0.01;
const HYB_POINT_TID: f64 = 0.14;
const HYB_TIX_GRANULE: f64 = 0.00002;
const HYB_TID_DECODE: f64 = 0.005;
const HYB_TABLE_BATCH_ROW: f64 = 0.01;
const HYB_B_HIT: f64 = 0.021;
const HYB_B_PASSES: f64 = 2.0;
const HYB_SORT_CMP: f64 = 0.0025;
const HYB_PAYLOAD_ROW: f64 = 0.0003;
const HYB_SETUP: f64 = 10.0;
const HYB_HIT_BYTES: f64 = 64.0;

#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum HybridDir {
    #[default]
    None,
    ColToBm25,
    Bm25ToCol,
    Adaptive,
    Or,
}

#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum HybridHost {
    #[default]
    Col,
    Table,
}

/// Planner inputs to the hybrid scan cost chooser (`SiftHybridEst`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct HybridEst {
    pub host: HybridHost,
    pub rows: f64,
    pub granules: f64,
    pub col_granules: f64,
    pub heap_fetch: f64,
    pub row_fetch: f64,
    pub sel_col: f64,
    pub sel_bm25: f64,
    pub postings: f64,
    pub limit: f64,
    pub hit_budget: f64,
    pub ranked: bool,
    pub has_col_quals: bool,
    pub covered: bool,
    pub sel_acl: f64,
    pub has_residual: bool,
    pub agg_mode: bool,
    pub reads_score: bool,
    pub probeable: bool,
    pub probe_rows: f64,
    pub bm25_dict_cost: f64,
    pub allvisfrac: f64,
    pub heap_blocks: f64,
    pub wide_scan: bool,
}

impl Default for HybridEst {
    fn default() -> Self {
        Self {
            host: HybridHost::Col,
            rows: 100_000.0,
            granules: 13.0,
            col_granules: 13.0,
            heap_fetch: SIFT_HYB_HEAP_ROW,
            row_fetch: SIFT_HYB_HEAP_ROW,
            sel_col: 1.0,
            sel_bm25: 0.01,
            postings: 1_000.0,
            limit: 0.0,
            hit_budget: 0.0,
            ranked: false,
            has_col_quals: false,
            covered: true,
            sel_acl: 1.0,
            has_residual: false,
            agg_mode: false,
            reads_score: false,
            probeable: false,
            probe_rows: 0.0,
            bm25_dict_cost: 0.0,
            allvisfrac: 1.0,
            heap_blocks: 64.0,
            wide_scan: false,
        }
    }
}

/// Candidate costs emitted by [`hybrid_choose`] (`SiftHybridCosts`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct HybridCosts {
    pub col_to_bm25: f64,
    pub bm25_to_col: f64,
    pub standard: f64,
}

/// Combined decision returned by [`hybrid_choose`].
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct HybridDecision {
    pub dir: HybridDir,
    pub costs: HybridCosts,
}

/// Fraction of granules hit at random (`sift_hybrid_granule_hit`).
#[inline]
pub fn hybrid_granule_hit(sel: f64, rows_per_granule: f64) -> f64 {
    1.0 - (1.0 - sel.clamp(0.0, 1.0)).powf(rows_per_granule.max(1.0))
}

#[inline]
fn scores_hits(e: &HybridEst) -> bool {
    e.ranked || e.reads_score
}

#[inline]
fn score_cost(e: &HybridEst, hits: f64) -> f64 {
    let blocks = e.heap_blocks.max(1.0);
    blocks * (1.0 - (-hits / blocks).exp()) * HYB_SCORE_BLOCK + hits * HYB_SCORE
}

#[inline]
fn text_cost(e: &HybridEst, hits: f64, postings_share: f64, ranks: bool) -> f64 {
    e.postings * postings_share.min(1.0) * HYB_POSTING
        + if ranks { score_cost(e, hits) } else { 0.0 }
}

#[inline]
fn matches_est(e: &HybridEst) -> f64 {
    (e.rows * e.sel_bm25).max(1.0)
}

#[inline]
fn vet_cost(e: &HybridEst, rows: f64) -> f64 {
    (1.0 - e.allvisfrac) * rows * e.heap_fetch
}

#[inline]
fn gives_rows(e: &HybridEst) -> bool {
    e.host == HybridHost::Table && !e.agg_mode
}

fn bridge_pass(e: &HybridEst, hits: f64, kept: f64, passes: f64, granules: f64) -> f64 {
    let rpg = e.rows / e.granules.max(1.0);
    let read = granules * hybrid_granule_hit(hits / (granules * rpg).max(1.0), rpg) * rpg;
    let row_op = if e.host == HybridHost::Table {
        HYB_TABLE_BATCH_ROW
    } else {
        HYB_TID_DECODE
    } + if e.has_col_quals { HYB_F2_ROW } else { 0.0 };
    hits * HYB_BRIDGE_ADD
        + kept * HYB_B_HIT
        + passes * (e.granules * HYB_TIX_GRANULE + read * row_op)
}

fn cost_col_to_bm25(e: &HybridEst) -> f64 {
    let rpg = e.rows / e.granules.max(1.0);
    let kept = e.rows * e.sel_col;
    let matched = kept * e.sel_bm25;
    let wanted = if e.limit > 0.0 {
        matched.min(e.limit)
    } else {
        matched
    };
    let scan = e.col_granules * rpg * HYB_F2_ROW;
    let pages = (e.heap_blocks * SIFT_BLK_PAGES).max(1.0);
    let posting_share = (kept / pages).min(1.0);
    let search = text_cost(e, matched, posting_share, scores_hits(e));
    let fold = if kept <= SIFT_TIDB_POINT_MAX {
        0.0
    } else {
        bridge_pass(e, matched, matched, 1.0, e.col_granules)
            + matched * HYB_PAYLOAD_ROW
            + if e.has_residual {
                matched * e.row_fetch
            } else {
                0.0
            }
    };
    let verify = if !e.agg_mode {
        wanted * e.row_fetch
    } else {
        fold
    };
    let point_extra = if e.agg_mode && kept <= SIFT_TIDB_POINT_MAX {
        matched * HYB_POINT_TID
    } else {
        0.0
    };
    HYB_SETUP + e.bm25_dict_cost + scan + kept * HYB_A_KEPT + search + verify + point_extra
}

fn cost_bm25_to_col(e: &HybridEst) -> f64 {
    let matched = e.rows * e.sel_bm25;
    let point = matched <= SIFT_TIDB_POINT_MAX;
    let hits = if e.ranked && e.limit > 0.0 {
        matched.min(2.0 * e.limit / e.sel_col.max(1e-6))
    } else {
        matched
    };
    let kept = hits * e.sel_col;
    let need_fetch = !e.covered || e.has_residual || gives_rows(e) || (point && !e.agg_mode);
    let fetch = if need_fetch {
        (if e.limit > 0.0 {
            kept.min(e.limit)
        } else {
            kept
        }) * e.row_fetch
    } else {
        0.0
    };
    let vis = if fetch > 0.0 || e.host == HybridHost::Table {
        0.0
    } else {
        vet_cost(e, kept)
    };
    let passes = if e.ranked && e.limit > 0.0 {
        HYB_B_PASSES
    } else {
        1.0
    };
    let sort = if e.ranked && !e.agg_mode {
        kept * kept.max(2.0).log2() * HYB_SORT_CMP
    } else {
        0.0
    };
    if point {
        return HYB_SETUP
            + e.bm25_dict_cost
            + text_cost(e, matched, 1.0, true)
            + matched * HYB_POINT_TID
            + fetch;
    }
    HYB_SETUP
        + e.bm25_dict_cost
        + text_cost(e, hits, hits / matches_est(e), scores_hits(e))
        + bridge_pass(e, hits, kept, passes, e.granules)
        + kept * HYB_PAYLOAD_ROW
        + fetch
        + vis
        + sort
}

fn cost_standard(e: &HybridEst) -> f64 {
    let matched = e.rows * e.sel_bm25;
    let fetched = if e.ranked && e.limit > 0.0 {
        matched.min(e.limit / e.sel_col.max(1e-6))
    } else {
        matched
    };
    let text_first =
        text_cost(e, fetched, fetched / matches_est(e), scores_hits(e)) + fetched * e.row_fetch;
    let probe = (e.probe_rows + 1.0) * e.row_fetch
        + if scores_hits(e) {
            score_cost(e, e.probe_rows + 1.0)
        } else {
            0.0
        };
    e.bm25_dict_cost
        + if e.probeable {
            text_first.min(probe)
        } else {
            text_first
        }
}

/// Returns `true` when `cost < costs.standard * SIFT_HYB_WIN` (`sift_hybrid_beats`).
#[inline]
pub fn hybrid_beats(cost: f64, costs: &HybridCosts) -> bool {
    cost < costs.standard * SIFT_HYB_WIN
}

/// Chooses the winning hybrid direction vs the standard plan (`sift_hybrid_choose`).
pub fn hybrid_choose(e: &HybridEst) -> HybridDecision {
    let mut c = HybridCosts {
        col_to_bm25: f64::MAX,
        bm25_to_col: f64::MAX,
        standard: cost_standard(e),
    };
    let bounded = e.limit > 0.0 || e.hit_budget <= 0.0;
    let quals = e.has_col_quals || e.sel_acl < 1.0;

    if quals
        && (!scores_hits(e)
            || bounded
            || e.rows * e.sel_col * e.sel_bm25 * HYB_HIT_BYTES <= e.hit_budget)
    {
        c.col_to_bm25 = cost_col_to_bm25(e);
    }
    let dir_b_eligible = if quals {
        e.covered || e.host == HybridHost::Col
    } else {
        (e.agg_mode || e.wide_scan) && e.covered
    };
    if dir_b_eligible
        && (!scores_hits(e) || bounded || e.rows * e.sel_bm25 * HYB_HIT_BYTES <= e.hit_budget)
    {
        c.bm25_to_col = cost_bm25_to_col(e);
    }

    let dir = if hybrid_beats(c.col_to_bm25, &c) || hybrid_beats(c.bm25_to_col, &c) {
        if c.col_to_bm25 == c.bm25_to_col {
            if e.sel_col <= e.sel_bm25 {
                HybridDir::ColToBm25
            } else {
                HybridDir::Bm25ToCol
            }
        } else if c.col_to_bm25 < c.bm25_to_col {
            HybridDir::ColToBm25
        } else {
            HybridDir::Bm25ToCol
        }
    } else {
        HybridDir::None
    };

    HybridDecision { dir, costs: c }
}

/// Returns `true` when both directions apply (`sift_hybrid_both_apply`).
pub fn hybrid_both_apply(e: &HybridEst) -> bool {
    let d = hybrid_choose(e);
    d.costs.col_to_bm25 < f64::MAX && d.costs.bm25_to_col < f64::MAX
}

/// Resolves `HybridDir::Adaptive` once selectivities are bound (`sift_hybrid_pick`).
pub fn hybrid_pick(e: &HybridEst) -> HybridDir {
    let d = hybrid_choose(e);
    if d.costs.col_to_bm25 == d.costs.bm25_to_col {
        if e.sel_col <= e.sel_bm25 {
            HybridDir::ColToBm25
        } else {
            HybridDir::Bm25ToCol
        }
    } else if d.costs.col_to_bm25 < d.costs.bm25_to_col {
        HybridDir::ColToBm25
    } else {
        HybridDir::Bm25ToCol
    }
}

/// Cost of `HybridDir::Or` (`sift_hybrid_or_cost`).
pub fn hybrid_or_cost(e: &HybridEst) -> f64 {
    let rpg = e.rows / e.granules.max(1.0);
    let kept = e.rows * e.sel_col;
    let matched = e.rows * e.sel_bm25;
    let kept_fetch = if e.host == HybridHost::Table {
        HYB_TABLE_ROW
    } else if e.covered {
        HYB_F2_ROW + (1.0 - e.allvisfrac) * e.heap_fetch
    } else {
        e.heap_fetch
    };
    HYB_SETUP
        + e.bm25_dict_cost
        + e.col_granules * rpg * HYB_F2_ROW
        + kept * (HYB_BRIDGE_ADD + kept_fetch)
        + e.postings * HYB_POSTING
        + matched * e.heap_fetch
}

/// Cost of `HybridDir::Or` folded into groups (`sift_hybrid_or_agg_cost`).
pub fn hybrid_or_agg_cost(e: &HybridEst) -> f64 {
    let rpg = e.rows / e.granules.max(1.0);
    let matched = e.rows * e.sel_bm25;
    HYB_SETUP
        + e.bm25_dict_cost
        + e.col_granules * rpg * HYB_F2_ROW
        + e.postings * HYB_POSTING
        + matched * e.heap_fetch
}
