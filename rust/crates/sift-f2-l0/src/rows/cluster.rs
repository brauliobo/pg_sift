//! Orders the rows of equal sort columns by their other columns, where parts get smaller by it or
//! their granules prune better.

use core::cmp::Ordering;
use core::ops::Range;

use sift_alloc::BudgetVec;
use sift_codec::f8_key;
use sift_host::SiftError;

use crate::cluster_order::{
    AxisValues, ClusterKind, ClusterOrderPlan, ClusterRows, SIFT_CLUSTER_HASH_SLOTS, SIFT_CLUSTER_MAX_COLS,
    SIFT_CLUSTER_MAX_NDV, SIFT_CLUSTER_MIN_ROWS, SIFT_CLUSTER_MIN_RUN, SIFT_CLUSTER_MIN_SCORE,
    SIFT_CLUSTER_MORTON_MIN_NDV, SIFT_CLUSTER_MORTON_SAMPLE, SIFT_CLUSTER_MORTON3_MAX, SIFT_CLUSTER_PROBES,
    SIFT_CLUSTER_PRUNE_WEIGHT, SIFT_CLUSTER_RANKS, SIFT_CLUSTER_REPROBE, SIFT_CLUSTER_SAMPLE, compute_group_stats,
    hilbert_pos, morton_positions, perm_change_flags, sample_rank_scaled_val,
};
use crate::rows::cell::Value;
use crate::rows::column::Values;
use crate::rows::layout::Kind;
use crate::rows::table::Rows;

const NULL_HASH: u64 = 0x9E37_79B9_7F4A_7C15;

/// What the choice of an order asks of the code around it.
pub trait ClusterHost {
    fn hash_text(&self, text: &[u8]) -> u32;
    fn hash_number(&self, low: u32, high: u64) -> u64;
    /// The bytes which the addresses and the columns `cols` of the rows `picks` take, encoded.
    fn encoded_bytes(&self, rows: &Rows, cols: &[usize], picks: &[usize]) -> Result<u64, SiftError>;
}

/// The columns and granules of the part which the rows go to.
#[derive(Copy, Clone, Debug)]
pub struct ClusterPolicy<'a> {
    pub granule_rows: usize,
    pub time_col: Option<usize>,
    /// Columns of random values, which no order makes smaller.
    pub random: &'a [usize],
    /// Columns of numbers which stand for the texts of a dictionary.
    pub coded: &'a [usize],
    /// Whether an order may serve pruning alone.
    pub prune: bool,
}

/// Remembers from granule to granule whether an order pays, instead of measuring each one.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct ClusterGate {
    pub probes: u32,
    pub since: u32,
    pub moved: bool,
}

impl ClusterGate {
    pub const fn wants_trial(&self) -> bool {
        self.probes < SIFT_CLUSTER_PROBES || self.since >= SIFT_CLUSTER_REPROBE
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Clustered {
    pub moved: bool,
    pub cross_granule: bool,
}

struct Candidate {
    col: usize,
    ndv: i32,
    is_time: bool,
}

type Better = fn(&Candidate, &Candidate) -> bool;

/// The best candidates, the best first, and the earlier column first among equals.
fn best_cols(candidates: impl Iterator<Item = Candidate>, better: Better) -> Vec<usize> {
    let mut best: Vec<Candidate> = Vec::with_capacity(SIFT_CLUSTER_MAX_COLS + 1);
    for new in candidates {
        let at = best.iter().rposition(|old| !better(&new, old));
        best.insert(at.map_or(0, |at| at + 1), new);
        best.truncate(SIFT_CLUSTER_MAX_COLS);
    }
    best.iter().map(|candidate| candidate.col).collect()
}

fn plan_of<'p>(
    kind: ClusterKind,
    cols: &[usize],
    g0: usize,
    hilbert: &'p [u32],
    morton: &'p [u64],
) -> ClusterOrderPlan<'p> {
    let mut slots = [0; SIFT_CLUSTER_MAX_COLS];
    slots[..cols.len()].copy_from_slice(cols);
    ClusterOrderPlan { kind, ncols: cols.len(), g0, cols: slots, hilbert, morton }
}

