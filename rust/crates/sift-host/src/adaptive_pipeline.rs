//! Pure-Rust adaptive predicate pipeline (`CAdaptivePipeline` / `CAdaptOp`,
//! `#![forbid(unsafe_code)]`).

pub const SIFT_APIPE_MAX_OPS: usize = 64;
pub const SIFT_APIPE_WARMUP_GRAN: u32 = 4;
pub const SIFT_APIPE_EPOCH_GRAN: u32 = 16;
pub const SIFT_APIPE_EXPLORE_GRAN: u32 = 64;
pub const SIFT_APIPE_HYSTERESIS: f64 = 0.85;
pub const SIFT_APIPE_EWMA_ALPHA: f64 = 0.25;
pub const SIFT_APIPE_DENSE_SURVIVAL: f64 = 0.5;
pub const SIFT_APIPE_IO_WEIGHT_WARM: f64 = 0.05;
pub const SIFT_APIPE_IO_WEIGHT_COLD: f64 = 0.8;
pub const SPSTAGE_SKIP_INDEX: i32 = 0;
pub const PRIOR_CPU_NS: [f64; 5] = [2.0, 5.0, 12.0, 25.0, 200.0];

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CAdaptOp {
    pub op_idx: u16,
    pub col: i16,
    pub stage: i32,
    pub barrier_group: u8,
    pub disabled: bool,
    pub seen: bool,
    pub ewma_pass: f64,
    pub ewma_cpu_ns: f64,
    pub ewma_io_bytes: f64,
    pub rank: f64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub early_exits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CAdaptivePipeline {
    pub n_ops: u16,
    pub n_active: u16,
    pub order: [u16; SIFT_APIPE_MAX_OPS],
    pub next: [u16; SIFT_APIPE_MAX_OPS],
    pub ops: [CAdaptOp; SIFT_APIPE_MAX_OPS],
    pub gran_survival: f64,
    pub granules_seen: u32,
    pub next_explore_at: u32,
    pub explore_cursor: u16,
    pub reorders: u32,
    pub io_cold: bool,
}

impl Default for CAdaptivePipeline {
    fn default() -> Self {
        Self {
            n_ops: 0,
            n_active: 0,
            order: [0; SIFT_APIPE_MAX_OPS],
            next: [0; SIFT_APIPE_MAX_OPS],
            ops: [CAdaptOp::default(); SIFT_APIPE_MAX_OPS],
            gran_survival: 0.0,
            granules_seen: 0,
            next_explore_at: 0,
            explore_cursor: 0,
            reorders: 0,
            io_cold: false,
        }
    }
}

impl CAdaptivePipeline {
    #[inline]
    pub fn init(&mut self) {
        *self = Self::default();
        self.gran_survival = 1.0;
        self.next_explore_at = SIFT_APIPE_EXPLORE_GRAN;
    }

    pub fn add(&mut self, op_idx: u16, col: i16, stage: i32, barrier_group: u8) -> u16 {
        let slot = self.n_ops;
        if (slot as usize) >= SIFT_APIPE_MAX_OPS {
            return slot;
        }
        let prior = PRIOR_CPU_NS
            .get(stage as usize)
            .copied()
            .unwrap_or(PRIOR_CPU_NS[4]);
        let op = &mut self.ops[slot as usize];
        op.op_idx = op_idx;
        op.col = col;
        op.stage = stage;
        op.barrier_group = barrier_group;
        op.ewma_pass = 0.5;
        op.ewma_cpu_ns = prior;
        self.n_ops = slot + 1;
        slot
    }

    pub fn start(&mut self) {
        let n_ops = self.n_ops as usize;
        for i in 0..n_ops {
            let op = self.ops[i];
            let op_bk = block_key(&op);
            let op_rk = rank_of(self, &op, None);
            let mut at = i;
            while at > 0 {
                let prev = self.ops[self.order[at - 1] as usize];
                let prev_bk = block_key(&prev);
                if prev_bk > op_bk || (prev_bk == op_bk && rank_of(self, &prev, None) > op_rk) {
                    self.order[at] = self.order[at - 1];
                    at -= 1;
                } else {
                    break;
                }
            }
            self.order[at] = i as u16;
        }
        make_next(self);
    }

    pub fn record(&mut self, slot: u16, rows_in: u32, rows_out: u32, cpu_ns: f64, io_bytes: f64) {
        if rows_in == 0 {
            return;
        }
        let op = &mut self.ops[slot as usize];
        let n = f64::from(rows_in);
        let (pass, cpu, io) = (f64::from(rows_out) / n, cpu_ns / n, io_bytes / n);
        if !op.seen {
            op.ewma_pass = pass;
            op.ewma_cpu_ns = cpu;
            op.ewma_io_bytes = io;
            op.seen = true;
        } else {
            op.ewma_pass = ewma(op.ewma_pass, pass);
            op.ewma_cpu_ns = ewma(op.ewma_cpu_ns, cpu);
            op.ewma_io_bytes = ewma(op.ewma_io_bytes, io);
        }
        op.rows_in = op.rows_in.wrapping_add(u64::from(rows_in));
        op.rows_out = op.rows_out.wrapping_add(u64::from(rows_out));
        if rows_out == 0 {
            op.early_exits = op.early_exits.wrapping_add(1);
        }
    }

    pub fn granule_done(&mut self, survived: bool) {
        let sv = if survived { 1.0 } else { 0.0 };
        self.gran_survival = if self.granules_seen == 0 {
            sv
        } else {
            ewma(self.gran_survival, sv)
        };
        self.granules_seen = self.granules_seen.wrapping_add(1);
        if self.granules_seen == SIFT_APIPE_WARMUP_GRAN
            || (self.granules_seen > SIFT_APIPE_WARMUP_GRAN
                && (self.granules_seen - SIFT_APIPE_WARMUP_GRAN)
                    .is_multiple_of(SIFT_APIPE_EPOCH_GRAN))
        {
            reorder(self);
        }
        make_next(self);
        if self.n_ops > 1 && self.granules_seen >= self.next_explore_at {
            explore(self);
            self.next_explore_at = self.next_explore_at.wrapping_add(SIFT_APIPE_EXPLORE_GRAN);
        }
    }

    #[inline]
    pub fn active_order(&self) -> &[u16] {
        &self.next[..self.n_active as usize]
    }

    #[inline]
    pub fn is_dense(&self) -> bool {
        self.gran_survival >= SIFT_APIPE_DENSE_SURVIVAL
    }
}

#[inline]
pub fn ewma(cur: f64, x: f64) -> f64 {
    cur + SIFT_APIPE_EWMA_ALPHA * (x - cur)
}

#[inline]
pub fn rank_of(p: &CAdaptivePipeline, op: &CAdaptOp, prev: Option<&CAdaptOp>) -> f64 {
    let w_io = if p.io_cold {
        SIFT_APIPE_IO_WEIGHT_COLD
    } else {
        SIFT_APIPE_IO_WEIGHT_WARM
    };
    let io = match prev {
        Some(pr) if op.col >= 0 && pr.col == op.col => 0.0,
        _ => op.ewma_io_bytes,
    };
    let drop = 1.0 - op.ewma_pass;
    let denom = if drop > 0.01 { drop } else { 0.01 };
    (op.ewma_cpu_ns + w_io * io) / denom
}

#[inline]
pub fn same_block(a: &CAdaptOp, b: &CAdaptOp) -> bool {
    a.barrier_group == b.barrier_group
        && (a.stage == SPSTAGE_SKIP_INDEX) == (b.stage == SPSTAGE_SKIP_INDEX)
}

#[inline]
pub fn block_key(op: &CAdaptOp) -> i32 {
    (if op.stage == SPSTAGE_SKIP_INDEX {
        0
    } else {
        256
    }) + i32::from(op.barrier_group)
}

pub fn make_next(p: &mut CAdaptivePipeline) {
    let (mut n_active, n_ops) = (0usize, p.n_ops as usize);
    for i in 0..n_ops {
        let idx = p.order[i];
        if !p.ops[idx as usize].disabled {
            p.next[n_active] = idx;
            n_active += 1;
        }
    }
    p.n_active = n_active as u16;
}

pub fn reorder(p: &mut CAdaptivePipeline) {
    let n_ops = p.n_ops as usize;
    let mut swapped = false;
    for _ in 0..n_ops {
        let mut changed = false;
        for i in 0..n_ops.saturating_sub(1) {
            let a = p.ops[p.order[i] as usize];
            let b = p.ops[p.order[i + 1] as usize];
            let prev = if i > 0 {
                Some(&p.ops[p.order[i - 1] as usize])
            } else {
                None
            };
            if !same_block(&a, &b) || !(a.seen || b.seen) {
                continue;
            }
            if rank_of(p, &b, prev) < SIFT_APIPE_HYSTERESIS * rank_of(p, &a, prev) {
                p.order.swap(i, i + 1);
                changed = true;
                swapped = true;
            }
        }
        if !changed {
            break;
        }
    }
    if swapped {
        p.reorders = p.reorders.wrapping_add(1);
    }
}

pub fn explore(p: &mut CAdaptivePipeline) {
    if p.n_ops == 0 {
        return;
    }
    let want = p.explore_cursor % p.n_ops;
    p.explore_cursor = p.explore_cursor.wrapping_add(1);
    let n_active = p.n_active as usize;
    let mut at = n_active;
    for i in 0..n_active {
        if p.next[i] == want {
            at = i;
        }
    }
    if at == n_active || p.ops[want as usize].stage == SPSTAGE_SKIP_INDEX {
        return;
    }
    let (mut first, mut i) = (n_active, at);
    while i > 0 && same_block(&p.ops[p.next[i - 1] as usize], &p.ops[want as usize]) {
        first = i - 1;
        i -= 1;
    }
    if first == n_active {
        return;
    }
    p.next.copy_within(first..at, first + 1);
    p.next[first] = want;
}
