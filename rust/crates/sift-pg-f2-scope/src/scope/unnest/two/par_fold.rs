//! Live C-ABI FFI cutover for `src/col/f2/agg/unnest/{two_stream_par_fold,two_stream_par}.c`.
//!
//! Owns `StreamPar` completely in Rust (`Box<StreamParState>`), replacing `pthread_mutex_t`/
//! `pthread_cond_t` with `std::sync::{Mutex, Condvar}` and running all worker-thread cell
//! hashing, root folding, child rollup, continuation folding, and outer batching in Rust.

use core::ffi::c_void;
use core::ptr;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

use sift_f2_agg::unnest::parallel_streams::{hash_words_key, two_stream_mix64, words_equal_mask};

use crate::f2::scope::unnest::two::outer::{
    CStreamParContResult, CStreamParResult, CStreamParValue, SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS,
    sift_two_stream_outer_add, sift_two_stream_outer_add_words, sift_two_stream_outer_begin_fact,
    sift_two_stream_outer_reset,
};
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_F64;
use sift_abi::agg::SVEC_I32;
use sift_abi::agg::SVEC_I64;
use sift_pg_base::abi::sift_types::CAggAcc;

use crate::f2::scope::common::STREAM_HASH_MIN;
pub(crate) use crate::f2::scope::common::STREAM_INIT_CELLS;
pub(crate) use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
pub(crate) const STREAM_PAR_OVERFLOW: u32 = u32::MAX;
pub(crate) const STREAM_PAR_TARGET_ROWS: u16 = 1024;
pub(crate) const STREAM_PAR_FLUSH_MIN_ROWS: u16 = 128;
pub(crate) const STREAM_PAR_MAX_SLOTS: i32 = 8;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum SlotState {
    Free,
    Queued,
    Running,
    Done,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ContKind {
    None,
    First,
    Mid,
    Last,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CStreamParPlanInfo {
    pub narms: i32,
    pub nkeys: i32,
    pub naggs: i32,
    pub base_id: i32,
    pub nroots: i32,
    pub nchildren: i32,
    pub available_threads: i32,
    pub exact_float: bool,
    pub outer_aggs_ok: bool,
    pub work_mem_bytes: u64,
    pub hash_mem_bytes: u64,
    pub max_rows: i64,
    pub averages: u32,
    pub outer_disjoint: u32,
    pub key_typid: [u32; SIFT_AGG_MAX_KEYS],
    pub roots: [u8; 32],
    pub children: [u8; 32],
    pub rollup_parent: [i8; 32],
    pub arm_notnull: [u32; 32],
    pub arm_key_mask: [u32; 32],
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ParCell {
    pub(crate) acc: [CAggAcc; STREAM_MAX_AGGS],
    pub(crate) valid: u32,
    pub(crate) row: u16,
}

#[derive(Debug)]
pub(crate) struct ParArmCells {
    pub(crate) cells: Vec<ParCell>,
    pub(crate) cap: usize,
    pub(crate) ht: Vec<u32>,
    pub(crate) ht_dirty: bool,
}

impl ParArmCells {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cells: Vec::with_capacity(cap),
            cap,
            ht: vec![0u32; cap * 2],
            ht_dirty: false,
        }
    }

    fn reset(&mut self) {
        self.cells.clear();
        if self.ht_dirty {
            self.ht.fill(0);
            self.ht_dirty = false;
        }
    }
}

#[derive(Debug)]
pub(crate) struct ParWorker {
    pub(crate) arms: Vec<ParArmCells>,
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ParContCell {
    pub(crate) key: [i64; SIFT_AGG_MAX_KEYS],
    pub(crate) acc: [CAggAcc; STREAM_MAX_AGGS],
    pub(crate) valid: u32,
}

#[derive(Debug)]
pub(crate) struct ParContArm {
    pub(crate) cells: Vec<ParContCell>,
    pub(crate) cap: usize,
    pub(crate) ht: Vec<u32>,
    pub(crate) ht_dirty: bool,
}

impl ParContArm {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cells: Vec::with_capacity(cap),
            cap,
            ht: vec![0u32; cap * 2],
            ht_dirty: false,
        }
    }

    fn reset(&mut self) {
        self.cells.clear();
        if self.ht_dirty {
            self.ht.fill(0);
            self.ht_dirty = false;
        }
    }
}

