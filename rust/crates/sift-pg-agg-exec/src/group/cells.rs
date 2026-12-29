//! Live C-ABI replacement for `src/agg/group/cells.c` (393 LOC).
//!
//! Pre-aggregated cell and distinct-cell folding into `SiftAggGroup`.
//! All PG callbacks and potentially-throwing C helpers go through
//! `SIFT_HOST_TRY` trampolines in `aex_shells_w2.c`.

use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group::{
    Acc, AccOp, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, acc_combine, agg_nan_op_index,
    classify_acc_op, fsum_combine, is_ext_call, is_gen_kind,
};
use sift_vec::VEC_LEN;

use crate::abi::agg::CAggAcc;
use crate::abi::inline::agg_exact_float;
use crate::abi::vec::{CSiftBatchSel, CSiftSaltedHT};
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
    unsafe {
        crate::common::status(
            crate::spill::group_ops::sift_rs_group_spill_if_over(g.cast()),
            err,
        )
    }
}

use crate::group::cells_dist::{cells_dist_grouped, cells_dist_plain};

use crate::leaf::{
    group_filter_take_c, group_row_takes_c, sift_r3_agg_set_bytes, sift_r3_cells_enter_pg,
    sift_r3_cells_fold_row, sift_r3_cells_grouped_slots, sift_r3_cells_leave_pg,
    sift_r3_cells_merge_acc, sift_r3_group_set_needs_check,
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
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_table_only(g, set) }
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

pub(super) unsafe fn dist_nan(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    agg: i32,
    v: *const CSiftVec,
    take: *const u64,
    n_raw: u16,
    n: u16,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads `spec->agg[agg]`, `v->nan`, and folds NaN rows through safe trampoline.
    unsafe {
        let g_ref = &*g;
        let a = (*g_ref.spec).agg.add(agg as usize);
        let vref = &*v;
        if vref.nan.is_null() || (take.is_null() && group_dist_tiers(g_ref) && call_fusable(&*a)) {
            return Ok(());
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
                        crate::guard::call_host(|__eb| {
                            sift_r3_cells_fold_row(g, a, plain.add(agg as usize), v, r as u16, __eb)
                        })?;
                    }
                }
            }
            return Ok(());
        }
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let agg_off = *g_ref.off.add(agg as usize) as usize;
        for k in 0..(n as usize) {
            let r = g_ref.sel[k];
            if acc_nan_row(vref, usize::from(r)) && group_row_takes_c(g, a, r) {
                let acc = sift_ht_ext_ptr(ht, g_ref.slots[k])
                    .add(agg_off)
                    .cast::<CAggAcc>();
                crate::guard::call_host(|__eb| sift_r3_cells_fold_row(g, a, acc, v, r, __eb))?;
            }
        }
    }
    Ok(())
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
    unsafe fn fill_ext_ptrs(
        &self,
        slots: *const *mut crate::abi::vec::CSiftAggSlot64,
        count: usize,
        out: &mut [MaybeUninit<*mut u8>; VEC_LEN],
    ) {
        unsafe {
            match *self {
                Self::Plain(_) => {}
                Self::Inline => {
                    let off = core::mem::offset_of!(crate::abi::vec::CSiftAggSlot64, agg_raw);
                    for k in 0..count {
                        out[k].write((*slots.add(k)).cast::<u8>().add(off));
                    }
                }
                Self::Flat { slab, stride } => {
                    for k in 0..count {
                        let slot = *slots.add(k);
                        out[k].write(slab.add((*slot).ext_idx as usize * stride));
                    }
                }
                Self::TwoLevel(tlht) => {
                    let buckets = &(*tlht).buckets;
                    for k in 0..count {
                        let slot = *slots.add(k);
                        let b = ((*slot).hash64 >> 56) as usize;
                        out[k].write(sift_ht_ext_ptr(&buckets[b], slot));
                    }
                }
            }
        }
    }
}

