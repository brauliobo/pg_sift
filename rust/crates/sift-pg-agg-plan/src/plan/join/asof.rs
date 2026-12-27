//! Thin C-ABI FFI bridge for `src/agg/expr/pg.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_planner::join_exec`.

use core::ffi::{c_int, c_void};

pub use sift_planner::join::exec::AsofCursor;
pub use sift_planner::join::exec::CSiftAsofHit;
pub use sift_planner::join::exec::CSiftAsofSpec;
pub use sift_planner::join::exec::CSiftAsofStats;
pub use sift_planner::join::exec::SIFT_ASOF_ACT_DONE;
pub use sift_planner::join::exec::SIFT_ASOF_ACT_ERR_DIM_ORDER;
pub use sift_planner::join::exec::SIFT_ASOF_ACT_ERR_FACT_ORDER;
pub use sift_planner::join::exec::SIFT_ASOF_ACT_NEED_BATCH;
pub use sift_planner::join::exec::SIFT_ASOF_ACT_NEED_RETAIN;
pub use sift_planner::join::exec::SIFT_ASOF_BACKWARD;
use sift_planner::join::exec::asof_match_arrays;
use sift_planner::join::exec::asof_probe_begin;
use sift_planner::join::exec::asof_probe_step;

use crate::plan::bridge::support::opt_slice;
use crate::plan::common::{c_slice, c_slice_mut};

/// C-ABI mirror of `SiftAsofBatch` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAsofBatch {
    pub n: u32,
    pub key: *const i64,
    pub ts: *const i64,
    pub key_valid: *const u64,
    pub ts_valid: *const u64,
    pub tag: *const u64,
}

/// C-ABI mirror of `SiftAsofArrays` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAsofArrays {
    pub n: u32,
    pub key: *const i64,
    pub ts: *const i64,
    pub tag: *const u64,
}

/// C-ABI state for `SiftAsofStream` (owned in a PG `MemoryContext` via `plan_agg2_shells.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAsofStream {
    pub spec: CSiftAsofSpec,
    pub next: *const c_void,
    pub retain: *const c_void,
    pub ctx: *mut c_void,
    pub b: CSiftAsofBatch,
    pub pos: u32,
    pub eof: bool,
    pub have_prev_dim: bool,
    pub prev_dim_key: i64,
    pub prev_dim_ts: i64,
    pub cand_in_batch: bool,
    pub have_cand: bool,
    pub cand_key: i64,
    pub cand_ts: i64,
    pub cand_tag: u64,
    pub have_prev_fact: bool,
    pub prev_fact_key: i64,
    pub prev_fact_ts: i64,
    pub st: CSiftAsofStats,
}

impl CSiftAsofStream {
    fn cursor(&self) -> AsofCursor {
        AsofCursor {
            spec: self.spec,
            pos: self.pos,
            eof: self.eof,
            has_retain: !self.retain.is_null(),
            have_prev_dim: self.have_prev_dim,
            prev_dim_key: self.prev_dim_key,
            prev_dim_ts: self.prev_dim_ts,
            cand_in_batch: self.cand_in_batch,
            have_cand: self.have_cand,
            cand_key: self.cand_key,
            cand_ts: self.cand_ts,
            cand_tag: self.cand_tag,
            have_prev_fact: self.have_prev_fact,
            prev_fact_key: self.prev_fact_key,
            prev_fact_ts: self.prev_fact_ts,
            st: self.st,
        }
    }

    fn apply_cursor(&mut self, c: AsofCursor) {
        self.pos = c.pos;
        self.eof = c.eof;
        self.have_prev_dim = c.have_prev_dim;
        self.prev_dim_key = c.prev_dim_key;
        self.prev_dim_ts = c.prev_dim_ts;
        self.cand_in_batch = c.cand_in_batch;
        self.have_cand = c.have_cand;
        self.cand_key = c.cand_key;
        self.cand_ts = c.cand_ts;
        self.cand_tag = c.cand_tag;
        self.have_prev_fact = c.have_prev_fact;
        self.prev_fact_key = c.prev_fact_key;
        self.prev_fact_ts = c.prev_fact_ts;
        self.st = c.st;
    }
}

