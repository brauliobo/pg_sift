//! Live C-ABI FFI cutover for `src/col/f2/agg/unnest/two_stream_outer.c`.
//!
//! Owns `StreamOuterBatch` completely in Rust (`Box<StreamOuterBatch>`), including
//! group hash table, distinct value table, sealed overflow segments, and spine
//! match bitset. Zero PG calls in worker-invoked `add`/`add_words`/`begin_fact`/`reset`.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::{
    apply_two_cov_dates, outer_distinct_hash, outer_key_hash_words, words_equal_mask,
};

use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::two_plan::helpers::{
    OuterKvecScratch, OuterOutputs, two_cov_batch_view, two_outer_direct_val, two_outer_emit_table,
    two_outer_fill_outputs, two_outer_fsum_add, two_outer_mark_spine, two_outer_plan_meta,
    two_outer_spine_probe,
};
use crate::f2::scope::unnest::two_plan::spine::{
    outer_datum_word, two_stream_outer_plan_build, two_stream_word,
};
use crate::f2::scope::unnest::two_plan::{StreamOuterPlan, StreamPlan};
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_I32;
use sift_pg_base::abi::sift_types::CAggAcc;

pub const STREAM_GROUPS: usize = 2048;
pub const STREAM_VALUES: usize = 4096;
pub use crate::f2::scope::common::{SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS, STREAM_OUTER_AGGS};

pub use crate::f2::scope::common::{
    STREAM_OUTER_KEY_CONST, STREAM_OUTER_KEY_NULL, STREAM_OUTER_KEY_SPINE,
};

#[repr(C)]
#[derive(Copy, Clone)]
pub union CStreamParValue {
    pub count: i64,
    pub avg: f64,
}

