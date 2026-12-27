//! Live C-ABI replacement for `src/agg/topn/topk_run.c` (387 LOC).
//!
//! Streams finalized groups from `SiftAggGroup` (salted HT, compact table, or
//! spilled/frozen paths) into `SiftGTopK` with lazy key/agg materialization and
//! leading `COUNT` pruning.

use crate::abi::vec::allocate;
use crate::common::{ht_next_occupied, status};
use crate::group::compact_emit::{group_compact_acc, group_compact_count};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::agg::CAggAcc;
use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::vec::CSiftAggSlot64;
use crate::c_host::sift_host_free;
use crate::common::acc_count;
use crate::consts::{SAGG_COUNT, SAGG_COUNT_STAR};
use crate::group::compact_emit::sift_rs_compact_next_slot;
use crate::group::topk::wants_candidate;
use crate::leaf::grp_rec_out::agg_datum;

use crate::abi::spec::CSiftAggSpec;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::topk::{
    CSiftGTopK, sift_gtopk_count, sift_gtopk_end, sift_gtopk_worst, sift_rs_gtopk_finish,
    sift_rs_gtopk_new, sift_rs_gtopk_next, sift_rs_gtopk_put, sift_rs_gtopk_wants,
    sift_rs_gtopk_wants_compare,
};

const INT8_LT_OPERATOR: u32 = 412;
const INT8_GT_OPERATOR: u32 = 413;
const TOPK_RUN: usize = 32;

/// Opaque PG-context-allocated `SiftAggTopKRun`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggTopKRun {
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
    natts: i32,
    tmp: *mut HostMemCtx,
    heap: *mut CSiftGTopK,
    count_agg: i32,
    count_desc: bool,
    rows_bound: bool,
    values: *mut u64,
    isnull: *mut bool,
    tmp_uses: u32,
    refused: u64,
    put: u64,
}

#[derive(Copy, Clone, Default)]
struct CountBar {
    set: bool,
    worst: i64,
}

#[repr(C)]
struct Cand {
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
    cslot: *const u64,
    acc: *const CAggAcc,
    values: *mut u64,
    isnull: *mut bool,
    keys_done: u32,
    aggs_done: u64,
}

type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;

use crate::group::dist_tiered::sift_ht_ext_ptr;

use crate::common::sift_r3_mcxt_reset;
use crate::leaf::{
    sift_r3_topk_cand_keys, sift_r3_topk_having, sift_r3_topk_run_init_pg, sift_r3_topk_tmp_release,
};

/// Callback invoked by `sift_gtopk_wants` for lazy candidate evaluation (`cand_lazy`).
///
/// # Safety
/// `ctx` must point to a valid `Cand`, `isnull` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_topk_cand_lazy_cb(
    ctx: *mut c_void,
    item: i32,
    isnull: *mut bool,
    val_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: materializes only the requested sort column of `Cand`.
    unsafe {
        let c = &mut *ctx.cast::<Cand>();
        let pos = (*(*c.g).spec).topk_item[item as usize].pos as usize;
        status(c.value(pos).map(|pair| (*val_out, *isnull) = pair), err)
    }
}

impl Cand {
    unsafe fn keys(&mut self, want: u32) -> Result<(), SiftError> {
        // SAFETY: The candidate's slot and output buffers belong to the same group.
        unsafe {
            sift_r3_topk_cand_keys(
                self.g,
                self.set,
                self.slot,
                self.cslot,
                self.values,
                self.isnull,
                want,
            )?;
        }
        self.keys_done |= want;
        Ok(())
    }

    unsafe fn value(&mut self, pos: usize) -> Result<(u64, bool), SiftError> {
        // SAFETY: The sort item indexes the candidate's key or aggregate columns.
        unsafe {
            let spec = &*(*self.g).spec;
            let nk = spec.nkeys as usize;
            if pos < nk {
                let bit = 1u32 << pos;
                if self.keys_done & bit == 0 {
                    self.keys(bit)?;
                }
            } else {
                let j = pos - nk;
                if j >= 64 || self.aggs_done & (1u64 << j) == 0 {
                    let pair =
                        agg_datum(self.g, spec.agg.add(j), self.acc.add(j), (*self.set).mask)?;
                    (*self.values.add(pos), *self.isnull.add(pos)) = pair;
                    if j < 64 {
                        self.aggs_done |= 1u64 << j;
                    }
                }
            }
            Ok((*self.values.add(pos), *self.isnull.add(pos)))
        }
    }

