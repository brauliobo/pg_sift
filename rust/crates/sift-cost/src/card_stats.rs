//! Zero-I/O cardinality statistics view types, equal-depth histogram helpers,
//! Yao NDV (`card_ndv`, `card_ndv_multi`), mean, and scope root row probes
//! (`src/agg/cost/card_est.{h,c}`, `src/col/hist.h`).

pub const CARD_MCV_MAX: usize = 16;
pub const CARD_HIST_BUCKETS: usize = 16;
pub const CARD_MAX_PREDS: usize = 32;
pub const CARD_TRUST_THRESHOLD: f64 = 0.5;
pub const CARD_SCOPE_EXACT_MAX: usize = 256;

pub const CSTAT_HAS_RANGE: u16 = 1 << 0;
pub const CSTAT_HAS_NDV: u16 = 1 << 1;
pub const CSTAT_HAS_KEY_PRESENT: u16 = 1 << 2;
pub const CSTAT_HAS_HIST: u16 = 1 << 3;
pub const CSTAT_HAS_MCV: u16 = 1 << 4;
pub const CSTAT_HAS_MEAN: u16 = 1 << 5;
pub const CSTAT_SAMPLED: u16 = 1 << 6;
pub const CSTAT_HAS_SKIP: u16 = 1 << 7;
pub const CSTAT_KEY_LEAF: u16 = 1 << 8;
pub const CSTAT_HAS_MSTATS: u16 = 1 << 9;
pub const CSTAT_HIST_REST: u16 = 1 << 10;

pub const MCV_IS_HASH: u32 = 1;
pub const CZONE_KEY_NONE: u32 = 1;
pub const CZONE_KEY_ALL: u32 = 2;

const NDV_DAMPING: f64 = 0.75;

#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct CardMcv {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct ColCardStats {
    pub col: u16,
    pub flags: u16,
    pub total_rows: u64,
    pub null_rows: u64,
    pub key_present_rows: u64,
    pub unheld_rows: u64,
    pub ndv_est: f64,
    pub avg_comp_bytes_row: f64,
    pub avg_dec_bytes_row: f64,
    pub zone_overlap_ratio: f64,
    pub zone_monotonicity: f64,
    pub min_i64: i64,
    pub max_i64: i64,
    pub skip_cover: f64,
    pub skip_keys: f64,
    pub mean: f64,
    /// `n_hist + 1` fence values for `n_hist` equal-depth buckets (`<= 16`).
    pub hist_bounds: Vec<i64>,
    pub mcvs: Vec<CardMcv>,
}

impl ColCardStats {
    #[inline]
    pub fn n_hist(&self) -> usize {
        self.hist_bounds
            .len()
            .saturating_sub(1)
            .min(CARD_HIST_BUCKETS)
    }

    #[inline]
    pub fn n_mcv(&self) -> usize {
        self.mcvs.len().min(CARD_MCV_MAX)
    }
}

/// Zero-copy read-only view of one column's cardinality statistics (`SiftColCardStats`).
pub trait ColCardStatsSource {
    fn flags(&self) -> u16;
    fn total_rows(&self) -> u64;
    fn null_rows(&self) -> u64;
    fn key_present_rows(&self) -> u64;
    fn unheld_rows(&self) -> u64;
    fn ndv_est(&self) -> f64;
    fn avg_comp_bytes_row(&self) -> f64;
    fn avg_dec_bytes_row(&self) -> f64;
    fn zone_overlap_ratio(&self) -> f64;
    fn zone_monotonicity(&self) -> f64;
    fn min_i64(&self) -> i64;
    fn max_i64(&self) -> i64;
    fn skip_cover(&self) -> f64;
    fn skip_keys(&self) -> f64;
    fn mean(&self) -> f64;
    /// `n_hist + 1` fence values for `n_hist` equal-depth buckets, or empty when none.
    fn hist_fences(&self) -> &[i64];
    /// Number of valid MCV entries (`<= CARD_MCV_MAX`).
    fn n_mcv(&self) -> usize;
    /// Returns the `idx`-th MCV entry (`idx < self.n_mcv()`).
    fn mcv(&self, idx: usize) -> CardMcv;

