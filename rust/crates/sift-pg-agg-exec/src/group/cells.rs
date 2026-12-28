//! Live C-ABI replacement for `src/agg/group/cells.c` (393 LOC).
//!
//! Pre-aggregated cell and distinct-cell folding into `SiftAggGroup`.
//! All PG callbacks and potentially-throwing C helpers go through
//! `SIFT_HOST_TRY` trampolines in `aex_shells_w2.c`.

use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group::{
    Acc, AccOp, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, acc_combine, agg_nan_op_index,
    classify_acc_op, is_ext_call, is_gen_kind,
};
use sift_vec::VEC_LEN;

use crate::abi::agg::CAggAcc;
use crate::abi::inline::agg_exact_float;
use crate::abi::vec::CSiftBatchSel;
use crate::abi::vec::CSiftSaltedHT;
use crate::common::{agg_kind_distinct, alloc_pg_bytes, ht_bytes, set_err};
use crate::host::nan_mask;
use crate::shared::exec_abi_vec::CSiftVec;

use crate::common::aggk;
use crate::group::abi::{CAggSet, CSiftAggGroup, call_fusable, group_dist_tiers};

const SIFT_CELL_AGG_FILTER: u8 = 0;
const SIFT_CELL_AGG_SKIP: u8 = 2;

use crate::group::dist_tiered::sift_ht_ext_ptr;

#[inline]
unsafe fn group_batch_chunk_cap(g: *const CSiftAggGroup) -> u16 {
    // SAFETY: caller guarantees `g` is a valid `CSiftAggGroup`.
    unsafe { crate::spill::group_ops::group_batch_chunk_cap(g.cast()) }
}

#[inline]
unsafe fn sift_r3_cells_spill_if_over(g: *mut CSiftAggGroup, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `g` and `err` are valid.
    unsafe { crate::spill::group_ops::sift_rs_group_spill_if_over(g.cast(), err) }
}

use crate::group::dist_fused::sift_rs_group_dist_fused_group_arms as sift_r3_cells_dist_fused_group_arms;

use crate::group::dist_ops::sift_rs_group_dist_group_rows as sift_r3_cells_dist_group_rows;

use crate::group::dist_fused::{
    SiftRsGroupDistFusedPlainArmsArgs,
    sift_rs_group_dist_fused_plain_arms as sift_r3_cells_dist_fused_plain_arms,
};

use crate::group::dist::sift_rs_group_dist_plain as sift_r3_cells_dist_plain;

use crate::leaf::{
    SiftR3CellsEnterPgArgs, group_filter_take_c, group_row_takes_c, sift_r3_agg_set_bytes,
    sift_r3_cells_enter_pg, sift_r3_cells_fold_row, sift_r3_cells_grouped_slots,
    sift_r3_cells_leave_pg, sift_r3_cells_merge_acc, sift_r3_fmasks_rows,
    sift_r3_group_set_needs_check,
};

#[inline]
unsafe fn mask_to_sel16(sel: *mut u16, mask: *const u64, n_raw: u16) -> u16 {
    // SAFETY: `sift_aggk` is initialized at load time with valid kernel pointers.
    unsafe { (aggk().mask_to_sel16)(sel, mask, n_raw) }
}

#[inline]
fn all_rows(n: u16) -> CSiftBatchSel {
    let mut bs = CSiftBatchSel {
        mask: [0u64; 32],
        n_raw: n,
        n_active: n,
        all_active: true,
        has_sel: false,
        sel: [0u16; VEC_LEN + 8],
    };
    for r in 0..(n as usize) {
        bs.mask[r >> 6] |= 1u64 << (r & 63);
    }
    bs
}