#[derive(Debug)]
pub(crate) struct ContInner {
    pub(crate) done_seq: u64,
    pub(crate) arms: Vec<ParContArm>,
    pub(crate) failed: bool,
}

pub(crate) struct ParBatch {
    pub(crate) key_data: Vec<Vec<i64>>,
    pub(crate) key_valid: Vec<[u64; SIFT_VEC_WORDS]>,
    pub(crate) keyvec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    pub(crate) keys: [*mut CSiftVec; SIFT_AGG_MAX_KEYS],
    pub(crate) arg_data: Vec<Vec<f64>>,
    pub(crate) arg_valid: Vec<[u64; SIFT_VEC_WORDS]>,
    pub(crate) argvec: [CSiftVec; STREAM_MAX_AGGS],
    pub(crate) args: [*mut CSiftVec; STREAM_MAX_AGGS],
    pub(crate) keep: [[u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS],
    pub(crate) rows: Vec<u16>,
    pub(crate) fact: Vec<u16>,
    pub(crate) nresult: Vec<u32>,
    pub(crate) nfacts: u16,
    pub(crate) nrows: u16,
    pub(crate) nraw: u16,
    pub(crate) last_id: i64,
    pub(crate) last_valid: bool,
    pub(crate) bulk_loaded: bool,
    pub(crate) cont_kind: ContKind,
    pub(crate) cont_seq: u64,
    pub(crate) rejected: bool,
    pub(crate) has_overflow: bool,
    pub(crate) helped: bool,
    pub(crate) result: Vec<CStreamParResult>,
    pub(crate) cont_result: Vec<CStreamParContResult>,
    pub(crate) cont_cap: usize,
    pub(crate) outer: *mut c_void,
}

// SAFETY: Slots are transferred cleanly between leader and workers via mutex synchronization.
unsafe impl Send for ParBatch {}

impl ParBatch {
    pub(crate) fn new(
        nkeys: usize,
        naggs: usize,
        narms: usize,
        averages: u32,
        cont_cap: usize,
        outer: *mut c_void,
    ) -> Box<Self> {
        let mut key_data = Vec::with_capacity(nkeys);
        let mut key_valid = Vec::with_capacity(nkeys);
        for _ in 0..nkeys {
            key_data.push(vec![0i64; SIFT_VEC_LEN + 8]);
            key_valid.push([0u64; SIFT_VEC_WORDS]);
        }
        let mut arg_data = Vec::with_capacity(naggs);
        let mut arg_valid = Vec::with_capacity(naggs);
        for j in 0..naggs {
            if ((averages >> j) & 1) != 0 {
                arg_data.push(vec![0.0f64; SIFT_VEC_LEN + 8]);
            } else {
                arg_data.push(Vec::new());
            }
            arg_valid.push([0u64; SIFT_VEC_WORDS]);
        }
        let rows: Vec<u16> = (0..SIFT_VEC_LEN as u16).collect();
        // SAFETY: `CSiftVec` zeroed and wired in `bind_ptrs`.
        let keyvec = [unsafe { core::mem::zeroed() }; SIFT_AGG_MAX_KEYS];
        // SAFETY: `CSiftVec` zeroed and wired in `bind_ptrs`.
        let argvec = [unsafe { core::mem::zeroed() }; STREAM_MAX_AGGS];
        let mut b = Box::new(Self {
            key_data,
            key_valid,
            keyvec,
            keys: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
            arg_data,
            arg_valid,
            argvec,
            args: [ptr::null_mut(); STREAM_MAX_AGGS],
            keep: [[0u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS],
            rows,
            fact: vec![0u16; SIFT_VEC_LEN + 1],
            nresult: vec![0u32; SIFT_VEC_LEN],
            nfacts: 0,
            nrows: 0,
            nraw: 0,
            last_id: 0,
            last_valid: false,
            bulk_loaded: false,
            cont_kind: ContKind::None,
            cont_seq: 0,
            rejected: false,
            has_overflow: false,
            helped: false,
            result: vec![
                CStreamParResult {
                    agg: [CStreamParValue { count: 0 }; STREAM_MAX_AGGS],
                    agg_valid: 0,
                    key_valid: 0,
                    row: 0,
                    arm: 0,
                };
                narms * SIFT_VEC_LEN
            ],
            cont_result: Vec::with_capacity(cont_cap),
            cont_cap,
            outer,
        });
        b.bind_ptrs(nkeys, naggs, averages);
        b
    }

    fn bind_ptrs(&mut self, nkeys: usize, naggs: usize, averages: u32) {
        let make_vec = |data: *mut c_void, valid: *mut u64, ty: u32| {
            // SAFETY: `CSiftVec` is POD and all pointer/scalar fields are zero-valid.
            let mut v: CSiftVec = unsafe { core::mem::zeroed() };
            v.data = data;
            v.valid = valid;
            v.dense = true;
            v.r#type = ty;
            v
        };
        for k in 0..nkeys {
            self.keyvec[k] = make_vec(
                self.key_data[k].as_mut_ptr().cast::<c_void>(),
                self.key_valid[k].as_mut_ptr(),
                SVEC_I64,
            );
            self.keys[k] = ptr::addr_of_mut!(self.keyvec[k]);
        }
        for j in 0..naggs {
            let data = if ((averages >> j) & 1) != 0 {
                self.arg_data[j].as_mut_ptr().cast::<c_void>()
            } else {
                ptr::null_mut()
            };
            self.argvec[j] = make_vec(data, self.arg_valid[j].as_mut_ptr(), SVEC_F64);
            self.args[j] = ptr::null_mut();
        }
    }

    pub(crate) fn reset_stage(&mut self, nkeys: usize, naggs: usize) {
        self.nrows = 0;
        self.nraw = 0;
        self.nfacts = 0;
        self.bulk_loaded = false;
        self.cont_kind = ContKind::None;
        self.cont_seq = 0;
        self.cont_result.clear();
        self.rejected = false;
        self.has_overflow = false;
        self.helped = false;
        for k in 0..nkeys {
            self.keyvec[k].r#type = SVEC_I64;
            self.keyvec[k].all_valid = false;
            self.key_valid[k].fill(0);
            self.keyvec[k].len = 0;
        }
        for j in 0..naggs {
            self.argvec[j].all_valid = false;
            self.arg_valid[j].fill(0);
            self.keep[j].fill(0);
            self.argvec[j].len = 0;
            self.args[j] = ptr::null_mut();
        }
    }
}

pub(crate) struct QueueState {
    pub(crate) q: VecDeque<usize>,
    pub(crate) inflight: usize,
    pub(crate) stopped: bool,
    pub(crate) slot_states: Vec<SlotState>,
}

/// Rust-owned state behind opaque `StreamPar *`.
pub(crate) struct StreamParState {
    pub(crate) plan: *const c_void,
    pub(crate) info: CStreamParPlanInfo,
    pub(crate) codes: *mut c_void,
    pub(crate) coded: u32,
    pub(crate) threads: usize,
    pub(crate) nslots: usize,
    pub(crate) started: bool,
    pub(crate) batches: u64,
    pub(crate) next_cont_seq: u64,
    pub(crate) queue_mu: Mutex<QueueState>,
    pub(crate) work_cv: Condvar,
    pub(crate) ready_cv: Condvar,
    pub(crate) cont_mu: Mutex<ContInner>,
    pub(crate) cont_cv: Condvar,
    pub(crate) workers: Vec<Mutex<ParWorker>>,
    pub(crate) pool: Vec<Box<ParBatch>>,
    pub(crate) stage_idx: usize,
    pub(crate) outer_scratch:
        Option<Box<crate::scope::unnest::two_plan::helpers::OuterKvecScratch>>,
    pub(crate) fold: *mut c_void,
    pub(crate) outer_plan_box: *mut c_void,
    pub(crate) serial_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; SIFT_VEC_WORDS],
    ),
    pub(crate) finish_fact_cb: unsafe extern "C" fn(*mut c_void),
    pub(crate) emit_cb:
        unsafe extern "C" fn(*mut c_void, i32, u16, *const *mut CSiftVec, u32, *const usize, u32),
    pub(crate) emit_words_cb:
        unsafe extern "C" fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
    pub(crate) arg: *mut c_void,
    pub(crate) rejected_ptr: *mut bool,
}