    #[inline]
    fn n_hist(&self) -> usize {
        self.hist_fences()
            .len()
            .saturating_sub(1)
            .min(CARD_HIST_BUCKETS)
    }
}

impl ColCardStatsSource for ColCardStats {
    #[inline]
    fn flags(&self) -> u16 {
        self.flags
    }
    #[inline]
    fn total_rows(&self) -> u64 {
        self.total_rows
    }
    #[inline]
    fn null_rows(&self) -> u64 {
        self.null_rows
    }
    #[inline]
    fn key_present_rows(&self) -> u64 {
        self.key_present_rows
    }
    #[inline]
    fn unheld_rows(&self) -> u64 {
        self.unheld_rows
    }
    #[inline]
    fn ndv_est(&self) -> f64 {
        self.ndv_est
    }
    #[inline]
    fn avg_comp_bytes_row(&self) -> f64 {
        self.avg_comp_bytes_row
    }
    #[inline]
    fn avg_dec_bytes_row(&self) -> f64 {
        self.avg_dec_bytes_row
    }
    #[inline]
    fn zone_overlap_ratio(&self) -> f64 {
        self.zone_overlap_ratio
    }
    #[inline]
    fn zone_monotonicity(&self) -> f64 {
        self.zone_monotonicity
    }
    #[inline]
    fn min_i64(&self) -> i64 {
        self.min_i64
    }
    #[inline]
    fn max_i64(&self) -> i64 {
        self.max_i64
    }
    #[inline]
    fn skip_cover(&self) -> f64 {
        self.skip_cover
    }
    #[inline]
    fn skip_keys(&self) -> f64 {
        self.skip_keys
    }
    #[inline]
    fn mean(&self) -> f64 {
        self.mean
    }
    #[inline]
    fn hist_fences(&self) -> &[i64] {
        let nh = ColCardStats::n_hist(self);
        if nh > 0 {
            &self.hist_bounds[..=nh]
        } else {
            &[]
        }
    }
    #[inline]
    fn n_mcv(&self) -> usize {
        ColCardStats::n_mcv(self)
    }
    #[inline]
    fn mcv(&self, idx: usize) -> CardMcv {
        self.mcvs[idx]
    }
}

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct CardZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

impl CardZone {
    pub const UNBOUNDED: Self = Self {
        min: i64::MIN,
        max: i64::MAX,
        nnull: 0,
        flags: 0,
    };
}

#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct SampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub weight: f32,
    pub tid_min: u64,
    pub tid_max: u64,
}

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct CardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct CardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub ndv_est: f64,
}

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct CardScopeRoot {
    pub key: i64,
    pub nrows: u64,
}

/// Zero-I/O summary view of one columnar store (`SiftCardStatsView`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct CardStatsView {
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub total_bytes: u64,
    pub nfiles: u32,
    pub has_l0: bool,
    pub rows_from_pg: bool,
    pub cols: Vec<ColCardStats>,
    pub parts: Vec<CardPartition>,
    pub sample: Vec<SampleGranule>,
    /// Flat `[ncols * sample.len()]` matrix of sampled zones (`col * n_sample + g`).
    pub sample_zones: Vec<CardZone>,
    /// Sorted by `key`.
    pub scope: Vec<CardScopeRoot>,
    pub scope_total_rows: u64,
    pub joints: Vec<CardJoint>,
}

impl CardStatsView {
    #[inline]
    pub fn col(&self, col: usize) -> Option<&ColCardStats> {
        self.cols.get(col)
    }