    unsafe fn materialize(&mut self) -> Result<(), SiftError> {
        // SAFETY: The buffers hold every column of the candidate tuple.
        unsafe {
            self.keys(!self.keys_done)?;
            let spec = &*(*self.g).spec;
            for j in 0..spec.naggs as usize {
                self.value(spec.nkeys as usize + j)?;
            }
        }
        Ok(())
    }
}

#[inline]
unsafe fn refresh_count_bar(r: &CSiftAggTopKRun, bar: &mut CountBar) {
    let mut worst = 0u64;
    let mut worst_null = false;
    // SAFETY: queries heap worst item 0.
    bar.set = r.count_agg >= 0
        && unsafe { sift_gtopk_worst(r.heap, 0, &mut worst, &mut worst_null) }
        && !worst_null;
    if bar.set {
        bar.worst = worst as i64;
    }
}

#[inline]
unsafe fn count_loses_n(r: &CSiftAggTopKRun, bar: &CountBar, n: i64) -> bool {
    // SAFETY: reads `ntopk` and `topk_ties` from `r.spec`.
    let only = unsafe {
        let spec = &*r.spec;
        spec.ntopk == 1 && !spec.topk_ties
    };
    if r.count_desc {
        if only { n <= bar.worst } else { n < bar.worst }
    } else if only {
        n >= bar.worst
    } else {
        n > bar.worst
    }
}

struct GroupOffer {
    g: *mut CSiftAggGroup,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    bar: CountBar,
}

impl GroupOffer {
    unsafe fn whole(&self, r: &mut CSiftAggTopKRun) -> Result<(), SiftError> {
        // SAFETY: The caller has materialized a full tuple into the run buffers.
        unsafe {
            if !self.qual.is_null()
                && !sift_r3_topk_having(self.qual, self.ec, self.slot, r.natts, r.values, r.isnull)?
            {
                return Ok(());
            }
            if wants_candidate(&*r.heap, |pos| Ok((*r.values.add(pos), *r.isnull.add(pos))))? {
                sift_rs_gtopk_put(r.heap, r.values, r.isnull)?;
                r.put += 1;
            } else {
                r.refused += 1;
            }
        }
        Ok(())
    }

    unsafe fn group(
        &mut self,
        r: &mut CSiftAggTopKRun,
        slot: *const CSiftAggSlot64,
        cslot: *const u64,
        acc: *const CAggAcc,
    ) -> Result<(), SiftError> {
        // SAFETY: The caller supplies one live slot and the corresponding accumulator array.
        unsafe {
            if self.bar.set {
                let i = r.count_agg as usize;
                let count = acc_count(&*(*r.spec).agg.add(i), &*acc.add(i));
                if count_loses_n(r, &self.bar, count) {
                    r.refused += 1;
                    return Ok(());
                }
            }
            let g = &*self.g;
            ptr::write_bytes(r.isnull, true as u8, (*g.spec).nkeys as usize);
            let mut c = Cand {
                g: self.g,
                set: g.set,
                slot,
                cslot,
                acc,
                values: r.values,
                isnull: r.isnull,
                keys_done: 0,
                aggs_done: 0,
            };
            if !self.qual.is_null() {
                c.materialize()?;
                self.whole(r)?;
                refresh_count_bar(r, &mut self.bar);
            } else if wants_candidate(&*r.heap, |pos| c.value(pos))? {
                c.materialize()?;
                sift_rs_gtopk_put(r.heap, r.values, r.isnull)?;
                r.put += 1;
                refresh_count_bar(r, &mut self.bar);
            } else {
                r.refused += 1;
            }
            sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
        }
        Ok(())
    }

    unsafe fn compact(
        &mut self,
        r: &mut CSiftAggTopKRun,
        acc: *mut CAggAcc,
    ) -> Result<(), SiftError> {
        // SAFETY: Each compact slot is live through decoding and insertion.
        unsafe {
            let set = (*self.g).set;
            let mut at = 0;
            loop {
                let slot = sift_rs_compact_next_slot((*set).cmp.cast(), &mut at);
                if slot.is_null() {
                    return Ok(());
                }
                check_interrupts()?;
                if self.bar.set
                    && r.rows_bound
                    && count_loses_n(r, &self.bar, group_compact_count(set.cast(), slot) as i64)
                {
                    r.refused += 1;
                    continue;
                }
                group_compact_acc(self.g.cast(), set.cast(), slot, acc.cast());
                self.group(r, ptr::null(), slot, acc)?;
            }
        }
    }