// SAFETY: `StreamParState` synchronizes all cross-thread state via `Mutex`/`Condvar`;
// worker threads only touch their own `workers[worker]`, the dequeued `pool[slot]`, and `cont_mu`.
unsafe impl Sync for StreamParState {}
// SAFETY: Owned exclusively by leader thread (worker threads are drained before drop).
unsafe impl Send for StreamParState {}

pub(crate) use crate::f2::scope::unnest::two_plan::helpers::{
    pg_two_par_call_serial, pg_two_par_clone_outer_plan, pg_two_par_emit_result,
    pg_two_par_eval_filters, pg_two_par_finalize, pg_two_par_fold_partials, pg_two_par_pool_start,
    two_par_plan_info,
};

#[inline]
pub(crate) fn word_type(t: u32) -> bool {
    t == SVEC_I64 || t == SVEC_I32 || t == SVEC_BOOL
}

#[inline]
pub(crate) fn vec_valid_at(v: &CSiftVec, r: u16) -> bool {
    if v.all_valid || v.valid.is_null() {
        return true;
    }
    let idx = usize::from(r);
    // SAFETY: `idx >> 6` is within `v.valid`.
    (unsafe { *v.valid.add(idx >> 6) } >> (idx & 63)) & 1 != 0
}

#[inline]
fn batch_key_word(info: &CStreamParPlanInfo, coded: u32, b: &ParBatch, k: usize, row: u16) -> i64 {
    let typid = if ((coded >> k) & 1) != 0 {
        20 // INT8OID
    } else {
        info.key_typid[k]
    };
    crate::scope::unnest::two_plan::spine::two_stream_word(&b.keyvec[k], typid, row)
}