unsafe fn merge_rows_op(
    g: *mut CSiftAggGroup,
    a: *const crate::abi::spec::CSiftAggCall,
    plain_dst: *mut CAggAcc,
    ext_ptrs: *const *mut u8,
    sel: *const u16,
    take: *const u64,
    has_filter: bool,
    is_dense: bool,
    acc_j: *const CAggAcc,
    naggs: usize,
    agg_off: usize,
    count: usize,
    op: AccOp,
    nmask: u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for k in 0..count {
            let r = if is_dense {
                k
            } else {
                usize::from(*sel.add(k))
            };
            if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let dst = if !plain_dst.is_null() {
                plain_dst
            } else {
                (*ext_ptrs.add(k)).add(agg_off).cast::<CAggAcc>()
            };
            let src = acc_j.add(r * naggs);
            if acc_combine(op, nmask, &mut *dst.cast::<Acc>(), &*src.cast::<Acc>()).is_err() {
                crate::guard::call_host(|__eb| sift_r3_cells_merge_acc(g, a, dst, src, __eb))?;
            }
        }
    }
    Ok(())
}

#[inline(always)]
unsafe fn merge_sum_int_acc(dst: *mut CAggAcc, src: *const CAggAcc) {
    unsafe {
        let lhs = ((((*dst).v1 as u64 as u128) << 64) | u128::from((*dst).v0)) as i128;
        let rhs = ((((*src).v1 as u64 as u128) << 64) | u128::from((*src).v0)) as i128;
        let sum = lhs.wrapping_add(rhs) as u128;
        (*dst).v0 = sum as u64;
        (*dst).v1 = (sum >> 64) as u64 as i64;
        (*dst).n += (*src).n;
        (*dst).aux += (*src).aux;
    }
}