#[inline]
fn acc_nan_row(v: &CSiftVec, r: usize) -> bool {
    if v.nan.is_null() {
        false
    } else {
        // SAFETY: `v.nan` covers `r >> 6`.
        ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

/// Returns whether the group table accepts pre-aggregated cells (`!g->frozen`).
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_takes_cells(g: *const CSiftAggGroup) -> bool {
    // SAFETY: `g` is a valid `SiftAggGroup`.
    !unsafe { (*g).frozen }
}

/// Flushes compact table and disables lock/compact for `set`.
///
/// # Safety
/// `g`, `set`, `err` must be valid.
pub unsafe fn sift_rs_group_table_only(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(native_group_table_only(g, set), err) }
}

pub(crate) unsafe fn native_group_table_only(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: updates `set->ht.lock_at`, `set->cmp_off` and calls PG trampoline.
    unsafe {
        (*set).ht.lock_at = 0;
        crate::leaf::first_cells::sift_r3_cells_table_only_pg(g, set)?;
        (*set).cmp_off = true;
    }
    Ok(())
}

struct DistNanArgs {
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    agg: i32,
    v: *const CSiftVec,
    take: *const u64,
    n_raw: u16,
    n: u16,
    err: *mut SiftErrBuf,
}
unsafe fn dist_nan(
    DistNanArgs {
        g,
        set,
        agg,
        v,
        take,
        n_raw,
        n,
        err,
    }: DistNanArgs,
) -> SiftStatus {
    // SAFETY: reads `spec->agg[agg]`, `v->nan`, and folds NaN rows through safe trampoline.
    unsafe {
        let g_ref = &*g;
        let a = (*g_ref.spec).agg.add(agg as usize);
        let vref = &*v;
        if vref.nan.is_null() || (take.is_null() && group_dist_tiers(g_ref) && call_fusable(&*a)) {
            return SiftStatus::Ok;
        }
        if !take.is_null() {
            let plain = (*set).plain;
            let nw = (n_raw as usize).div_ceil(64);
            for w in 0..nw {
                let rest = (n_raw as usize) - (w << 6);
                let mut bits = if rest >= 64 {
                    *take.add(w)
                } else {
                    *take.add(w) & ((1u64 << rest) - 1)
                };
                while bits != 0 {
                    let r = (w << 6) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if acc_nan_row(vref, r) {
                        crate::try_status!(sift_r3_cells_fold_row(
                            g,
                            a,
                            plain.add(agg as usize),
                            v,
                            r as u16,
                            err
                        ));
                    }
                }
            }
            return SiftStatus::Ok;
        }
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let agg_off = *g_ref.off.add(agg as usize) as usize;
        for k in 0..(n as usize) {
            let r = g_ref.sel[k];
            if acc_nan_row(vref, usize::from(r)) && group_row_takes_c(g, a, r) {
                let acc = sift_ht_ext_ptr(ht, g_ref.slots[k])
                    .add(agg_off)
                    .cast::<CAggAcc>();
                crate::try_status!(sift_r3_cells_fold_row(g, a, acc, v, r, err));
            }
        }
    }
    SiftStatus::Ok
}

const _: () = assert!(size_of::<Acc>() == size_of::<CAggAcc>());

enum ExtLoc {
    Plain(*mut CAggAcc),
    Inline,
    Flat { slab: *mut u8, stride: usize },
    TwoLevel(*const crate::abi::vec::CSiftTwoLevelHT),
}

impl ExtLoc {
    #[inline(always)]
    fn from_ht(h: &CSiftSaltedHT) -> Self {
        if h.inline_ext {
            Self::Inline
        } else {
            Self::Flat {
                slab: h.ext_slab,
                stride: h.ext_stride as usize,
            }
        }
    }

    #[inline(always)]
    unsafe fn resolve(set: *const CAggSet) -> Self {
        unsafe {
            if (*set).nk == 0 {
                return Self::Plain((*set).plain);
            }
            let tlht = (*set).tlht.cast::<crate::abi::vec::CSiftTwoLevelHT>();
            if !tlht.is_null() {
                let t = &*tlht;
                if !t.two_level {
                    Self::from_ht(&t.single)
                } else {
                    Self::TwoLevel(tlht)
                }
            } else {
                Self::from_ht(&(*set).ht)
            }
        }
    }

    #[inline(always)]
    unsafe fn dst_at(
        &self,
        slots: *const *mut crate::abi::vec::CSiftAggSlot64,
        k: usize,
        j: usize,
        agg_off: usize,
    ) -> *mut CAggAcc {
        unsafe {
            match *self {
                Self::Plain(plain) => plain.add(j),
                Self::Inline => (*slots.add(k))
                    .cast::<u8>()
                    .add(core::mem::offset_of!(crate::abi::vec::CSiftAggSlot64, agg_raw) + agg_off)
                    .cast::<CAggAcc>(),
                Self::Flat { slab, stride } => {
                    let slot = *slots.add(k);
                    slab.add((*slot).ext_idx as usize * stride + agg_off)
                        .cast::<CAggAcc>()
                }
                Self::TwoLevel(tlht) => {
                    let slot = *slots.add(k);
                    let b = ((*slot).hash64 >> 56) as usize;
                    sift_ht_ext_ptr(&(*tlht).buckets[b], slot)
                        .add(agg_off)
                        .cast::<CAggAcc>()
                }
            }
        }
    }
}

struct MergeRowsOpArgs<'a0> {
    g: *mut CSiftAggGroup,
    a: *const crate::abi::spec::CSiftAggCall,
    loc: &'a0 ExtLoc,
    slots: *const *mut crate::abi::vec::CSiftAggSlot64,
    sel: *const u16,
    take: *const u64,
    has_filter: bool,
    acc: *const CAggAcc,
    naggs: usize,
    j: usize,
    agg_off: usize,
    count: usize,
    op: AccOp,
    nmask: u8,
    err: *mut SiftErrBuf,
}
#[inline(always)]
unsafe fn merge_rows_op(
    MergeRowsOpArgs {
        g,
        a,
        loc,
        slots,
        sel,
        take,
        has_filter,
        acc,
        naggs,
        j,
        agg_off,
        count,
        op,
        nmask,
        err,
    }: MergeRowsOpArgs<'_>,
) -> SiftStatus {
    unsafe {
        for k in 0..count {
            let r = usize::from(*sel.add(k));
            if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let dst = loc.dst_at(slots, k, j, agg_off);
            let src = acc.add(r * naggs + j);
            if acc_combine(op, nmask, &mut *dst.cast::<Acc>(), &*src.cast::<Acc>()).is_err() {
                crate::try_status!(sift_r3_cells_merge_acc(g, a, dst, src, err));
            }
        }
    }
    SiftStatus::Ok
}