fn hash_row_key(
    info: &CStreamParPlanInfo,
    coded: u32,
    b: &ParBatch,
    valid: u32,
    compare: u32,
    row: u16,
) -> u64 {
    let mut h = two_stream_mix64(u64::from(valid));
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        let kw = batch_key_word(info, coded, b, k, row);
        h ^= two_stream_mix64(
            (kw as u64).wrapping_add((k as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        );
        m &= m - 1;
    }
    h
}

fn row_keys_eq(
    info: &CStreamParPlanInfo,
    coded: u32,
    b: &ParBatch,
    compare: u32,
    left: u16,
    right: u16,
) -> bool {
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        if batch_key_word(info, coded, b, k, left) != batch_key_word(info, coded, b, k, right) {
            return false;
        }
        m &= m - 1;
    }
    true
}

fn extract_row_take(
    info: &CStreamParPlanInfo,
    b: &ParBatch,
    row: u16,
    score: &mut [f64; STREAM_MAX_AGGS],
) -> u32 {
    let mut take = 0u32;
    let r = usize::from(row);
    for (j, sc) in score.iter_mut().enumerate().take(info.naggs as usize) {
        let keep_bit = (b.keep[j][r >> 6] >> (r & 63)) & 1 != 0;
        let arg_ok = b.args[j].is_null() || vec_valid_at(&b.argvec[j], row);
        if keep_bit && arg_ok {
            take |= 1u32 << j;
            if ((info.averages >> j) & 1) != 0 {
                *sc = b.arg_data[j][r];
            }
        }
    }
    take
}

fn find_worker_cell<'a>(
    info: &CStreamParPlanInfo,
    coded: u32,
    b: &ParBatch,
    ac: &'a mut ParArmCells,
    row: u16,
    valid: u32,
) -> Option<&'a mut [CAggAcc; STREAM_MAX_AGGS]> {
    let id_mask = !(1u32 << (info.base_id as u32));
    let compare = valid & id_mask;
    let mask = ac.ht.len() - 1;
    let mut slot = 0usize;
    if ac.cells.len() < STREAM_HASH_MIN && !ac.ht_dirty {
        for (j, c) in ac.cells.iter().enumerate() {
            if c.valid == valid && row_keys_eq(info, coded, b, compare, row, c.row) {
                return Some(&mut ac.cells[j].acc);
            }
        }
    } else {
        if !ac.ht_dirty {
            ac.ht_dirty = true;
            for (j, c) in ac.cells.iter().enumerate() {
                let cmp = c.valid & id_mask;
                let mut s = (hash_row_key(info, coded, b, c.valid, cmp, c.row) as usize) & mask;
                while ac.ht[s] != 0 {
                    s = (s + 1) & mask;
                }
                ac.ht[s] = (j + 1) as u32;
            }
        }
        slot = (hash_row_key(info, coded, b, valid, compare, row) as usize) & mask;
        while ac.ht[slot] != 0 {
            let idx = (ac.ht[slot] - 1) as usize;
            let c = &ac.cells[idx];
            if c.valid == valid && row_keys_eq(info, coded, b, compare, row, c.row) {
                return Some(&mut ac.cells[idx].acc);
            }
            slot = (slot + 1) & mask;
        }
    }
    if ac.cells.len() == ac.cap {
        return None;
    }
    let idx = ac.cells.len();
    ac.cells.push(ParCell {
        acc: [CAggAcc::default(); STREAM_MAX_AGGS],
        valid,
        row,
    });
    if ac.ht_dirty {
        ac.ht[slot] = (idx + 1) as u32;
    }
    Some(&mut ac.cells[idx].acc)
}

