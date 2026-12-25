//! Adaptive non-raising conjunct ordering (`SiftAdaptiveFilter`).
//!
//! Exact port of `src/agg/filter_adapt.{h,c}`:
//! - Tracks per-conjunct EWMA pass rate, CPU ns/row, and I/O bytes/row.
//! - Reorders only non-raising conjuncts (`barrier_group == 0`) within contiguous
//!   segments separated by raising barriers (`barrier_group >= 1`), guaranteeing
//!   PostgreSQL raising-order parity.
//! - Applies 15% hysteresis (`0.85`), clusters same-column conjuncts, and runs a
//!   periodic exploration probe every 64 granules.

use sift_simd::popcount_u64;

pub const AFILT_WARMUP: u32 = 4;
pub const AFILT_EPOCH: u32 = 16;
pub const AFILT_EXPLORE: u32 = 64;
pub const AFILT_SAMPLE: u32 = 4;
pub const AFILT_HYSTERESIS: f64 = 0.85;
pub const AFILT_ALPHA: f64 = 0.25;
pub const AFILT_W_IO_WARM: f64 = 0.05;
pub const AFILT_W_IO_COLD: f64 = 0.8;
pub const AFILT_WINDOW: u32 = 32;

/// Prior cost class of a conjunct before runtime measurements (`SiftCostClass`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CostClass {
    Const = 0,
    BoolBits = 1,
    Rle = 2,
    DictBitset = 3,
    Delta = 4,
    Num64 = 5,
    Fsst = 6,
    DimSemi = 7,
    StrBlock = 8,
}

/// Prior nanoseconds per row for a `CostClass` (`sift_cost_class_ns`).
#[inline]
pub const fn cost_class_ns(c: CostClass) -> f64 {
    match c {
        CostClass::Const => 0.1,
        CostClass::BoolBits => 0.2,
        CostClass::Rle => 0.3,
        CostClass::DictBitset => 0.8,
        CostClass::Delta => 1.2,
        CostClass::Num64 => 1.5,
        CostClass::Fsst => 3.0,
        CostClass::DimSemi => 4.0,
        CostClass::StrBlock => 15.0,
    }
}

/// Initial metadata for one conjunct (`SiftConjunctInit`).
#[derive(Clone, Copy, Debug)]
pub struct ConjunctInit {
    pub col: i32,
    /// `0` = non-raising (free to reorder within its segment);
    /// `>= 1` = may raise an error (fixed barrier; never reordered across any predicate).
    pub barrier_group: u8,
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// Runtime EWMA state for one conjunct (`SiftConjunctState`).
#[derive(Clone, Copy, Debug)]
pub struct ConjunctState {
    pub col: i32,
    pub barrier_group: u8,
    pub seen: bool,
    pub seen_cpu: bool,
    pub pass: f64,
    pub cpu: f64,
    pub io: f64,
    pub total_rows_in: u64,
    pub total_rows_out: u64,
    pub total_skipped: u64,
}

/// Adaptive conjunct scheduler preserving raising-predicate barriers (`SiftAdaptiveFilter`).
#[derive(Clone, Debug)]
pub struct AdaptiveFilter {
    io_cold: bool,
    base_order: Vec<usize>,
    cur: Vec<usize>,
    seg_start: Vec<usize>,
    seg_end: Vec<usize>,
    explore_cursor: usize,
    explore_slot: Option<usize>,
    granules_seen: u32,
    n_reorders: u32,
    window: u32,
    st: Vec<ConjunctState>,
}

impl AdaptiveFilter {
    pub fn new(init: &[ConjunctInit], io_cold: bool) -> Self {
        let n = init.len();
        let mut af = Self {
            io_cold,
            base_order: vec![0; n],
            cur: vec![0; n],
            seg_start: vec![0; n],
            seg_end: vec![0; n],
            explore_cursor: 0,
            explore_slot: None,
            granules_seen: 0,
            n_reorders: 0,
            window: 0xFFFF,
            st: Vec::with_capacity(n),
        };
        af.reset(init, io_cold);
        af
    }

