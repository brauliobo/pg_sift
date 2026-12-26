//! Live C-ABI replacement for `src/agg/topn/topk_run.c` (387 LOC).
//!
//! Streams finalized groups from `SiftAggGroup` (salted HT, compact table, or
//! spilled/frozen paths) into `SiftGTopK` with lazy key/agg materialization and
//! leading `COUNT` pruning.

use crate::agg::exec::group::compact_emit::{group_compact_acc, group_compact_count};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::agg::exec::{
    abi::agg::CAggAcc,
    common::alloc_pg_bytes,
    consts::{SAGG_COUNT, SAGG_COUNT_STAR},
};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};

use crate::agg::exec::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup};
use crate::agg::exec::group::topk::{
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
    r: *mut CSiftAggTopKRun,
    values: *mut u64,
    isnull: *mut bool,
    keys_done: u32,
    aggs_done: u64,
}

type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;

use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;

use crate::agg::exec::common::sift_r3_mcxt_reset;
use crate::agg::exec::leaf::{
    sift_r3_topk_agg_datum, sift_r3_topk_cand_keys, sift_r3_topk_cand_lazy_fn,
    sift_r3_topk_cand_whole_fn, sift_r3_topk_compact_each, sift_r3_topk_group_next,
    sift_r3_topk_having, sift_r3_topk_run_init_pg, sift_r3_topk_tmp_release,
};

#[inline]
unsafe fn ht_next_occupied(ht: &CSiftSaltedHT, mut pos: u32) -> u32 {
    while pos < ht.capacity {
        // SAFETY: `pos < ht.capacity` is within `ht.ctrl`.
        if (unsafe { *ht.ctrl.add(pos as usize) } & 0x80) != 0 {
            break;
        }
        pos += 1;
    }
    pos
}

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
        let spec = &*(*c.g).spec;
        let nkeys = spec.nkeys;
        let tk = spec.topk_item[item as usize];
        let pos = tk.pos;
        if pos < nkeys {
            if ((c.keys_done >> (pos as u32)) & 1) == 0 {
                let st = sift_r3_topk_cand_keys(
                    c.g,
                    c.set,
                    c.slot,
                    c.cslot,
                    c.values,
                    c.isnull,
                    1u32 << (pos as u32),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                c.keys_done |= 1u32 << (pos as u32);
            }
            *isnull = *c.isnull.add(pos as usize);
            *val_out = *c.values.add(pos as usize);
            return SiftStatus::Ok;
        }
        let j = (pos - nkeys) as usize;
        let a = spec.agg.add(j);
        let mask = (*c.set).mask;
        if j >= 64 {
            return sift_r3_topk_agg_datum(c.g, a, c.acc.add(j), mask, val_out, isnull, err);
        }
        if ((c.aggs_done >> j) & 1) == 0 {
            let st = sift_r3_topk_agg_datum(
                c.g,
                a,
                c.acc.add(j),
                mask,
                c.values.add(pos as usize),
                c.isnull.add(pos as usize),
                err,
            );
            if !st.is_ok() {
                return st;
            }
            c.aggs_done |= 1u64 << j;
        }
        *isnull = *c.isnull.add(pos as usize);
        *val_out = *c.values.add(pos as usize);
    }
    SiftStatus::Ok
}

/// Callback invoked by `sift_gtopk_wants` for already-materialized tuples (`cand_whole`).
///
/// # Safety
/// `ctx` must point to a valid `Cand`, `isnull` must be writable.
pub unsafe extern "C" fn sift_rs_topk_cand_whole_cb(
    ctx: *mut c_void,
    item: i32,
    isnull: *mut bool,
) -> u64 {
    // SAFETY: reads pre-materialized column at `spec->topk_item[item].pos`.
    unsafe {
        let c = &*ctx.cast::<Cand>();
        let tk = (*(*c.r).spec).topk_item[item as usize];
        let pos = tk.pos as usize;
        *isnull = *c.isnull.add(pos);
        *c.values.add(pos)
    }
}

