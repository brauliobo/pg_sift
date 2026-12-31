use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::{CSiftAggSlot64, allocate};
use crate::c::sift_host_free;
use crate::common::{acc_count, sift_r3_mcxt_reset};
use crate::consts::{SAGG_COUNT, SAGG_COUNT_STAR};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::compact_emit::{group_compact_acc, group_compact_count, sift_rs_compact_next_slot};
use crate::group::topk::{
    CSiftGTopK, sift_gtopk_count, sift_gtopk_end, sift_gtopk_worst, sift_rs_gtopk_finish, sift_rs_gtopk_new,
    sift_rs_gtopk_next, sift_rs_gtopk_put, sift_rs_gtopk_wants, sift_rs_gtopk_wants_compare, wants_candidate,
};
use crate::leaf::grp_rec_out::agg_datum;
use crate::leaf::{sift_r3_topk_cand_keys, sift_r3_topk_having, sift_r3_topk_run_init_pg, sift_r3_topk_tmp_release};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::pg_own_box;

const INT8_LT_OPERATOR: u32 = 412;
const INT8_GT_OPERATOR: u32 = 413;
const TOPK_RUN: usize = 32;

#[derive(Debug)]
pub struct CSiftAggTopKRun {
    spec: *const CSiftAggSpec,
    natts: i32,
    tmp: *mut HostMemCtx,
    heap: *mut CSiftGTopK,
    count_agg: i32,
    count_desc: bool,
    rows_bound: bool,
    values: Vec<u64>,
    isnull: Vec<bool>,
    tmp_uses: u32,
    refused: u64,
    put: u64,
}

#[derive(Copy, Clone, Default)]
struct CountBar {
    set: bool,
    worst: i64,
}

struct Cand<'a> {
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
    cslot: *const u64,
    acc: *const Acc,
    values: &'a mut [u64],
    isnull: &'a mut [bool],
    keys_done: u32,
    aggs_done: u64,
}

type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;

impl Cand<'_> {
    unsafe fn keys(&mut self, want: u32) -> Result<(), SiftError> {
        let (v, n) = (self.values.as_mut_ptr(), self.isnull.as_mut_ptr());
        unsafe { sift_r3_topk_cand_keys(self.g, self.set, self.slot, self.cslot, v, n, want)? };
        self.keys_done |= want;
        Ok(())
    }

    unsafe fn value(&mut self, pos: usize) -> Result<(u64, bool), SiftError> {
        unsafe {
            let spec = &*(*self.g).spec;
            let nk = spec.keys.len();
            if pos < nk {
                let bit = 1u32 << pos;
                if self.keys_done & bit == 0 {
                    self.keys(bit)?;
                }
            } else {
                let j = pos - nk;
                if j >= 64 || self.aggs_done & (1u64 << j) == 0 {
                    let pair = agg_datum(self.g, spec.calls.as_ptr().add(j), self.acc.add(j), (*self.set).mask)?;
                    (self.values[pos], self.isnull[pos]) = pair;
                    if j < 64 {
                        self.aggs_done |= 1u64 << j;
                    }
                }
            }
            Ok((self.values[pos], self.isnull[pos]))
        }
    }

    unsafe fn materialize(&mut self) -> Result<(), SiftError> {
        unsafe {
            self.keys(!self.keys_done)?;
            let spec = &*(*self.g).spec;
            for j in 0..spec.calls.len() {
                self.value(spec.keys.len() + j)?;
            }
        }
        Ok(())
    }
}

#[inline]
fn refresh_count_bar(r: &CSiftAggTopKRun, bar: &mut CountBar) {
    let (mut worst, mut worst_null) = (0u64, false);
    bar.set = r.count_agg >= 0
        && !r.heap.is_null()
        && unsafe { sift_gtopk_worst(&*r.heap, 0, &mut worst, &mut worst_null) }
        && !worst_null;
    if bar.set {
        bar.worst = worst as i64;
    }
}

#[inline]
fn count_loses_n(r: &CSiftAggTopKRun, bar: &CountBar, n: i64) -> bool {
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
    qual: *mut sift_abi::PgList,
    ec: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    bar: CountBar,
}

