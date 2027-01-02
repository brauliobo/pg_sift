use super::elem::append_live_row;
use super::{
    ASRC_HLL, CLiveGranMap, CLivePatch, CSiftAggPreagg, CellDicts, FIRST_LOW_INVALID_HEAP_ATT, SIFT_DV_MASK_WORDS,
    SIFT_PREAGG_DEAD_MAX, SLUG_BASELINE_UNAVAIL, SLUG_EXTREMUM_INVAL, SLUG_MEM_LIMIT, SLUG_ROW_LIMIT,
    SLUG_UNSUBTRACTABLE, SLUG_UNSUPPORTED_CUBE, SLUG_UNSUPPORTED_DIM, SLUG_UNSUPPORTED_PATCH, SLUG_UNSUPPORTED_PRED,
    live_cell_from, live_changed_rows, live_dv_masks, live_open_view, live_row_changed, store_attr_leaves,
};
use crate::abi_readers::part_hdr_dims;
use crate::common::PG_MAX_ALLOC_SIZE;
use crate::preagg::core::abi::CSiftDerivedPredicate;
use crate::preagg::core::host::{
    bms_iter, pg_alloc_cur, pg_env, pg_mcxt_mem, pp_agg_correction_view, pp_preagg_v2_subtract, pp_pred_ctx_begin,
    pp_pred_ctx_eval, rel_info, sift_pg_pp_note_stat, sift_preagg_delta_ok,
};