struct CellsMergeChunkArgs {
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    acc: *const CAggAcc,
    filters: bool,
    agg_mode: *const u8,
    count: u16,
    err: *mut SiftErrBuf,
}
unsafe fn cells_merge_chunk(
    CellsMergeChunkArgs {
        g,
        set,
        bs,
        acc,
        filters,
        agg_mode,
        count,
        err,
    }: CellsMergeChunkArgs,
) -> SiftStatus {
    // SAFETY: merges active cell accumulators into plain or grouped slots.
    unsafe {
        let g_ref = &*g;
        let spec = &*g_ref.spec;
        let naggs = spec.naggs as usize;
        let disjoint = g_ref.dist_count_pieces;
        let loc = ExtLoc::resolve(set);
        let slots = g_ref.slots.as_ptr();
        let sel = g_ref.sel.as_ptr();
        let count_us = usize::from(count);

        for j in 0..naggs {
            let a = spec.agg.add(j);
            let mode = if agg_mode.is_null() {
                SIFT_CELL_AGG_FILTER
            } else {
                *agg_mode.add(j)
            };
            if mode == SIFT_CELL_AGG_SKIP {
                continue;
            }
            if agg_kind_distinct((*a).kind) && (j >= 64 || ((disjoint >> j) & 1) == 0) {
                continue;
            }
            let has_filter = filters && mode == SIFT_CELL_AGG_FILTER;
            let mut taken = 0u16;
            let take = if has_filter {
                group_filter_take_c(g, a, bs, &mut taken)
            } else {
                (*bs).mask.as_ptr()
            };
            let agg_off = *g_ref.off.add(j) as usize;
            let call = &*a;
            match call.kind {
                SAGG_COUNT | SAGG_COUNT_STAR => {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = loc.dst_at(slots, k, j, agg_off);
                        let src = acc.add(r * naggs + j);
                        (*dst).n += (*src).n;
                        (*dst).aux += (*src).aux;
                    }
                }
                SAGG_COUNT_DISTINCT => {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = loc.dst_at(slots, k, j, agg_off);
                        let src = acc.add(r * naggs + j);
                        (*dst).v0 = (*dst).v0.wrapping_add((*src).v0);
                        (*dst).aux |= (*src).aux;
                    }
                }
                k if is_gen_kind(k) || is_ext_call(k, call.arg.typid) => {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = loc.dst_at(slots, k, j, agg_off);
                        let src = acc.add(r * naggs + j);
                        crate::try_status!(sift_r3_cells_merge_acc(g, a, dst, src, err));
                    }
                }
                kind => {
                    let op =
                        classify_acc_op(kind, call.arg.typid, call.arg.derive, agg_exact_float());
                    let nmask = nan_mask(agg_nan_op_index(kind, call.arg.typid));
                    macro_rules! dispatch_op {
                        ($op:expr) => {
                            crate::try_status!(merge_rows_op(MergeRowsOpArgs {
                                g,
                                a,
                                loc: &loc,
                                slots,
                                sel,
                                take,
                                has_filter,
                                acc,
                                naggs,
                                j,
                                agg_off,
                                count: count_us,
                                op: $op,
                                nmask,
                                err
                            }))
                        };
                    }
                    match op {
                        AccOp::SumInt => dispatch_op!(AccOp::SumInt),
                        AccOp::SumF64 => dispatch_op!(AccOp::SumF64),
                        AccOp::SumF64Row => dispatch_op!(AccOp::SumF64Row),
                        AccOp::SumWide => dispatch_op!(AccOp::SumWide),
                        AccOp::MinInt => dispatch_op!(AccOp::MinInt),
                        AccOp::MaxInt => dispatch_op!(AccOp::MaxInt),
                        AccOp::MinF64 => dispatch_op!(AccOp::MinF64),
                        AccOp::MaxF64 => dispatch_op!(AccOp::MaxF64),
                        AccOp::ArgMax => dispatch_op!(AccOp::ArgMax),
                        AccOp::ArgMin => dispatch_op!(AccOp::ArgMin),
                        AccOp::Count => dispatch_op!(AccOp::Count),
                        AccOp::CountPiece => dispatch_op!(AccOp::CountPiece),
                        AccOp::None => {}
                    }
                }
            }
        }
    }
    SiftStatus::Ok
}