struct Clusterer<'a, H> {
    rows: &'a Rows,
    host: &'a H,
    policy: &'a ClusterPolicy<'a>,
}

impl<H> ClusterRows for Clusterer<'_, H> {
    #[inline]
    fn same_cell(&self, col: usize, r1: i32, r2: i32) -> bool {
        self.cell_cmp(col, r1, r2) == Ordering::Equal
    }
    #[inline]
    fn cell_cmp(&self, col: usize, r1: i32, r2: i32) -> Ordering {
        let (column, a, b) = (self.rows.column(col), r1 as usize, r2 as usize);
        match (column.nulls()[a], column.nulls()[b]) {
            (false, false) => column.cmp_values(&self.rows.arena, a, b),
            (null_a, null_b) => null_a.cmp(&null_b),
        }
    }
    #[inline]
    fn same_group(&self, r1: i32, r2: i32) -> bool {
        let mut keys = self.rows.layout().sort().iter();
        keys.all(|key| self.same_cell(key.col, r1, r2))
    }
    #[inline]
    fn tid_cmp(&self, r1: i32, r2: i32) -> Ordering {
        let tids = self.rows.tids();
        tids[r1 as usize].cmp(&tids[r2 as usize])
    }
    #[inline]
    fn axis_values(&self, col: usize) -> AxisValues<'_> {
        let column = self.rows.column(col);
        match column.values() {
            Values::Int(vals) => AxisValues::Int { nulls: column.nulls(), vals },
            Values::Float(vals) => AxisValues::Float { nulls: column.nulls(), vals },
            Values::Text(_) => AxisValues::Other,
        }
    }
}

