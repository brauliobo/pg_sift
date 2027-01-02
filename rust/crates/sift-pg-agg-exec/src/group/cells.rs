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

use sift_vec::VEC_LEN;

use crate::abi::inline::agg_exact_float;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS};
use crate::common::{
    agg_kind_distinct, alloc_pg_bytes, batch_sel_all as all_rows, opt_slice, set_err, vec_is_nan as acc_nan_row,
};
use crate::host::nan_rule;
use crate::shared::exec_abi_vec::CSiftVec;
use sift_abi::float::NanRule;
use sift_pg_base::guard::opt_slice_mut;

use crate::group::abi::{CAggSet, CSiftAggGroup, call_fusable, group_dist_tiers};

const SIFT_CELL_AGG_FILTER: u8 = 0;
const SIFT_CELL_AGG_SKIP: u8 = 2;

use crate::group::cells_dist::{cells_dist_grouped, cells_dist_plain};
use crate::spill::group_ops::group_batch_chunk_cap;

use crate::leaf::{
    group_row_takes, sift_r3_agg_set_bytes, sift_r3_cells_enter_pg, sift_r3_cells_fold_row,
    sift_r3_cells_grouped_slots, sift_r3_cells_leave_pg, sift_r3_cells_merge_acc, sift_r3_group_set_needs_check,
};

use sift_simd::bits::mask_to_sel16;
/// Returns whether the group table accepts pre-aggregated cells (`!g->frozen`).
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_takes_cells(g: *const CSiftAggGroup) -> bool {
    // SAFETY: `g` is a valid `SiftAggGroup`.
    !unsafe { (*g).frozen }
}

crate::pg_safe_fns! {
    pub sift_rs_group_table_only(g: &mut CSiftAggGroup, index: SetIndex) -> Result<(), sift_host::SiftError> => {
    {
        let set = g.set_ptr(index.ordinal() as usize);
        (*set).ht.set_lock_at(0);
        crate::leaf::first_cells::sift_r3_cells_table_only_pg(g, index)?;
        (*set).cmp_off = true;
    }
    Ok(())
};
}

