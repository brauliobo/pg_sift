//! Live C-ABI FFI cutover for `src/col/f2/agg/unnest/two_stream.c`.
//!
//! Owns `StreamFold` (per-arm cell hash tables, open-addressing rehashing, rollup DAG
//! `finish_fact`, `stream_serial`, `stream_batch`, and `stream_scan`) in Rust while
//! delegating PG executor/spine/explain calls to `SIFT_HOST_TRY`-guarded leaf hooks.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::two_stream_mix64;

use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::two_outer::{
    CStreamParContResult, CStreamParValue, SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS,
    sift_rs_two_stream_outer_emit, sift_two_stream_outer_add_words, sift_two_stream_outer_can_fit,
    sift_two_stream_outer_full, sift_two_stream_outer_reset,
};
use crate::f2::scope::unnest::two_par_fold::CStreamParPlanInfo;
use crate::shared::CSiftVec;
use sift_pg_base::abi::sift_types::CAggAcc;

use crate::f2::scope::common::STREAM_HASH_MIN;
pub(crate) use crate::f2::scope::common::STREAM_INIT_CELLS;

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct StreamCell {
    pub(crate) key: [Datum; SIFT_AGG_MAX_KEYS],
    pub(crate) valid: u32,
    pub(crate) acc: [CAggAcc; STREAM_MAX_AGGS],
}

#[derive(Debug)]
pub(crate) struct StreamArmCells {
    pub(crate) cells: Vec<StreamCell>,
    pub(crate) cap: usize,
    pub(crate) ht: Vec<u32>,
    pub(crate) ht_dirty: bool,
}