impl<H: ClusterHost> Clusterer<'_, H> {
    fn sample_rows(&self, max: usize) -> impl Iterator<Item = usize> + use<H> {
        let (len, count) = (self.rows.len(), self.rows.len().min(max));
        (0..count).map(move |at| at * len / count)
    }

    fn cell_hash(&self, col: usize, row: usize) -> u64 {
        let number = |bits: u64| self.host.hash_number(bits as u32, bits >> 32) | 1;
        match self.rows.cell(col, row).value {
            None => NULL_HASH,
            Some(Value::Int(value)) => self.host.hash_number(value as u32, (value >> 32) as u64) | 1,
            Some(Value::Float(value)) => number(value.to_bits()),
            Some(Value::Text(text)) => (u64::from(self.host.hash_text(text)) << 1) | 1,
        }
    }

    /// The distinct values in a sample of a column; more than the most that count are not told
    /// apart.
    fn sample_ndv(&self, col: usize) -> i32 {
        let mut seen = [0u64; SIFT_CLUSTER_HASH_SLOTS];
        let mut ndv = 0;
        for row in self.sample_rows(SIFT_CLUSTER_SAMPLE) {
            if ndv > SIFT_CLUSTER_MAX_NDV {
                break;
            }
            let hash = self.cell_hash(col, row);
            let mut slot = (hash >> 7) as usize % SIFT_CLUSTER_HASH_SLOTS;
            while seen[slot] != 0 && seen[slot] != hash {
                slot = (slot + 1) % SIFT_CLUSTER_HASH_SLOTS;
            }
            ndv += i32::from(seen[slot] == 0);
            seen[slot] = hash;
        }
        ndv
    }

    fn clusterable(&self) -> impl Iterator<Item = usize> + '_ {
        let layout = self.rows.layout();
        layout.top().iter().copied().filter(|col| {
            !layout.groups().iter().any(|group| group.col == *col)
                && !layout.sort().iter().any(|key| key.col == *col)
                && !self.policy.random.contains(col)
        })
    }

    fn numbers(&self) -> impl Iterator<Item = usize> + '_ {
        let kinds = self.rows.layout().kinds();
        self.clusterable().filter(|&col| kinds[col] != Kind::Text)
    }

    fn candidate(&self, col: usize) -> Candidate {
        Candidate { col, ndv: self.sample_ndv(col), is_time: self.policy.time_col == Some(col) }
    }

    fn few_valued_cols(&self, max_ndv: i32) -> Vec<usize> {
        let few = self.clusterable().map(|col| self.candidate(col));
        best_cols(few.filter(|it| (2..=max_ndv).contains(&it.ndv)), |a, b| a.ndv < b.ndv)
    }

    /// Two columns of many distinct numbers for a Hilbert curve, the time column first.
    fn curve_cols(&self) -> Option<[usize; 2]> {
        let is_time = |col: &usize| self.policy.time_col == Some(*col);
        let (time, rest): (Vec<_>, Vec<_>) = self.numbers().partition(is_time);
        let many = |col: &usize| self.sample_ndv(*col) > SIFT_CLUSTER_MAX_NDV;
        let mut cols = time.into_iter().chain(rest).filter(many);
        Some([cols.next()?, cols.next()?])
    }

    fn prunable_cols(&self) -> Vec<usize> {
        let plain = self.numbers().filter(|col| !self.policy.coded.contains(col));
        let varied = plain.map(|col| self.candidate(col)).filter(|it| it.ndv >= SIFT_CLUSTER_MORTON_MIN_NDV);
        best_cols(varied, |a, b| !b.is_time && (a.is_time || a.ndv > b.ndv))
    }

    /// Where each value of a column stands among a sample of it, from 0 to `max_rank`.
    fn ranks(&self, col: usize, sample: usize, max_rank: u32) -> Result<impl Iterator<Item = u32> + '_, SiftError> {
        let column = self.rows.column(col);
        let (nulls, values) = (column.nulls(), column.values());
        let key_at = move |row: usize| -> Option<i64> {
            if nulls[row] {
                return None;
            }
            match values {
                Values::Int(vals) => Some(vals[row]),
                Values::Float(vals) => Some(f8_key(vals[row])),
                Values::Text(_) => None,
            }
        };
        let sampled = self.sample_rows(sample);
        let mut sample = BudgetVec::collect(self.rows.budget(), sample, sampled.filter_map(key_at))?;
        sample.sort_unstable();
        Ok((0..self.rows.len()).map(move |row| {
            let key = key_at(row);
            sample_rank_scaled_val(key.is_none(), key.unwrap_or(0), &sample, max_rank)
        }))
    }

    fn order(&self, plan: &ClusterOrderPlan<'_>, limit: usize) -> Result<BudgetVec<i32>, SiftError> {
        let mut perm = BudgetVec::collect(self.rows.budget(), self.rows.len(), 0..self.rows.len() as i32)?;
        plan.order_rows(self, &mut perm, limit);
        Ok(perm)
    }

    fn encoded_bytes(&self, cols: &[usize], perm: Option<&[i32]>, at: Range<usize>) -> Result<i64, SiftError> {
        let picks = match perm {
            Some(perm) => BudgetVec::collect(self.rows.budget(), at.len(), perm[at].iter().map(|&row| row as usize)),
            None => BudgetVec::collect(self.rows.budget(), at.len(), at),
        }?;
        Ok(self.host.encoded_bytes(self.rows, cols, &picks)? as i64)
    }

    /// An order of all rows, or none when the order they have serves as well.
    fn best_order(&self, gated: bool, trial: bool) -> Result<Option<BudgetVec<i32>>, SiftError> {
        let (len, sorted) = (self.rows.len(), !self.rows.layout().sort().is_empty());
        if len < SIFT_CLUSTER_MIN_ROWS as usize || self.rows.layout().ncols() <= self.rows.layout().sort().len() {
            return Ok(None);
        }
        let granule = len.min(self.policy.granule_rows);
        let (groups, longest, lo, hi) = compute_group_stats(len, |a, b| self.same_group(a, b));
        let rows_per_group = len as f64 / groups as f64;
        let max_ndv = if sorted {
            f64::from(SIFT_CLUSTER_MAX_NDV).min(rows_per_group / 2.0) as i32
        } else {
            SIFT_CLUSTER_MAX_NDV
        };
        if self.policy.prune && !gated && len > granule && longest > granule {
            let cols = self.prunable_cols();
            if cols.len() >= 2 {
                return self.pruning_order(cols, granule, max_ndv, lo..hi);
            }
        }
        if rows_per_group < SIFT_CLUSTER_MIN_RUN {
            return Ok(None);
        }
        self.run_order(granule, max_ndv, trial)
    }

    fn pruning_order(
        &self,
        cols: Vec<usize>,
        granule: usize,
        max_ndv: i32,
        longest: Range<usize>,
    ) -> Result<Option<BudgetVec<i32>>, SiftError> {
        let few = self.few_valued_cols(max_ndv);
        let mut measured = cols.clone();
        measured.extend(few.iter().filter(|col| !cols.contains(col)));
        let (len, ncols) = (self.rows.len(), cols.len());
        let pruning = Pruning::new(self, cols, granule)?;
        if (0..ncols).any(|at| pruning.span(at..at + 1, None) <= 0.15) {
            return Ok(None);
        }
        let sample = longest.start..longest.start + longest.len().min(granule);
        let span = pruning.span(0..ncols, None);
        let bytes = self.encoded_bytes(&measured, None, sample.clone())?;
        let score = |perm: &[i32]| -> Result<f64, SiftError> {
            let saved = bytes - self.encoded_bytes(&measured, Some(perm), sample.clone())?;
            let narrowed = span - pruning.span(0..ncols, Some(perm));
            Ok(narrowed * SIFT_CLUSTER_PRUNE_WEIGHT + saved as f64 / sample.len().max(1) as f64)
        };
        let morton = BudgetVec::collect(self.rows.budget(), len, morton_positions(&pruning.ranks, len, ncols))?;
        let by_morton = plan_of(ClusterKind::Morton, &pruning.cols, granule, &[], &morton);
        let by_morton = self.order(&by_morton, len)?;
        let mut best = (score(&by_morton)?, by_morton);
        if !few.is_empty() {
            let by_snake = self.order(&plan_of(ClusterKind::Snake, &few, 0, &[], &[]), len)?;
            let snake = score(&by_snake)?;
            if snake > best.0 {
                best = (snake, by_snake);
            }
        }
        Ok((best.0 >= SIFT_CLUSTER_MIN_SCORE).then_some(best.1))
    }

    /// Orders the rows within each run of equal sort columns; a trial measures one granule first.
    fn run_order(&self, granule: usize, max_ndv: i32, trial: bool) -> Result<Option<BudgetVec<i32>>, SiftError> {
        let (mut kind, mut cols) = (ClusterKind::Snake, self.few_valued_cols(max_ndv));
        let mut hilbert = BudgetVec::new(self.rows.budget())?;
        if cols.is_empty()
            && self.rows.layout().sort().is_empty()
            && let Some([x, y]) = self.curve_cols()
        {
            let ranks = |col| self.ranks(col, SIFT_CLUSTER_SAMPLE, SIFT_CLUSTER_RANKS - 1);
            let positions = ranks(x)?.zip(ranks(y)?).map(|(x, y)| hilbert_pos(x, y));
            hilbert = BudgetVec::collect(self.rows.budget(), self.rows.len(), positions)?;
            (kind, cols) = (ClusterKind::Hilbert, vec![x, y]);
        }
        if cols.is_empty() {
            return Ok(None);
        }
        let plan = plan_of(kind, &cols, 0, &hilbert, &[]);
        if trial {
            let perm = self.order(&plan, granule)?;
            let before = self.encoded_bytes(&cols, None, 0..granule)?;
            let after = self.encoded_bytes(&cols, Some(&perm), 0..granule)?;
            if before - after < granule as i64 / 2 {
                return Ok(None);
            }
            if granule >= self.rows.len() {
                return Ok(Some(perm));
            }
        }
        self.order(&plan, self.rows.len()).map(Some)
    }
}

