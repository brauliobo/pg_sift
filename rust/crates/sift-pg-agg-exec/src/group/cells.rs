//! Live C-ABI replacement for `src/agg/group/cells.c` (393 LOC).
//!
//! Pre-aggregated cell and distinct-cell folding into `SiftAggGroup`.
//! All PG callbacks and potentially-throwing C helpers go through
//! `SIFT_HOST_TRY` trampolines in `aex_shells_w2.c`.

use crate::spill::group::SetIndex;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::acc::{Acc, AccOp};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, agg_nan_op_index, classify_acc_op, is_ext_call, is_gen_kind,
};
use sift_pg_base::guard::opt_slice_mut;
use sift_vec::VEC_LEN;

use crate::abi::inline::agg_exact_float;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS};
use crate::common::{
    agg_kind_distinct, alloc_pg_bytes, batch_sel_all as all_rows, opt_slice, set_err, vec_is_nan as acc_nan_row,
};
use crate::host::nan_rule;
use crate::shared::exec_abi_vec::CSiftVec;
use sift_abi::float::NanRule;

use crate::group::abi::{CAggSet, CSiftAggGroup, call_fusable, group_dist_tiers};

const SIFT_CELL_AGG_FILTER: u8 = 0;
const SIFT_CELL_AGG_SKIP: u8 = 2;

#[inline]
unsafe fn group_batch_chunk_cap(g: *const CSiftAggGroup) -> u16 {
    // SAFETY: caller guarantees `g` is a valid `CSiftAggGroup`.
    unsafe { crate::spill::group_ops::group_batch_chunk_cap(&*g) }
}

use crate::group::cells_dist::{cells_dist_grouped, cells_dist_plain};

use crate::leaf::{
    group_row_takes, sift_r3_agg_set_bytes, sift_r3_cells_enter_pg, sift_r3_cells_fold_row,
    sift_r3_cells_grouped_slots, sift_r3_cells_leave_pg, sift_r3_cells_merge_acc, sift_r3_group_set_needs_check,
};

#[inline]
unsafe fn mask_to_sel16(sel: *mut u16, mask: *const u64, n_raw: u16) -> u16 {
    let rows = usize::from(n_raw);
    unsafe { sift_simd::bits::mask_to_sel16(opt_slice_mut(sel, rows), opt_slice(mask, rows.div_ceil(64)), n_raw) }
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
pub unsafe fn sift_rs_group_table_only(g: *mut CSiftAggGroup, set: *mut CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_table_only(g, set) }
}

pub(crate) unsafe fn native_group_table_only(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: updates `set->ht.lock_at()`, `set->cmp_off` and calls PG trampoline.
    unsafe {
        (*set).ht.set_lock_at(0);
        let index = SetIndex::of(&*g, set);
        crate::leaf::first_cells::sift_r3_cells_table_only_pg(&mut *g, index)?;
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
        let a = (*g_ref.spec).calls.as_ptr().add(agg as usize);
        let vref = &*v;
        if vref.nan_ptr().is_null() || (take.is_null() && group_dist_tiers(g_ref) && call_fusable(&*a)) {
            return Ok(());
        }
        if !take.is_null() {
            let plain = (*set).plain;
            let nw = (n_raw as usize).div_ceil(64);
            for (w, &word) in opt_slice(take, nw).iter().enumerate() {
                let rest = (n_raw as usize) - (w << 6);
                let mut bits = if rest >= 64 { word } else { word & ((1u64 << rest) - 1) };
                while bits != 0 {
                    let r = (w << 6) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if acc_nan_row(vref, r) {
                        sift_r3_cells_fold_row(&mut *g, &*a, &mut *plain.add(agg as usize), vref, r as u16)?;
                    }
                }
            }
            return Ok(());
        }
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let agg_off = *g_ref.off.add(agg as usize) as usize;
        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            if acc_nan_row(vref, usize::from(r)) && group_row_takes(&*g, &*a, r) {
                let acc = (*ht).state_ptr((*g).slots[k]).add(agg_off).cast::<Acc>();
                sift_r3_cells_fold_row(&mut *g, &*a, &mut *acc, vref, r)?;
            }
        }
    }
    Ok(())
}