    pub fn reset(&mut self, init: &[ConjunctInit], io_cold: bool) {
        let n = init.len();
        self.io_cold = io_cold;
        self.explore_slot = None;
        self.explore_cursor = 0;
        self.granules_seen = 0;
        self.window = 0xFFFF;
        self.base_order.resize(n, 0);
        self.cur.resize(n, 0);
        self.seg_start.resize(n, 0);
        self.seg_end.resize(n, 0);
        self.st.clear();
        for (i, ci) in init.iter().enumerate() {
            self.st.push(ConjunctState {
                col: ci.col,
                barrier_group: ci.barrier_group,
                seen: false,
                seen_cpu: false,
                pass: ci.pass_prior.clamp(0.001, 0.99),
                cpu: ci.cpu_ns_row,
                io: ci.io_bytes_row,
                total_rows_in: 0,
                total_rows_out: 0,
                total_skipped: 0,
            });
            self.base_order[i] = i;
        }
        self.set_groups();
        self.sort_groups(1.0);
        self.cluster_columns();
        self.n_reorders = 0;
        self.cur.copy_from_slice(&self.base_order);
    }

    /// Conjunct evaluation order for the next granule (`sift_afilt_order`).
    #[inline]
    pub fn order(&self) -> &[usize] {
        &self.cur
    }

    /// Baseline learned order without temporary exploration overrides.
    #[inline]
    pub fn base_order(&self) -> &[usize] {
        &self.base_order
    }

    #[inline]
    pub const fn explore_slot(&self) -> Option<usize> {
        self.explore_slot
    }

    #[inline]
    pub const fn granules_seen(&self) -> u32 {
        self.granules_seen
    }

    #[inline]
    pub const fn n_reorders(&self) -> u32 {
        self.n_reorders
    }

    #[inline]
    pub fn states(&self) -> &[ConjunctState] {
        &self.st
    }

    #[inline]
    pub fn seg_start(&self) -> &[usize] {
        &self.seg_start
    }

    #[inline]
    pub fn seg_end(&self) -> &[usize] {
        &self.seg_end
    }

    #[inline]
    pub const fn explore_cursor(&self) -> usize {
        self.explore_cursor
    }

    #[inline]
    pub const fn window(&self) -> u32 {
        self.window
    }

    #[inline]
    pub const fn io_cold(&self) -> bool {
        self.io_cold
    }

    /// Reconstructs an [`AdaptiveFilter`] from raw serialized state (for C FFI parity).
    #[allow(clippy::too_many_arguments)]
    pub fn from_raw(
        io_cold: bool,
        base_order: Vec<usize>,
        cur: Vec<usize>,
        seg_start: Vec<usize>,
        seg_end: Vec<usize>,
        explore_cursor: usize,
        explore_slot: Option<usize>,
        granules_seen: u32,
        n_reorders: u32,
        window: u32,
        st: Vec<ConjunctState>,
    ) -> Self {
        Self {
            io_cold,
            base_order,
            cur,
            seg_start,
            seg_end,
            explore_cursor,
            explore_slot,
            granules_seen,
            n_reorders,
            window,
            st,
        }
    }

    /// Whether CPU timing should be sampled on the upcoming granule (`sift_afilt_sample_cpu`).
    #[inline]
    pub const fn sample_cpu(&self) -> bool {
        self.granules_seen < AFILT_WARMUP || self.granules_seen.is_multiple_of(AFILT_SAMPLE)
    }

    /// Whether the next granule is better read densely (`sift_afilt_dense`).
    #[inline]
    pub const fn dense(&self) -> bool {
        popcount_u64(self.window as u64) * 2 >= AFILT_WINDOW
    }

    /// Records measured conjunct statistics on a granule (`sift_afilt_record`).
    pub fn record(
        &mut self,
        slot: usize,
        rows_in: u32,
        rows_out: u32,
        cpu_ns: f64,
        io_bytes: u32,
        granule_rows: u32,
    ) {
        if slot >= self.st.len() || rows_in == 0 {
            return;
        }
        let s = &mut self.st[slot];
        s.pass = ewma(s.pass, f64::from(rows_out) / f64::from(rows_in), s.seen);
        if cpu_ns > 0.0 {
            s.cpu = ewma(s.cpu, cpu_ns / f64::from(rows_in), s.seen_cpu);
            s.seen_cpu = true;
        }
        if io_bytes > 0 && granule_rows > 0 {
            s.io = ewma(s.io, f64::from(io_bytes) / f64::from(granule_rows), s.seen);
        }
        s.seen = true;
        s.total_rows_in += u64::from(rows_in);
        s.total_rows_out += u64::from(rows_out);
    }

