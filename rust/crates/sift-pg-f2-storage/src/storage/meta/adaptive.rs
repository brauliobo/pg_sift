//! The order in which a scan tests its predicates, learned over the granules it reads.

use core::ffi::c_int;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::{SiftConjunctInit, SiftConjunctState};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_vec::adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD, AFILT_W_IO_WARM,
    AFILT_WARMUP, AFILT_WINDOW,
};

/// C-ABI mirror of `SiftAdaptiveFilter` (`agg/vec.h`). Zeroed, it has no predicate.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAdaptiveFilter {
    n: c_int,
    io_cold: bool,
    order: *mut c_int,
    cur: *mut c_int,
    seg_start: *mut c_int,
    seg_end: *mut c_int,
    explore_cursor: c_int,
    explore_slot: c_int,
    granules_seen: u32,
    n_reorders: u32,
    window: u32,
    st: *mut SiftConjunctState,
}
sift_pg_base::from_zeros!(SiftAdaptiveFilter);

/// What one predicate did with the rows of a granule.
#[derive(Copy, Clone, Debug)]
pub struct ConjunctRun {
    pub rows_in: u32,
    pub rows_out: u32,
    pub cpu_ns: f64,
    pub io_bytes: u32,
    pub granule_rows: u32,
}

struct Buffers<'a> {
    order: &'a mut [c_int],
    cur: &'a mut [c_int],
    seg_start: &'a mut [c_int],
    seg_end: &'a mut [c_int],
    st: &'a mut [SiftConjunctState],
}

impl SiftAdaptiveFilter {
    /// Orders the predicates of `init` by their priors. The arrays live in `cx`, or in the current context when omitted.
    pub fn new(cx: Option<&HostMemCtx>, init: &[SiftConjunctInit]) -> Result<Self, SiftError> {
        let cx = sift_pg_base::pg::mem::context_ptr(cx);
        let n = init.len();
        let order = alloc_typed_in::<c_int>(cx, 4 * n.max(1), true)?;
        let mut filter = Self {
            n: n as c_int,
            io_cold: false,
            order,
            cur: order.wrapping_add(n),
            seg_start: order.wrapping_add(2 * n),
            seg_end: order.wrapping_add(3 * n),
            explore_cursor: 0,
            explore_slot: -1,
            granules_seen: 0,
            n_reorders: 0,
            window: 0xFFFF,
            st: alloc_typed_in(cx, n.max(1), true)?,
        };
        filter.reset(init, false);
        Ok(filter)
    }

    /// Forgets what was learned and starts again from the priors of `init`.
    pub fn reset(&mut self, init: &[SiftConjunctInit], io_cold: bool) {
        self.io_cold = io_cold;
        self.explore_cursor = 0;
        self.explore_slot = -1;
        self.granules_seen = 0;
        self.n_reorders = 0;
        self.window = 0xFFFF;
        let Buffers { order, cur, seg_start, seg_end, st } = self.buffers();
        for (i, (state, prior)) in st.iter_mut().zip(init).enumerate() {
            *state = SiftConjunctState {
                col: prior.col,
                barrier_group: prior.barrier_group,
                pass: prior.pass_prior.clamp(0.001, 0.99),
                cpu: prior.cpu_ns_row,
                io: prior.io_bytes_row,
                ..SiftConjunctState::default()
            };
            order[i] = i as c_int;
        }
        let mut first = 0;
        while let Some(state) = st.get(first) {
            let free = if state.barrier_group == 0 {
                st[first + 1..].iter().take_while(|s| s.barrier_group == 0).count()
            } else {
                0
            };
            let end = first + 1 + free;
            seg_start[first..end].fill(first as c_int);
            seg_end[first..end].fill(end as c_int);
            first = end;
        }
        reorder_and_cluster(st, order, seg_end, io_cold, 1.0);
        cur.copy_from_slice(order);
    }