unsafe fn cells_merge_chunk(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    acc: *const CAggAcc,
    filters: bool,
    agg_mode: *const u8,
    count: u16,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: merges active cell accumulators into plain or grouped slots.
    unsafe {
        let count_us = usize::from(count).min(VEC_LEN);
        if count_us == 0 {
            return Ok(());
        }
        let g_ref = &*g;
        let spec = &*g_ref.spec;
        let naggs = spec.naggs as usize;
        let disjoint = g_ref.dist_count_pieces;
        let loc = ExtLoc::resolve(set);
        let sel = g_ref.sel.as_ptr();
        let is_dense = *sel == 0 && usize::from(*sel.add(count_us - 1)) == count_us - 1;
        let plain_base = match loc {
            ExtLoc::Plain(p) => p,
            _ => ptr::null_mut(),
        };
        let mut ext_buf = [MaybeUninit::<*mut u8>::uninit(); VEC_LEN];
        if plain_base.is_null() {
            loc.fill_ext_ptrs(g_ref.slots.as_ptr(), count_us, &mut ext_buf);
        }
        let ext_ptrs = ext_buf.as_ptr().cast::<*mut u8>();

        macro_rules! for_each_row {
            ($has_filter:expr, $take:expr, $acc_j:expr, $body:expr) => {
                if !$has_filter && is_dense {
                    let mut src = $acc_j;
                    for k in 0..count_us {
                        $body(k, src);
                        src = src.add(naggs);
                    }
                } else if !$has_filter {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        $body(k, $acc_j.add(r * naggs));
                    }
                } else {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        if ((*$take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        $body(k, $acc_j.add(r * naggs));
                    }
                }
            };
        }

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
            let acc_j = acc.add(j);
            let plain_dst = if plain_base.is_null() {
                ptr::null_mut()
            } else {
                plain_base.add(j)
            };
            let call = &*a;
            match call.kind {
                SAGG_COUNT | SAGG_COUNT_STAR => {
                    if !plain_dst.is_null() {
                        let (mut dn, mut daux) = ((*plain_dst).n, (*plain_dst).aux);
                        for_each_row!(has_filter, take, acc_j, |_k: usize, src: *const CAggAcc| {
                            dn += (*src).n;
                            daux += (*src).aux;
                        });
                        (*plain_dst).n = dn;
                        (*plain_dst).aux = daux;
                    } else {
                        for_each_row!(has_filter, take, acc_j, |k: usize, src: *const CAggAcc| {
                            let dst = (*ext_ptrs.add(k)).add(agg_off).cast::<CAggAcc>();
                            (*dst).n += (*src).n;
                            (*dst).aux += (*src).aux;
                        });
                    }
                }
                SAGG_COUNT_DISTINCT => {
                    if !plain_dst.is_null() {
                        let (mut dv0, mut daux) = ((*plain_dst).v0, (*plain_dst).aux);
                        for_each_row!(has_filter, take, acc_j, |_k: usize, src: *const CAggAcc| {
                            dv0 = dv0.wrapping_add((*src).v0);
                            daux |= (*src).aux;
                        });
                        (*plain_dst).v0 = dv0;
                        (*plain_dst).aux = daux;
                    } else {
                        for_each_row!(has_filter, take, acc_j, |k: usize, src: *const CAggAcc| {
                            let dst = (*ext_ptrs.add(k)).add(agg_off).cast::<CAggAcc>();
                            (*dst).v0 = (*dst).v0.wrapping_add((*src).v0);
                            (*dst).aux |= (*src).aux;
                        });
                    }
                }
                k if is_gen_kind(k) || is_ext_call(k, call.arg.typid) => {
                    for k in 0..count_us {
                        let r = usize::from(*sel.add(k));
                        if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = if !plain_dst.is_null() {
                            plain_dst
                        } else {
                            (*ext_ptrs.add(k)).add(agg_off).cast::<CAggAcc>()
                        };
                        crate::guard::call_host(|__eb| {
                            sift_r3_cells_merge_acc(g, a, dst, acc_j.add(r * naggs), __eb)
                        })?;
                    }
                }
                kind => {
                    let op =
                        classify_acc_op(kind, call.arg.typid, call.arg.derive, agg_exact_float());
                    let nmask = nan_mask(agg_nan_op_index(kind, call.arg.typid));
                    match op {
                        AccOp::SumInt => {
                            if !plain_dst.is_null() {
                                for_each_row!(
                                    has_filter,
                                    take,
                                    acc_j,
                                    |_k: usize, src: *const CAggAcc| merge_sum_int_acc(
                                        plain_dst, src
                                    )
                                );
                            } else {
                                for_each_row!(
                                    has_filter,
                                    take,
                                    acc_j,
                                    |k: usize, src: *const CAggAcc| {
                                        let dst = (*ext_ptrs.add(k)).add(agg_off).cast::<CAggAcc>();
                                        merge_sum_int_acc(dst, src);
                                    }
                                );
                            }
                        }
                        AccOp::SumF64 => {
                            if !plain_dst.is_null() {
                                let dst = &mut *plain_dst.cast::<Acc>();
                                for_each_row!(
                                    has_filter,
                                    take,
                                    acc_j,
                                    |_k: usize, src: *const CAggAcc| {
                                        fsum_combine(dst, &*src.cast::<Acc>(), nmask);
                                    }
                                );
                            } else {
                                for_each_row!(
                                    has_filter,
                                    take,
                                    acc_j,
                                    |k: usize, src: *const CAggAcc| {
                                        let dst =
                                            &mut *(*ext_ptrs.add(k)).add(agg_off).cast::<Acc>();
                                        fsum_combine(dst, &*src.cast::<Acc>(), nmask);
                                    }
                                );
                            }
                        }
                        AccOp::None => {}
                        other => merge_rows_op(
                            g, a, plain_dst, ext_ptrs, sel, take, has_filter, is_dense, acc_j,
                            naggs, agg_off, count_us, other, nmask,
                        )?,
                    }
                }
            }
        }
    }
    Ok(())
}

enum ChunkKind<'a> {
    Merge {
        bs: *const CSiftBatchSel,
        acc: *const CAggAcc,
        filters: bool,
        agg_mode: *const u8,
        dist_aggs: &'a [i32],
        dist_argvec: *const *mut CSiftVec,
    },
    Dist {
        aggs: &'a [i32],
        argvec: *const *mut CSiftVec,
    },
}