impl core::fmt::Debug for CStreamParValue {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CStreamParValue")
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStreamParResult {
    pub agg: [CStreamParValue; STREAM_MAX_AGGS],
    pub agg_valid: u32,
    pub key_valid: u32,
    pub row: u16,
    pub arm: u8,
}

#[derive(Copy, Clone, Debug)]
pub struct CStreamParContResult {
    pub key: [i64; SIFT_AGG_MAX_KEYS],
    pub agg: [CStreamParValue; STREAM_MAX_AGGS],
    pub agg_valid: u32,
    pub key_valid: u32,
    pub arm: u8,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct COuterPlanMeta {
    pub outer_nkeys: i32,
    pub outer_naggs: i32,
    pub narms: i32,
    pub nout: i32,
    pub strings: u32,
    pub jsonb: u32,
    pub disjoint: u32,
    pub distinct: u32,
    pub f64_mask: u32,
    pub sums: u32,
    pub counts: u32,
    pub averages: u32,
    pub has_spine: bool,
    pub spine_nrows: u32,
    pub spine_nproj: i32,
    pub spine_proj_slot: [i8; SIFT_AGG_MAX_KEYS],
    pub spine_proj_keys: *const i64,
    pub spine_proj_valid: *const u32,
    pub outer_key_type: [u32; SIFT_AGG_MAX_KEYS],
    pub outer_agg_arg_attno: [i32; STREAM_OUTER_AGGS],
    pub outer_agg_arg_type: [u32; STREAM_OUTER_AGGS],
    pub outer_agg_nan_op: [u32; STREAM_OUTER_AGGS],
    pub key_source: [i8; SIFT_AGG_MAX_KEYS],
    pub lit_sv: *const CSiftStrView,
    pub lit_datum: *const Datum,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoCovBatchView {
    pub active: bool,
    pub whole_skip: bool,
    pub date_vec: *const CSiftVec,
    pub day_lo: *const i32,
    pub day_hi: *const i32,
    pub nmonths: u32,
    pub bs_mask: *mut u64,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct StreamOuterGroup {
    pub(crate) key: [i64; SIFT_AGG_MAX_KEYS],
    pub(crate) key_valid: u32,
    hash: u64,
    last: [u16; STREAM_OUTER_AGGS],
}

impl Default for StreamOuterGroup {
    fn default() -> Self {
        Self {
            key: [0; SIFT_AGG_MAX_KEYS],
            key_valid: 0,
            hash: 0,
            last: [0; STREAM_OUTER_AGGS],
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct StreamOuterDistinct {
    pub(crate) value: Datum,
    pub(crate) group: u16,
    pub(crate) agg: u8,
}

#[derive(Debug)]
struct StreamOuterSeg {
    groups: Vec<StreamOuterGroup>,
    acc: Vec<CAggAcc>,
    values: Vec<StreamOuterDistinct>,
    cells: u32,
}

/// Rust-owned state behind opaque `StreamOuterBatch *`.
#[derive(Debug)]
pub struct StreamOuterBatchState {
    plan_ptr: *const c_void,
    meta: COuterPlanMeta,
    key_map: [[i8; SIFT_AGG_MAX_KEYS]; 32],
    const_word: [[i64; SIFT_AGG_MAX_KEYS]; 32],
    const_valid: [u32; 32],
    dynamic_keys: [u32; 32],
    counts_only: bool,
    groups: Vec<StreamOuterGroup>,
    group_at: Vec<u16>,
    acc: Vec<CAggAcc>,
    values: Vec<StreamOuterDistinct>,
    value_at: Vec<u16>,
    outputs: Box<[OuterOutputs]>,
    spine_matched: Vec<u64>,
    segs: Vec<StreamOuterSeg>,
    sealed: usize,
    cells: u32,
    full: bool,
}

// SAFETY: Each `StreamOuterBatchState` belongs to one batch slot and is accessed exclusively by one thread at a time.
unsafe impl Send for StreamOuterBatchState {}

#[inline]
fn i128_acc_add(acc: &mut CAggAcc, x: i64) {
    let cur = ((acc.v1 as u64 as u128) << 64 | (acc.v0 as u128)) as i128;
    let next = cur.wrapping_add(i128::from(x)) as u128;
    acc.v0 = next as u64;
    acc.v1 = (next >> 64) as i64;
}

impl StreamOuterBatchState {
    fn reset_active(&mut self) {
        self.group_at.fill(0);
        if self.meta.distinct != 0 {
            self.value_at.fill(0);
        }
        self.groups.clear();
        self.acc.clear();
        self.values.clear();
        self.cells = 0;
    }

    fn seal_segment(&mut self) -> bool {
        if self.groups.is_empty() {
            return true;
        }
        let Some(seg) = self.segs.get_mut(self.sealed) else {
            return false;
        };
        core::mem::swap(&mut self.groups, &mut seg.groups);
        core::mem::swap(&mut self.acc, &mut seg.acc);
        core::mem::swap(&mut self.values, &mut seg.values);
        seg.cells = self.cells;
        self.sealed += 1;
        self.reset_active();
        true
    }

    fn group_index(&mut self, vals: &[i64], valid: u32) -> Option<usize> {
        let nkeys = self.meta.outer_nkeys as usize;
        let naggs = self.meta.outer_naggs as usize;
        let hash = outer_key_hash_words(nkeys, vals, valid);
        let mask = self.group_at.len() - 1;
        let mut at = (hash as usize) & mask;
        while self.group_at[at] != 0 {
            let i = (self.group_at[at] - 1) as usize;
            let g = &self.groups[i];
            if g.hash == hash && g.key_valid == valid && words_equal_mask(&g.key, vals, valid) {
                return Some(i);
            }
            at = (at + 1) & mask;
        }
        if self.groups.len() == STREAM_GROUPS {
            if self.meta.disjoint != 0 || !self.seal_segment() {
                return None;
            }
            at = (hash as usize) & mask;
        }
        let i = self.groups.len();
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        key[..nkeys].copy_from_slice(&vals[..nkeys]);
        self.groups.push(StreamOuterGroup {
            key,
            key_valid: valid,
            hash,
            last: [0; STREAM_OUTER_AGGS],
        });
        self.acc.resize(self.acc.len() + naggs, CAggAcc::default());
        self.group_at[at] = (i + 1) as u16;
        Some(i)
    }

    #[inline(always)]
    fn save_distinct(&mut self, group: usize, agg: usize, value: Datum) -> bool {
        let last = &mut self.groups[group].last[agg];
        let vals_ptr = self.values.as_ptr();
        if *last != 0 && unsafe { (*vals_ptr.add(usize::from(*last - 1))).value } == value {
            return true;
        }
        const INDEX: u16 = (STREAM_VALUES - 1) as u16;
        let hash = outer_distinct_hash(group, agg, value as u64);
        let tag = ((hash >> 16) as u16 & !INDEX).max(STREAM_VALUES as u16);
        let mask = self.value_at.len() - 1;
        let vat_ptr = self.value_at.as_mut_ptr();
        let mut at = hash as usize & mask;
        // SAFETY: `at <= mask < self.value_at.len()` and every stored index `< self.values.len()`.
        unsafe {
            loop {
                let entry = *vat_ptr.add(at);
                if entry == 0 {
                    break;
                }
                if entry & !INDEX == tag {
                    let d = &*vals_ptr.add(usize::from(entry & INDEX));
                    if usize::from(d.group) == group
                        && usize::from(d.agg) == agg
                        && d.value == value
                    {
                        *last = (entry & INDEX) + 1;
                        return true;
                    }
                }
                at = (at + 1) & mask;
            }
            if self.values.len() == STREAM_VALUES {
                return false;
            }
            self.values.push(StreamOuterDistinct {
                value,
                group: group as u16,
                agg: agg as u8,
            });
            *last = self.values.len() as u16;
            *vat_ptr.add(at) = tag | (*last - 1);
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_common(
        &mut self,
        arm_idx: u8,
        words: *const *mut CSiftVec,
        row: u16,
        direct_words: *const i64,
        key_valid: u32,
        agg_vals: *const CStreamParValue,
        agg_valid: u32,
        fact: u16,
    ) {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            if self.full {
                return;
            }
            let mut srow = -1i64;
            if self.meta.has_spine {
                srow = two_outer_spine_probe(
                    self.plan_ptr.cast(),
                    arm_idx,
                    words,
                    row,
                    direct_words,
                    key_valid,
                );
                if srow < 0 {
                    return;
                }
                let sr = srow as usize;
                self.spine_matched[sr >> 6] |= 1u64 << (sr & 63);
            }

            let nkeys = self.meta.outer_nkeys as usize;
            let naggs = self.meta.outer_naggs as usize;
            let a = usize::from(arm_idx);
            let mut okey_buf = [core::mem::MaybeUninit::<i64>::uninit(); SIFT_AGG_MAX_KEYS];
            for k in 0..nkeys {
                okey_buf[k].write(self.const_word[a][k]);
            }
            let okey = core::slice::from_raw_parts_mut(okey_buf.as_mut_ptr().cast::<i64>(), nkeys);
            let mut ovalid = self.const_valid[a];
            let mut dynamic = self.dynamic_keys[a];
            while dynamic != 0 {
                let k = dynamic.trailing_zeros() as usize;
                dynamic &= dynamic - 1;
                let src = self.key_map[a][k];
                let okey_slot = &mut okey[k];
                if src == STREAM_OUTER_KEY_SPINE {
                    let ps = self.meta.spine_proj_slot[k] as usize;
                    let sr = srow as usize;
                    if ((*self.meta.spine_proj_valid.add(sr)) >> ps) & 1 != 0 {
                        *okey_slot = *self
                            .meta
                            .spine_proj_keys
                            .add(sr * (self.meta.spine_nproj as usize) + ps);
                        ovalid |= 1u32 << k;
                    }
                } else if ((key_valid >> (src as u32)) & 1) != 0 {
                    let src_u = src as usize;
                    let typid = self.meta.outer_key_type[k];
                    *okey_slot = if !direct_words.is_null() {
                        *direct_words.add(src_u)
                    } else {
                        two_stream_word(&**words.add(src_u), typid, row)
                    };
                    ovalid |= 1u32 << k;
                }
            }

            let Some(mut group) = self.group_index(okey, ovalid) else {
                self.full = true;
                return;
            };

            if self.counts_only {
                self.cells = self.cells.wrapping_add(1);
                for acc in &mut self.acc[group * naggs..][..naggs] {
                    acc.n += 1;
                }
                return;
            }

            two_outer_fill_outputs(
                self.plan_ptr.cast(),
                arm_idx,
                words,
                row,
                direct_words,
                key_valid,
                agg_vals,
                agg_valid,
                &mut self.outputs[a],
            );

            if self.meta.distinct != 0
                && self.values.len() + self.meta.distinct.count_ones() as usize > STREAM_VALUES
                && !self.groups.is_empty()
                && self.meta.disjoint == 0
            {
                if !self.seal_segment() {
                    self.full = true;
                    return;
                }
                let Some(ng) = self.group_index(okey, ovalid) else {
                    self.full = true;
                    return;
                };
                group = ng;
            }
            self.cells = self.cells.wrapping_add(1);
            let acc_base = group * naggs;
            for j in 0..naggs {
                let bit = 1u32 << j;
                if (self.meta.counts & bit) != 0 {
                    self.acc[acc_base + j].n += 1;
                    continue;
                }
                let mut v: Datum = 0;
                let has_v = two_outer_direct_val(
                    self.plan_ptr.cast(),
                    self.meta.outer_agg_arg_attno[j] - 1,
                    self.outputs[a].values.as_ptr(),
                    self.outputs[a].nulls.as_ptr(),
                    &mut v,
                );
                if !has_v {
                    continue;
                }
                if (self.meta.disjoint & bit) != 0 {
                    let last = &mut self.groups[group].last[j];
                    if *last != fact {
                        self.acc[acc_base + j].v0 += 1;
                        *last = fact;
                    }
                } else if (self.meta.distinct & bit) != 0 {
                    if !self.save_distinct(group, j, v) {
                        self.full = true;
                    }
                } else {
                    if (self.meta.f64_mask & bit) != 0 {
                        two_outer_fsum_add(
                            &mut self.acc[acc_base + j],
                            v,
                            self.meta.outer_agg_nan_op[j],
                        );
                    } else if (self.meta.sums & bit) != 0 {
                        let x = outer_datum_word(self.meta.outer_agg_arg_type[j], v);
                        i128_acc_add(&mut self.acc[acc_base + j], x);
                    }
                    self.acc[acc_base + j].n += 1;
                }
            }
        }
    }
}

/// Direct live export of `sift_two_stream_outer_size`.
///
/// # Safety
/// `p` must be a valid `StreamOuterPlan *`.
pub unsafe fn sift_two_stream_outer_size(p: *const c_void) -> usize {
    let mut meta = COuterPlanMeta::default();
    let mut kmap = [[0i8; SIFT_AGG_MAX_KEYS]; 32];
    let mut cword = [[0i64; SIFT_AGG_MAX_KEYS]; 32];
    unsafe { two_outer_plan_meta(p.cast(), &mut meta, &mut kmap, &mut cword) };
    let spine_bytes = if meta.has_spine && meta.spine_nrows > 0 {
        (meta.spine_nrows as usize).div_ceil(64) * size_of::<u64>()
    } else {
        0
    };
    size_of::<StreamOuterBatchState>()
        + meta.narms as usize * size_of::<OuterOutputs>()
        + STREAM_GROUPS * size_of::<StreamOuterGroup>()
        + 2 * STREAM_GROUPS * size_of::<u16>()
        + STREAM_GROUPS * (meta.outer_naggs.max(0) as usize) * size_of::<CAggAcc>()
        + if meta.distinct == 0 {
            0
        } else {
            STREAM_VALUES * (size_of::<StreamOuterDistinct>() + 2 * size_of::<u16>())
        }
        + spine_bytes
}

/// Direct live export of `sift_two_stream_outer_new`.
///
/// # Safety
/// `p` must be a valid `StreamOuterPlan *`.
pub unsafe fn sift_two_stream_outer_new(p: *const c_void, seg_budget: u64) -> *mut c_void {
    let mut meta = COuterPlanMeta::default();
    let mut key_map = [[0i8; SIFT_AGG_MAX_KEYS]; 32];
    let mut const_word = [[0i64; SIFT_AGG_MAX_KEYS]; 32];
    unsafe { two_outer_plan_meta(p.cast(), &mut meta, &mut key_map, &mut const_word) };
    let mut const_valid = [0; 32];
    let mut dynamic_keys = [0; 32];
    for k in 0..meta.outer_nkeys as usize {
        if (meta.strings | meta.jsonb) & (1 << k) != 0 {
            meta.outer_key_type[k] = 20;
        }
        for a in 0..meta.narms as usize {
            match key_map[a][k] {
                STREAM_OUTER_KEY_CONST => const_valid[a] |= 1 << k,
                STREAM_OUTER_KEY_NULL => (),
                _ => dynamic_keys[a] |= 1 << k,
            }
        }
    }
    let naggs = meta.outer_naggs.max(0) as usize;
    let has_dist = meta.distinct != 0;
    let need = STREAM_GROUPS * size_of::<StreamOuterGroup>()
        + STREAM_GROUPS * naggs * size_of::<CAggAcc>()
        + if has_dist {
            STREAM_VALUES * size_of::<StreamOuterDistinct>()
        } else {
            0
        };
    let max_segs = if need > 0 && seg_budget >= need as u64 {
        ((seg_budget / need as u64).min(4)) as usize
    } else {
        0
    };
    let spine_words = if meta.has_spine && meta.spine_nrows > 0 {
        (meta.spine_nrows as usize).div_ceil(64)
    } else {
        0
    };
    let segment = || StreamOuterSeg {
        groups: Vec::with_capacity(STREAM_GROUPS),
        acc: Vec::with_capacity(STREAM_GROUPS * naggs),
        values: Vec::with_capacity(if has_dist { STREAM_VALUES } else { 0 }),
        cells: 0,
    };
    let active = segment();
    let batch = Box::new(StreamOuterBatchState {
        plan_ptr: p,
        meta,
        key_map,
        const_word,
        const_valid,
        dynamic_keys,
        counts_only: meta.counts.count_ones() == meta.outer_naggs as u32,
        groups: active.groups,
        group_at: vec![0u16; 2 * STREAM_GROUPS],
        acc: active.acc,
        values: active.values,
        outputs: unsafe { OuterOutputs::for_plan(p.cast()) },
        value_at: if has_dist {
            vec![0u16; 2 * STREAM_VALUES]
        } else {
            Vec::new()
        },
        spine_matched: vec![0u64; spine_words],
        segs: core::iter::repeat_with(segment).take(max_segs).collect(),
        sealed: 0,
        cells: 0,
        full: false,
    });
    Box::into_raw(batch).cast::<c_void>()
}

/// Direct live export of `sift_two_stream_outer_free`.
///
/// # Safety
/// `b` must be null or returned by `sift_two_stream_outer_new`.
pub unsafe fn sift_two_stream_outer_free(b: *mut StreamOuterBatchState) {
    if b.is_null() {
        return;
    }
    // SAFETY: drops owned `StreamOuterBatchState`.
    unsafe { drop(Box::from_raw(b)) };
}

/// Direct live export of `sift_two_stream_outer_reset`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_two_stream_outer_reset(b: *mut StreamOuterBatchState) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is a live `StreamOuterBatchState`.
    let st = unsafe { &mut *b };
    st.reset_active();
    st.sealed = 0;
    st.full = false;
    st.spine_matched.fill(0);
}

/// Direct live export of `sift_two_stream_outer_can_fit`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_two_stream_outer_can_fit(
    b: *const StreamOuterBatchState,
    est_cells: u32,
) -> bool {
    // SAFETY: `b` is a live `StreamOuterBatchState`.
    let st = unsafe { &*b };
    if st.groups.is_empty() {
        return true;
    }
    if st.groups.len() + (est_cells as usize) > STREAM_GROUPS {
        return false;
    }
    if st.meta.distinct != 0
        && (st.values.len() as u64)
            + u64::from(est_cells) * u64::from(st.meta.distinct.count_ones())
            > STREAM_VALUES as u64
    {
        return false;
    }
    true
}

/// Direct live export of `sift_two_stream_outer_full`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_two_stream_outer_full(b: *const StreamOuterBatchState) -> bool {
    // SAFETY: `b` is a live `StreamOuterBatchState`.
    unsafe { (*b).full }
}

/// Direct live export of `sift_two_stream_outer_begin_fact`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_two_stream_outer_begin_fact(b: *mut StreamOuterBatchState, est_cells: u32) {
    // SAFETY: `b` is a live `StreamOuterBatchState`.
    let st = unsafe { &mut *b };
    if st.full || st.meta.disjoint == 0 || st.groups.is_empty() {
        return;
    }
    if st.groups.len() + (est_cells as usize) > STREAM_GROUPS && !st.seal_segment() {
        st.full = true;
    }
}

/// Rust-internal `sift_two_stream_outer_add`.
///
/// # Safety
/// `b`, `words`, and `row` must be valid.
pub unsafe fn sift_two_stream_outer_add(
    b: *mut StreamOuterBatchState,
    words: *const *mut CSiftVec,
    row: *const CStreamParResult,
    fact: u16,
) {
    // SAFETY: `b` and `row` are valid.
    // SAFETY: `row` is valid.
    let (st, r) = unsafe { (&mut *b, &*row) };
    st.add_common(
        r.arm,
        words,
        r.row,
        ptr::null(),
        r.key_valid,
        r.agg.as_ptr(),
        r.agg_valid,
        fact,
    );
}

/// Direct live export of `sift_two_stream_outer_add_words`.
///
/// # Safety
/// `b` and `row` must be valid.
pub unsafe fn sift_two_stream_outer_add_words(
    b: *mut StreamOuterBatchState,
    r: &CStreamParContResult,
    fact: u16,
) {
    // SAFETY: `b` and `row` are valid.
    let st = unsafe { &mut *b };
    st.add_common(
        r.arm,
        ptr::null(),
        0,
        r.key.as_ptr(),
        r.key_valid,
        r.agg.as_ptr(),
        r.agg_valid,
        fact,
    );
}

/// Rust-internal `sift_rs_two_stream_outer_plan`.
///
/// # Safety
/// All pointers must be valid (`spine` may be null).
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_two_stream_outer_plan(
    out: &mut Option<StreamOuterPlan>,
    plan: &StreamPlan,
    inputs: *const c_void,
    fold: *mut c_void,
    spine: *mut c_void,
    spine_keys: *const sift_abi::PgList,
    codes: *mut c_void,
    coded: u32,
    disjoint: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        two_stream_outer_plan_build(
            plan, inputs, fold, spine, spine_keys, codes, coded, disjoint, out, err,
        )
    }
}

/// Rust-internal `sift_rs_two_stream_outer_emit`.
///
/// # Safety
/// `fold`, `b`, `ok_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_two_stream_outer_emit(
    scratch: &mut Option<Box<OuterKvecScratch>>,
    fold: *mut c_void,
    b: *const StreamOuterBatchState,
    codes: *const c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = &*b;
        if st.full {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        if st.meta.has_spine && !st.spine_matched.is_empty() {
            two_outer_mark_spine(st.plan_ptr.cast(), &st.spine_matched);
        }
        for seg in &st.segs[..st.sealed] {
            crate::try_status!(two_outer_emit_table(
                scratch,
                fold,
                st.plan_ptr.cast(),
                codes,
                &seg.groups,
                &seg.acc,
                seg.cells,
                &seg.values,
                err,
            ));
        }
        crate::try_status!(two_outer_emit_table(
            scratch,
            fold,
            st.plan_ptr.cast(),
            codes,
            &st.groups,
            &st.acc,
            st.cells,
            &st.values,
            err,
        ));
        *ok_out = true;
        SiftStatus::Ok
    }
}

/// Rust-internal `sift_f2_unnest_apply_two_cov_mask` (zero PG throws).
///
/// # Safety
/// `u` and `b` must be valid pointers.
pub unsafe fn sift_f2_unnest_apply_two_cov_mask(
    u: *mut c_void,
    b: *const c_void,
    words: i32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut view = CTwoCovBatchView::default();
        two_cov_batch_view(u.cast(), b.cast(), &mut view);
        if !view.active {
            return !view.whole_skip;
        }
        let w = words.max(0) as usize;
        let (mask, dv) = (slice::from_raw_parts_mut(view.bs_mask, w), &*view.date_vec);
        let n = w * 64;
        let is_i32 = dv.r#type == SVEC_I32;
        let d32 = if is_i32 {
            slice::from_raw_parts(dv.data.cast::<i32>(), n)
        } else {
            &[]
        };
        let d64 = if !is_i32 {
            slice::from_raw_parts(dv.data.cast::<i64>(), n)
        } else {
            &[]
        };
        let dvalid = if dv.all_valid || dv.valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(dv.valid, w))
        };
        let nm = view.nmonths as usize;
        let (lo, hi) = (
            slice::from_raw_parts(view.day_lo, nm),
            slice::from_raw_parts(view.day_hi, nm),
        );
        apply_two_cov_dates(mask, w, is_i32, d32, d64, dvalid, lo, hi)
    }
}