impl StreamArmCells {
    pub(crate) fn new() -> Self {
        Self {
            cells: Vec::with_capacity(STREAM_INIT_CELLS),
            cap: STREAM_INIT_CELLS,
            ht: Vec::new(),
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

pub(crate) struct StreamFoldState {
    pub(crate) plan: *const c_void,
    pub(crate) info: CStreamParPlanInfo,
    pub(crate) par: *mut c_void,
    pub(crate) outer_plan: Option<crate::f2::scope::unnest::two_plan::StreamOuterPlan>,
    pub(crate) outer: *mut c_void,
    pub(crate) outer_fact: u16,
    pub(crate) outer_scratch: Option<Box<super::two_plan::helpers::OuterKvecScratch>>,
    pub(crate) fold: *mut c_void,
    pub(crate) inputs: *const c_void,
    pub(crate) spine: *mut c_void,
    pub(crate) probe: *mut c_void,
    pub(crate) spine_keys: *const sift_abi::PgList,
    pub(crate) last_spine: *mut c_void,
    pub(crate) reuse_spine: bool,
    pub(crate) probed_spine: bool,
    pub(crate) codes: *mut c_void,
    pub(crate) coded: u32,
    pub(crate) arms: Vec<StreamArmCells>,
    pub(crate) active_arms: u32,
    pub(crate) id: Datum,
    pub(crate) budget: u64,
    pub(crate) cell_bytes: u64,
    pub(crate) have_fact: bool,
    pub(crate) id_valid: bool,
    pub(crate) rejected: bool,
    pub(crate) err: *mut SiftErrBuf,
    pub(crate) cb_status: SiftStatus,
}

pub(crate) use crate::f2::scope::unnest::two_plan::driver::{
    ts_can_add_inner, ts_cov_inner, ts_emit_par_row, ts_finalize_cell, ts_first_row_id,
    ts_fold_output, ts_genkeys_prep, ts_scan_driver, ts_serial_rows,
};
pub(crate) use crate::f2::scope::unnest::two_plan::t_pg_explain;

#[inline]
fn hash_cell_key(key: &[Datum; SIFT_AGG_MAX_KEYS], valid: u32, compare: u32) -> u64 {
    let mut h = two_stream_mix64(u64::from(valid));
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        h ^= two_stream_mix64(
            (key[k] as u64).wrapping_add((k as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        );
        m &= m - 1;
    }
    h
}

#[inline]
fn cell_keys_match(
    c: &StreamCell,
    key: &[Datum; SIFT_AGG_MAX_KEYS],
    valid: u32,
    compare: u32,
) -> bool {
    if c.valid != valid {
        return false;
    }
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        if c.key[k] != key[k] {
            return false;
        }
        m &= m - 1;
    }
    true
}

impl StreamFoldState {
    fn arm_rehash(&mut self, arm: usize, new_ht_cap: usize) -> bool {
        let id_mask = !(1u32 << (self.info.base_id as u32));
        let old_bytes = (self.arms[arm].ht.len() * size_of::<u32>()) as u64;
        let new_bytes = (new_ht_cap * size_of::<u32>()) as u64;
        if self.cell_bytes - old_bytes + new_bytes > self.budget {
            return false;
        }
        let mut ht = vec![0u32; new_ht_cap];
        let mask = new_ht_cap - 1;
        for (j, c) in self.arms[arm].cells.iter().enumerate() {
            let cmp = c.valid & id_mask;
            let mut s = (hash_cell_key(&c.key, c.valid, cmp) as usize) & mask;
            while ht[s] != 0 {
                s = (s + 1) & mask;
            }
            ht[s] = (j + 1) as u32;
        }
        self.arms[arm].ht = ht;
        self.arms[arm].ht_dirty = true;
        self.cell_bytes = self.cell_bytes - old_bytes + new_bytes;
        true
    }

    pub(crate) fn find_cell(
        &mut self,
        arm: usize,
        key: &[Datum; SIFT_AGG_MAX_KEYS],
        valid: u32,
    ) -> Option<usize> {
        let id_mask = !(1u32 << (self.info.base_id as u32));
        let compare = valid & id_mask;
        let mut slot = 0usize;
        if self.arms[arm].cells.len() < STREAM_HASH_MIN && !self.arms[arm].ht_dirty {
            for (j, c) in self.arms[arm].cells.iter().enumerate() {
                if cell_keys_match(c, key, valid, compare) {
                    return Some(j);
                }
            }
        } else {
            if !self.arms[arm].ht_dirty {
                if self.arms[arm].ht.is_empty() {
                    let ncap = (self.arms[arm].cap * 2).max(64);
                    if !self.arm_rehash(arm, ncap) {
                        return None;
                    }
                } else {
                    let ac = &mut self.arms[arm];
                    ac.ht_dirty = true;
                    let mask = ac.ht.len() - 1;
                    for (j, c) in ac.cells.iter().enumerate() {
                        let cmp = c.valid & id_mask;
                        let mut s = (hash_cell_key(&c.key, c.valid, cmp) as usize) & mask;
                        while ac.ht[s] != 0 {
                            s = (s + 1) & mask;
                        }
                        ac.ht[s] = (j + 1) as u32;
                    }
                }
            }
            let mask = self.arms[arm].ht.len() - 1;
            slot = (hash_cell_key(key, valid, compare) as usize) & mask;
            while self.arms[arm].ht[slot] != 0 {
                let idx = (self.arms[arm].ht[slot] - 1) as usize;
                if cell_keys_match(&self.arms[arm].cells[idx], key, valid, compare) {
                    return Some(idx);
                }
                slot = (slot + 1) & mask;
            }
        }
        if self.arms[arm].cells.len() == self.arms[arm].cap {
            let new_cap = self.arms[arm].cap * 2;
            let old_bytes = (self.arms[arm].cap * size_of::<StreamCell>()) as u64;
            let new_bytes = (new_cap * size_of::<StreamCell>()) as u64;
            if self.cell_bytes - old_bytes + new_bytes > self.budget {
                return None;
            }
            self.arms[arm].cap = new_cap;
            let add = new_cap - self.arms[arm].cells.len();
            self.arms[arm].cells.reserve(add);
            self.cell_bytes = self.cell_bytes - old_bytes + new_bytes;
        }
        if self.arms[arm].ht_dirty && (self.arms[arm].cells.len() + 1) * 2 > self.arms[arm].ht.len()
        {
            let ncap = self.arms[arm].ht.len() * 2;
            if !self.arm_rehash(arm, ncap) {
                return None;
            }
            let mask = self.arms[arm].ht.len() - 1;
            slot = (hash_cell_key(key, valid, compare) as usize) & mask;
            while self.arms[arm].ht[slot] != 0 {
                slot = (slot + 1) & mask;
            }
        }
        let mut cell = StreamCell {
            key: [0; SIFT_AGG_MAX_KEYS],
            valid,
            acc: [CAggAcc::default(); STREAM_MAX_AGGS],
        };
        let mut m = valid;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            cell.key[k] = key[k];
            m &= m - 1;
        }
        let idx = self.arms[arm].cells.len();
        self.arms[arm].cells.push(cell);
        if self.arms[arm].ht_dirty {
            self.arms[arm].ht[slot] = (idx + 1) as u32;
        }
        Some(idx)
    }

    pub(crate) fn finish_fact(&mut self) {
        if self.cb_status != SiftStatus::Ok {
            return;
        }
        let narms = self.info.narms as usize;
        let naggs = self.info.naggs as usize;
        for ci in 0..(self.info.nchildren as usize) {
            let a = usize::from(self.info.children[ci]);
            let par = self.info.rollup_parent[a] as usize;
            let pcnt = self.arms[par].cells.len();
            for c in 0..pcnt {
                let src = &self.arms[par].cells[c];
                if (src.valid & self.info.arm_notnull[a]) != self.info.arm_notnull[a] {
                    continue;
                }
                let key = src.key;
                let Some(dst_idx) = self.find_cell(a, &key, src.valid & self.info.arm_key_mask[a])
                else {
                    self.rejected = true;
                    return;
                };
                let [src, dst] = self
                    .arms
                    .get_disjoint_mut([par, a])
                    .unwrap_or_else(|_| unreachable!());
                for j in 0..naggs {
                    let avg = ((self.info.averages >> j) & 1) != 0;
                    if !super::two_plan::spine::two_stream_combine_acc(
                        &mut dst.cells[dst_idx].acc[j],
                        &src.cells[c].acc[j],
                        avg,
                        self.info.max_rows,
                    ) {
                        self.rejected = true;
                        return;
                    }
                }
            }
        }

        if !self.outer.is_null() {
            let mut total_cells = 0u32;
            for a in 0..narms {
                if ((self.active_arms >> a) & 1) != 0 {
                    total_cells = total_cells.wrapping_add(self.arms[a].cells.len() as u32);
                }
            }
            if total_cells > 0 {
                // SAFETY: `self.outer` is a valid `StreamOuterBatchState`.
                let fits = self.outer_fact != u16::MAX
                    && unsafe { sift_two_stream_outer_can_fit(self.outer.cast(), total_cells) };
                if !fits {
                    let mut ok = false;
                    // SAFETY: emits outer batch under `SIFT_HOST_TRY`.
                    let st = unsafe {
                        sift_rs_two_stream_outer_emit(
                            &mut self.outer_scratch,
                            self.fold,
                            self.outer.cast(),
                            self.codes,
                            &mut ok,
                            self.err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        self.cb_status = st;
                        return;
                    }
                    // SAFETY: resets outer batch.
                    unsafe { sift_two_stream_outer_reset(self.outer.cast()) };
                    self.outer_fact = 0;
                }
                self.outer_fact = self.outer_fact.wrapping_add(1);
                let fact = self.outer_fact;
                for a in 0..narms {
                    // SAFETY: `self.outer` is valid.
                    if unsafe { sift_two_stream_outer_full(self.outer.cast()) } {
                        break;
                    }
                    if ((self.active_arms >> a) & 1) == 0 {
                        continue;
                    }
                    for c in 0..self.arms[a].cells.len() {
                        // SAFETY: `self.outer` is valid.
                        if unsafe { sift_two_stream_outer_full(self.outer.cast()) } {
                            break;
                        }
                        let cell = &self.arms[a].cells[c];
                        let mut row = CStreamParContResult {
                            key: [0; SIFT_AGG_MAX_KEYS],
                            agg: [CStreamParValue { count: 0 }; STREAM_MAX_AGGS],
                            agg_valid: 0,
                            key_valid: cell.valid,
                            arm: a as u8,
                        };
                        let st = unsafe {
                            ts_finalize_cell(
                                self.plan.cast(),
                                self.codes,
                                self.coded,
                                cell.key.as_ptr(),
                                cell.valid,
                                cell.acc.as_ptr(),
                                true,
                                &mut row,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                self.err,
                            )
                        };
                        if st != SiftStatus::Ok {
                            self.cb_status = st;
                            return;
                        }
                        // SAFETY: adds words to Rust-owned `StreamOuterBatch`.
                        unsafe { sift_two_stream_outer_add_words(self.outer.cast(), &row, fact) };
                    }
                }
                // SAFETY: `self.outer` is valid.
                if !unsafe { sift_two_stream_outer_full(self.outer.cast()) } {
                    for ac in &mut self.arms {
                        ac.reset();
                    }
                    self.have_fact = false;
                    return;
                }
                // SAFETY: resets overflowed outer batch and falls through to direct fold.
                unsafe { sift_two_stream_outer_reset(self.outer.cast()) };
                self.outer_fact = 0;
            }
        }

        for a in 0..narms {
            if ((self.active_arms >> a) & 1) != 0 {
                for c in 0..self.arms[a].cells.len() {
                    let cell = &self.arms[a].cells[c];
                    let mut agg_d = [0usize; STREAM_MAX_AGGS];
                    let mut agg_valid = 0u32;
                    let mut key_d = [0usize; SIFT_AGG_MAX_KEYS];
                    let st = unsafe {
                        ts_finalize_cell(
                            self.plan.cast(),
                            self.codes,
                            self.coded,
                            cell.key.as_ptr(),
                            cell.valid,
                            cell.acc.as_ptr(),
                            false,
                            ptr::null_mut(),
                            agg_d.as_mut_ptr(),
                            &mut agg_valid,
                            key_d.as_mut_ptr(),
                            self.err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        self.cb_status = st;
                        return;
                    }
                    let st = self.fold_output(
                        a as i32,
                        key_d.as_ptr(),
                        cell.valid,
                        agg_d.as_ptr(),
                        agg_valid,
                    );
                    if st != SiftStatus::Ok {
                        self.cb_status = st;
                        return;
                    }
                }
            }
            self.arms[a].reset();
        }
        self.have_fact = false;
    }

    fn fold_output(
        &mut self,
        a: i32,
        key_d: *const Datum,
        valid: u32,
        agg: *const Datum,
        agg_valid: u32,
    ) -> SiftStatus {
        unsafe {
            ts_fold_output(
                self.plan.cast(),
                self.fold,
                self.inputs,
                self.spine,
                self.probe,
                self.spine_keys,
                &mut self.last_spine,
                self.reuse_spine,
                &mut self.probed_spine,
                a,
                key_d,
                valid,
                agg,
                agg_valid,
                self.err,
            )
        }
    }

    pub(crate) fn emit_par_row(
        &mut self,
        a: i32,
        row: u16,
        keys_vecs: *const *mut CSiftVec,
        words: *const i64,
        valid: u32,
        agg: *const Datum,
        agg_valid: u32,
    ) {
        if self.cb_status != SiftStatus::Ok {
            return;
        }
        let mut key_d = [0usize; SIFT_AGG_MAX_KEYS];
        unsafe {
            ts_emit_par_row(
                self.plan.cast(),
                self.codes,
                self.coded,
                row,
                keys_vecs,
                words,
                valid,
                key_d.as_mut_ptr(),
            );
        }
        let st = self.fold_output(a, key_d.as_ptr(), valid, agg, agg_valid);
        if st != SiftStatus::Ok {
            self.cb_status = st;
        }
    }
}