unsafe fn cells_for_chunks(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    kind: &ChunkKind<'_>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: runs `group_table_only` and processes selection in budget-safe chunks.
    unsafe {
        let sel = (*g).sel.as_mut_ptr();
        let n = mask_to_sel16(sel, bs.mask.as_ptr(), bs.n_raw);
        let row_cap = group_batch_chunk_cap(g);
        (sift_rs_group_table_only(g, set))?;
        if n == 0 {
            return Ok(());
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
                crate::guard::call_host(|__eb| sift_r3_cells_spill_if_over(g, __eb))?;
            }
            if row_cap < n {
                ptr::copy_nonoverlapping(
                    saved.as_ptr().add(usize::from(off)),
                    sel,
                    usize::from(chunk),
                );
            }
            (sift_r3_cells_grouped_slots(g, set, chunk, keyvec))?;
            match kind {
                ChunkKind::Merge {
                    bs: mbs,
                    acc,
                    filters,
                    agg_mode,
                    dist_aggs,
                    dist_argvec,
                } => {
                    cells_merge_chunk(g, set, *mbs, *acc, *filters, *agg_mode, chunk)?;
                    if !dist_aggs.is_empty() {
                        cells_dist_grouped(g, set, dist_aggs, *dist_argvec, chunk)?;
                    }
                }
                ChunkKind::Dist { aggs, argvec } => {
                    cells_dist_grouped(g, set, aggs, *argvec, chunk)?;
                }
            }
            off += chunk;
            if off < n && sift_r3_group_set_needs_check(g, set, ht_b, was_near, row_cap) {
                crate::guard::call_host(|__eb| sift_r3_cells_spill_if_over(g, __eb))?;
            }
        }
    }
    Ok(())
}

/// Rust entrypoint for `sift_agg_group_merge_cells` / `update_cells` / `update_cells_prov`.
///
/// # Safety
/// `g`, `bs` (when `use_all_rows` is false), `keyvec`, `acc`, `err` must be valid.
struct CellsUpdateInnerArgs<'a> {
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    acc: *const CAggAcc,
    eval_fclause_mask: u64,
    agg_mode: *const u8,
    dist_aggs: &'a [i32],
    err: *mut SiftErrBuf,
}