enum ExtLoc<'a> {
    Plain(*mut Acc),
    Table(&'a CSiftSaltedHT),
    TwoLevel(&'a [CSiftSaltedHT; SIFT_TWOLEVEL_BUCKETS]),
}

impl<'a> ExtLoc<'a> {
    #[inline(always)]
    unsafe fn resolve(set: &'a CAggSet) -> Self {
        if set.nk == 0 {
            return Self::Plain(set.plain);
        }
        // SAFETY: the set owns its two-level table.
        match unsafe { set.tlht.cast::<CSiftTwoLevelHT>().as_ref() } {
            Some(t) if t.two_level => Self::TwoLevel(&t.buckets),
            Some(t) => Self::Table(&t.single),
            None => Self::Table(&set.ht),
        }
    }

    #[inline(always)]
    unsafe fn fill_ext_ptrs(&self, slots: &[*mut CSiftAggSlot64], out: &mut [MaybeUninit<*mut u8>; VEC_LEN]) {
        // SAFETY: the slots are those of the rows of this batch, and it adds no more groups.
        unsafe {
            match self {
                Self::Plain(_) => {}
                Self::Table(table) => {
                    for (dst, &slot) in out.iter_mut().zip(slots) {
                        dst.write(table.state_ptr(slot));
                    }
                }
                Self::TwoLevel(buckets) => {
                    for (dst, &slot) in out.iter_mut().zip(slots) {
                        dst.write(buckets[((*slot).hash64 >> 56) as usize].state_ptr(slot));
                    }
                }
            }
        }
    }
}

unsafe fn merge_rows_op(
    g: *mut CSiftAggGroup,
    a: *const crate::abi::spec::CSiftAggCall,
    plain_dst: *mut Acc,
    ext_ptrs: &[*mut u8],
    sel: &[u16],
    take: *const u64,
    has_filter: bool,
    is_dense: bool,
    acc_j: *const Acc,
    naggs: usize,
    agg_off: usize,
    op: AccOp,
    nan: NanRule,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for k in 0..sel.len() {
            let r = if is_dense { k } else { usize::from(sel[k]) };
            if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let dst = if !plain_dst.is_null() { plain_dst } else { ext_ptrs[k].add(agg_off).cast::<Acc>() };
            let src = acc_j.add(r * naggs);
            if (*dst).merge(op, nan, &*src).is_err() {
                sift_r3_cells_merge_acc(&mut *g, &*a, &mut *dst, &*src)?;
            }
        }
    }
    Ok(())
}

#[inline(always)]
fn merge_sum(dst: &mut Acc, int: bool, nan: NanRule, src: &Acc) {
    if int {
        dst.merge_int(src);
    } else {
        dst.fsum_merge(src, nan);
    }
}