pub(super) unsafe fn dist_nan(
    g: &mut CSiftAggGroup,
    index: SetIndex,
    agg: i32,
    v: *const CSiftVec,
    take: *const u64,
    n_raw: u16,
    n: u16,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads `spec->agg[agg]`, `v->nan`, and folds NaN rows through safe trampoline.
    unsafe {
        let set = g.set_ptr(index.ordinal() as usize);
        let calls = &(&*g.spec).calls;
        let a = &calls[agg as usize];
        let vref = &*v;
        if vref.nan_ptr().is_null() || (take.is_null() && group_dist_tiers(g) && call_fusable(a)) {
            return Ok(());
        }
        if !take.is_null() {
            let plain = &mut opt_slice_mut((*set).plain, calls.len())[agg as usize];
            let nw = (n_raw as usize).div_ceil(64);
            for (w, &word) in opt_slice(take, nw).iter().enumerate() {
                let rest = (n_raw as usize) - (w << 6);
                let mut bits = if rest >= 64 { word } else { word & ((1u64 << rest) - 1) };
                while bits != 0 {
                    let r = (w << 6) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if acc_nan_row(vref, r) {
                        sift_r3_cells_fold_row(g, a, plain, vref, r as u16)?;
                    }
                }
            }
            return Ok(());
        }
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let agg_off = opt_slice(g.off, calls.len())[agg as usize] as usize;
        let stride = (*ht).ext_stride() as usize;
        for k in 0..(n as usize) {
            let r = g.sel[k];
            if acc_nan_row(vref, usize::from(r)) && group_row_takes(g, a, r) {
                let st = opt_slice_mut((*ht).state_ptr(g.slots[k]), stride);
                let acc = &mut *st[agg_off..].as_mut_ptr().cast::<Acc>();
                sift_r3_cells_fold_row(g, a, acc, vref, r)?;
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
    crate::pg_safe_fns! {
    #[inline(always)]
        resolve(set: &'a CAggSet) -> Self => {
        if set.nk == 0 {
            return Self::Plain(set.plain);
        }
        // SAFETY: the set owns its two-level table.
        match { set.tlht.cast::<CSiftTwoLevelHT>().as_ref() } {
            Some(t) if t.two_level => Self::TwoLevel(&t.buckets),
            Some(t) => Self::Table(&t.single),
            None => Self::Table(&set.ht),
        }
    };
    #[inline(always)]
        fill_ext_ptrs(&self, slots: &[*mut CSiftAggSlot64], out: &mut [MaybeUninit<*mut u8>; VEC_LEN]) => {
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
        };
    }
}

unsafe fn merge_rows_op(
    g: &mut CSiftAggGroup,
    a: &crate::abi::spec::CSiftAggCall,
    mut plain_dst: Option<&mut Acc>,
    ext_ptrs: &[*mut u8],
    count: usize,
    take: &[u64],
    has_filter: bool,
    is_dense: bool,
    accs: &[Acc],
    j: usize,
    naggs: usize,
    agg_off: usize,
    op: AccOp,
    nan: NanRule,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for k in 0..count {
            let r = if is_dense { k } else { usize::from(g.sel[k]) };
            if has_filter && ((take[r >> 6] >> (r & 63)) & 1) == 0 {
                continue;
            }
            let dst = plain_dst.as_deref_mut().unwrap_or_else(|| {
                &mut *opt_slice_mut(ext_ptrs[k], agg_off + size_of::<Acc>())[agg_off..].as_mut_ptr().cast::<Acc>()
            });
            let src = &accs[r * naggs + j];
            if dst.merge(op, nan, src).is_err() {
                sift_r3_cells_merge_acc(g, a, dst, src)?;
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
    g: &mut CSiftAggGroup,
    index: SetIndex,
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
        let set = g.set_ptr(index.ordinal() as usize);
        let spec = &*g.spec;
        let naggs = spec.calls.len();
        let disjoint = g.dist_count_pieces;
        let loc = ExtLoc::resolve(&*set);

        let is_dense = g.sel[0] == 0 && usize::from(g.sel[count_us - 1]) == count_us - 1;
        let plain_base = match loc {
            ExtLoc::Plain(p) => p,
            _ => ptr::null_mut(),
        };
        let mut ext_buf = [MaybeUninit::<*mut u8>::uninit(); VEC_LEN];
        let ext_ptrs = if plain_base.is_null() {
            loc.fill_ext_ptrs(&g.slots[..count_us], &mut ext_buf);
            opt_slice(ext_buf.as_ptr().cast::<*mut u8>(), count_us)
        } else {
            &[]
        };

        let max_r = usize::from(g.sel[count_us - 1]) + 1;
        let accs = opt_slice(acc, max_r * naggs);
        let plain_s = opt_slice_mut(plain_base, naggs);

        macro_rules! for_each_row {
            ($has_filter:expr, $take:expr, $j:expr, $body:expr) => {
                if !$has_filter && is_dense {
                    for k in 0..count_us {
                        $body(k, &accs[k * naggs + $j]);
                    }
                } else if !$has_filter {
                    for (k, &sr) in g.sel[..count_us].iter().enumerate() {
                        $body(k, &accs[usize::from(sr) * naggs + $j]);
                    }
                } else {
                    for (k, &sr) in g.sel[..count_us].iter().enumerate() {
                        let r = usize::from(sr);
                        if (($take[r >> 6] >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        $body(k, &accs[r * naggs + $j]);
                    }
                }
            };
        }

        let aggs = &spec.calls[..naggs];
        let modes = opt_slice(agg_mode, naggs);
        let offs = opt_slice(g.off, naggs);
        for (j, call) in aggs.iter().enumerate() {
            let mode = if modes.is_empty() { SIFT_CELL_AGG_FILTER } else { modes[j] };
            if mode == SIFT_CELL_AGG_SKIP {
                continue;
            }
            if agg_kind_distinct(call.kind) && (j >= 64 || ((disjoint >> j) & 1) == 0) {
                continue;
            }
            let has_filter = filters && mode == SIFT_CELL_AGG_FILTER;
            let mut taken = 0u16;
            let take = opt_slice(
                if has_filter {
                    crate::group::filter_derive::group_filter_take(g, call, &*bs, &mut taken)
                } else {
                    (*bs).mask.as_ptr()
                },
                sift_vec::VEC_WORDS,
            );
            let agg_off = offs[j] as usize;
            let ext_acc = |k: usize| -> &mut Acc {
                &mut *opt_slice_mut(ext_ptrs[k], agg_off + size_of::<Acc>())[agg_off..].as_mut_ptr().cast::<Acc>()
            };
            match call.kind {
                SAGG_COUNT | SAGG_COUNT_STAR => {
                    if let Some(pd) = plain_s.get_mut(j) {
                        let (mut dn, mut daux) = (pd.n, pd.aux);
                        for_each_row!(has_filter, take, j, |_k: usize, src: &Acc| {
                            dn += src.n;
                            daux += src.aux;
                        });
                        (pd.n, pd.aux) = (dn, daux);
                    } else {
                        for_each_row!(has_filter, take, j, |k: usize, src: &Acc| {
                            let dst = ext_acc(k);
                            dst.n += src.n;
                            dst.aux += src.aux;
                        });
                    }
                }
                SAGG_COUNT_DISTINCT => {
                    if let Some(pd) = plain_s.get_mut(j) {
                        let (mut dv0, mut daux) = (pd.v0, pd.aux);
                        for_each_row!(has_filter, take, j, |_k: usize, src: &Acc| {
                            dv0 = dv0.wrapping_add(src.v0);
                            daux |= src.aux;
                        });
                        (pd.v0, pd.aux) = (dv0, daux);
                    } else {
                        for_each_row!(has_filter, take, j, |k: usize, src: &Acc| {
                            let dst = ext_acc(k);
                            dst.v0 = dst.v0.wrapping_add(src.v0);
                            dst.aux |= src.aux;
                        });
                    }
                }
                k if is_gen_kind(k) || is_ext_call(k, call.arg.typid) => {
                    for k in 0..count_us {
                        let r = usize::from(g.sel[k]);
                        if has_filter && ((take[r >> 6] >> (r & 63)) & 1) == 0 {
                            continue;
                        }
                        let dst = plain_s.get_mut(j).unwrap_or_else(|| ext_acc(k));
                        sift_r3_cells_merge_acc(g, call, dst, &accs[r * naggs + j])?;
                    }
                }
                kind => {
                    let op = classify_acc_op(kind, call.arg.typid, call.arg.derive, agg_exact_float());
                    let nan = nan_rule(agg_nan_op_index(kind, call.arg.typid));
                    match op {
                        AccOp::SumInt | AccOp::SumF64 => {
                            let int = op == AccOp::SumInt;
                            if let Some(dst) = plain_s.get_mut(j) {
                                for_each_row!(has_filter, take, j, |_k: usize, src: &Acc| merge_sum(
                                    dst, int, nan, src
                                ));
                            } else {
                                for_each_row!(has_filter, take, j, |k: usize, src: &Acc| {
                                    merge_sum(ext_acc(k), int, nan, src);
                                });
                            }
                        }
                        AccOp::None => {}
                        other => merge_rows_op(
                            g,
                            call,
                            plain_s.get_mut(j),
                            ext_ptrs,
                            count_us,
                            take,
                            has_filter,
                            is_dense,
                            accs,
                            j,
                            naggs,
                            agg_off,
                            other,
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

crate::pg_safe_fns! {
    cells_for_chunks(
    g: &mut CSiftAggGroup,
    index: SetIndex,
    bs: &CSiftBatchSel,
    keyvec: &[Option<&CSiftVec>],
    kind: &ChunkKind<'_>,
) -> Result<(), sift_host::SiftError> => {
    // SAFETY: runs `group_table_only` and processes selection in budget-safe chunks.
    {
        let set = g.set_ptr(index.ordinal() as usize);
        let n = mask_to_sel16(&mut g.sel, &bs.mask, bs.n_raw);
        let row_cap = group_batch_chunk_cap(g);
        sift_rs_group_table_only(g, index)?;
        if n == 0 {
            return Ok(());
        }
        let mut saved = [0u16; VEC_LEN];
        if row_cap < n {
            saved[..n as usize].copy_from_slice(&g.sel[..n as usize]);
        }
        for off in (0..n).step_by(row_cap as usize) {
            let chunk = row_cap.min(n - off);
            let ht_b = sift_r3_agg_set_bytes(&*set);
            let ht = &(*set).ht;
            let was_near = ht.count() + u32::from(row_cap) > ht.grow_at();
            if g.spilled && ht.count() + u32::from(chunk) > ht.grow_at() {
                crate::spill::group_ops::sift_rs_group_spill_if_over(g)?;
            }
            if row_cap < n {
                g.sel[..chunk as usize].copy_from_slice(&saved[off as usize..(off + chunk) as usize]);
            }
            (sift_r3_cells_grouped_slots(g, &mut *set, chunk, keyvec))?;
            match kind {
                ChunkKind::Merge { bs: mbs, acc, filters, agg_mode, dist_aggs, dist_argvec } => {
                    cells_merge_chunk(g, index, *mbs, *acc, *filters, *agg_mode, chunk)?;
                    if !dist_aggs.is_empty() {
                        cells_dist_grouped(g, index, dist_aggs, *dist_argvec, chunk)?;
                    }
                }
                ChunkKind::Dist { aggs, argvec } => {
                    cells_dist_grouped(g, index, aggs, *argvec, chunk)?;
                }
            }
            if off + chunk < n && sift_r3_group_set_needs_check(g, &*set, ht_b, was_near, row_cap) {
                crate::spill::group_ops::sift_rs_group_spill_if_over(g)?;
            }
        }
    }
    Ok(())
};
}

/// Rust entrypoint for `sift_agg_group_merge_cells` / `update_cells` / `update_cells_prov`.
///
/// # Safety
/// `g`, `bs` (when `use_all_rows` is false), `keyvec`, `acc`, `err` must be valid.
struct CellsUpdateInnerArgs<'a> {
    g: &'a mut CSiftAggGroup,
    bs: &'a CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    acc: *const Acc,
    eval_fclause_mask: u64,
    agg_mode: *const u8,
    dist_aggs: &'a [i32],
}

crate::pg_safe_fns! {
    cells_update_inner(
    CellsUpdateInnerArgs { g, bs, keyvec, argvec, acc, eval_fclause_mask, agg_mode, dist_aggs }: CellsUpdateInnerArgs<
        '_,
    >,
) -> Result<(), sift_host::SiftError> => {
        if g.frozen {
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
            g.filters_active = false;
        }
        g.codes_in_flight = !g.gkeys.is_null();

        let only = if g.fold >= 0 && !g.fold_off {
            g.fold_owed = true;
            g.fold
        } else {
            -1
        };
        let nsets = g.nsets();
        let const_groups = (*g.spec).constant_groups;

        let merge_kind = ChunkKind::Merge { bs, acc, filters: eval_filters, agg_mode, dist_aggs, dist_argvec: argvec };
        let dist_only_kind = ChunkKind::Dist { aggs: dist_aggs, argvec };
        for s_u in 0..(nsets.max(0) as usize) {
            let set = g.set_ptr(s_u);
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
                    let n = mask_to_sel16(&mut g.sel, &bs_r.mask, bs_r.n_raw);
                    res = cells_merge_chunk(g, SetIndex::at(s as u32), bs, acc, eval_filters, agg_mode, n);
                }
                if res.is_ok() && !dist_aggs.is_empty() {
                    res = cells_dist_plain(g, SetIndex::at(s as u32), dist_aggs, argvec, bs_r, false);
                }
                res
            } else if do_merge {
                cells_for_chunks(g, SetIndex::at(s as u32), bs_r, keyvec, &merge_kind)
            } else {
                cells_for_chunks(g, SetIndex::at(s as u32), bs_r, keyvec, &dist_only_kind)
            };
            if let Err(e) = res {
                g.codes_in_flight = false;
                return Err(e);
            }
            if nsets > 1
                && s + 1 < nsets
                && nk > 0
                && ((!dist_aggs.is_empty() && only >= 0)
                    || (only < 0 && sift_r3_group_set_needs_check(g, &*set, ht_b, was_near, chunk_cap)))
                && let Err(e) = crate::spill::group_ops::sift_rs_group_spill_if_over(g)
            {
                g.codes_in_flight = false;
                return Err(e);
            }
        }
        (*g).codes_in_flight = false;
        sift_r3_cells_leave_pg(&mut *g, _mcxt)
    };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cells_update(
    g: &mut CSiftAggGroup,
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
                bs: &*bs,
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
pub struct SiftRsCellsUpdateWithDistArgs<'a> {
    pub g: &'a mut CSiftAggGroup,
    pub bs_in: *const CSiftBatchSel,
    pub keyvec: *const *mut CSiftVec,
    pub acc: *const Acc,
    pub dist_aggs_ptr: *const i32,
    pub ndist_aggs: i32,
    pub dist_argvec: *const *mut CSiftVec,
    pub err: *mut SiftErrBuf,
}

crate::pg_safe_fns! {
/// Fused entrypoint that updates both regular cell accumulators and scalar distinct
/// aggregates using a single group hash lookup per batch chunk.
///
/// # Safety
/// `g`, `bs_in`, `keyvec`, `acc`, `dist_aggs_ptr`, `dist_argvec`, `err` must be valid.
    pub sift_rs_cells_update_with_dist(
    SiftRsCellsUpdateWithDistArgs {
        g,
        bs_in,
        keyvec,
        acc,
        dist_aggs_ptr,
        ndist_aggs,
        dist_argvec,
        err,
    }: SiftRsCellsUpdateWithDistArgs<'_>,
) -> SiftStatus => {
        let dist_aggs = crate::guard::opt_slice(dist_aggs_ptr, ndist_aggs.max(0) as usize);
        crate::common::status(
            cells_update_inner(CellsUpdateInnerArgs {
                g,
                bs: &*bs_in,
                keyvec,
                argvec: dist_argvec,
                acc,
                eval_fclause_mask: 0,
                agg_mode: ptr::null(),
                dist_aggs,
            }),
            err,
        )
    };
}
/// Rust entrypoint for `sift_agg_group_update_dist_cells` / `_prov` / `_batch` / `merge_dist`.
///
/// # Safety
/// `g`, `aggs`, `keyvec`, `argvec`, `err` must be valid.
pub unsafe fn sift_rs_cells_dist_update(
    g: &mut CSiftAggGroup,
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
        if g.frozen {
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
            let spec_naggs = (&*g.spec).calls.len().max(1);
            let buf = alloc_pg_bytes(ptr::null_mut(), spec_naggs * size_of::<*mut CSiftVec>(), 8, true, err)
                .cast::<*mut CSiftVec>();
            if buf.is_null() {
                return SiftStatus::ErrOom;
            }
            opt_slice_mut(buf, spec_naggs)[aggs[0] as usize] = single_dist_arg;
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

        let nsets = g.nsets() as usize;
        let const_groups = (&*g.spec).constant_groups;
        let kind = ChunkKind::Dist { aggs, argvec };
        let res = (|| -> Result<(), sift_host::SiftError> {
            for s in 0..nsets {
                let set = g.set_ptr(s);
                if (*set).nk == 0 {
                    (*set).plain_row |= const_groups;
                    cells_dist_plain(g, SetIndex::at(s as u32), aggs, argvec, &*bs, filters)?;
                } else {
                    cells_for_chunks(g, SetIndex::at(s as u32), &*bs, keyvec, &kind)?;
                    if nsets > 1 && s + 1 < nsets {
                        crate::spill::group_ops::sift_rs_group_spill_if_over(g)?;
                    }
                }
            }
            Ok(())
        })();
        g.codes_in_flight = false;
        let leave_st = match res {
            Ok(()) => crate::common::status(sift_r3_cells_leave_pg(&mut *g, _mcxt), err),
            Err(e) => {
                drop(_mcxt);
                crate::common::status(Err(e), err)
            }
        };
        sift_pg_base::guard::free_opt(owned_argvec);
        leave_st
    }
}