unsafe fn cells_update_inner(
    CellsUpdateInnerArgs {
        g,
        bs,
        mut keyvec,
        argvec,
        acc,
        eval_fclause_mask,
        agg_mode,
        dist_aggs,
        err,
    }: CellsUpdateInnerArgs<'_>,
) -> SiftStatus {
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
        crate::try_status!(crate::common::status(
            sift_r3_cells_enter_pg(
                g,
                bs,
                &mut keyvec,
                argvec,
                eval_fclause_mask,
                eval_filters,
                &mut old_cx
            ),
            err
        ));
        if !dist_aggs.is_empty() {
            (*g).filters_active = false;
        }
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

        let merge_kind = ChunkKind::Merge {
            bs,
            acc,
            filters: eval_filters,
            agg_mode,
            dist_aggs,
            dist_argvec: argvec,
        };
        let dist_only_kind = ChunkKind::Dist {
            aggs: dist_aggs,
            argvec,
        };
        for s in 0..nsets {
            let do_merge = only < 0 || s == only;
            if !do_merge && dist_aggs.is_empty() {
                continue;
            }
            let set = sets_base.add(s as usize);
            let nk = (*set).nk;
            let ht = &(*set).ht;
            let ht_b = if nk > 0 { ht_bytes(ht) } else { 0 };
            let was_near = nk > 0 && ht.count + u32::from(chunk_cap) > ht.grow_at;

            let st = if nk == 0 {
                (*set).plain_row |= const_groups;
                let mut st = SiftStatus::Ok;
                if do_merge {
                    let n = mask_to_sel16((*g).sel.as_mut_ptr(), (*bs).mask.as_ptr(), (*bs).n_raw);
                    st = crate::common::status(
                        cells_merge_chunk(g, set, bs, acc, eval_filters, agg_mode, n),
                        err,
                    );
                }
                if st.is_ok() && !dist_aggs.is_empty() {
                    st = cells_dist_plain(g, set, dist_aggs, argvec, &*bs, false, err);
                }
                st
            } else if do_merge {
                crate::common::status(cells_for_chunks(g, set, &*bs, keyvec, &merge_kind), err)
            } else {
                crate::common::status(cells_for_chunks(g, set, &*bs, keyvec, &dist_only_kind), err)
            };
            if !st.is_ok() {
                (*g).codes_in_flight = false;
                crate::shared::externs::sift_cpg_mcxt_switch(old_cx.cast());
                return st;
            }
            if nsets > 1
                && s + 1 < nsets
                && nk > 0
                && ((!dist_aggs.is_empty() && only >= 0)
                    || (only < 0
                        && sift_r3_group_set_needs_check(g, set, ht_b, was_near, chunk_cap)))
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

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cells_update(
    g: *mut CSiftAggGroup,
    bs_in: *const CSiftBatchSel,
    all_n: u16,
    use_all_rows: bool,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    acc: *const CAggAcc,
    eval_fclause_mask: u64,
    agg_mode: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let owned_bs;
    let bs = if use_all_rows {
        owned_bs = all_rows(all_n);
        &owned_bs as *const CSiftBatchSel
    } else {
        bs_in
    };
    unsafe {
        cells_update_inner(CellsUpdateInnerArgs {
            g,
            bs,
            keyvec,
            argvec,
            acc,
            eval_fclause_mask,
            agg_mode,
            dist_aggs: &[],
            err,
        })
    }
}

#[derive(Debug)]
pub struct SiftRsCellsUpdateWithDistArgs {
    pub g: *mut CSiftAggGroup,
    pub bs_in: *const CSiftBatchSel,
    pub keyvec: *const *mut CSiftVec,
    pub acc: *const CAggAcc,
    pub dist_aggs_ptr: *const i32,
    pub ndist_aggs: i32,
    pub dist_argvec: *const *mut CSiftVec,
    pub err: *mut SiftErrBuf,
}

/// Fused entrypoint that updates both regular cell accumulators and scalar distinct
/// aggregates using a single group hash lookup per batch chunk.
///
/// # Safety
/// `g`, `bs_in`, `keyvec`, `acc`, `dist_aggs_ptr`, `dist_argvec`, `err` must be valid.
pub unsafe fn sift_rs_cells_update_with_dist(
    SiftRsCellsUpdateWithDistArgs {
        g,
        bs_in,
        keyvec,
        acc,
        dist_aggs_ptr,
        ndist_aggs,
        dist_argvec,
        err,
    }: SiftRsCellsUpdateWithDistArgs,
) -> SiftStatus {
    unsafe {
        let dist_aggs = crate::guard::opt_slice(dist_aggs_ptr, ndist_aggs.max(0) as usize);
        cells_update_inner(CellsUpdateInnerArgs {
            g,
            bs: bs_in,
            keyvec,
            argvec: dist_argvec,
            acc,
            eval_fclause_mask: 0,
            agg_mode: ptr::null(),
            dist_aggs,
            err,
        })
    }
}
/// Rust entrypoint for `sift_agg_group_update_dist_cells` / `_prov` / `_batch` / `merge_dist`.
///
/// # Safety
/// `g`, `aggs`, `keyvec`, `argvec`, `err` must be valid.
pub unsafe fn sift_rs_cells_dist_update(
    g: *mut CSiftAggGroup,
    aggs_ptr: *const i32,
    naggs: i32,
    bs_in: *const CSiftBatchSel,
    all_n: u16,
    use_all_rows: bool,
    mut keyvec: *const *mut CSiftVec,
    argvec_in: *const *mut CSiftVec,
    single_dist_arg: *mut CSiftVec,
    eval_fclause_mask: u64,
    err: *mut SiftErrBuf,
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
        let st = crate::common::status(
            sift_r3_cells_enter_pg(
                g,
                bs,
                &mut keyvec,
                argvec,
                eval_fclause_mask,
                filters,
                &mut old_cx,
            ),
            err,
        );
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
        let kind = ChunkKind::Dist { aggs, argvec };

        let mut fail_st = SiftStatus::Ok;
        'sets: for s in 0..nsets {
            let set = sets_base.add(s as usize);
            if (*set).nk == 0 {
                (*set).plain_row |= const_groups;
                let st = cells_dist_plain(g, set, aggs, argvec, &*bs, filters, err);
                if !st.is_ok() {
                    fail_st = st;
                    break 'sets;
                }
            } else {
                let st =
                    crate::common::status(cells_for_chunks(g, set, &*(bs), keyvec, &kind), err);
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