unsafe fn cells_merge_chunk(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    acc: *const Acc,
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
        let naggs = spec.calls.len();
        let disjoint = g_ref.dist_count_pieces;
        let loc = ExtLoc::resolve(&*set);
        let sel = &g_ref.sel[..count_us];
        let is_dense = sel[0] == 0 && usize::from(sel[count_us - 1]) == count_us - 1;
        let plain_base = match loc {
            ExtLoc::Plain(p) => p,
            _ => ptr::null_mut(),
        };
        let mut ext_buf = [MaybeUninit::<*mut u8>::uninit(); VEC_LEN];
        if plain_base.is_null() {
            loc.fill_ext_ptrs(&g_ref.slots[..count_us], &mut ext_buf);
        }
        let ext_ptrs = opt_slice(ext_buf.as_ptr().cast::<*mut u8>(), count_us);

        macro_rules! for_each_row {
            ($has_filter:expr, $take:expr, $acc_j:expr, $body:expr) => {
                if !$has_filter && is_dense {
                    let mut src = $acc_j;
                    for k in 0..count_us {
                        $body(k, &*src);
                        src = src.add(naggs);
                    }
                } else if !$has_filter {
                    for (k, &sr) in sel.iter().enumerate() {
                        $body(k, &*$acc_j.add(usize::from(sr) * naggs));
                    }
                } else {
                    for (k, &sr) in sel.iter().enumerate() {
                        let r = usize::from(sr);
                        if ((*$take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        $body(k, &*$acc_j.add(r * naggs));
                    }
                }
            };
        }

        let aggs = &spec.calls[..naggs];
        let modes = opt_slice(agg_mode, naggs);
        let offs = opt_slice(g_ref.off, naggs);
        for (j, call) in aggs.iter().enumerate() {
            let a = ptr::from_ref(call);
            let mode = if modes.is_empty() { SIFT_CELL_AGG_FILTER } else { modes[j] };
            if mode == SIFT_CELL_AGG_SKIP {
                continue;
            }
            if agg_kind_distinct(call.kind) && (j >= 64 || ((disjoint >> j) & 1) == 0) {
                continue;
            }
            let has_filter = filters && mode == SIFT_CELL_AGG_FILTER;
            let mut taken = 0u16;
            let take = if has_filter {
                crate::group::filter_derive::group_filter_take(&*g, a, bs, &mut taken)
            } else {
                (*bs).mask.as_ptr()
            };
            let agg_off = offs[j] as usize;
            let acc_j = acc.add(j);
            let plain_dst = if plain_base.is_null() { ptr::null_mut() } else { plain_base.add(j) };
            match call.kind {
                SAGG_COUNT | SAGG_COUNT_STAR => {
                    if let Some(pd) = plain_dst.as_mut() {
                        let (mut dn, mut daux) = (pd.n, pd.aux);
                        for_each_row!(has_filter, take, acc_j, |_k: usize, src: &Acc| {
                            dn += src.n;
                            daux += src.aux;
                        });
                        pd.n = dn;
                        pd.aux = daux;
                    } else {
                        for_each_row!(has_filter, take, acc_j, |k: usize, src: &Acc| {
                            let dst = &mut *ext_ptrs[k].add(agg_off).cast::<Acc>();
                            dst.n += src.n;
                            dst.aux += src.aux;
                        });
                    }
                }
                SAGG_COUNT_DISTINCT => {
                    if let Some(pd) = plain_dst.as_mut() {
                        let (mut dv0, mut daux) = (pd.v0, pd.aux);
                        for_each_row!(has_filter, take, acc_j, |_k: usize, src: &Acc| {
                            dv0 = dv0.wrapping_add(src.v0);
                            daux |= src.aux;
                        });
                        pd.v0 = dv0;
                        pd.aux = daux;
                    } else {
                        for_each_row!(has_filter, take, acc_j, |k: usize, src: &Acc| {
                            let dst = &mut *ext_ptrs[k].add(agg_off).cast::<Acc>();
                            dst.v0 = dst.v0.wrapping_add(src.v0);
                            dst.aux |= src.aux;
                        });
                    }
                }
                k if is_gen_kind(k) || is_ext_call(k, call.arg.typid) => {
                    for (k, &sr) in sel.iter().enumerate() {
                        let r = usize::from(sr);
                        if has_filter && ((*take.add(r >> 6) >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = if !plain_dst.is_null() { plain_dst } else { ext_ptrs[k].add(agg_off).cast::<Acc>() };
                        sift_r3_cells_merge_acc(&mut *g, call, &mut *dst, &*acc_j.add(r * naggs))?;
                    }
                }
                kind => {
                    let op = classify_acc_op(kind, call.arg.typid, call.arg.derive, agg_exact_float());
                    let nan = nan_rule(agg_nan_op_index(kind, call.arg.typid));
                    match op {
                        AccOp::SumInt | AccOp::SumF64 => {
                            let int = op == AccOp::SumInt;
                            if let Some(dst) = plain_dst.as_mut() {
                                for_each_row!(has_filter, take, acc_j, |_k: usize, src: &Acc| merge_sum(
                                    dst, int, nan, src
                                ));
                            } else {
                                for_each_row!(has_filter, take, acc_j, |k: usize, src: &Acc| {
                                    merge_sum(&mut *ext_ptrs[k].add(agg_off).cast::<Acc>(), int, nan, src);
                                });
                            }
                        }
                        AccOp::None => {}
                        other => merge_rows_op(
                            g, a, plain_dst, ext_ptrs, sel, take, has_filter, is_dense, acc_j, naggs, agg_off, other,
                            nan,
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
        acc: *const Acc,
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
    keyvec: &[Option<&CSiftVec>],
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
            sift_pg_base::guard::copy_opt(sel, saved.as_mut_ptr(), usize::from(n));
        }
        for off in (0..n).step_by(row_cap as usize) {
            let chunk = row_cap.min(n - off);
            let ht_b = sift_r3_agg_set_bytes(&*set);
            let ht = &(*set).ht;
            let was_near = ht.count() + u32::from(row_cap) > ht.grow_at();
            if (*g).spilled && ht.count() + u32::from(chunk) > ht.grow_at() {
                crate::spill::group_ops::sift_rs_group_spill_if_over(&mut *g)?;
            }
            if row_cap < n {
                sift_pg_base::guard::copy_opt(saved.as_ptr().add(usize::from(off)), sel, usize::from(chunk));
            }
            (sift_r3_cells_grouped_slots(&mut *g, &mut *set, chunk, keyvec))?;
            match kind {
                ChunkKind::Merge { bs: mbs, acc, filters, agg_mode, dist_aggs, dist_argvec } => {
                    cells_merge_chunk(g, set, *mbs, *acc, *filters, *agg_mode, chunk)?;
                    if !dist_aggs.is_empty() {
                        cells_dist_grouped(g, set, dist_aggs, *dist_argvec, chunk)?;
                    }
                }
                ChunkKind::Dist { aggs, argvec } => {
                    cells_dist_grouped(g, set, aggs, *argvec, chunk)?;
                }
            }
            if off + chunk < n && sift_r3_group_set_needs_check(&*g, &*set, ht_b, was_near, row_cap) {
                crate::spill::group_ops::sift_rs_group_spill_if_over(&mut *g)?;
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
    acc: *const Acc,
    eval_fclause_mask: u64,
    agg_mode: *const u8,
    dist_aggs: &'a [i32],
}

unsafe fn cells_update_inner(
    CellsUpdateInnerArgs { g, bs, keyvec, argvec, acc, eval_fclause_mask, agg_mode, dist_aggs }: CellsUpdateInnerArgs<
        '_,
    >,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*g).frozen {
            return Err(sift_host::SiftError::invariant(
                "cells reached a table that sends the rows of its other groups away",
            ));
        }
        let bs_r = &*bs;
        if bs_r.n_active == 0 {
            return Ok(());
        }
        let chunk_cap = group_batch_chunk_cap(g);
        let eval_filters = !argvec.is_null() && eval_fclause_mask != 0;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let spec = &*(*g).spec;
        let keys = crate::guard::opt_slice(keyvec.cast(), spec.keys.len());
        let args = if eval_filters { crate::guard::opt_slice(argvec.cast(), spec.vectors()) } else { &[] };
        let keyvec = sift_r3_cells_enter_pg(&mut *g, bs_r, keys, args, eval_fclause_mask)?;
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
        let nsets = (*g).nsets();
        let const_groups = (*(*g).spec).constant_groups;

        let merge_kind = ChunkKind::Merge { bs, acc, filters: eval_filters, agg_mode, dist_aggs, dist_argvec: argvec };
        let dist_only_kind = ChunkKind::Dist { aggs: dist_aggs, argvec };
        for s_u in 0..(nsets.max(0) as usize) {
            let set = (*g).set_ptr(s_u);
            let s = s_u as i32;
            let do_merge = only < 0 || s == only;
            if !do_merge && dist_aggs.is_empty() {
                continue;
            }
            let nk = (*set).nk;
            let ht_b = if nk > 0 { (*set).ht.bytes() } else { 0 };
            let was_near = nk > 0 && (*set).ht.count() + u32::from(chunk_cap) > (*set).ht.grow_at();

            let res = if nk == 0 {
                (*set).plain_row |= const_groups;
                let mut res = Ok(());
                if do_merge {
                    let n = mask_to_sel16((*g).sel.as_mut_ptr(), bs_r.mask.as_ptr(), bs_r.n_raw);
                    res = cells_merge_chunk(g, set, bs, acc, eval_filters, agg_mode, n);
                }
                if res.is_ok() && !dist_aggs.is_empty() {
                    res = cells_dist_plain(g, set, dist_aggs, argvec, bs_r, false);
                }
                res
            } else if do_merge {
                cells_for_chunks(g, set, bs_r, keyvec, &merge_kind)
            } else {
                cells_for_chunks(g, set, bs_r, keyvec, &dist_only_kind)
            };
            if let Err(e) = res {
                (*g).codes_in_flight = false;
                return Err(e);
            }
            if nsets > 1
                && s + 1 < nsets
                && nk > 0
                && ((!dist_aggs.is_empty() && only >= 0)
                    || (only < 0 && sift_r3_group_set_needs_check(&*g, &*set, ht_b, was_near, chunk_cap)))
                && let Err(e) = crate::spill::group_ops::sift_rs_group_spill_if_over(&mut *g)
            {
                (*g).codes_in_flight = false;
                return Err(e);
            }
        }
        (*g).codes_in_flight = false;
        sift_r3_cells_leave_pg(&mut *g, _mcxt)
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
    acc: *const Acc,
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
        crate::common::status(
            cells_update_inner(CellsUpdateInnerArgs {
                g,
                bs,
                keyvec,
                argvec,
                acc,
                eval_fclause_mask,
                agg_mode,
                dist_aggs: &[],
            }),
            err,
        )
    }
}

#[derive(Debug)]
pub struct SiftRsCellsUpdateWithDistArgs {
    pub g: *mut CSiftAggGroup,
    pub bs_in: *const CSiftBatchSel,
    pub keyvec: *const *mut CSiftVec,
    pub acc: *const Acc,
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
        crate::common::status(
            cells_update_inner(CellsUpdateInnerArgs {
                g,
                bs: bs_in,
                keyvec,
                argvec: dist_argvec,
                acc,
                eval_fclause_mask: 0,
                agg_mode: ptr::null(),
                dist_aggs,
            }),
            err,
        )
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
    keyvec: *const *mut CSiftVec,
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
        let aggs = crate::guard::opt_slice(aggs_ptr, naggs.max(0) as usize);
        let mut owned_argvec: *mut *mut CSiftVec = ptr::null_mut();
        let argvec = if !argvec_in.is_null() {
            argvec_in
        } else {
            let spec_naggs = (&*(*g).spec).calls.len().max(1);
            let buf = alloc_pg_bytes(ptr::null_mut(), spec_naggs * size_of::<*mut CSiftVec>(), 8, true, err)
                .cast::<*mut CSiftVec>();
            if buf.is_null() {
                return SiftStatus::ErrOom;
            }
            *buf.add(aggs[0] as usize) = single_dist_arg;
            owned_argvec = buf;
            buf.cast_const()
        };

        let filters = eval_fclause_mask != 0;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let spec = &*(*g).spec;
        let keys = crate::guard::opt_slice(keyvec.cast(), spec.keys.len());
        let width = if !filters {
            0
        } else if owned_argvec.is_null() {
            spec.vectors()
        } else {
            spec.calls.len()
        };
        let args = crate::guard::opt_slice(argvec.cast(), width);
        let keyvec = match sift_r3_cells_enter_pg(&mut *g, &*bs, keys, args, eval_fclause_mask) {
            Ok(keys) => keys,
            Err(e) => {
                sift_pg_base::guard::free_opt(owned_argvec);
                return crate::common::status(Err(e), err);
            }
        };
        (*g).filters_active = filters && (*g).nfilters > 0;
        (*g).codes_in_flight = !(*g).gkeys.is_null();

        let nsets = (*g).nsets();
        let sets_base = (*g).set_ptr(0);
        let spec = &*(*g).spec;
        let const_groups = spec.constant_groups;
        let kind = ChunkKind::Dist { aggs, argvec };

        let mut fail_st = SiftStatus::Ok;
        'sets: for s in 0..nsets {
            let set = sets_base.add(s as usize);
            if (*set).nk == 0 {
                (*set).plain_row |= const_groups;
                let st = crate::common::status(cells_dist_plain(g, set, aggs, argvec, &*bs, filters), err);
                if !st.is_ok() {
                    fail_st = st;
                    break 'sets;
                }
            } else {
                let st = crate::common::status(cells_for_chunks(g, set, &*(bs), keyvec, &kind), err);
                if !st.is_ok() {
                    fail_st = st;
                    break 'sets;
                }
                if nsets > 1 && s + 1 < nsets {
                    let st = crate::common::status(crate::spill::group_ops::sift_rs_group_spill_if_over(&mut *g), err);
                    if !st.is_ok() {
                        fail_st = st;
                        break 'sets;
                    }
                }
            }
        }
        (*g).codes_in_flight = false;
        let leave_st = if fail_st.is_ok() {
            crate::common::status(sift_r3_cells_leave_pg(&mut *g, _mcxt), err)
        } else {
            drop(_mcxt);
            fail_st
        };
        sift_pg_base::guard::free_opt(owned_argvec);
        leave_st
    }
}