use crate::preagg::core::views::{
    DerivedBaseRef, DvGranRef, LiveGranMapRef, LiveGranuleView, PreaggGranMut, StoreView, StoredView,
};
use crate::preagg::live_elem::sift_r3_rs_preagg_elem_live_replay_row;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::preagg::live_engine::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_PCUBE_ELEMENTS, check_live_cube_supported,
    collect_live_delta_with_prior, compute_live_overlay_reserve, filter_non_dead_rows,
};
use sift_f2_agg::preagg::plan_live::collect_live_delta_masks;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::v4_api::sift_derived_predicate_end;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::SiftPartBuf;
use sift_pg_f2_storage::storage::abi::granule_gp::sift_r3_part_buf_append;
fn collect_pred_attrs(
    attrs: Option<&sift_abi::PgBitmapset>,
    base: DerivedBaseRef<'_>,
) -> Option<(Vec<c_int>, Vec<c_int>, Vec<u32>)> {
    unsafe {
        let store = base.store.cast::<sift_pg_table::types::CSiftF2Store>();
        let store_ref = StoreView::new(&*store);
        let (mut atts, mut leaves, mut kinds) = (Vec::new(), Vec::new(), Vec::new());

        for bit in bms_iter(attrs.map_or(ptr::null(), ptr::from_ref).cast()) {
            let att = bit + FIRST_LOW_INVALID_HEAP_ATT;
            let leaf = if att > 0 && !base.leaf.is_null() {
                c_int::from(opt_slice(base.leaf, att as usize + 1)[att as usize])
            } else {
                -1
            };
            if leaf < 0 {
                return None;
            }
            let kind = opt_slice(store_ref.kinds, leaf as usize + 1)[leaf as usize] as u32;
            let single =
                store_attr_leaves(store_ref, opt_slice(store_ref.leaf_attno, leaf as usize + 1)[leaf as usize]) == 1;
            if !matches!(kind, SIFT_CELL_INT | SIFT_CELL_F8 | SIFT_CELL_STR) || !single {
                return None;
            }
            atts.push(att);
            leaves.push(leaf);
            kinds.push(kind);
        }
        Some((atts, leaves, kinds))
    }
}
fn eval_pred_row_once(
    pred: &mut CSiftDerivedPredicate,
    base: DerivedBaseRef<'_>,
    pmap: Option<LiveGranMapRef<'_>>,
    view: &LiveGranuleView,
    row: u16,
    atts: &mut [c_int],
    leaves: &mut [c_int],
    kinds: &[u32],
    cells: &mut [CSiftCell],
) -> Result<Option<bool>, SiftError> {
    for k in 0..atts.len() {
        let kind = kinds.get(k).copied().unwrap_or(SIFT_CELL_INT);
        if !live_cell_from(pmap, view, leaves[k], row, kind, &mut cells[k])? {
            return Ok(None);
        }
    }
    let pass = pp_pred_ctx_eval(pred, base.raw(), cells, atts, leaves)?;
    Ok(Some(pass))
}
fn eval_predicate_rows(
    par: &crate::views::ParView<'_>,
    offer: &GranuleOffer<'_>,
    prior_patch: Option<LiveGranMapRef<'_>>,
    view: &LiveGranuleView,
    rows: &[u16],
    dead: &[u64; SIFT_DV_MASK_WORDS],
    remove: &mut [u16; SIFT_PREAGG_DEAD_MAX],
    nr: &mut c_int,
    insert: &mut [u16; SIFT_PREAGG_DEAD_MAX],
    ni: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(108);
        let base = StoredView::new(par.stored()).binding();
        let ri = rel_info(par.stored().index.as_ref(), false)?;
        let heap = par.vet().map_or(par.stored().heap, |vet| vet.heap);
        let mut pred = CSiftDerivedPredicate::default();
        pp_pred_ctx_begin(&*heap, ri.indpred.cast::<sift_abi::PgList>().as_ref(), &mut pred)?;
        let res = (|| -> Result<bool, SiftError> {
            let Some((mut atts, mut leaves, kinds)) = collect_pred_attrs(pred.attrs.as_ref(), base) else {
                return Ok(false);
            };
            let mut cells: Vec<CSiftCell> = vec![FromZeros::new_zeroed(); atts.len()];
            for &row in rows {
                for after in 0..=1 {
                    if after == 1 && ((dead[(row >> 6) as usize] >> (row & 63)) & 1) != 0 {
                        break;
                    }
                    let pmap = if after == 1 { LiveGranMapRef::from_offer(offer) } else { prior_patch };
                    let Some(pass) = eval_pred_row_once(
                        &mut pred,
                        base,
                        pmap,
                        view,
                        row,
                        &mut atts,
                        &mut leaves,
                        &kinds,
                        &mut cells,
                    )?
                    else {
                        return Ok(false);
                    };
                    if pass {
                        if after == 1 {
                            insert[*ni as usize] = row;
                            *ni += 1;
                        } else {
                            remove[*nr as usize] = row;
                            *nr += 1;
                        }
                    }
                }
            }
            Ok(true)
        })();
        sift_derived_predicate_end(&mut *ptr::addr_of_mut!(pred).cast());
        res
    }
}
pub(crate) fn agg_preagg_live_inner(
    par: &mut CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    baseline: Option<DvGranRef<'_>>,
    prior: Option<LiveGranMapRef<'_>>,
    mut gr: PreaggGranMut<'_>,
    base_cells: u32,
    work_cap: Option<&mut u32>,
    cr: &mut sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats,
) -> Result<Option<&'static core::ffi::CStr>, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(107);
        let prior_patch = prior;
        let or = o;
        let offer_view = or;
        let cd = &(*par.pb.pp).cube[par.pb.cube as usize];
        let mut prior = [0u64; SIFT_DV_MASK_WORDS];
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut changed = [0u64; SIFT_DV_MASK_WORDS];
        let mut ignored = [0u64; SIFT_DV_MASK_WORDS];
        if !live_dv_masks(baseline, o, &mut prior, &mut dead)? {
            return Ok(Some(SLUG_ROW_LIMIT));
        }
        live_changed_rows(par.stored_view(), LiveGranMapRef::from_offer(offer_view), &mut changed, &mut ignored);
        if prior_patch.is_some() {
            let mut prior_ign = [0u64; SIFT_DV_MASK_WORDS];
            live_changed_rows(par.stored_view(), prior_patch, &mut changed, &mut prior_ign);
        }
        let Some(gd_ref) = offer_view.gd() else {
            return Ok(Some(SLUG_ROW_LIMIT));
        };
        let gd_nrows = u32::from(gd_ref.nrows);
        let gd_data_len = gd_ref.data_len as usize;
        let mut rows = [0u16; SIFT_PREAGG_DEAD_MAX];
        let collect_res = if prior_patch.is_none() {
            collect_live_delta_masks(&prior, &dead, &changed, Some(&ignored), gd_nrows as usize, &mut rows, None)
                .map(|(nn, aa, ign)| (nn as u16, aa as u16, ign))
        } else {
            collect_live_delta_with_prior(&prior, &dead, &changed, &ignored, gd_nrows as usize, &mut rows, |r| {
                live_row_changed(par.stored_view(), LiveGranMapRef::from_offer(or), prior_patch, r)
            })
        };
        let (n, add) = match collect_res {
            Ok((nn, aa, ign)) => {
                cr.ignored += ign;
                (nn, aa)
            }
            Err(1) => return Ok(Some(SLUG_BASELINE_UNAVAIL)),
            Err(_) => return Ok(Some(SLUG_ROW_LIMIT)),
        };
        if n == 0 {
            return Ok(None);
        }
        let max_total =
            if work_cap.is_some() { (SIFT_PREAGG_DEAD_MAX as u64) * 8 } else { SIFT_PREAGG_DEAD_MAX as u64 };
        if !sift_preagg_delta_ok(gd_nrows, n) || cr.updates + cr.deletes + u64::from(n) > max_total {
            return Ok(Some(SLUG_ROW_LIMIT));
        }
        let mut reads = par.pb.reads;
        for j in 0..(&*par.spec).calls.len() {
            if opt_slice(par.pb.agg, j + 1)[j].src == ASRC_HLL {
                reads.sketches = true;
            }
        }
        if let Some(code) = check_live_cube_supported(
            par.stored.live,
            or.is_remapped(),
            par.pb.has_cond_stream,
            cd.nsketches,
            reads.sketches,
            cd.flags,
            cd.ndistinct,
            &cd.dim_kind[..(cd.ndims as usize)],
        ) {
            return Ok(if code == 1 { Some(SLUG_UNSUPPORTED_CUBE) } else { Some(SLUG_UNSUPPORTED_DIM) });
        }
        let mut cell_dicts = CellDicts::new();
        cell_dicts.bind(cd, &par.pb.dict, &mut reads);
        let masks = 4 * size_of::<[u64; SIFT_DV_MASK_WORDS]>() + 2 * size_of::<[u16; SIFT_PREAGG_DEAD_MAX]>();
        let limit = pg_env().work_mem_bytes;
        let csize = cd.cell_size();
        let mut patch_bytes = 0usize;
        let mut map = or.record().patch.cast::<CLiveGranMap>();
        while let Some(mr) = map.as_ref() {
            patch_bytes += size_of::<CLiveGranMap>() + (mr.npatches as usize) * size_of::<CLivePatch>();
            map = mr.under;
        }
        let wcap_ok = work_cap.as_deref().is_some_and(|cap| *cap >= gr.ncells + u32::from(add));
        let (bytes, reserve) = compute_live_overlay_reserve(
            masks,
            pg_mcxt_mem(&*par.gcx.cast()),
            gd_data_len,
            gr.ncells,
            add,
            csize,
            wcap_ok,
            gr.dist.cap as usize,
            cd.cell_ndist(),
            n,
            cd.ndims as usize,
            cd.nmeasures as usize,
            cd.ndistinct as usize,
            patch_bytes,
        );
        if reserve > limit || bytes > PG_MAX_ALLOC_SIZE {
            return Ok(Some(SLUG_MEM_LIMIT));
        }
        let partial = rel_info(par.stored.index.as_ref(), false)?.has_pred;
        let view = live_open_view(o, cd, &par.pb.reads, if partial { par.stored.inputs.as_ref() } else { None })?;
        let mut remove_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
        let mut insert_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
        let (mut nr, mut ni) = (0, 0);
        let remove_ptr: *const u16;
        if partial {
            let par_view = crate::views::ParView::from_ref(par);
            if !eval_predicate_rows(
                &par_view,
                &offer_view,
                prior_patch,
                &view,
                &rows[..usize::from(n)],
                &dead,
                &mut remove_buf,
                &mut nr,
                &mut insert_buf,
                &mut ni,
            )? {
                return Ok(Some(SLUG_UNSUPPORTED_PRED));
            }
            remove_ptr = remove_buf.as_ptr();
        } else {
            nr = c_int::from(n);
            remove_ptr = rows.as_ptr();
            ni = filter_non_dead_rows(&rows[..usize::from(n)], &dead, &mut insert_buf) as i32;
        }
        let mut peak = 0usize;
        reads.prior_patch = prior_patch.map_or(ptr::null(), |v| ptr::from_ref(v.raw())).cast();
        reads.peak_bytes = &mut peak;
        let mut apply_step = |mut target: PreaggGranMut<'_>,
                              cap_io: &mut u32|
         -> Result<Option<&'static core::ffi::CStr>, SiftError> {
            sift_pg_pp_note_stat(110);
            if nr > 0 {
                let all_cells = target.ncells;
                target.ncells = base_cells;
                let ok = pp_preagg_v2_subtract(
                    cd,
                    target.raw(),
                    view.raw(),
                    &*remove_ptr,
                    nr as u64,
                    ptr::from_ref(&reads) as usize as u64,
                )?;
                if !ok {
                    return Ok(if reads.minmax != 0 { Some(SLUG_EXTREMUM_INVAL) } else { Some(SLUG_UNSUBTRACTABLE) });
                }
                target.ncells = all_cells;
                peak = peak.max(pg_mcxt_mem(&*par.gcx.cast()));
                if masks + peak > limit {
                    return Ok(Some(SLUG_MEM_LIMIT));
                }
            }
            if ni > 0 {
                if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
                    let mut ccap = if *cap_io > 0 { *cap_io } else { target.ncells };
                    for &irow in insert_buf.iter().take(ni as usize) {
                        if !sift_r3_rs_preagg_elem_live_replay_row(
                            o,
                            &view,
                            cd,
                            &mut par.pb.dict,
                            par.pcx.as_ref(),
                            reads.dist,
                            target.reborrow(),
                            &mut ccap,
                            irow,
                        )? {
                            return Ok(Some(SLUG_UNSUPPORTED_PATCH));
                        }
                    }
                    *cap_io = ccap;
                } else {
                    for &irow in insert_buf.iter().take(ni as usize) {
                        if !append_live_row(par, or, &view, cd, &reads, target.reborrow(), irow)? {
                            return Ok(Some(SLUG_UNSUPPORTED_PATCH));
                        }
                    }
                }
                peak = peak.max(pg_mcxt_mem(&*par.gcx.cast()));
                if masks + peak > limit {
                    return Ok(Some(SLUG_MEM_LIMIT));
                }
            }
            Ok(None)
        };
        let reason: Option<&'static core::ffi::CStr>;
        if let Some(work_cap) = work_cap {
            let need = gr.ncells + (ni as u32);
            if *work_cap == 0 {
                let ncap = need.max(gr.ncells + 64);
                let copy = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), (ncap as usize) * csize, 8, false)?
                    .cast::<c_void>();

                sift_pg_base::guard::copy_opt(gr.cells, copy, (gr.ncells as usize) * csize);
                let mut dist = SiftPartBuf::default();
                if gr.dist.len > 0 {
                    pg_try(|eb| {
                        sift_r3_part_buf_append(
                            &mut *ptr::addr_of_mut!(dist).cast(),
                            opt_slice(gr.dist.data.cast::<u8>(), gr.dist.len as usize),
                            &mut *eb,
                        )
                    })?;
                }
                gr.cells = copy;
                gr.dist = dist;
                *work_cap = ncap;
            } else if need > *work_cap {
                let ncap = need.max((*work_cap) * 2);
                let grown = repalloc_checked(gr.cells.cast(), (ncap as usize) * csize)?.cast::<c_void>();

                gr.cells = grown;
                *work_cap = ncap;
            }
            let mut ccap = *work_cap;
            reason = apply_step(gr.reborrow(), &mut ccap)?;
            if ccap > *work_cap {
                *work_cap = ccap;
            }
        } else {
            let mut work = *gr;
            work.cells = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), bytes, 8, false)?.cast();

            sift_pg_base::guard::copy_opt(gr.cells, work.cells, (gr.ncells as usize) * csize);
            work.dist = SiftPartBuf::default();
            if gr.dist.len > 0 {
                pg_try(|eb| {
                    sift_r3_part_buf_append(
                        &mut *ptr::addr_of_mut!(work.dist).cast(),
                        opt_slice(gr.dist.data.cast::<u8>(), gr.dist.len as usize),
                        &mut *eb,
                    )
                })?;
            }
            let mut ccap = gr.ncells + u32::from(add);
            reason = apply_step(PreaggGranMut::new(&mut work), &mut ccap)?;
            if reason.is_none() {
                *gr = work;
            }
        }
        cr.peak = cr.peak.max((masks + peak) as u64);
        if reason.is_some() {
            return Ok(reason);
        }
        cr.updates += u64::from(add);
        cr.deletes += u64::from(n - add);
        cr.granules += 1;
        Ok(None)
    }
}
pub(super) fn live_filter_pred_dead(
    stored: Option<StoredView<'_>>,
    o: &GranuleOffer<'_>,
    pmap: Option<LiveGranMapRef<'_>>,
    rows: &mut [u16],
    np: &mut u16,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(sr) = stored else {
            return Ok(true);
        };
        let ri = rel_info(sr.index.as_ref(), false)?;
        if ri.indpred.is_null() {
            return Ok(true);
        }
        if !sr.live || sr.heap.is_null() || sr.binding.store.is_null() {
            return Ok(false);
        }
        let base = sr.binding();
        let mut pred = CSiftDerivedPredicate::default();
        pp_pred_ctx_begin(&*sr.heap, ri.indpred.cast::<sift_abi::PgList>().as_ref(), &mut pred)?;
        let res = (|| -> Result<Option<u16>, SiftError> {
            let (ncols, _) = part_hdr_dims(&*o.record().part.cast());
            let want = pg_alloc_cur(ncols as usize, true)?.cast::<bool>();
            let Some((mut atts, mut leaves, kinds)) = collect_pred_attrs(pred.attrs.as_ref(), base)
                .filter(|(_, l, _)| l.iter().all(|&lf| (lf as u32) < ncols))
            else {
                return Ok(None);
            };
            for &lf in &leaves {
                opt_slice_mut(want, lf as usize + 1)[lf as usize] = true;
            }
            let view = LiveGranuleView::from_opened(pp_agg_correction_view(o, opt_slice(want, ncols as usize))?);
            let mut cells: Vec<CSiftCell> = vec![FromZeros::new_zeroed(); atts.len()];
            let mut kept = 0u16;
            for i in 0..usize::from(*np) {
                let row = rows[i];
                let Some(pass) =
                    eval_pred_row_once(&mut pred, base, pmap, &view, row, &mut atts, &mut leaves, &kinds, &mut cells)?
                else {
                    return Ok(None);
                };
                if pass {
                    rows[usize::from(kept)] = row;
                    kept += 1;
                }
            }
            Ok(Some(kept))
        })();
        sift_derived_predicate_end(&mut *ptr::addr_of_mut!(pred).cast());
        if let Some(kept) = res? {
            *np = kept;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