/// The ranks of the columns worth pruning by, one column after the other.
struct Pruning<'a> {
    rows: &'a Rows,
    cols: Vec<usize>,
    ranks: BudgetVec<u32>,
    max_rank: u32,
    granule: usize,
}

impl<'a> Pruning<'a> {
    fn new<H: ClusterHost>(from: &Clusterer<'a, H>, cols: Vec<usize>, granule: usize) -> Result<Self, SiftError> {
        let max_rank = if cols.len() == 3 { SIFT_CLUSTER_MORTON3_MAX } else { u32::MAX };
        let mut ranks = BudgetVec::collect(from.rows.budget(), cols.len() * from.rows.len(), [])?;
        for &col in &cols {
            from.ranks(col, SIFT_CLUSTER_MORTON_SAMPLE, max_rank)?.try_for_each(|rank| ranks.push(rank))?;
        }
        Ok(Self { rows: from.rows, ranks, cols, max_rank, granule })
    }

    /// The mean share of its ranks which each of the columns at `cols` spans in a granule.
    fn span(&self, cols: Range<usize>, perm: Option<&[i32]>) -> f64 {
        let len = self.rows.len();
        let granules = len.div_ceil(self.granule);
        if granules <= 1 || cols.is_empty() {
            return 1.0;
        }
        let count = granules * cols.len();
        let mut sum = 0.0;
        for lo in (0..len).step_by(self.granule) {
            for at in cols.clone() {
                let nulls = self.rows.column(self.cols[at]).nulls();
                let ranks = &self.ranks[at * len..(at + 1) * len];
                let mut bounds: Option<(u32, u32)> = None;
                for row in lo..(lo + self.granule).min(len) {
                    let row = perm.map_or(row, |perm| perm[row] as usize);
                    if !nulls[row] {
                        let (min, max) = bounds.unwrap_or((ranks[row], ranks[row]));
                        bounds = Some((min.min(ranks[row]), max.max(ranks[row])));
                    }
                }
                let width = bounds.map_or(0, |(min, max)| max - min);
                sum += f64::from(width) / f64::from(self.max_rank);
            }
        }
        sum / count as f64
    }
}

impl Rows {
    /// Orders sorted rows of equal sort columns by their other columns where that pays.
    pub fn cluster(
        &mut self,
        host: &impl ClusterHost,
        policy: &ClusterPolicy<'_>,
        gate: Option<&mut ClusterGate>,
    ) -> Result<Clustered, SiftError> {
        let trial = gate.as_deref().is_none_or(ClusterGate::wants_trial);
        let gated = gate.is_some();
        let skip = !trial && gate.as_deref().is_some_and(|gate| !gate.moved);
        let perm = if skip {
            None
        } else {
            let rows = &*self;
            Clusterer { rows, host, policy }.best_order(gated, trial)?
        };
        let mut done = Clustered::default();
        if let Some(perm) = perm {
            let granule = self.len().min(policy.granule_rows);
            (done.moved, done.cross_granule) = perm_change_flags(&perm, granule);
            if done.moved {
                self.permute(&perm)?;
            }
        }
        if let Some(gate) = gate {
            *gate = if trial {
                ClusterGate { probes: gate.probes + 1, since: 0, moved: done.moved }
            } else {
                ClusterGate { since: gate.since + 1, ..*gate }
            };
        }
        Ok(done)
    }
}
