//! Rust cutover of `src/core/shrink.c` and `src/core/adapt_pipe.c`.

use core::ffi::c_char;

const SHRINK_BLOCK_NAMES: [&[u8]; 7] = [
    b"none\0",
    b"standby\0",
    b"lock\0",
    b"snapshot\0",
    b"tail_pinned\0",
    b"meta_slab_pinned\0",
    b"below_threshold\0",
];

/// Replaces `sift_shrink_block_name` from `src/core/shrink.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_shrink_block_name(why: u32) -> *const c_char {
    let idx = (why as usize).min(SHRINK_BLOCK_NAMES.len() - 1);
    SHRINK_BLOCK_NAMES[idx].as_ptr().cast::<c_char>()
}

/* ---- Adaptive predicate pipeline (replaces src/core/adapt_pipe.c) ---- */

pub const SIFT_APIPE_MAX_OPS: usize = 64;
const SIFT_APIPE_WARMUP_GRAN: u32 = 4;
const SIFT_APIPE_EPOCH_GRAN: u32 = 16;
const SIFT_APIPE_EXPLORE_GRAN: u32 = 64;
const SIFT_APIPE_HYSTERESIS: f64 = 0.85;
const SIFT_APIPE_EWMA_ALPHA: f64 = 0.25;
const SIFT_APIPE_DENSE_SURVIVAL: f64 = 0.5;
const SIFT_APIPE_IO_WEIGHT_WARM: f64 = 0.05;
const SIFT_APIPE_IO_WEIGHT_COLD: f64 = 0.8;

const SPSTAGE_SKIP_INDEX: i32 = 0;
const PRIOR_CPU_NS: [f64; 5] = [2.0, 5.0, 12.0, 25.0, 200.0];

#[repr(C)]
#[derive(Clone, Copy, Debug)]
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

#[inline]
fn ewma(cur: f64, x: f64) -> f64 {
    cur + SIFT_APIPE_EWMA_ALPHA * (x - cur)
}

#[inline]
fn rank_of(p: &CAdaptivePipeline, op: &CAdaptOp, prev: Option<&CAdaptOp>) -> f64 {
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
fn same_block(a: &CAdaptOp, b: &CAdaptOp) -> bool {
    a.barrier_group == b.barrier_group
        && (a.stage == SPSTAGE_SKIP_INDEX) == (b.stage == SPSTAGE_SKIP_INDEX)
}

#[inline]
fn block_key(op: &CAdaptOp) -> i32 {
    (if op.stage == SPSTAGE_SKIP_INDEX {
        0
    } else {
        256
    }) + i32::from(op.barrier_group)
}

fn make_next(p: &mut CAdaptivePipeline) {
    let mut n_active = 0usize;
    let n_ops = p.n_ops as usize;
    for i in 0..n_ops {
        let idx = p.order[i];
        if !p.ops[idx as usize].disabled {
            p.next[n_active] = idx;
            n_active += 1;
        }
    }
    p.n_active = n_active as u16;
}

fn reorder(p: &mut CAdaptivePipeline) {
    let n_ops = p.n_ops as usize;
    let mut changed = true;
    let mut swapped = false;
    let mut pass = 0usize;
    while changed && pass < n_ops {
        changed = false;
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
        pass += 1;
    }
    if swapped {
        p.reorders = p.reorders.wrapping_add(1);
    }
}

fn explore(p: &mut CAdaptivePipeline) {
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
    let mut first = n_active;
    let mut i = at;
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

/// Replaces `sift_apipe_init` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_init(p: *mut CAdaptivePipeline) {
    // SAFETY: caller provides a valid writable `SiftAdaptivePipeline`.
    unsafe {
        core::ptr::write_bytes(p, 0, 1);
        (*p).gran_survival = 1.0;
        (*p).next_explore_at = SIFT_APIPE_EXPLORE_GRAN;
    }
}

/// Replaces `sift_apipe_add` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_add(
    p: *mut CAdaptivePipeline,
    op_idx: u16,
    col: i16,
    stage: i32,
    barrier_group: u8,
) -> u16 {
    // SAFETY: caller provides a valid writable `SiftAdaptivePipeline`.
    let p = unsafe { &mut *p };
    let slot = p.n_ops;
    debug_assert!((slot as usize) < SIFT_APIPE_MAX_OPS);
    let prior = PRIOR_CPU_NS
        .get(stage as usize)
        .copied()
        .unwrap_or(PRIOR_CPU_NS[4]);
    let op = &mut p.ops[slot as usize];
    op.op_idx = op_idx;
    op.col = col;
    op.stage = stage;
    op.barrier_group = barrier_group;
    op.ewma_pass = 0.5;
    op.ewma_cpu_ns = prior;
    p.n_ops = slot + 1;
    slot
}