fn find_cont_cell<'a>(
    info: &CStreamParPlanInfo,
    ac: &'a mut ParContArm,
    key: &[i64; SIFT_AGG_MAX_KEYS],
    valid: u32,
) -> Option<&'a mut [CAggAcc; STREAM_MAX_AGGS]> {
    let id_mask = !(1u32 << (info.base_id as u32));
    let compare = valid & id_mask;
    let mask = ac.ht.len() - 1;
    let mut slot = 0usize;
    if ac.cells.len() < STREAM_HASH_MIN && !ac.ht_dirty {
        for (j, c) in ac.cells.iter().enumerate() {
            if c.valid == valid && words_equal_mask(&c.key, key, compare) {
                return Some(&mut ac.cells[j].acc);
            }
        }
    } else {
        if !ac.ht_dirty {
            ac.ht_dirty = true;
            for (j, c) in ac.cells.iter().enumerate() {
                let mut s = (hash_words_key(&c.key, c.valid, c.valid & id_mask) as usize) & mask;
                while ac.ht[s] != 0 {
                    s = (s + 1) & mask;
                }
                ac.ht[s] = (j + 1) as u32;
            }
        }
        slot = (hash_words_key(key, valid, compare) as usize) & mask;
        loop {
            let entry = ac.ht[slot];
            if entry == 0 {
                break;
            }
            let idx = (entry - 1) as usize;
            let c = &ac.cells[idx];
            if c.valid == valid && words_equal_mask(&c.key, key, compare) {
                return Some(&mut ac.cells[idx].acc);
            }
            slot = (slot + 1) & mask;
        }
    }
    if ac.cells.len() == ac.cap {
        return None;
    }
    let idx = ac.cells.len();
    let mut kcopy = [0i64; SIFT_AGG_MAX_KEYS];
    let mut m = valid;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        kcopy[k] = key[k];
        m &= m - 1;
    }
    ac.cells.push(ParContCell {
        key: kcopy,
        acc: [CAggAcc::default(); STREAM_MAX_AGGS],
        valid,
    });
    if ac.ht_dirty {
        ac.ht[slot] = (idx + 1) as u32;
    }
    Some(&mut ac.cells[idx].acc)
}

fn accumulate_take(
    info: &CStreamParPlanInfo,
    acc: &mut [CAggAcc; STREAM_MAX_AGGS],
    take: u32,
    score: &[f64; STREAM_MAX_AGGS],
) -> bool {
    let mut m = take;
    while m != 0 {
        let j = m.trailing_zeros() as usize;
        m &= m - 1;
        let avg = ((info.averages >> j) & 1) != 0;
        if !crate::scope::unnest::two_plan::spine::two_stream_accumulate_acc(
            &mut acc[j],
            avg,
            if avg { score[j] } else { 0.0 },
            info.max_rows,
        ) {
            return false;
        }
    }
    true
}

fn combine_all(
    info: &CStreamParPlanInfo,
    dst: &mut [CAggAcc; STREAM_MAX_AGGS],
    src: &[CAggAcc; STREAM_MAX_AGGS],
) -> bool {
    for j in 0..(info.naggs as usize) {
        let avg = ((info.averages >> j) & 1) != 0;
        if !crate::scope::unnest::two_plan::spine::two_stream_combine_acc(
            &mut dst[j],
            &src[j],
            avg,
            info.max_rows,
        ) {
            return false;
        }
    }
    true
}