impl GroupOffer {
    unsafe fn whole(&self, r: &mut CSiftAggTopKRun) -> Result<(), SiftError> {
        unsafe {
            let (v, n) = (r.values.as_mut_ptr(), r.isnull.as_mut_ptr());
            if !self.qual.is_null() && !sift_r3_topk_having(self.qual, self.ec.cast(), self.slot.cast(), r.natts, v, n)?
            {
                return Ok(());
            }
            if wants_candidate(&*r.heap, |pos| Ok((r.values[pos], r.isnull[pos])))? {
                sift_rs_gtopk_put(&mut *r.heap, r.values.as_ptr(), r.isnull.as_ptr())?;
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
        acc: *const Acc,
    ) -> Result<(), SiftError> {
        unsafe {
            if self.bar.set {
                let i = r.count_agg as usize;
                let count = acc_count(&(&*r.spec).calls[i], &*acc.add(i));
                if count_loses_n(r, &self.bar, count) {
                    r.refused += 1;
                    return Ok(());
                }
            }
            let g = &*self.g;
            let nk = (&*g.spec).keys.len();
            r.isnull[..nk].fill(true);
            let mut c = Cand {
                g: self.g,
                set: g.set_ptr(0),
                slot,
                cslot,
                acc,
                values: &mut r.values,
                isnull: &mut r.isnull,
                keys_done: 0,
                aggs_done: 0,
            };
            if !self.qual.is_null() {
                c.materialize()?;
                self.whole(r)?;
                refresh_count_bar(r, &mut self.bar);
            } else if wants_candidate(&*r.heap, |pos| c.value(pos))? {
                c.materialize()?;
                sift_rs_gtopk_put(&mut *r.heap, r.values.as_ptr(), r.isnull.as_ptr())?;
                r.put += 1;
                refresh_count_bar(r, &mut self.bar);
            } else {
                r.refused += 1;
            }
            sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
        }
        Ok(())
    }

    unsafe fn compact(&mut self, r: &mut CSiftAggTopKRun, acc: *mut Acc) -> Result<(), SiftError> {
        unsafe {
            let set = (*self.g).set_ptr(0);
            let mut at = 0;
            loop {
                let slot = sift_rs_compact_next_slot(&*(*set).cmp, &mut at);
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
                group_compact_acc(self.g.cast(), set.cast(), slot, acc);
                self.group(r, ptr::null(), slot, acc)?;
            }
        }
    }

    unsafe fn run(&mut self, r: &mut CSiftAggTopKRun) -> Result<(), SiftError> {
        unsafe {
            refresh_count_bar(r, &mut self.bar);
            let set = (*self.g).set_ptr(0);
            let set = &*set;
            if (*self.g).spilled || (*self.g).frozen || set.nk == 0 || !set.tlht.is_null() {
                while c_try(|| {
                    crate::host::sift_agg_group_next(self.g, r.values.as_mut_ptr().cast(), r.isnull.as_mut_ptr())
                })? {
                    check_interrupts()?;
                    self.whole(r)?;
                    sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
                }
            } else if !set.cmp.is_null() {
                let n = (&*(*self.g).spec).calls.len().max(1);
                let acc = allocate((*self.g).cx, n * size_of::<Acc>(), 8, false)?.cast();
                let result = self.compact(r, acc);
                sift_host_free(acc);
                result?;
            } else {
                let ht = &set.ht;
                let mut iter = ht.groups().peekable();
                while iter.peek().is_some() {
                    check_interrupts()?;
                    let mut run = [None; TOPK_RUN];
                    let mut n = 0;
                    for slot in iter.by_ref().take(TOPK_RUN) {
                        run[n] = Some(slot);
                        n += 1;
                    }
                    for slot in run.into_iter().flatten() {
                        self.group(r, slot, ptr::null(), (*ht).state_ptr(slot).cast())?;
                    }
                }
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_topk_run_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    desc: *mut sift_abi::PgTupleDesc,
) -> Result<*mut CSiftAggTopKRun, SiftError> {
    unsafe {
        let spec_ref = &*spec;
        let (natts, tmp) = sift_r3_topk_run_init_pg(cx, desc)?;
        let (mut count_agg, mut count_desc, mut rows_bound) = (-1, false, false);
        let (ntopk, nkeys) = (spec_ref.ntopk, spec_ref.keys.count());
        let tk0 = spec_ref.topk_item[0];
        if ntopk > 0 && tk0.pos >= nkeys && (tk0.sortop == INT8_LT_OPERATOR || tk0.sortop == INT8_GT_OPERATOR) {
            let agg_idx = (tk0.pos - nkeys) as usize;
            let kind = spec_ref.calls[agg_idx].kind;
            if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                count_agg = agg_idx as i32;
                count_desc = tk0.sortop == INT8_GT_OPERATOR;
                rows_bound = count_desc || kind == SAGG_COUNT_STAR;
            }
        }
        let heap = sift_rs_gtopk_new(cx, spec_ref.topk, desc, ntopk, spec_ref.topk_item.as_ptr(), spec_ref.topk_ties)?;
        let n = natts.max(1) as usize;
        let run = CSiftAggTopKRun {
            spec,
            natts,
            tmp,
            heap,
            count_agg,
            count_desc,
            rows_bound,
            values: vec![0u64; n],
            isnull: vec![false; n],
            tmp_uses: 0,
            refused: 0,
            put: 0,
        };
        let (r_ptr, _) = pg_own_box(cx, run)?;
        Ok(r_ptr)
    }
}

pub unsafe fn sift_rs_topk_run_offer_groups(
    r_ptr: *mut CSiftAggTopKRun,
    g: *mut CSiftAggGroup,
    qual: *mut sift_abi::PgList,
    ec: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *r_ptr;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.tmp);
        let result = GroupOffer { g, qual, ec, slot, bar: CountBar::default() }.run(r);
        drop(_old_mcxt);
        sift_r3_mcxt_reset(r.tmp);
        result
    }
}

pub unsafe fn sift_agg_topk_run_worst(
    r: *const CSiftAggTopKRun,
    item: i32,
    value: &mut u64,
    isnull: &mut bool,
) -> bool {
    unsafe { sift_gtopk_worst(&*(*r).heap, item, value, isnull) }
}

pub unsafe fn sift_rs_topk_run_next(
    r_ptr: *mut CSiftAggTopKRun,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*r_ptr;
        let Some((v, n)) = sift_rs_gtopk_next(r.heap)? else {
            return Ok(false);
        };
        sift_pg_base::guard::copy_opt(v, values, r.natts.max(0) as usize);
        sift_pg_base::guard::copy_opt(n, isnull, r.natts.max(0) as usize);
        Ok(true)
    }
}

fn run_wants_with(
    r: &mut CSiftAggTopKRun,
    check: impl FnOnce(*mut CSiftGTopK) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let wants = check(r.heap)?;
    if !wants {
        r.refused += 1;
    }
    Ok(wants)
}

pub unsafe fn sift_rs_topk_run_wants(
    r_ptr: &mut CSiftAggTopKRun,
    value: TopKValueFn,
    ctx: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { run_wants_with(r_ptr, |h| sift_rs_gtopk_wants(h, value, ctx)) }
}

pub unsafe fn sift_rs_topk_run_wants_compare(
    r_ptr: &mut CSiftAggTopKRun,
    compare: TopKCompareFn,
    ctx: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { run_wants_with(r_ptr, |h| sift_rs_gtopk_wants_compare(h, compare, ctx)) }
}

pub unsafe fn sift_rs_topk_run_put(
    r: &mut CSiftAggTopKRun,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_gtopk_put(&mut *r.heap, values, isnull)? };
    r.put += 1;
    Ok(())
}

pub unsafe fn sift_agg_topk_run_dropped(r: *const CSiftAggTopKRun) -> u64 {
    unsafe {
        let rr = &*r;
        rr.refused + rr.put - u64::from(sift_gtopk_count(rr.heap))
    }
}

pub unsafe fn sift_rs_topk_run_finish(r_ptr: *mut CSiftAggTopKRun) -> Result<(), SiftError> {
    unsafe { sift_rs_gtopk_finish(&mut *(*r_ptr).heap) }
}

pub unsafe fn sift_agg_topk_run_end(r_ptr: *mut CSiftAggTopKRun) {
    unsafe { sift_gtopk_end(&mut *(*r_ptr).heap) }
}