unsafe fn cand_whole_tuple(c: &Cand, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: materializes remaining uncomputed key and aggregate columns.
    unsafe {
        let spec = &*(*c.g).spec;
        let nkeys = spec.nkeys as usize;
        let naggs = spec.naggs as usize;
        let aggs = spec.agg;
        let mask = (*c.set).mask;
        let st = sift_r3_topk_cand_keys(
            c.g,
            c.set,
            c.slot,
            c.cslot,
            c.values,
            c.isnull,
            !c.keys_done,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        for j in 0..naggs {
            if j >= 64 || ((c.aggs_done >> j) & 1) == 0 {
                let st = sift_r3_topk_agg_datum(
                    c.g,
                    aggs.add(j),
                    c.acc.add(j),
                    mask,
                    c.values.add(nkeys + j),
                    c.isnull.add(nkeys + j),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
        }
    }
    SiftStatus::Ok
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

#[inline]
fn acc_count(a: &CSiftAggCall, acc: &CAggAcc) -> i64 {
    if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_COUNT {
        acc.n + acc.aux
    } else {
        (acc.v0 as i64) + i64::from(acc.aux != 0)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn offer_whole(
    r: &mut CSiftAggTopKRun,
    values: *mut u64,
    isnull: *mut bool,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !qual.is_null() {
        let mut ok = false;
        // SAFETY: evaluates HAVING qual via `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_r3_topk_having(qual, ec, slot, r.natts, values, isnull, &mut ok, err) };
        if !st.is_ok() {
            return st;
        }
        if !ok {
            return SiftStatus::Ok;
        }
    }
    let mut c = Cand {
        g: ptr::null(),
        set: ptr::null(),
        slot: ptr::null(),
        cslot: ptr::null(),
        acc: ptr::null(),
        r: r as *mut CSiftAggTopKRun,
        values,
        isnull,
        keys_done: 0,
        aggs_done: 0,
    };
    let mut wants = false;
    // SAFETY: tests candidate against heap.
    let st = unsafe {
        sift_rs_gtopk_wants(
            r.heap,
            sift_r3_topk_cand_whole_fn(),
            (&mut c as *mut Cand).cast(),
            &mut wants,
            err,
        )
    };
    if !st.is_ok() {
        return st;
    }
    if wants {
        // SAFETY: inserts tuple into heap.
        let st = unsafe { sift_rs_gtopk_put(r.heap, values, isnull, err) };
        if !st.is_ok() {
            return st;
        }
        r.put += 1;
    } else {
        r.refused += 1;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn offer_group(
    r: &mut CSiftAggTopKRun,
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    s: *const CSiftAggSlot64,
    cslot: *const u64,
    acc: *const CAggAcc,
    bar: &mut CountBar,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks count bar and offers candidate lazily or eagerly.
    unsafe {
        if bar.set {
            let ca = r.count_agg as usize;
            let cnt = acc_count(&*(*r.spec).agg.add(ca), &*acc.add(ca));
            if count_loses_n(r, bar, cnt) {
                r.refused += 1;
                return SiftStatus::Ok;
            }
        }
        let nkeys = (*(*g).spec).nkeys as usize;
        for i in 0..nkeys {
            *r.isnull.add(i) = true;
        }
        let mut c = Cand {
            g,
            set,
            slot: s,
            cslot,
            acc,
            r: r as *mut CSiftAggTopKRun,
            values: r.values,
            isnull: r.isnull,
            keys_done: 0,
            aggs_done: 0,
        };
        if !qual.is_null() {
            let st = cand_whole_tuple(&c, err);
            if !st.is_ok() {
                return st;
            }
            let st = offer_whole(r, r.values, r.isnull, qual, ec, slot, err);
            if !st.is_ok() {
                return st;
            }
            refresh_count_bar(r, bar);
        } else {
            let mut wants = false;
            let st = sift_rs_gtopk_wants(
                r.heap,
                sift_r3_topk_cand_lazy_fn(),
                (&mut c as *mut Cand).cast(),
                &mut wants,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            if wants {
                let st = cand_whole_tuple(&c, err);
                if !st.is_ok() {
                    return st;
                }
                let st = sift_rs_gtopk_put(r.heap, r.values, r.isnull, err);
                if !st.is_ok() {
                    return st;
                }
                r.put += 1;
                refresh_count_bar(r, bar);
            } else {
                r.refused += 1;
            }
        }
        sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
    }
    SiftStatus::Ok
}

struct CompactOfferCtx {
    r: *mut CSiftAggTopKRun,
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    bar: CountBar,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    acc: *mut CAggAcc,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

unsafe extern "C" fn offer_compact_cb(arg: *mut c_void, s: *const u64) {
    // SAFETY: `arg` points to `CompactOfferCtx`.
    unsafe {
        let o = &mut *arg.cast::<CompactOfferCtx>();
        if !o.status.is_ok() {
            return;
        }
        let st = sift_host_check_interrupts(o.err);
        if !st.is_ok() {
            o.status = st;
            return;
        }
        let r = &mut *o.r;
        if o.bar.set
            && r.rows_bound
            && count_loses_n(r, &o.bar, group_compact_count(o.set.cast(), s) as i64)
        {
            r.refused += 1;
            return;
        }
        group_compact_acc(o.g.cast(), o.set.cast(), s, o.acc.cast());
        o.status = offer_group(
            r,
            o.g,
            o.set,
            ptr::null(),
            s,
            o.acc,
            &mut o.bar,
            o.qual,
            o.ec,
            o.slot,
            o.err,
        );
    }
}

/// Rust entrypoint for `sift_agg_topk_run_new`.
///
/// # Safety
/// `spec`, `desc`, `out`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_topk_run_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
    out: *mut *mut CSiftAggTopKRun,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates and initializes `CSiftAggTopKRun`.
    unsafe {
        let r_ptr = alloc_pg_bytes(cx, size_of::<CSiftAggTopKRun>(), 8, true, err)
            .cast::<CSiftAggTopKRun>();
        if r_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let r = &mut *r_ptr;
        let spec_ref = &*spec;
        r.spec = spec;
        r.desc = desc;
        let st = sift_r3_topk_run_init_pg(cx, desc, &mut r.natts, &mut r.tmp, err);
        if !st.is_ok() {
            return st;
        }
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
        let st = sift_rs_gtopk_new(
            cx,
            spec_ref.topk,
            desc,
            ntopk,
            spec_ref.topk_item.as_ptr(),
            spec_ref.topk_ties,
            &mut r.heap,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        let n = r.natts.max(1) as usize;
        let vals = alloc_pg_bytes(cx, n * size_of::<u64>(), 8, false, err);
        if vals.is_null() {
            return SiftStatus::ErrOom;
        }
        let nulls = alloc_pg_bytes(cx, n * size_of::<bool>(), 1, false, err);
        if nulls.is_null() {
            return SiftStatus::ErrOom;
        }
        r.values = vals.cast();
        r.isnull = nulls.cast();
        *out = r_ptr;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_topk_run_offer_groups`.
///
/// # Safety
/// `r_ptr`, `g`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_topk_run_offer_groups(
    r_ptr: *mut CSiftAggTopKRun,
    g: *mut CSiftAggGroup,
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: streams groups from `g->set[0]` into `r->heap`.
    unsafe {
        let r = &mut *r_ptr;
        let g_ref = &*g;
        let set: *const CAggSet = g_ref.set;
        let set_ref = &*set;
        let ht: *const CSiftSaltedHT = &raw const set_ref.ht;
        let old = crate::agg::exec::common::sift_r3_mcxt_switch(r.tmp);
        let mut bar = CountBar::default();
        refresh_count_bar(r, &mut bar);

        let mut st = SiftStatus::Ok;
        if g_ref.spilled || g_ref.frozen || set_ref.nk == 0 || !set_ref.tlht.is_null() {
            loop {
                let mut got = false;
                st = sift_r3_topk_group_next(g, r.values, r.isnull, &mut got, err);
                if !st.is_ok() || !got {
                    break;
                }
                st = sift_host_check_interrupts(err);
                if !st.is_ok() {
                    break;
                }
                st = offer_whole(r, r.values, r.isnull, qual, ec, slot, err);
                if !st.is_ok() {
                    break;
                }
                sift_r3_topk_tmp_release(r.tmp, &mut r.tmp_uses);
            }
        } else if !set_ref.cmp.is_null() {
            let naggs = (*g_ref.spec).naggs.max(1) as usize;
            let acc = alloc_pg_bytes(g_ref.cx, naggs * size_of::<CAggAcc>(), 8, false, err)
                .cast::<CAggAcc>();
            if acc.is_null() {
                crate::agg::exec::common::sift_r3_mcxt_switch(old);
                sift_r3_mcxt_reset(r.tmp);
                return SiftStatus::ErrOom;
            }
            let mut ctx = CompactOfferCtx {
                r: r_ptr,
                g,
                set,
                bar,
                qual,
                ec,
                slot,
                acc,
                err,
                status: SiftStatus::Ok,
            };
            st = sift_r3_topk_compact_each(
                set,
                offer_compact_cb,
                (&mut ctx as *mut CompactOfferCtx).cast(),
                err,
            );
            if st.is_ok() {
                st = ctx.status;
            }
            sift_host_free(acc.cast());
        } else {
            let ht_ref = &*ht;
            let mut at = ht_next_occupied(ht_ref, 0);
            while at < ht_ref.capacity {
                st = sift_host_check_interrupts(err);
                if !st.is_ok() {
                    break;
                }
                let mut run = [ptr::null::<CSiftAggSlot64>(); TOPK_RUN];
                let mut n = 0usize;
                while n < TOPK_RUN && at < ht_ref.capacity {
                    run[n] = ht_ref.slots.add(at as usize);
                    n += 1;
                    at = ht_next_occupied(ht_ref, at + 1);
                }
                for slot_p in &run[..n] {
                    let acc = sift_ht_ext_ptr(ht, *slot_p).cast::<CAggAcc>();
                    st = offer_group(
                        r,
                        g,
                        set,
                        *slot_p,
                        ptr::null(),
                        acc,
                        &mut bar,
                        qual,
                        ec,
                        slot,
                        err,
                    );
                    if !st.is_ok() {
                        break;
                    }
                }
                if !st.is_ok() {
                    break;
                }
            }
        }
        crate::agg::exec::common::sift_r3_mcxt_switch(old);
        sift_r3_mcxt_reset(r.tmp);
        st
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
pub(crate) unsafe fn sift_rs_topk_run_next(
    r_ptr: *mut CSiftAggTopKRun,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_gtopk_next` and copies into caller buffers.
    unsafe {
        let r = &mut *r_ptr;
        let mut v = ptr::null();
        let mut n = ptr::null();
        let mut got = false;
        let st = sift_rs_gtopk_next(r.heap, &mut v, &mut n, &mut got, err);
        if !st.is_ok() {
            return st;
        }
        if got {
            let natts = r.natts as usize;
            ptr::copy_nonoverlapping(v, values, natts);
            ptr::copy_nonoverlapping(n, isnull, natts);
        }
        *got_out = got;
    }
    SiftStatus::Ok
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
        let st = check(r.heap, &mut wants);
        if !st.is_ok() {
            return st;
        }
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
pub(crate) unsafe fn sift_rs_topk_run_wants(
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
pub(crate) unsafe fn sift_rs_topk_run_wants_compare(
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
pub(crate) unsafe fn sift_rs_topk_run_put(
    r_ptr: *mut CSiftAggTopKRun,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: inserts tuple into heap and increments `put`.
    unsafe {
        let r = &mut *r_ptr;
        let st = sift_rs_gtopk_put(r.heap, values, isnull, err);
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topk_run_dropped(r: *const CSiftAggTopKRun) -> u64 {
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
pub(crate) unsafe fn sift_rs_topk_run_finish(
    r_ptr: *mut CSiftAggTopKRun,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r_ptr` is valid.
    unsafe { sift_rs_gtopk_finish((*r_ptr).heap, err) }
}

/// Ends the top-K run and frees any spilled tuplesort.
///
/// # Safety
/// `r_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topk_run_end(r_ptr: *mut CSiftAggTopKRun) {
    // SAFETY: `r_ptr` is valid.
    unsafe { sift_gtopk_end((*r_ptr).heap) }
}