enum ChunkKind<'a> {
    Merge {
        bs: *const CSiftBatchSel,
        acc: *const CAggAcc,
        filters: bool,
        agg_mode: *const u8,
    },
    Dist {
        aggs: &'a [i32],
        argvec: *const *mut CSiftVec,
    },
}

fn dist_cell_arms(g: &CSiftAggGroup, f: i32, aggs: &[i32], i: usize) -> u64 {
    // SAFETY: reads `dslot`, `dfused`, `dfused_arm` from `SiftAggGroup`.
    unsafe {
        let mut arms = 0u64;
        for (k, &agg) in aggs.iter().enumerate() {
            let slot = *g.dslot.add(agg as usize) as usize;
            if *g.dfused.add(slot) != f {
                continue;
            }
            if k < i {
                return 0;
            }
            arms |= 1u64 << (*g.dfused_arm.add(slot) as u32);
        }
        arms
    }
}

unsafe fn cells_for_chunks(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    kind: &ChunkKind<'_>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs `group_table_only` and processes selection in budget-safe chunks.
    unsafe {
        let sel = (*g).sel.as_mut_ptr();
        let n = mask_to_sel16(sel, bs.mask.as_ptr(), bs.n_raw);
        let row_cap = group_batch_chunk_cap(g);
        crate::try_status!(sift_rs_group_table_only(g, set, err));
        if n == 0 {
            return SiftStatus::Ok;
        }
        let mut saved = [0u16; VEC_LEN];
        if row_cap < n {
            ptr::copy_nonoverlapping(sel, saved.as_mut_ptr(), usize::from(n));
        }
        let mut off = 0u16;
        while off < n {
            let chunk = row_cap.min(n - off);
            let ht_b = sift_r3_agg_set_bytes(set);
            let ht = &(*set).ht;
            let was_near = ht.count + u32::from(row_cap) > ht.grow_at;
            if (*g).spilled && ht.count + u32::from(chunk) > ht.grow_at {
                crate::try_status!(sift_r3_cells_spill_if_over(g, err));
            }
            if row_cap < n {
                ptr::copy_nonoverlapping(
                    saved.as_ptr().add(usize::from(off)),
                    sel,
                    usize::from(chunk),
                );
            }
            crate::try_status!(sift_r3_cells_grouped_slots(g, set, chunk, keyvec, err));
            match kind {
                ChunkKind::Merge {
                    bs: mbs,
                    acc,
                    filters,
                    agg_mode,
                } => {
                    crate::try_status!(cells_merge_chunk(CellsMergeChunkArgs {
                        g,
                        set,
                        bs: *mbs,
                        acc: *acc,
                        filters: *filters,
                        agg_mode: *agg_mode,
                        count: chunk,
                        err
                    }));
                }
                ChunkKind::Dist { aggs, argvec } => {
                    let g_ref = &*g;
                    let tiers = group_dist_tiers(g_ref);
                    for (i, &agg) in aggs.iter().enumerate() {
                        let f = if tiers {
                            *g_ref.dfused.add(*g_ref.dslot.add(agg as usize) as usize)
                        } else {
                            -1
                        };
                        if f >= 0 {
                            let arms = dist_cell_arms(g_ref, f, aggs, i);
                            if arms != 0 {
                                crate::try_status!(sift_r3_cells_dist_fused_group_arms(
                                    g,
                                    set,
                                    f,
                                    *argvec.add(agg as usize),
                                    arms,
                                    chunk,
                                    err,
                                ));
                            }
                        } else {
                            crate::try_status!(dist_nan(DistNanArgs {
                                g,
                                set,
                                agg,
                                v: *argvec.add(agg as usize),
                                take: ptr::null(),
                                n_raw: 0,
                                n: chunk,
                                err
                            }));
                            crate::try_status!(sift_r3_cells_dist_group_rows(
                                g, set, agg, *argvec, chunk, err
                            ));
                        }
                    }
                }
            }
            off += chunk;
            if off < n && sift_r3_group_set_needs_check(g, set, ht_b, was_near, row_cap) {
                crate::try_status!(sift_r3_cells_spill_if_over(g, err));
            }
        }
    }
    SiftStatus::Ok
}