    #[inline]
    pub fn zone(&self, col: usize, g: usize) -> CardZone {
        let n_sample = self.sample.len();
        let idx = col.saturating_mul(n_sample).saturating_add(g);
        self.sample_zones
            .get(idx)
            .copied()
            .unwrap_or(CardZone::UNBOUNDED)
    }
}

/// Zero-copy read-only view of one columnar store's cardinality statistics (`SiftCardStatsView`).
pub trait CardStatsSource {
    type Col: ColCardStatsSource;

    fn total_live_rows(&self) -> u64;
    fn total_granules(&self) -> u64;
    fn has_l0(&self) -> bool;
    fn ncols(&self) -> usize;
    fn col(&self, col: usize) -> Option<&Self::Col>;
    fn nparts(&self) -> usize;
    fn part(&self, idx: usize) -> Option<CardPartition>;
    fn n_sample(&self) -> usize;
    fn sample(&self, g: usize) -> SampleGranule;
    fn zone(&self, col: usize, g: usize) -> CardZone;
    fn n_scope(&self) -> usize;
    fn scope_at(&self, idx: usize) -> CardScopeRoot;
    fn scope_total_rows(&self) -> u64;
    fn n_joints(&self) -> usize;
    fn joint_at(&self, idx: usize) -> CardJoint;
}

impl CardStatsSource for CardStatsView {
    type Col = ColCardStats;

    #[inline]
    fn total_live_rows(&self) -> u64 {
        self.total_live_rows
    }
    #[inline]
    fn total_granules(&self) -> u64 {
        self.total_granules
    }
    #[inline]
    fn has_l0(&self) -> bool {
        self.has_l0
    }
    #[inline]
    fn ncols(&self) -> usize {
        self.cols.len()
    }
    #[inline]
    fn col(&self, col: usize) -> Option<&ColCardStats> {
        CardStatsView::col(self, col)
    }
    #[inline]
    fn nparts(&self) -> usize {
        self.parts.len()
    }
    #[inline]
    fn part(&self, idx: usize) -> Option<CardPartition> {
        self.parts.get(idx).copied()
    }
    #[inline]
    fn n_sample(&self) -> usize {
        self.sample.len()
    }
    #[inline]
    fn sample(&self, g: usize) -> SampleGranule {
        self.sample[g]
    }
    #[inline]
    fn zone(&self, col: usize, g: usize) -> CardZone {
        CardStatsView::zone(self, col, g)
    }
    #[inline]
    fn n_scope(&self) -> usize {
        self.scope.len()
    }
    #[inline]
    fn scope_at(&self, idx: usize) -> CardScopeRoot {
        self.scope[idx]
    }
    #[inline]
    fn scope_total_rows(&self) -> u64 {
        self.scope_total_rows
    }
    #[inline]
    fn n_joints(&self) -> usize {
        self.joints.len()
    }
    #[inline]
    fn joint_at(&self, idx: usize) -> CardJoint {
        self.joints[idx]
    }
}

#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum CardPredKind {
    IsNull,
    IsNotNull,
    KeyExists,
    KeyAbsent,
    #[default]
    Eq,
    In,
    Range,
    LikePrefix,
    ScopeIn,
}

#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct CardPred {
    pub kind: CardPredKind,
    pub col: u16,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub vals: Vec<u64>,
    pub is_hash: bool,
    pub unknown_len: bool,
    pub dict_absent: bool,
    pub dict_lo: u32,
    pub dict_hi: u32,
    pub dict_n: u32,
}

/// Zero-copy borrowed predicate view (`SiftCardPred`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct CardPredRef<'a> {
    pub kind: CardPredKind,
    pub col: u16,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub vals: &'a [u64],
    pub is_hash: bool,
    pub unknown_len: bool,
    pub dict_absent: bool,
    pub dict_lo: u32,
    pub dict_hi: u32,
    pub dict_n: u32,
}