    unsafe fn run(&mut self, r: &mut CSiftAggTopKRun) -> Result<(), SiftError> {
        // SAFETY: The input group lives until all offers have completed.
        unsafe {
            refresh_count_bar(r, &mut self.bar);
            let set = (*self.g).set;
            if (*self.g).spilled || (*self.g).frozen || (*set).nk == 0 || !(*set).tlht.is_null() {
                while c_try(|| {
                    crate::host::sift_agg_group_next(
                        self.g.cast(),
                        r.values.cast(),
                        r.isnull.cast(),
                    )
                })? {
                    check_interrupts()?;
                    self.whole(r)?;
                    sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
                }
            } else if !(*set).cmp.is_null() {
                let n = (*(*self.g).spec).naggs.max(1) as usize;
                let acc = allocate((*self.g).cx, n * size_of::<CAggAcc>(), 8, false)?.cast();
                let result = self.compact(r, acc);
                sift_host_free(acc.cast());
                result?;
            } else {
                let ht = &(*set).ht;
                let mut at = ht_next_occupied(ht, 0);
                while at < ht.capacity {
                    check_interrupts()?;
                    let mut run = [ptr::null::<CSiftAggSlot64>(); TOPK_RUN];
                    let mut n = 0;
                    while n < TOPK_RUN && at < ht.capacity {
                        run[n] = ht.slots.add(at as usize);
                        n += 1;
                        at = ht_next_occupied(ht, at + 1);
                    }
                    for &slot in &run[..n] {
                        self.group(r, slot, ptr::null(), sift_ht_ext_ptr(ht, slot).cast())?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Rust entrypoint for `sift_agg_topk_run_new`.
///
/// # Safety
/// `spec`, `desc`, `out`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
) -> Result<*mut CSiftAggTopKRun, SiftError> {
    // SAFETY: The run, heap and tuple buffers share the caller's context.
    unsafe {
        let r_ptr = allocate(cx, size_of::<CSiftAggTopKRun>(), 8, true)?.cast::<CSiftAggTopKRun>();
        let r = &mut *r_ptr;
        let spec_ref = &*spec;
        r.spec = spec;
        r.desc = desc;
        (r.natts, r.tmp) = sift_r3_topk_run_init_pg(cx, desc)?;
        r.count_agg = -1;
        let ntopk = spec_ref.ntopk;
        let nkeys = spec_ref.nkeys;
        let tk0 = spec_ref.topk_item[0];
        if ntopk > 0
            && tk0.pos >= nkeys
            && (tk0.sortop == INT8_LT_OPERATOR || tk0.sortop == INT8_GT_OPERATOR)
        {
            let agg_idx = (tk0.pos - nkeys) as usize;
            let kind = (*spec_ref.agg.add(agg_idx)).kind;
            if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                r.count_agg = agg_idx as i32;
                r.count_desc = tk0.sortop == INT8_GT_OPERATOR;
                r.rows_bound = r.count_desc || kind == SAGG_COUNT_STAR;
            }
        }
        r.heap = sift_rs_gtopk_new(
            cx,
            spec_ref.topk,
            desc,
            ntopk,
            spec_ref.topk_item.as_ptr(),
            spec_ref.topk_ties,
        )?;
        let n = r.natts.max(1) as usize;
        r.values = allocate(cx, n * size_of::<u64>(), 8, false)?.cast();
        r.isnull = allocate(cx, n, 1, false)?.cast();
        Ok(r_ptr)
    }
}

/// Rust entrypoint for `sift_agg_topk_run_offer_groups`.
///
/// # Safety
/// `r_ptr`, `g`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_offer_groups(
    r_ptr: *mut CSiftAggTopKRun,
    g: *mut CSiftAggGroup,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: The run owns its temporary context, restored on success and error.
    unsafe {
        let r = &mut *r_ptr;
        let old = crate::shared::externs::sift_cpg_mcxt_switch(r.tmp);
        let result = GroupOffer {
            g,
            qual,
            ec,
            slot,
            bar: CountBar::default(),
        }
        .run(r);
        crate::shared::externs::sift_cpg_mcxt_switch(old);
        sift_r3_mcxt_reset(r.tmp);
        result
    }
}

/// Returns the sort column `item` of the worst held group.
///
/// # Safety
/// `r`, `value`, `isnull` must be valid pointers.
pub unsafe extern "C" fn sift_agg_topk_run_worst(
    r: *const CSiftAggTopKRun,
    item: i32,
    value: *mut u64,
    isnull: *mut bool,
) -> bool {
    // SAFETY: `r` is valid.
    unsafe { sift_gtopk_worst((*r).heap, item, value, isnull) }
}

/// Rust entrypoint for `sift_agg_topk_run_next`.
///
/// # Safety
/// `r_ptr`, `values`, `isnull`, `got_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_next(
    r_ptr: *mut CSiftAggTopKRun,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: Both caller arrays hold natts columns and are disjoint from the heap.
    unsafe {
        let r = &*r_ptr;
        let Some((v, n)) = sift_rs_gtopk_next(r.heap)? else {
            return Ok(false);
        };
        ptr::copy_nonoverlapping(v, values, r.natts as usize);
        ptr::copy_nonoverlapping(n, isnull, r.natts as usize);
        Ok(true)
    }
}

unsafe fn run_wants_with(
    r_ptr: *mut CSiftAggTopKRun,
    wants_out: *mut bool,
    check: impl FnOnce(*mut CSiftGTopK, *mut bool) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller guarantees `r_ptr` and `wants_out` are valid.
    unsafe {
        let r = &mut *r_ptr;
        let mut wants = false;
        crate::try_status!(check(r.heap, &mut wants));
        if !wants {
            r.refused += 1;
        }
        *wants_out = wants;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_topk_run_wants`.
///
/// # Safety
/// `r_ptr`, `wants_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_wants(
    r_ptr: *mut CSiftAggTopKRun,
    value: TopKValueFn,
    ctx: *mut c_void,
    wants_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_gtopk_wants` and updates refused count.
    unsafe {
        run_wants_with(r_ptr, wants_out, |h, w| {
            sift_rs_gtopk_wants(h, value, ctx, w, err)
        })
    }
}

/// Rust entrypoint for `sift_agg_topk_run_wants_compare`.
///
/// # Safety
/// `r_ptr`, `wants_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_wants_compare(
    r_ptr: *mut CSiftAggTopKRun,
    compare: TopKCompareFn,
    ctx: *mut c_void,
    wants_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_gtopk_wants_compare` and updates refused count.
    unsafe {
        run_wants_with(r_ptr, wants_out, |h, w| {
            sift_rs_gtopk_wants_compare(h, compare, ctx, w, err)
        })
    }
}

/// Rust entrypoint for `sift_agg_topk_run_put`.
///
/// # Safety
/// `r_ptr`, `values`, `isnull`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_put(
    r_ptr: *mut CSiftAggTopKRun,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: inserts tuple into heap and increments `put`.
    unsafe {
        let r = &mut *r_ptr;
        let st = status(sift_rs_gtopk_put(r.heap, values, isnull), err);
        if st.is_ok() {
            r.put += 1;
        }
        st
    }
}

/// Returns total groups dropped by top-N heap filtering.
///
/// # Safety
/// `r` must be valid.
pub unsafe fn sift_agg_topk_run_dropped(r: *const CSiftAggTopKRun) -> u64 {
    // SAFETY: `r` is valid.
    unsafe {
        let rr = &*r;
        rr.refused + rr.put - u64::from(sift_gtopk_count(rr.heap))
    }
}

/// Rust entrypoint for `sift_agg_topk_run_finish`.
///
/// # Safety
/// `r_ptr`, `err` must be valid pointers.
pub unsafe fn sift_rs_topk_run_finish(r_ptr: *mut CSiftAggTopKRun) -> Result<(), SiftError> {
    // SAFETY: The run owns a live heap.
    unsafe { sift_rs_gtopk_finish((*r_ptr).heap) }
}

/// Ends the top-K run and frees any spilled tuplesort.
///
/// # Safety
/// `r_ptr` must be valid.
pub unsafe fn sift_agg_topk_run_end(r_ptr: *mut CSiftAggTopKRun) {
    // SAFETY: `r_ptr` is valid.
    unsafe { sift_gtopk_end((*r_ptr).heap) }
}