#[derive(Debug)]
pub struct SiftRsCellsUpdateArgs {
    pub g: *mut CSiftAggGroup,
    pub bs_in: *const CSiftBatchSel,
    pub all_n: u16,
    pub use_all_rows: bool,
    pub keyvec: *const *mut CSiftVec,
    pub argvec: *const *mut CSiftVec,
    pub acc: *const CAggAcc,
    pub eval_fclause_mask: u64,
    pub agg_mode: *const u8,
    pub err: *mut SiftErrBuf,
}
/// Rust entrypoint for `sift_agg_group_merge_cells` / `update_cells` / `update_cells_prov`.
///
/// # Safety
/// `g`, `bs` (when `use_all_rows` is false), `keyvec`, `acc`, `err` must be valid.
pub unsafe fn sift_rs_cells_update(
    SiftRsCellsUpdateArgs {
        g,
        bs_in,
        all_n,
        use_all_rows,
        mut keyvec,
        argvec,
        acc,
        eval_fclause_mask,
        agg_mode,
        err,
    }: SiftRsCellsUpdateArgs,
) -> SiftStatus {
    let owned_bs;
    let bs = if use_all_rows {
        owned_bs = all_rows(all_n);
        &owned_bs as *const CSiftBatchSel
    } else {
        bs_in
    };
    // SAFETY: validates non-frozen invariant and iterates sets in `g`.
    unsafe {
        if (*g).frozen {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "cells reached a table that sends the rows of its other groups away",
            );
            return SiftStatus::ErrInvariant;
        }
        if (*bs).n_active == 0 {
            return SiftStatus::Ok;
        }
        let chunk_cap = group_batch_chunk_cap(g);
        let eval_filters = !argvec.is_null() && eval_fclause_mask != 0;
        let mut old_cx = ptr::null_mut();
        crate::try_status!(sift_r3_cells_enter_pg(SiftR3CellsEnterPgArgs {
            g,
            bs,
            keyvec_io: &mut keyvec,
            argvec,
            eval_fclause_mask,
            eval_filters,
            old_cx_out: &mut old_cx,
            err
        }));
        (*g).codes_in_flight = !(*g).gkeys.is_null();

        let only = if (*g).fold >= 0 && !(*g).fold_off {
            (*g).fold_owed = true;
            (*g).fold
        } else {
            -1
        };
        let nsets = (*g).nsets;
        let sets_base = (*g).set;
        let const_groups = (*(*g).spec).constant_groups;

        let kind = ChunkKind::Merge {
            bs,
            acc,
            filters: eval_filters,
            agg_mode,
        };
        for s in 0..nsets {
            if only >= 0 && s != only {
                continue;
            }
            let set = sets_base.add(s as usize);
            let nk = (*set).nk;
            let ht = &(*set).ht;
            let ht_b = if nk > 0 { ht_bytes(ht) } else { 0 };
            let was_near = nk > 0 && ht.count + u32::from(chunk_cap) > ht.grow_at;

            let st = if nk == 0 {
                let n = mask_to_sel16((*g).sel.as_mut_ptr(), (*bs).mask.as_ptr(), (*bs).n_raw);
                (*set).plain_row |= const_groups;
                cells_merge_chunk(CellsMergeChunkArgs {
                    g,
                    set,
                    bs,
                    acc,
                    filters: eval_filters,
                    agg_mode,
                    count: n,
                    err,
                })
            } else {
                cells_for_chunks(g, set, &*(bs), keyvec, &kind, err)
            };
            if !st.is_ok() {
                (*g).codes_in_flight = false;
                crate::shared::externs::sift_cpg_mcxt_switch(old_cx.cast());
                return st;
            }
            if only < 0
                && nsets > 1
                && s + 1 < nsets
                && nk > 0
                && sift_r3_group_set_needs_check(g, set, ht_b, was_near, chunk_cap)
            {
                let st = sift_r3_cells_spill_if_over(g, err);
                if !st.is_ok() {
                    (*g).codes_in_flight = false;
                    crate::shared::externs::sift_cpg_mcxt_switch(old_cx.cast());
                    return st;
                }
            }
        }
        (*g).codes_in_flight = false;
        sift_r3_cells_leave_pg(g, old_cx.cast(), err)
    }
}