impl CardPredRef<'_> {
    pub const EMPTY: Self = Self {
        kind: CardPredKind::Eq,
        col: 0,
        has_lo: false,
        has_hi: false,
        lo: 0,
        hi: 0,
        vals: &[],
        is_hash: false,
        unknown_len: false,
        dict_absent: false,
        dict_lo: 0,
        dict_hi: 0,
        dict_n: 0,
    };
}

impl CardPred {
    #[inline]
    pub fn as_ref_view(&self) -> CardPredRef<'_> {
        CardPredRef {
            kind: self.kind,
            col: self.col,
            has_lo: self.has_lo,
            has_hi: self.has_hi,
            lo: self.lo,
            hi: self.hi,
            vals: &self.vals,
            is_hash: self.is_hash,
            unknown_len: self.unknown_len,
            dict_absent: self.dict_absent,
            dict_lo: self.dict_lo,
            dict_hi: self.dict_hi,
            dict_n: self.dict_n,
        }
    }
}

#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct CardQuery {
    pub preds: Vec<CardPred>,
    pub has_window: bool,
    pub win_lo: i64,
    pub win_hi: i64,
    pub lead_col: Option<u16>,
    pub payload_cols: Vec<u16>,
    pub has_uncovered: bool,
}

/// Zero-copy read-only view of a cardinality query (`SiftCardQuery`).
pub trait CardQuerySource {
    fn npreds(&self) -> usize;
    fn pred(&self, idx: usize) -> CardPredRef<'_>;
    fn has_window(&self) -> bool;
    fn win_lo(&self) -> i64;
    fn win_hi(&self) -> i64;
    fn lead_col(&self) -> Option<u16>;
    fn payload_cols(&self) -> &[u16];
    fn has_uncovered(&self) -> bool;
}

impl CardQuerySource for CardQuery {
    #[inline]
    fn npreds(&self) -> usize {
        self.preds.len()
    }
    #[inline]
    fn pred(&self, idx: usize) -> CardPredRef<'_> {
        self.preds[idx].as_ref_view()
    }
    #[inline]
    fn has_window(&self) -> bool {
        self.has_window
    }
    #[inline]
    fn win_lo(&self) -> i64 {
        self.win_lo
    }
    #[inline]
    fn win_hi(&self) -> i64 {
        self.win_hi
    }
    #[inline]
    fn lead_col(&self) -> Option<u16> {
        self.lead_col
    }
    #[inline]
    fn payload_cols(&self) -> &[u16] {
        &self.payload_cols
    }
    #[inline]
    fn has_uncovered(&self) -> bool {
        self.has_uncovered
    }
}

/// Stack-allocated cardinality estimate with zero heap allocations.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct CardEstBuf {
    pub total_live_rows: f64,
    pub est_rows: f64,
    pub selectivity: f64,
    pub g_eff: f64,
    pub g_total: f64,
    pub b_pred_comp: f64,
    pub b_pay_dec: f64,
    pub key_correlation: f64,
    pub confidence: f64,
    pub exact_zero: bool,
    pub used_scope_l2: bool,
    pub npreds: usize,
    pub decided: [f64; CARD_MAX_PREDS],
    pub shared: [bool; CARD_MAX_PREDS],
    pub has_uncovered_quals: bool,
}

impl Default for CardEstBuf {
    fn default() -> Self {
        Self {
            total_live_rows: 0.0,
            est_rows: 1.0,
            selectivity: 1.0,
            g_eff: 0.0,
            g_total: 0.0,
            b_pred_comp: 0.0,
            b_pay_dec: 0.0,
            key_correlation: 0.0,
            confidence: 0.0,
            exact_zero: false,
            used_scope_l2: false,
            npreds: 0,
            decided: [0.0; CARD_MAX_PREDS],
            shared: [false; CARD_MAX_PREDS],
            has_uncovered_quals: false,
        }
    }
}