    /// Records that conjunct `slot` was skipped because an earlier conjunct eliminated all rows.
    pub fn skipped(&mut self, slot: usize) {
        if let Some(s) = self.st.get_mut(slot) {
            s.total_skipped += 1;
        }
    }

    /// Finishes a granule and updates ordering / exploration schedule (`sift_afilt_granule_done`).
    pub fn granule_done(&mut self, survived: bool) {
        self.window = (self.window << 1) | u32::from(survived);
        self.granules_seen += 1;
        let should_resort = self.granules_seen == AFILT_WARMUP
            || (self.granules_seen > AFILT_WARMUP
                && (self.granules_seen - AFILT_WARMUP).is_multiple_of(AFILT_EPOCH));
        if should_resort {
            self.sort_groups(AFILT_HYSTERESIS);
            self.cluster_columns();
        }
        self.cur.copy_from_slice(&self.base_order);
        self.explore_slot = None;
        if self.st.len() > 1
            && self.granules_seen.is_multiple_of(AFILT_EXPLORE)
            && let Some(pos) = self.pick_explore()
        {
            let front = self.seg_start[pos];
            let moved = self.base_order[pos];
            self.cur[front + 1..=pos].copy_from_slice(&self.base_order[front..pos]);
            self.cur[front] = moved;
            self.explore_slot = Some(moved);
        }
    }

    fn rank(&self, order: &[usize], pos: usize) -> f64 {
        let s = &self.st[order[pos]];
        let w = if self.io_cold {
            AFILT_W_IO_COLD
        } else {
            AFILT_W_IO_WARM
        };
        let mut io = s.io;
        for &prev_slot in &order[..pos] {
            if self.st[prev_slot].col == s.col {
                io = 0.0;
                break;
            }
        }
        (s.cpu + w * io) / (1.0 - s.pass).max(0.01)
    }

    fn set_groups(&mut self) {
        let n = self.st.len();
        let mut i = 0;
        while i < n {
            let mut j = i + 1;
            if self.st[i].barrier_group == 0 {
                while j < n && self.st[j].barrier_group == 0 {
                    j += 1;
                }
            }
            for k in i..j {
                self.seg_start[k] = i;
                self.seg_end[k] = j;
            }
            i = j;
        }
    }

    fn sort_groups(&mut self, hysteresis: f64) {
        let n = self.st.len();
        let mut a = 0;
        while a < n {
            let b = self.seg_end[a];
            for j in (a + 1)..b {
                let mut k = j;
                while k > a {
                    let rk = self.rank(&self.base_order, k);
                    let rp = self.rank(&self.base_order, k - 1);
                    if rk < rp * hysteresis {
                        self.base_order.swap(k, k - 1);
                        self.n_reorders += 1;
                        k -= 1;
                    } else {
                        break;
                    }
                }
            }
            a = b;
        }
    }

    fn cluster_columns(&mut self) {
        let n = self.st.len();
        let mut a = 0;
        while a < n {
            let b = self.seg_end[a];
            for pos in a..b {
                for q in (pos + 2)..b {
                    if self.st[self.base_order[q]].col == self.st[self.base_order[pos]].col {
                        let moved = self.base_order[q];
                        self.base_order.copy_within((pos + 1)..q, pos + 2);
                        self.base_order[pos + 1] = moved;
                        self.n_reorders += 1;
                        break;
                    }
                }
            }
            a = b;
        }
    }

    fn pick_explore(&mut self) -> Option<usize> {
        let n = self.st.len();
        for k in 0..n {
            let pos = (self.explore_cursor + k) % n;
            if self.st[self.base_order[pos]].barrier_group == 0 && pos != self.seg_start[pos] {
                self.explore_cursor = (pos + 1) % n;
                return Some(pos);
            }
        }
        None
    }
}

#[inline]
fn ewma(old: f64, sample: f64, seen: bool) -> f64 {
    if seen {
        old + AFILT_ALPHA * (sample - old)
    } else {
        sample
    }
}