    fn buffers(&mut self) -> Buffers<'_> {
        let n = self.n as usize;
        // SAFETY: `new` allocated `n` values for each field, which nothing else can change; zeroed, `n` is 0.
        unsafe {
            Buffers {
                order: opt_slice_mut(self.order, n),
                cur: opt_slice_mut(self.cur, n),
                seg_start: opt_slice_mut(self.seg_start, n),
                seg_end: opt_slice_mut(self.seg_end, n),
                st: opt_slice_mut(self.st, n),
            }
        }
    }

    /// The predicates in the order for the granule that is read next.
    pub fn order(&self) -> &[c_int] {
        // SAFETY: as in `buffers`.
        unsafe { opt_slice(self.cur, self.n as usize) }
    }

    pub fn states(&self) -> &[SiftConjunctState] {
        // SAFETY: as in `buffers`.
        unsafe { opt_slice(self.st, self.n as usize) }
    }

    pub const fn granules_seen(&self) -> u32 {
        self.granules_seen
    }

    pub const fn io_cold(&self) -> bool {
        self.io_cold
    }

    pub const fn set_io_cold(&mut self, io_cold: bool) {
        self.io_cold = io_cold;
    }

    /// Whether to measure the time of the predicates in this granule.
    pub const fn samples_cpu(&self) -> bool {
        self.granules_seen < AFILT_WARMUP || self.granules_seen.is_multiple_of(AFILT_SAMPLE)
    }

    /// Whether a row survived in at least half of the last granules.
    pub const fn is_dense(&self) -> bool {
        self.window.count_ones() * 2 >= AFILT_WINDOW
    }

    pub fn record(&mut self, slot: usize, run: ConjunctRun) {
        if run.rows_in == 0 {
            return;
        }
        let blend = |old: f64, sample: f64, seen: bool| if seen { old + AFILT_ALPHA * (sample - old) } else { sample };
        let rows_in = f64::from(run.rows_in);
        let s = &mut self.buffers().st[slot];
        s.pass = blend(s.pass, f64::from(run.rows_out) / rows_in, s.seen);
        if run.cpu_ns > 0.0 {
            s.cpu = blend(s.cpu, run.cpu_ns / rows_in, s.seen_cpu);
            s.seen_cpu = true;
        }
        if run.io_bytes > 0 && run.granule_rows > 0 {
            s.io = blend(s.io, f64::from(run.io_bytes) / f64::from(run.granule_rows), s.seen);
        }
        s.seen = true;
        s.total_rows_in += u64::from(run.rows_in);
        s.total_rows_out += u64::from(run.rows_out);
    }

    /// Notes that no row was left for this predicate.
    pub fn skipped(&mut self, slot: usize) {
        self.buffers().st[slot].total_skipped += 1;
    }

    pub fn granule_done(&mut self, survived: bool) {
        self.window = (self.window << 1) | u32::from(survived);
        self.granules_seen += 1;
        self.explore_slot = -1;
        let (seen, io_cold, n) = (self.granules_seen, self.io_cold, self.n as usize);
        if seen >= AFILT_WARMUP && (seen - AFILT_WARMUP).is_multiple_of(AFILT_EPOCH) {
            let Buffers { order, seg_end, st, .. } = self.buffers();
            self.n_reorders += reorder_and_cluster(st, order, seg_end, io_cold, AFILT_HYSTERESIS);
        }
        let start = self.explore_cursor as usize;
        let Buffers { order, cur, seg_start, st, .. } = self.buffers();
        cur.copy_from_slice(order);
        if n < 2 || !seen.is_multiple_of(AFILT_EXPLORE) {
            return;
        }
        let movable = |pos: &usize| st[order[*pos] as usize].barrier_group == 0 && *pos != seg_start[*pos] as usize;
        let Some(pos) = (0..n).map(|k| (start + k) % n).find(movable) else {
            return;
        };
        cur[seg_start[pos] as usize..=pos].rotate_right(1);
        let slot = order[pos];
        self.explore_cursor = ((pos + 1) % n) as c_int;
        self.explore_slot = slot;
    }
}

fn slot_rank(st: &[SiftConjunctState], order: &[c_int], pos: usize, w_io: f64) -> f64 {
    let s = &st[order[pos] as usize];
    let shared_col = order[..pos].iter().any(|&prev| st[prev as usize].col == s.col);
    let io = if shared_col { 0.0 } else { s.io };
    (s.cpu + w_io * io) / (1.0 - s.pass).max(0.01)
}

/// Sorts each group of predicates that may trade places by rank, those on one column together, and counts the moves.
fn reorder_and_cluster(
    st: &[SiftConjunctState],
    order: &mut [c_int],
    seg_end: &[c_int],
    io_cold: bool,
    hysteresis: f64,
) -> u32 {
    let w_io = if io_cold { AFILT_W_IO_COLD } else { AFILT_W_IO_WARM };
    let (mut a, mut moves) = (0, 0);
    while let Some(&end) = seg_end.get(a) {
        let b = end as usize;
        for j in (a + 1)..b {
            for k in (a + 1..=j).rev() {
                if slot_rank(st, order, k, w_io) >= slot_rank(st, order, k - 1, w_io) * hysteresis {
                    break;
                }
                order.swap(k, k - 1);
                moves += 1;
            }
        }
        for pos in a..b {
            let col = st[order[pos] as usize].col;
            let next = (pos + 2).min(b);
            if let Some(ahead) = order[next..b].iter().position(|&s| st[s as usize].col == col) {
                order[pos + 1..=next + ahead].rotate_right(1);
                moves += 1;
            }
        }
        a = b;
    }
    moves
}