fn finalize_cell_acc(
    info: &CStreamParPlanInfo,
    acc: &[CAggAcc; STREAM_MAX_AGGS],
    agg_out: &mut [CStreamParValue; STREAM_MAX_AGGS],
    valid_out: &mut u32,
) {
    // SAFETY: pure thread-safe `finalize_acc`.
    unsafe {
        pg_two_par_finalize(
            acc.as_ptr(),
            info.naggs,
            info.averages,
            agg_out.as_mut_ptr(),
            valid_out,
        );
    }
}

fn fold_fact(p: &StreamParState, b: &mut ParBatch, w: &mut ParWorker, f: usize) -> i32 {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let info = &p.info;
        let narms = info.narms as usize;
        let first = usize::from(b.fact[f]);
        let end = usize::from(b.fact[f + 1]);
        let mut rc = 1i32;

        'outer: for i in first..end {
            let row = b.rows[i];
            let mut valid = 0u32;
            for k in 0..(info.nkeys as usize) {
                if vec_valid_at(&b.keyvec[k], row) {
                    valid |= 1u32 << k;
                }
            }
            let mut score = [0.0f64; STREAM_MAX_AGGS];
            let take = extract_row_take(info, b, row, &mut score);
            for ri in 0..(info.nroots as usize) {
                let a = usize::from(info.roots[ri]);
                if (valid & info.arm_notnull[a]) != info.arm_notnull[a] {
                    continue;
                }
                let Some(acc) = find_worker_cell(
                    info,
                    p.coded,
                    b,
                    &mut w.arms[a],
                    row,
                    valid & info.arm_key_mask[a],
                ) else {
                    rc = 0;
                    break 'outer;
                };
                if !accumulate_take(info, acc, take, &score) {
                    rc = -1;
                    break 'outer;
                }
            }
        }

        if rc > 0 {
            'child: for ci in 0..(info.nchildren as usize) {
                let a = usize::from(info.children[ci]);
                let par = info.rollup_parent[a] as usize;
                let pcnt = w.arms[par].cells.len();
                for c in 0..pcnt {
                    let src_cell = w.arms[par].cells[c];
                    if (src_cell.valid & info.arm_notnull[a]) != info.arm_notnull[a] {
                        continue;
                    }
                    let Some(dst) = find_worker_cell(
                        info,
                        p.coded,
                        b,
                        &mut w.arms[a],
                        src_cell.row,
                        src_cell.valid & info.arm_key_mask[a],
                    ) else {
                        rc = 0;
                        break 'child;
                    };
                    if !combine_all(info, dst, &src_cell.acc) {
                        rc = -1;
                        break 'child;
                    }
                }
            }
        }

        if rc > 0 {
            let total_cells: u32 = w.arms.iter().map(|a| a.cells.len() as u32).sum();
            if !b.outer.is_null() {
                sift_two_stream_outer_begin_fact(b.outer.cast(), total_cells);
            }
            let mut nres = 0usize;
            for (a, ac) in w.arms.iter().enumerate().take(narms) {
                for cell in &ac.cells {
                    let out = &mut b.result[first * narms + nres];
                    nres += 1;
                    out.arm = a as u8;
                    out.row = cell.row;
                    out.key_valid = cell.valid;
                    finalize_cell_acc(info, &cell.acc, &mut out.agg, &mut out.agg_valid);
                    if !b.outer.is_null() {
                        sift_two_stream_outer_add(
                            b.outer.cast(),
                            b.keys.as_ptr(),
                            out,
                            (f + 1) as u16,
                        );
                    }
                }
            }
            b.nresult[f] = nres as u32;
        }

        for ac in &mut w.arms {
            ac.reset();
        }
        rc
    }
}