#[derive(Debug)]
pub struct SiftRsCellsDistUpdateArgs {
    pub g: *mut CSiftAggGroup,
    pub aggs_ptr: *const i32,
    pub naggs: i32,
    pub bs_in: *const CSiftBatchSel,
    pub all_n: u16,
    pub use_all_rows: bool,
    pub keyvec: *const *mut CSiftVec,
    pub argvec_in: *const *mut CSiftVec,
    pub single_dist_arg: *mut CSiftVec,
    pub eval_fclause_mask: u64,
    pub err: *mut SiftErrBuf,
}
/// Rust entrypoint for `sift_agg_group_update_dist_cells` / `_prov` / `_batch` / `merge_dist`.
///
/// # Safety
/// `g`, `aggs`, `keyvec`, `argvec`, `err` must be valid.
pub unsafe fn sift_rs_cells_dist_update(
    SiftRsCellsDistUpdateArgs {
        g,
        aggs_ptr,
        naggs,
        bs_in,
        all_n,
        use_all_rows,
        mut keyvec,
        argvec_in,
        single_dist_arg,
        eval_fclause_mask,
        err,
    }: SiftRsCellsDistUpdateArgs,
) -> SiftStatus {
    // SAFETY: prepares optional temporary argvec for `merge_dist` and updates every set.
    unsafe {
        if (*g).frozen {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "distinct values of cells reached a table that sends the rows of its other groups away",
            );
            return SiftStatus::ErrInvariant;
        }
        let owned_bs;
        let bs = if use_all_rows {
            owned_bs = all_rows(all_n);
            &owned_bs as *const CSiftBatchSel
        } else {
            bs_in
        };
        if (*bs).n_active == 0 {
            return SiftStatus::Ok;
        }
        let aggs = core::slice::from_raw_parts(aggs_ptr, naggs.max(0) as usize);
        let mut owned_argvec: *mut *mut CSiftVec = ptr::null_mut();
        let argvec = if !argvec_in.is_null() {
            argvec_in
        } else {
            let spec_naggs = (*(*g).spec).naggs.max(1) as usize;
            let buf = alloc_pg_bytes(
                ptr::null_mut(),
                spec_naggs * size_of::<*mut CSiftVec>(),
                8,
                true,
                err,
            )
            .cast::<*mut CSiftVec>();
            if buf.is_null() {
                return SiftStatus::ErrOom;
            }
            *buf.add(aggs[0] as usize) = single_dist_arg;
            owned_argvec = buf;
            buf.cast_const()
        };

        let filters = eval_fclause_mask != 0;
        let mut old_cx = ptr::null_mut();
        let st = sift_r3_cells_enter_pg(SiftR3CellsEnterPgArgs {
            g,
            bs,
            keyvec_io: &mut keyvec,
            argvec,
            eval_fclause_mask,
            eval_filters: filters,
            old_cx_out: &mut old_cx,
            err,
        });
        if !st.is_ok() {
            sift_pg_base::guard::free_opt(owned_argvec);
            return st;
        }
        (*g).filters_active = filters && (*g).nfilters > 0;
        (*g).codes_in_flight = !(*g).gkeys.is_null();

        let nsets = (*g).nsets;
        let sets_base = (*g).set;
        let spec = &*(*g).spec;
        let const_groups = spec.constant_groups;
        let spec_aggs = spec.agg;
        let tiers = group_dist_tiers(&*g);
        let dslot = (*g).dslot;
        let dfused = (*g).dfused;
        let fused_plan = (*g).fused_plan;
        let fmasks = (*g).fmasks;
        let kind = ChunkKind::Dist { aggs, argvec };

        let mut fail_st = SiftStatus::Ok;
        'sets: for s in 0..nsets {
            let set = sets_base.add(s as usize);
            if (*set).nk == 0 {
                (*set).plain_row |= const_groups;
                for (i, &agg) in aggs.iter().enumerate() {
                    let f = if tiers {
                        *dfused.add(*dslot.add(agg as usize) as usize)
                    } else {
                        -1
                    };
                    let mut taken = (*bs).n_active;
                    let take = if filters {
                        group_filter_take_c(g, spec_aggs.add(agg as usize), bs, &mut taken)
                    } else {
                        (*bs).mask.as_ptr()
                    };
                    if taken != 0 {
                        let st = dist_nan(DistNanArgs {
                            g,
                            set,
                            agg,
                            v: *argvec.add(agg as usize),
                            take,
                            n_raw: (*bs).n_raw,
                            n: 0,
                            err,
                        });
                        if !st.is_ok() {
                            fail_st = st;
                            break 'sets;
                        }
                    }
                    if f >= 0 {
                        let arms = dist_cell_arms(&*g, f, aggs, i);
                        if arms != 0 {
                            let fclause_mask = (*fused_plan.add(f as usize)).fclause_mask;
                            let frows = if (*g).filters_active && fclause_mask != 0 {
                                sift_r3_fmasks_rows(fmasks.cast())
                            } else {
                                ptr::null()
                            };
                            let st = sift_r3_cells_dist_fused_plain_arms(
                                SiftRsGroupDistFusedPlainArmsArgs {
                                    g,
                                    set,
                                    f,
                                    v: *argvec.add(agg as usize),
                                    arms,
                                    bs,
                                    frows,
                                    err,
                                },
                            );
                            if !st.is_ok() {
                                fail_st = st;
                                break 'sets;
                            }
                        }
                    } else if taken != 0 {
                        let st =
                            sift_r3_cells_dist_plain(g, set, agg, (*bs).n_raw, take, argvec, err);
                        if !st.is_ok() {
                            fail_st = st;
                            break 'sets;
                        }
                    }
                }
            } else {
                let st = cells_for_chunks(g, set, &*(bs), keyvec, &kind, err);
                if !st.is_ok() {
                    fail_st = st;
                    break 'sets;
                }
                if nsets > 1 && s + 1 < nsets {
                    let st = sift_r3_cells_spill_if_over(g, err);
                    if !st.is_ok() {
                        fail_st = st;
                        break 'sets;
                    }
                }
            }
        }
        (*g).codes_in_flight = false;
        let leave_st = if fail_st.is_ok() {
            sift_r3_cells_leave_pg(g, old_cx.cast(), err)
        } else {
            crate::shared::externs::sift_cpg_mcxt_switch(old_cx.cast());
            fail_st
        };
        sift_pg_base::guard::free_opt(owned_argvec);
        leave_st
    }
}
