use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::two_plan::helpers::{
    OuterKvecScratch, OuterOutputs, TwoOuterEmitTableArgs, TwoOuterFillOutputsArgs,
    two_cov_batch_view, two_outer_direct_val, two_outer_emit_table, two_outer_fill_outputs,
    two_outer_fsum_add, two_outer_mark_spine, two_outer_plan_meta, two_outer_spine_probe,
};
use crate::f2::scope::unnest::two_plan::spine::{
    TwoStreamOuterPlanBuildArgs, outer_datum_word, two_stream_outer_plan_build, two_stream_word,
};
use crate::f2::scope::unnest::two_plan::{StreamOuterPlan, StreamPlan};
use crate::shared::{CSiftStrView, CSiftVec};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::SVEC_I32;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::{
    ApplyTwoCovDatesArgs, apply_two_cov_dates, outer_distinct_hash, outer_key_hash_words,
};
use sift_pg_base::abi::sift_types::CAggAcc;
pub const STREAM_GROUPS: usize = 2048;
pub const STREAM_VALUES: usize = 4096;
const GROUP_AT_MASK: usize = 2 * STREAM_GROUPS - 1;
const VALUE_AT_MASK: usize = 4 * STREAM_VALUES - 1;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn prefetch_t0(p: *const u8) {
    // SAFETY: `_mm_prefetch` is a non-faulting architectural hint.
    unsafe {
        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(p.cast());
    }
}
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
unsafe impl Send for StreamOuterBatchState {}
#[inline]
fn i128_acc_add(acc: &mut CAggAcc, x: i64) {
    let cur = ((acc.v1 as u64 as u128) << 64 | (acc.v0 as u128)) as i128;
    let next = cur.wrapping_add(i128::from(x)) as u128;
    acc.v0 = next as u64;
    acc.v1 = (next >> 64) as i64;
}
struct AddCommonArgs {
    arm_idx: u8,
    words: *const *mut CSiftVec,
    row: u16,
    direct_words: *const i64,
    key_valid: u32,
    agg_vals: *const CStreamParValue,
    agg_valid: u32,
    fact: u16,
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
    #[inline(always)]
    fn group_index(&mut self, vals: &[i64], valid: u32) -> Option<usize> {
        const GROUP_INDEX_MASK: u16 = (STREAM_GROUPS - 1) as u16;
        let nkeys = self.meta.outer_nkeys as usize;
        let naggs = self.meta.outer_naggs as usize;
        let hash = outer_key_hash_words(nkeys, vals, valid);
        let tag = ((hash >> 16) as u16 & !GROUP_INDEX_MASK).max(STREAM_GROUPS as u16);
        debug_assert_eq!(self.group_at.len(), 2 * STREAM_GROUPS);
        let mut at = (hash as usize) & GROUP_AT_MASK;
        // SAFETY: `GROUP_AT_MASK` is `group_at.len() - 1` (power-of-two); every nonzero
        // entry encodes `tag | index` where `index < self.groups.len()`.
        unsafe {
            let gat = self.group_at.as_mut_ptr();
            let gptr = self.groups.as_ptr();
            let vptr = vals.as_ptr();
            loop {
                let entry = *gat.add(at);
                if entry == 0 {
                    break;
                }
                if (entry & !GROUP_INDEX_MASK) == tag {
                    let i = usize::from(entry & GROUP_INDEX_MASK);
                    let g = &*gptr.add(i);
                    if g.hash == hash && g.key_valid == valid {
                        let mut m = valid;
                        let mut eq = true;
                        let gk = g.key.as_ptr();
                        while m != 0 {
                            let k = m.trailing_zeros() as usize;
                            if *gk.add(k) != *vptr.add(k) {
                                eq = false;
                                break;
                            }
                            m &= m - 1;
                        }
                        if eq {
                            return Some(i);
                        }
                    }
                }
                at = (at + 1) & GROUP_AT_MASK;
            }
            if self.groups.len() == STREAM_GROUPS {
                if self.meta.disjoint != 0 || !self.seal_segment() {
                    return None;
                }
                at = (hash as usize) & GROUP_AT_MASK;
            }
            let i = self.groups.len();
            // `groups` and `acc` are pre-initialized to `STREAM_GROUPS` / `STREAM_GROUPS * naggs`
            // zeroed slots in `sift_two_stream_outer_new`, so unused tail words remain valid zeros.
            debug_assert!(self.groups.capacity() >= STREAM_GROUPS);
            debug_assert!(self.acc.capacity() >= STREAM_GROUPS * naggs);
            let slot = self.groups.as_mut_ptr().add(i);
            ptr::copy_nonoverlapping(vptr, (*slot).key.as_mut_ptr(), nkeys);
            (*slot).key_valid = valid;
            (*slot).hash = hash;
            if (self.meta.disjoint | self.meta.distinct) != 0 {
                ptr::write_bytes((*slot).last.as_mut_ptr(), 0, naggs);
            }
            self.groups.set_len(i + 1);
            let old_acc = self.acc.len();
            ptr::write_bytes(self.acc.as_mut_ptr().add(old_acc), 0, naggs);
            self.acc.set_len(old_acc + naggs);
            *self.group_at.as_mut_ptr().add(at) = tag | (i as u16);
            Some(i)
        }
    }
    #[inline(always)]
    fn save_distinct(&mut self, group: usize, agg: usize, value: Datum) -> bool {
        debug_assert!(group < self.groups.len() && agg < STREAM_OUTER_AGGS);
        debug_assert_eq!(self.value_at.len(), 4 * STREAM_VALUES);
        // SAFETY: `group` was returned by `group_index` (`< self.groups.len()`) and
        // `agg < naggs <= STREAM_OUTER_AGGS`. `self.values` is pre-reserved to
        // `STREAM_VALUES` in `sift_two_stream_outer_new` and in every `StreamOuterSeg`.
        unsafe {
            let last = (*self.groups.as_mut_ptr().add(group))
                .last
                .get_unchecked_mut(agg);
            let vals_ptr = self.values.as_ptr();
            let last_idx = *last;
            if last_idx != 0 && (*vals_ptr.add(usize::from(last_idx - 1))).value == value {
                return true;
            }
            const INDEX: u16 = (STREAM_VALUES - 1) as u16;
            let hash = outer_distinct_hash(group, agg, value as u64);
            let tag = ((hash >> 16) as u16 & !INDEX).max(STREAM_VALUES as u16);
            let vat_ptr = self.value_at.as_mut_ptr();
            let mut at = hash as usize & VALUE_AT_MASK;
            loop {
                let entry = *vat_ptr.add(at);
                if entry == 0 {
                    break;
                }
                if entry & !INDEX == tag {
                    let idx = entry & INDEX;
                    let d = &*vals_ptr.add(usize::from(idx));
                    if usize::from(d.group) == group
                        && usize::from(d.agg) == agg
                        && d.value == value
                    {
                        *last = idx + 1;
                        return true;
                    }
                }
                at = (at + 1) & VALUE_AT_MASK;
            }
            let cur_len = self.values.len();
            if cur_len == STREAM_VALUES {
                return false;
            }
            debug_assert!(cur_len < self.values.capacity());
            self.values
                .as_mut_ptr()
                .add(cur_len)
                .write(StreamOuterDistinct {
                    value,
                    group: group as u16,
                    agg: agg as u8,
                });
            self.values.set_len(cur_len + 1);
            *last = (cur_len + 1) as u16;
            *vat_ptr.add(at) = tag | (cur_len as u16);
            true
        }
    }
    fn add_common(
        &mut self,
        AddCommonArgs {
            arm_idx,
            words,
            row,
            direct_words,
            key_valid,
            agg_vals,
            agg_valid,
            fact,
        }: AddCommonArgs,
    ) {
        unsafe {
            if self.full {
                return;
            }
            let mut srow = -1i64;
            if self.meta.has_spine {
                srow = two_outer_spine_probe(
                    &*self.plan_ptr.cast::<StreamOuterPlan>(),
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
                *self.spine_matched.get_unchecked_mut(sr >> 6) |= 1u64 << (sr & 63);
            }
            let nkeys = self.meta.outer_nkeys as usize;
            let naggs = self.meta.outer_naggs as usize;
            let a = usize::from(arm_idx);
            let mut okey_buf = [core::mem::MaybeUninit::<i64>::uninit(); SIFT_AGG_MAX_KEYS];
            let okey_ptr = okey_buf.as_mut_ptr().cast::<i64>();
            ptr::copy_nonoverlapping(self.const_word.get_unchecked(a).as_ptr(), okey_ptr, nkeys);
            let okey = core::slice::from_raw_parts_mut(okey_ptr, nkeys);
            let mut ovalid = *self.const_valid.get_unchecked(a);
            let mut dynamic = *self.dynamic_keys.get_unchecked(a);
            let kmap = self.key_map.get_unchecked(a);
            while dynamic != 0 {
                let k = dynamic.trailing_zeros() as usize;
                dynamic &= dynamic - 1;
                let src = *kmap.get_unchecked(k);
                let okey_slot = okey_ptr.add(k);
                if src == STREAM_OUTER_KEY_SPINE {
                    let ps = *self.meta.spine_proj_slot.get_unchecked(k) as usize;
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
                    let typid = *self.meta.outer_key_type.get_unchecked(k);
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
                let acc_ptr = self.acc.as_mut_ptr().add(group * naggs);
                for j in 0..naggs {
                    (*acc_ptr.add(j)).n += 1;
                }
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                prefetch_t0(self.acc.as_ptr().add(group * naggs).cast());
                prefetch_t0(self.groups.as_ptr().add(group).cast());
            }
            two_outer_fill_outputs(TwoOuterFillOutputsArgs {
                p_raw: &*self.plan_ptr.cast::<StreamOuterPlan>(),
                arm_idx,
                words,
                row,
                dw: direct_words,
                kv: key_valid,
                av: agg_vals,
                av_valid: agg_valid,
                out: self.outputs.get_unchecked_mut(a),
            });
            let distinct_mask = self.meta.distinct;
            let disjoint_mask = self.meta.disjoint;
            if distinct_mask != 0
                && self.values.len() + distinct_mask.count_ones() as usize > STREAM_VALUES
                && !self.groups.is_empty()
                && disjoint_mask == 0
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
            let counts_mask = self.meta.counts;
            let f64_mask = self.meta.f64_mask;
            let sums_mask = self.meta.sums;
            let out_vals = self.outputs.get_unchecked(a).values.as_ptr();
            let out_nulls = self.outputs.get_unchecked(a).nulls.as_ptr();
            let acc_ptr = self.acc.as_mut_ptr().add(group * naggs);
            let plan_ptr: *const StreamOuterPlan = self.plan_ptr.cast();
            for j in 0..naggs {
                let bit = 1u32 << j;
                if (counts_mask & bit) != 0 {
                    (*acc_ptr.add(j)).n += 1;
                    continue;
                }
                let mut v: Datum = 0;
                let has_v = two_outer_direct_val(
                    &*plan_ptr,
                    *self.meta.outer_agg_arg_attno.get_unchecked(j) - 1,
                    out_vals,
                    out_nulls,
                    &mut v,
                );
                if !has_v {
                    continue;
                }
                if (disjoint_mask & bit) != 0 {
                    let last = (*self.groups.as_mut_ptr().add(group))
                        .last
                        .get_unchecked_mut(j);
                    if *last != fact {
                        (*acc_ptr.add(j)).v0 += 1;
                        *last = fact;
                    }
                } else if (distinct_mask & bit) != 0 {
                    if !self.save_distinct(group, j, v) {
                        self.full = true;
                    }
                } else {
                    let dst = &mut *acc_ptr.add(j);
                    if (f64_mask & bit) != 0 {
                        two_outer_fsum_add(dst, v, *self.meta.outer_agg_nan_op.get_unchecked(j));
                    } else if (sums_mask & bit) != 0 {
                        let x = outer_datum_word(*self.meta.outer_agg_arg_type.get_unchecked(j), v);
                        i128_acc_add(dst, x);
                    }
                    dst.n += 1;
                }
            }
        }
    }
}
pub unsafe fn sift_two_stream_outer_size(p: *const c_void) -> usize {
    let mut meta = COuterPlanMeta::default();
    let mut kmap = [[0i8; SIFT_AGG_MAX_KEYS]; 32];
    let mut cword = [[0i64; SIFT_AGG_MAX_KEYS]; 32];
    unsafe {
        two_outer_plan_meta(
            &*p.cast::<StreamOuterPlan>(),
            &mut meta,
            &mut kmap,
            &mut cword,
        )
    };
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
            STREAM_VALUES * (size_of::<StreamOuterDistinct>() + 4 * size_of::<u16>())
        }
        + spine_bytes
}
pub unsafe fn sift_two_stream_outer_new(p: *const c_void, seg_budget: u64) -> *mut c_void {
    unsafe {
        let mut meta = COuterPlanMeta::default();
        let mut key_map = [[0i8; SIFT_AGG_MAX_KEYS]; 32];
        let mut const_word = [[0i64; SIFT_AGG_MAX_KEYS]; 32];
        two_outer_plan_meta(
            &*p.cast::<StreamOuterPlan>(),
            &mut meta,
            &mut key_map,
            &mut const_word,
        );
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
        let segment = || {
            let mut groups = vec![StreamOuterGroup::default(); STREAM_GROUPS];
            groups.clear();
            let mut acc = vec![CAggAcc::default(); STREAM_GROUPS * naggs];
            acc.clear();
            StreamOuterSeg {
                groups,
                acc,
                values: Vec::with_capacity(if has_dist { STREAM_VALUES } else { 0 }),
                cells: 0,
            }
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
            outputs: OuterOutputs::for_plan(p.cast()),
            value_at: if has_dist {
                vec![0u16; 4 * STREAM_VALUES]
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
}
pub unsafe fn sift_two_stream_outer_free(b: *mut StreamOuterBatchState) {
    if b.is_null() {
        return;
    }
    unsafe { drop(Box::from_raw(b)) };
}
pub unsafe fn sift_two_stream_outer_reset(b: *mut StreamOuterBatchState) {
    if b.is_null() {
        return;
    }
    let st = unsafe { &mut *b };
    st.reset_active();
    st.sealed = 0;
    st.full = false;
    st.spine_matched.fill(0);
}
pub unsafe fn sift_two_stream_outer_can_fit(
    b: *const StreamOuterBatchState,
    est_cells: u32,
) -> bool {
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
pub unsafe fn sift_two_stream_outer_full(b: *const StreamOuterBatchState) -> bool {
    unsafe { (*b).full }
}
pub unsafe fn sift_two_stream_outer_begin_fact(b: *mut StreamOuterBatchState, est_cells: u32) {
    let st = unsafe { &mut *b };
    if st.full || st.meta.disjoint == 0 || st.groups.is_empty() {
        return;
    }
    if st.groups.len() + (est_cells as usize) > STREAM_GROUPS && !st.seal_segment() {
        st.full = true;
    }
}
pub unsafe fn sift_two_stream_outer_add(
    b: *mut StreamOuterBatchState,
    words: *const *mut CSiftVec,
    row: &CStreamParResult,
    fact: u16,
) {
    let (st, r) = unsafe { (&mut *b, row) };
    st.add_common(AddCommonArgs {
        arm_idx: r.arm,
        words,
        row: r.row,
        direct_words: ptr::null(),
        key_valid: r.key_valid,
        agg_vals: r.agg.as_ptr(),
        agg_valid: r.agg_valid,
        fact,
    });
}
pub unsafe fn sift_two_stream_outer_add_words(
    b: *mut StreamOuterBatchState,
    r: &CStreamParContResult,
    fact: u16,
) {
    let st = unsafe { &mut *b };
    st.add_common(AddCommonArgs {
        arm_idx: r.arm,
        words: ptr::null(),
        row: 0,
        direct_words: r.key.as_ptr(),
        key_valid: r.key_valid,
        agg_vals: r.agg.as_ptr(),
        agg_valid: r.agg_valid,
        fact,
    });
}
#[derive(Debug)]
pub struct SiftRsTwoStreamOuterPlanArgs<'a0, 'a1> {
    pub out: &'a0 mut Option<StreamOuterPlan>,
    pub plan: &'a1 StreamPlan,
    pub inputs: *const c_void,
    pub fold: *mut c_void,
    pub spine: *mut c_void,
    pub spine_keys: *const sift_abi::PgList,
    pub codes: *mut c_void,
    pub coded: u32,
    pub disjoint: bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_two_stream_outer_plan(
    SiftRsTwoStreamOuterPlanArgs {
        out,
        plan,
        inputs,
        fold,
        spine,
        spine_keys,
        codes,
        coded,
        disjoint,
        err,
    }: SiftRsTwoStreamOuterPlanArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        two_stream_outer_plan_build(TwoStreamOuterPlanBuildArgs {
            plan,
            inputs,
            fold,
            spine,
            spine_keys,
            codes,
            coded,
            disjoint,
            out_opt: out,
            err,
        })
    }
}
pub(crate) unsafe fn sift_rs_two_stream_outer_emit(
    scratch: &mut Option<Box<OuterKvecScratch>>,
    fold: *mut c_void,
    b: *const StreamOuterBatchState,
    codes: *const c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
                TwoOuterEmitTableArgs {
                    cells: seg.cells,
                    values: &seg.values,
                    err
                }
            ));
        }
        crate::try_status!(two_outer_emit_table(
            scratch,
            fold,
            st.plan_ptr.cast(),
            codes,
            &st.groups,
            &st.acc,
            TwoOuterEmitTableArgs {
                cells: st.cells,
                values: &st.values,
                err
            }
        ));
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2_unnest_apply_two_cov_mask(
    u: *mut c_void,
    b: *const c_void,
    words: i32,
) -> bool {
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
        apply_two_cov_dates(ApplyTwoCovDatesArgs {
            mask,
            words: w,
            is_i32,
            dates_i32: d32,
            dates_i64: d64,
            date_valid: dvalid,
            day_lo: lo,
            day_hi: hi,
        })
    }
}