/// Begins probing one fact row against `s` (validates fact ordering, handles NULLs).
///
/// # Safety
/// `s_ptr` and `hit_out` must be valid pointers.
pub unsafe fn sift_rs_asof_probe_begin(
    s_ptr: *mut CSiftAsofStream,
    key: i64,
    key_null: bool,
    ts: i64,
    ts_null: bool,
    hit_out: &mut CSiftAsofHit,
) -> c_int {
    // SAFETY: `s_ptr` and `hit_out` are valid.
    let (s, out) = unsafe { (&mut *s_ptr, &mut *hit_out) };
    let mut cur = s.cursor();
    let (rc, hit) = asof_probe_begin(&mut cur, key, key_null, ts, ts_null);
    s.apply_cursor(cur);
    *out = hit;
    rc
}

/// Advances the ASOF merge state machine over the current batch.
///
/// # Safety
/// `s_ptr`, `hit_out`, and `retain_tag_out` must be valid pointers.
pub unsafe fn sift_rs_asof_probe_step(
    s_ptr: *mut CSiftAsofStream,
    key: i64,
    ts: i64,
    hit_out: &mut CSiftAsofHit,
    retain_tag_out: &mut u64,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (s, out, retain_out) = (&mut *s_ptr, &mut *hit_out, &mut *retain_tag_out);
        let n = s.b.n as usize;
        let words = s.b.n.div_ceil(64) as usize;
        let (dk, dt, dtag, kv, tv) = (
            c_slice(s.b.key, n),
            c_slice(s.b.ts, n),
            c_slice(s.b.tag, n),
            opt_slice(s.b.key_valid, words),
            opt_slice(s.b.ts_valid, words),
        );
        let mut cur = s.cursor();
        let (rc, hit, tag) = asof_probe_step(&mut cur, dk, dt, dtag, kv, tv, key, ts);
        s.apply_cursor(cur);
        if rc == SIFT_ASOF_ACT_NEED_RETAIN {
            *retain_out = tag;
        } else if rc == SIFT_ASOF_ACT_DONE {
            *out = hit;
        }
        rc
    }
}

/// Returns pointer to `SiftAsofStats` inside `s` (`pub` — called by `join::asof_exec`).
///
/// # Safety
/// `s_ptr` must be a valid `CSiftAsofStream` pointer.
pub unsafe fn sift_asof_stats(s_ptr: *const CSiftAsofStream) -> *const CSiftAsofStats {
    // SAFETY: `s_ptr` is valid.
    unsafe { &raw const (*s_ptr).st }
}

/// Binary-search ASOF matching over unsorted fact arrays against sorted dim arrays
/// (`sift_asof_match_arrays`).
///
/// # Safety
/// All non-null pointers must be valid for `dim.n` / `nfact` elements.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_asof_match_arrays(
    spec: CSiftAsofSpec,
    dim_ptr: *const CSiftAsofArrays,
    nfact: u32,
    key: *const i64,
    ts: *const i64,
    key_valid: *const u64,
    ts_valid: *const u64,
    hits: *mut CSiftAsofHit,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dim = &*dim_ptr;
        let dn = dim.n as usize;
        let nf = nfact as usize;
        let fwords = nfact.div_ceil(64) as usize;
        let (dim_keys, dim_ts, dim_tags, fk, ft, kv, tv, hits_s) = (
            c_slice(dim.key, dn),
            c_slice(dim.ts, dn),
            c_slice(dim.tag, dn),
            c_slice(key, nf),
            c_slice(ts, nf),
            opt_slice(key_valid, fwords),
            opt_slice(ts_valid, fwords),
            c_slice_mut(hits, nf),
        );
        asof_match_arrays(spec, dim_keys, dim_ts, dim_tags, fk, ft, kv, tv, hits_s);
    }
}