/// Replaces `sift_apipe_start` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_start(p: *mut CAdaptivePipeline) {
    // SAFETY: caller provides a valid writable `SiftAdaptivePipeline`.
    let p = unsafe { &mut *p };
    let n_ops = p.n_ops as usize;
    for i in 0..n_ops {
        let op = p.ops[i];
        let op_bk = block_key(&op);
        let op_rk = rank_of(p, &op, None);
        let mut at = i;
        while at > 0 {
            let prev = p.ops[p.order[at - 1] as usize];
            let prev_bk = block_key(&prev);
            if prev_bk > op_bk || (prev_bk == op_bk && rank_of(p, &prev, None) > op_rk) {
                p.order[at] = p.order[at - 1];
                at -= 1;
            } else {
                break;
            }
        }
        p.order[at] = i as u16;
    }
    make_next(p);
}

/// Replaces `sift_apipe_record` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_record(
    p: *mut CAdaptivePipeline,
    slot: u16,
    rows_in: u32,
    rows_out: u32,
    cpu_ns: f64,
    io_bytes: f64,
) {
    // SAFETY: caller provides a valid writable `SiftAdaptivePipeline`.
    let p = unsafe { &mut *p };
    if rows_in == 0 {
        return;
    }
    let op = &mut p.ops[slot as usize];
    let n = f64::from(rows_in);
    let pass = f64::from(rows_out) / n;
    let cpu = cpu_ns / n;
    let io = io_bytes / n;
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

/// Replaces `sift_apipe_granule_done` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_granule_done(p: *mut CAdaptivePipeline, survived: bool) {
    // SAFETY: caller provides a valid writable `SiftAdaptivePipeline`.
    let p = unsafe { &mut *p };
    let sv = if survived { 1.0 } else { 0.0 };
    p.gran_survival = if p.granules_seen == 0 {
        sv
    } else {
        ewma(p.gran_survival, sv)
    };
    p.granules_seen = p.granules_seen.wrapping_add(1);
    if p.granules_seen == SIFT_APIPE_WARMUP_GRAN
        || (p.granules_seen > SIFT_APIPE_WARMUP_GRAN
            && (p.granules_seen - SIFT_APIPE_WARMUP_GRAN).is_multiple_of(SIFT_APIPE_EPOCH_GRAN))
    {
        reorder(p);
    }
    make_next(p);
    if p.n_ops > 1 && p.granules_seen >= p.next_explore_at {
        explore(p);
        p.next_explore_at = p.next_explore_at.wrapping_add(SIFT_APIPE_EXPLORE_GRAN);
    }
}

/// Replaces `sift_apipe_order` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_order(p: *const CAdaptivePipeline, n: *mut u16) -> *const u16 {
    // SAFETY: caller provides valid `p` and writable `n`.
    unsafe {
        *n = (*p).n_active;
        (*p).next.as_ptr()
    }
}

/// Replaces `sift_apipe_dense` from `src/core/adapt_pipe.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_apipe_dense(p: *const CAdaptivePipeline) -> bool {
    // SAFETY: caller provides a valid `SiftAdaptivePipeline`.
    unsafe { (*p).gran_survival >= SIFT_APIPE_DENSE_SURVIVAL }
}