fn fold_cont_batch(p: &StreamParState, b: &mut ParBatch) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let info = &p.info;
        let mut cont = p.cont_mu.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let stopped = p.queue_mu.lock().unwrap_or_else(|e| e.into_inner()).stopped;
            if cont.done_seq == b.cont_seq || stopped {
                if stopped {
                    b.rejected = true;
                    return;
                }
                break;
            }
            cont = p.cont_cv.wait(cont).unwrap_or_else(|e| e.into_inner());
        }
        if b.cont_kind == ContKind::First {
            for ac in &mut cont.arms {
                ac.reset();
            }
            cont.failed = false;
        }
        if !cont.failed {
            'rows: for i in 0..usize::from(b.nrows) {
                let row = b.rows[i];
                let mut key = [0i64; SIFT_AGG_MAX_KEYS];
                let mut score = [0.0f64; STREAM_MAX_AGGS];
                let mut valid = 0u32;
                for (k, key_slot) in key.iter_mut().enumerate().take(info.nkeys as usize) {
                    if vec_valid_at(&b.keyvec[k], row) {
                        valid |= 1u32 << k;
                        *key_slot = batch_key_word(info, p.coded, b, k, row);
                    }
                }
                let take = extract_row_take(info, b, row, &mut score);
                for ri in 0..(info.nroots as usize) {
                    let a = usize::from(info.roots[ri]);
                    if (valid & info.arm_notnull[a]) != info.arm_notnull[a] {
                        continue;
                    }
                    let Some(acc) =
                        find_cont_cell(info, &mut cont.arms[a], &key, valid & info.arm_key_mask[a])
                    else {
                        cont.failed = true;
                        break 'rows;
                    };
                    if !accumulate_take(info, acc, take, &score) {
                        cont.failed = true;
                        break 'rows;
                    }
                }
            }
        }
        if b.cont_kind == ContKind::Last {
            b.cont_result.clear();
            if !cont.failed {
                'cchild: for ci in 0..(info.nchildren as usize) {
                    let a = usize::from(info.children[ci]);
                    let par = info.rollup_parent[a] as usize;
                    let pcnt = cont.arms[par].cells.len();
                    for c in 0..pcnt {
                        let sc = cont.arms[par].cells[c];
                        if (sc.valid & info.arm_notnull[a]) != info.arm_notnull[a] {
                            continue;
                        }
                        let Some(dst) = find_cont_cell(
                            info,
                            &mut cont.arms[a],
                            &sc.key,
                            sc.valid & info.arm_key_mask[a],
                        ) else {
                            cont.failed = true;
                            break 'cchild;
                        };
                        if !combine_all(info, dst, &sc.acc) {
                            cont.failed = true;
                            break 'cchild;
                        }
                    }
                }
            }
            if !cont.failed {
                let total: usize = cont.arms.iter().map(|a| a.cells.len()).sum();
                if total > b.cont_cap {
                    cont.failed = true;
                } else {
                    if !b.outer.is_null() {
                        sift_two_stream_outer_reset(b.outer.cast());
                        sift_two_stream_outer_begin_fact(b.outer.cast(), total as u32);
                    }
                    for (a, ac) in cont.arms.iter().enumerate() {
                        for cell in &ac.cells {
                            let mut out = CStreamParContResult {
                                key: cell.key,
                                agg: [CStreamParValue { count: 0 }; STREAM_MAX_AGGS],
                                agg_valid: 0,
                                key_valid: cell.valid,
                                arm: a as u8,
                            };
                            finalize_cell_acc(info, &cell.acc, &mut out.agg, &mut out.agg_valid);
                            if !b.outer.is_null() {
                                sift_two_stream_outer_add_words(b.outer.cast(), &out, 1);
                            }
                            b.cont_result.push(out);
                        }
                    }
                }
            }
            if cont.failed {
                b.rejected = true;
            }
            for ac in &mut cont.arms {
                ac.reset();
            }
            cont.failed = false;
        } else if cont.failed {
            b.rejected = true;
        }
        cont.done_seq += 1;
        p.cont_cv.notify_all();
    }
}

pub(crate) fn fold_batch(p: &StreamParState, b: &mut ParBatch, worker: usize) {
    if b.cont_kind != ContKind::None {
        fold_cont_batch(p, b);
        return;
    }
    let mut w = p.workers[worker].lock().unwrap_or_else(|e| e.into_inner());
    if !b.outer.is_null() {
        // SAFETY: `b.outer` belongs exclusively to this batch.
        unsafe { sift_two_stream_outer_reset(b.outer.cast()) };
    }
    for f in 0..usize::from(b.nfacts) {
        let rc = fold_fact(p, b, &mut w, f);
        if rc == 0 {
            b.nresult[f] = STREAM_PAR_OVERFLOW;
            b.has_overflow = true;
        } else if rc < 0 {
            b.rejected = true;
            break;
        }
    }
}