impl From<CardEstBuf> for CardEst {
    fn from(b: CardEstBuf) -> Self {
        let np = b.npreds.min(CARD_MAX_PREDS);
        Self {
            total_live_rows: b.total_live_rows,
            est_rows: b.est_rows,
            selectivity: b.selectivity,
            g_eff: b.g_eff,
            g_total: b.g_total,
            b_pred_comp: b.b_pred_comp,
            b_pay_dec: b.b_pay_dec,
            key_correlation: b.key_correlation,
            confidence: b.confidence,
            exact_zero: b.exact_zero,
            used_scope_l2: b.used_scope_l2,
            decided: b.decided[..np].to_vec(),
            shared: b.shared[..np].to_vec(),
            has_uncovered_quals: b.has_uncovered_quals,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct CardEst {
    pub total_live_rows: f64,
    pub est_rows: f64,
    pub selectivity: f64,
    pub g_eff: f64,
    pub g_total: f64,
    pub b_pred_comp: f64,
    pub b_pay_dec: f64,
    pub key_correlation: f64,
    pub confidence: f64,
    pub exact_zero: bool,
    pub used_scope_l2: bool,
    pub decided: Vec<f64>,
    pub shared: Vec<bool>,
    pub has_uncovered_quals: bool,
}

impl Default for CardEst {
    fn default() -> Self {
        Self {
            total_live_rows: 0.0,
            est_rows: 1.0,
            selectivity: 1.0,
            g_eff: 0.0,
            g_total: 0.0,
            b_pred_comp: 0.0,
            b_pay_dec: 0.0,
            key_correlation: 0.0,
            confidence: 0.0,
            exact_zero: false,
            used_scope_l2: false,
            decided: Vec::new(),
            shared: Vec::new(),
            has_uncovered_quals: false,
        }
    }
}

/// Returns whether the planner should replace PG's row estimate with `est`
/// (`confidence >= 0.5` and no RLS / security barrier).
#[inline]
pub fn should_trust_estimate(est: &CardEst, has_rls: bool, has_security_barrier: bool) -> bool {
    !has_rls && !has_security_barrier && est.confidence >= CARD_TRUST_THRESHOLD
}

/// Share of rows of an integer equal-depth histogram below `t` (`sift_hist_below`).
#[inline]
pub fn hist_below(fences: &[i64], t: f64) -> f64 {
    let nb = fences.len().saturating_sub(1);
    if nb == 0 {
        return 0.0;
    }
    let mut a = fences[0] as f64;
    if t <= a {
        return 0.0;
    }
    for b in 0..nb {
        let c = (fences[b + 1] as f64) + if b + 1 < nb { 0.5 } else { 1.0 };
        if t < c {
            return ((b as f64) + (t - a) / (c - a)) / (nb as f64);
        }
        a = c;
    }
    1.0
}

/// Share of rows of an integer equal-depth histogram in `[lo, hi]` (`sift_hist_range`).
#[inline]
pub fn hist_range(fences: &[i64], lo: i64, hi: i64) -> f64 {
    (hist_below(fences, (hi as f64) + 1.0) - hist_below(fences, lo as f64)).max(0.0)
}

#[inline]
pub(crate) fn clamp01(x: f64) -> f64 {
    x.clamp(0.0, 1.0)
}

#[inline]
pub(crate) fn frac_of(part: u64, whole: u64) -> f64 {
    if whole > 0 {
        clamp01((part as f64) / (whole as f64))
    } else {
        0.0
    }
}

#[inline]
pub(crate) fn null_frac<C: ColCardStatsSource>(cs: &C) -> f64 {
    frac_of(cs.null_rows(), cs.total_rows())
}

pub(crate) fn mcv_sum<C: ColCardStatsSource>(cs: &C) -> f64 {
    if (cs.flags() & CSTAT_HAS_MCV) == 0 {
        return 0.0;
    }
    let n = cs.n_mcv().min(CARD_MCV_MAX);
    (0..n).map(|i| f64::from(cs.mcv(i).freq)).sum()
}

/// Mean of non-NULL values of an integer leaf (`sift_card_mean`).
pub fn card_mean<C: ColCardStatsSource>(cs: &C) -> Option<f64> {
    let flags = cs.flags();
    if (flags & CSTAT_HAS_MEAN) != 0 {
        return Some(cs.mean());
    }
    if (flags & CSTAT_HAS_RANGE) == 0 {
        return None;
    }
    let fences = cs.hist_fences();
    let n_hist = fences.len().saturating_sub(1).min(CARD_HIST_BUCKETS);
    if (flags & CSTAT_HAS_HIST) == 0 || n_hist == 0 {
        return Some(((cs.min_i64() as f64) + (cs.max_i64() as f64)) / 2.0);
    }
    let sum: f64 = (0..n_hist)
        .map(|b| ((fences[b] as f64) + (fences[b + 1] as f64)) / 2.0)
        .sum();
    let rest_mean = sum / (n_hist as f64);
    if (flags & CSTAT_HIST_REST) == 0 {
        return Some(rest_mean);
    }
    let mut w = (1.0 - null_frac(cs) - mcv_sum(cs)).max(0.0);
    let mut s = w * rest_mean;
    let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
    for i in 0..n_mcv {
        let m = cs.mcv(i);
        if (m.flags & MCV_IS_HASH) == 0 {
            let f = f64::from(m.freq);
            s += f * ((m.val_or_hash as i64) as f64);
            w += f;
        }
    }
    Some(if w > 0.0 { s / w } else { rest_mean })
}

/// Yao distinct-value estimate surviving `r_out` rows out of `n` (`sift_card_ndv`).
#[inline]
pub fn card_ndv(d: f64, n: f64, r_out: f64) -> f64 {
    let r = r_out.min(n);
    if d <= 1.0 || r <= 0.0 {
        return d.min(r.max(0.0));
    }
    if r >= n {
        return d;
    }
    let yao = d * (1.0 - ((n / d) * (-r / n).ln_1p()).exp());
    d.min(r).min(yao)
}

/// Multi-key damped group estimate (`sift_card_ndv_multi`, `NDV_DAMPING = 0.75`).
pub fn card_ndv_multi(d: &[f64], r_out: f64, cells: f64) -> f64 {
    if d.is_empty() {
        return 1.0;
    }
    let mut imax = 0usize;
    for (i, &val) in d.iter().enumerate() {
        if val > d[imax] {
            imax = i;
        }
    }
    let mut prod = 1.0;
    for (i, &val) in d.iter().enumerate() {
        if i != imax {
            prod *= val.max(1.0).powf(NDV_DAMPING);
        }
    }
    let best = r_out.min(d[imax] * prod);
    if cells > 0.0 { best.min(cells) } else { best }
}

/// Scope root row count for `keys`, returning `(rows, exact)` (`sift_card_scope_rows`).
pub fn card_scope_rows<S: CardStatsSource>(s: &S, keys: &[u64]) -> (f64, bool) {
    let n_scope = s.n_scope();
    if keys.is_empty() || n_scope == 0 {
        return (0.0, true);
    }
    let probe = |key: u64| -> f64 {
        let k = key as i64;
        let mut lo = 0usize;
        let mut hi = n_scope;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let root = s.scope_at(mid);
            match root.key.cmp(&k) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return root.nrows as f64,
            }
        }
        0.0
    };
    if keys.len() <= CARD_SCOPE_EXACT_MAX {
        let rows = keys.iter().map(|&k| probe(k)).sum();
        return (rows, true);
    }
    let mut rows = 0.0;
    for i in 0..CARD_SCOPE_EXACT_MAX {
        let k = (i * keys.len()) / CARD_SCOPE_EXACT_MAX;
        rows += probe(keys[k]);
    }
    rows *= (keys.len() as f64) / (CARD_SCOPE_EXACT_MAX as f64);
    let total = s.scope_total_rows();
    if total > 0 && rows > (total as f64) {
        rows = total as f64;
    }
    (rows, false)
}
