use super::elem::append_live_row;
use super::{
    ASRC_HLL, CLiveDeltaStats, CLiveGran, CLiveGranMap, CLivePartBuf, CLivePatch, CLivePreagg,
    CellDicts, FIRST_LOW_INVALID_HEAP_ATT, SIFT_DV_MASK_WORDS, SIFT_PREAGG_DEAD_MAX,
    SLUG_BASELINE_UNAVAIL, SLUG_EXTREMUM_INVAL, SLUG_MEM_LIMIT, SLUG_ROW_LIMIT,
    SLUG_UNSUBTRACTABLE, SLUG_UNSUPPORTED_CUBE, SLUG_UNSUPPORTED_DIM, SLUG_UNSUPPORTED_PATCH,
    SLUG_UNSUPPORTED_PRED, live_cell_from, live_changed_rows, live_dv_masks, live_open_view,
    live_row_changed, store_attr_leaves,
};
use crate::abi_readers::part_hdr_dims;
use crate::common::{PG_MAX_ALLOC_SIZE, host_alloc_in, host_realloc_ptr};
use crate::preagg::core::abi::{
    CSiftAggPreagg, CSiftDerivedPredicate, CSiftF2StoreView, CSiftPreaggStored,
};
use crate::preagg::core::host::{
    has_err, pg_alloc_cur, pg_bms_next, pg_env, pg_mcxt_mem, pg_rel_info, sift_pg_pp_call_c,
    sift_pg_pp_note_stat, sift_pg_pp_pred_ctx_op, sift_preagg_delta_ok,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live_elem::sift_r3_rs_preagg_elem_live_replay_row;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::preagg::live_engine::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_PCUBE_ELEMENTS, check_live_cube_supported,
    collect_live_delta_with_prior, compute_live_overlay_reserve, filter_non_dead_rows,
};
use sift_f2_agg::preagg::plan_live::collect_live_delta_masks;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::v4_api::sift_derived_predicate_end;
use sift_pg_f2_storage::storage::abi::granule_gp::sift_r3_part_buf_append;
unsafe fn collect_pred_attrs(
    attrs: *const sift_abi::PgBitmapset,
    base: &crate::preagg::core::abi::CSiftDerivedBase,
    int_only_ncols: Option<(u32, *mut bool)>,
) -> Option<(Vec<c_int>, Vec<c_int>, Vec<u32>)> {
    unsafe {
        let store = base.store.cast::<CSiftF2StoreView>();
        let (mut atts, mut leaves, mut kinds) = (Vec::new(), Vec::new(), Vec::new());
        let mut bit = -1;
        loop {
            bit = pg_bms_next(attrs, bit);
            if bit < 0 {
                break;
            }
            let att = bit + FIRST_LOW_INVALID_HEAP_ATT;
            let leaf = if att > 0 && !base.leaf.is_null() {
                c_int::from(*base.leaf.add(att as usize))
            } else {
                -1
            };
            if leaf < 0 {
                return None;
            }
            let kind = *(*store).kinds.add(leaf as usize);
            let single = store_attr_leaves(store, *(*store).leaf_attno.add(leaf as usize)) == 1;
            if let Some((ncols, want)) = int_only_ncols {
                if (leaf as u32) >= ncols || kind != SIFT_CELL_INT || !single {
                    return None;
                }
                *want.add(leaf as usize) = true;
            } else if !matches!(kind, SIFT_CELL_INT | SIFT_CELL_F8 | SIFT_CELL_STR) || !single {
                return None;
            }
            atts.push(att);
            leaves.push(leaf);
            kinds.push(kind);
        }
        Some((atts, leaves, kinds))
    }
}
struct EvalPredRowOnceArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pred: &'a0 mut CSiftDerivedPredicate,
    base: &'a1 crate::preagg::core::abi::CSiftDerivedBase,
    pmap: *const CLiveGranMap,
    view: *const c_void,
    row: u16,
    atts: &'a2 [c_int],
    leaves: &'a3 [c_int],
    kinds: &'a4 [u32],
    cells: &'a5 mut [CSiftCell],
    err: *mut SiftErrBuf,
}
unsafe fn eval_pred_row_once(
    EvalPredRowOnceArgs {
        pred,
        base,
        pmap,
        view,
        row,
        atts,
        leaves,
        kinds,
        cells,
        err,
    }: EvalPredRowOnceArgs<'_, '_, '_, '_, '_, '_>,
) -> Option<bool> {
    unsafe {
        for k in 0..atts.len() {
            let kind = if kinds.is_empty() {
                SIFT_CELL_INT
            } else {
                kinds[k]
            };
            if !live_cell_from(pmap, view, leaves[k], row, kind, &mut cells[k], err) {
                return None;
            }
        }
        return_on_error!(err, None);
        let pass =
            sift_pg_pp_pred_ctx_op(crate::leaf::ops::preagg_planning::SiftPgPpPredCtxOpArgs {
                op: 1,
                heap: ptr::null_mut(),
                indpred: ptr::null_mut(),
                pred,
                base,
                cells: cells.as_ptr().cast(),
                atts: atts.as_ptr(),
                leaves: leaves.as_ptr(),
                n: atts.len() as i32,
                err: &mut *err,
            });
        if has_err(err) { None } else { Some(pass) }
    }
}
struct EvalPredicateRowsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pa: *const CSiftAggPreagg,
    o: &'a0 CSiftF2GranOffer,
    prior_patch: *const CLiveGranMap,
    view: *const c_void,
    rows: &'a1 [u16],
    dead: &'a2 [u64; SIFT_DV_MASK_WORDS],
    remove: &'a3 mut [u16; SIFT_PREAGG_DEAD_MAX],
    nr: &'a4 mut c_int,
    insert: &'a5 mut [u16; SIFT_PREAGG_DEAD_MAX],
    ni: &'a6 mut c_int,
    err: *mut SiftErrBuf,
}
unsafe fn eval_predicate_rows(
    EvalPredicateRowsArgs {
        pa,
        o,
        prior_patch,
        view,
        rows,
        dead,
        remove,
        nr,
        insert,
        ni,
        err,
    }: EvalPredicateRowsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        sift_pg_pp_note_stat(108);
        let par = &*pa;
        let base = &par.stored.binding;
        let ri = pg_rel_info(par.stored.index, false, err);
        return_on_error!(err, false);
        let mut pred = CSiftDerivedPredicate::default();
        sift_pg_pp_pred_ctx_op(crate::leaf::ops::preagg_planning::SiftPgPpPredCtxOpArgs {
            op: 0,
            heap: (*par.vet).heap,
            indpred: ri.indpred,
            pred: &mut pred,
            base,
            cells: ptr::null(),
            atts: ptr::null(),
            leaves: ptr::null(),
            n: 0,
            err: &mut *err,
        });
        return_on_error!(err, false);
        let Some((atts, leaves, kinds)) = collect_pred_attrs(pred.attrs, base, None) else {
            sift_derived_predicate_end(ptr::addr_of_mut!(pred).cast());
            return false;
        };
        let mut ok = true;
        let mut cells: Vec<CSiftCell> = vec![FromZeros::new_zeroed(); atts.len()];
        for &row in rows {
            if !ok || has_err(err) {
                break;
            }
            for after in 0..=1 {
                if after == 1 && ((dead[(row >> 6) as usize] >> (row & 63)) & 1) != 0 {
                    break;
                }
                let pmap = if after == 1 {
                    o.patch.cast::<CLiveGranMap>()
                } else {
                    prior_patch
                };
                let Some(pass) = eval_pred_row_once(EvalPredRowOnceArgs {
                    pred: &mut pred,
                    base,
                    pmap,
                    view,
                    row,
                    atts: &atts,
                    leaves: &leaves,
                    kinds: &kinds,
                    cells: &mut cells,
                    err,
                }) else {
                    ok = false;
                    break;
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
        sift_derived_predicate_end(ptr::addr_of_mut!(pred).cast());
        ok && !has_err(err)
    }
}
pub(crate) struct AggPreaggLiveInnerArgs {
    pub(crate) pa: *mut CLivePreagg,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) baseline: *const c_void,
    pub(crate) prior_patch: *const CLiveGranMap,
    pub(crate) gran: *mut CLiveGran,
    pub(crate) base_cells: u32,
    pub(crate) work_cap: *mut u32,
    pub(crate) cost: *mut CLiveDeltaStats,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn agg_preagg_live_inner(
    AggPreaggLiveInnerArgs {
        pa,
        o,
        baseline,
        prior_patch,
        gran,
        base_cells,
        work_cap,
        cost,
        err,
    }: AggPreaggLiveInnerArgs,
) -> *const c_char {
    if pa.is_null() || o.is_null() || gran.is_null() || cost.is_null() {
        return ptr::null();
    }
    unsafe {
        sift_pg_pp_note_stat(107);
        let (par, or) = (&*pa, &*o);
        let gr = &mut *gran;
        let cr = &mut *cost;
        let cd = &*par
            .pb
            .pp
            .add(40)
            .cast::<CSiftPreaggCubeDesc>()
            .add(par.pb.cube as usize);
        let mut prior = [0u64; SIFT_DV_MASK_WORDS];
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut changed = [0u64; SIFT_DV_MASK_WORDS];
        let mut ignored = [0u64; SIFT_DV_MASK_WORDS];
        if !live_dv_masks(baseline, o, prior.as_mut_ptr(), dead.as_mut_ptr(), err) || has_err(err) {
            return SLUG_ROW_LIMIT.as_ptr().cast();
        }
        live_changed_rows(
            &par.stored,
            or.patch.cast::<CLiveGranMap>(),
            &mut changed,
            &mut ignored,
        );
        if !prior_patch.is_null() {
            let mut prior_ign = [0u64; SIFT_DV_MASK_WORDS];
            live_changed_rows(&par.stored, prior_patch, &mut changed, &mut prior_ign);
        }
        let gd_nrows = u32::from((*or.gd).nrows);
        let gd_data_len = (*or.gd).data_len as usize;
        let mut rows = [0u16; SIFT_PREAGG_DEAD_MAX];
        let collect_res = if prior_patch.is_null() {
            collect_live_delta_masks(
                &prior,
                &dead,
                &changed,
                Some(&ignored),
                gd_nrows as usize,
                &mut rows,
                None,
            )
            .map(|(nn, aa, ign)| (nn as u16, aa as u16, ign))
        } else {
            collect_live_delta_with_prior(
                &prior,
                &dead,
                &changed,
                &ignored,
                gd_nrows as usize,
                &mut rows,
                |r| live_row_changed(&par.stored, or.patch.cast::<CLiveGranMap>(), prior_patch, r),
            )
        };
        let (n, add) = match collect_res {
            Ok((nn, aa, ign)) => {
                cr.ignored += ign;
                (nn, aa)
            }
            Err(1) => return SLUG_BASELINE_UNAVAIL.as_ptr().cast(),
            Err(_) => return SLUG_ROW_LIMIT.as_ptr().cast(),
        };
        if n == 0 {
            return ptr::null();
        }
        let max_total = if !work_cap.is_null() {
            (SIFT_PREAGG_DEAD_MAX as u64) * 8
        } else {
            SIFT_PREAGG_DEAD_MAX as u64
        };
        if !sift_preagg_delta_ok(gd_nrows, n) || cr.updates + cr.deletes + u64::from(n) > max_total
        {
            return SLUG_ROW_LIMIT.as_ptr().cast();
        }
        let mut reads = par.pb.reads;
        for j in 0..((*par.spec).naggs.max(0) as usize) {
            if (*par.pb.agg.add(j)).src == ASRC_HLL {
                reads.sketches = true;
            }
        }
        if let Some(code) = check_live_cube_supported(
            sift_f2_agg::preagg::live_engine::CheckLiveCubeSupportedArgs {
                stored_live: par.stored.live,
                has_phys: !or.phys.is_null(),
                has_cond_stream: par.pb.has_cond_stream,
                cd_nsketches: cd.nsketches,
                reads_sketches: reads.sketches,
                cd_flags: cd.flags,
                cd_ndistinct: cd.ndistinct,
                dim_kinds: &cd.dim_kind[..(cd.ndims as usize)],
            },
        ) {
            return if code == 1 {
                SLUG_UNSUPPORTED_CUBE.as_ptr().cast()
            } else {
                SLUG_UNSUPPORTED_DIM.as_ptr().cast()
            };
        }
        let mut cell_dicts = CellDicts::new();
        cell_dicts.bind(cd, par.pb.dict.as_ptr(), &mut reads);
        let masks = 4 * size_of::<[u64; SIFT_DV_MASK_WORDS]>()
            + 2 * size_of::<[u16; SIFT_PREAGG_DEAD_MAX]>();
        let limit = pg_env().work_mem_bytes;
        let csize = cd.cell_size();
        let mut patch_bytes = 0usize;
        let mut map = or.patch.cast::<CLiveGranMap>();
        while !map.is_null() {
            patch_bytes +=
                size_of::<CLiveGranMap>() + ((*map).npatches as usize) * size_of::<CLivePatch>();
            map = (*map).under;
        }
        let wcap_ok = !work_cap.is_null() && *work_cap >= gr.ncells + u32::from(add);
        let (bytes, reserve) = compute_live_overlay_reserve(
            sift_f2_agg::preagg::live_engine::ComputeLiveOverlayReserveArgs {
                masks_bytes: masks,
                gcx_alloc: pg_mcxt_mem(par.gcx.cast()),
                gd_data_len,
                gran_ncells: gr.ncells,
                add,
                cell_size: csize,
                work_cap_sufficient: wcap_ok,
                dist_cap: gr.dist.cap as usize,
                cell_ndist: cd.cell_ndist(),
                n_rows: n,
                ndims: cd.ndims as usize,
                nmeasures: cd.nmeasures as usize,
                ndistinct: cd.ndistinct as usize,
                patch_map_bytes: patch_bytes,
            },
        );
        if reserve > limit || bytes > PG_MAX_ALLOC_SIZE {
            return SLUG_MEM_LIMIT.as_ptr().cast();
        }
        let partial = pg_rel_info(par.stored.index, false, err).has_pred;
        return_on_error!(err, ptr::null());
        let mut view_buf = [0u64; 32];
        live_open_view(
            o,
            cd,
            &par.pb.reads,
            if partial {
                par.stored.inputs
            } else {
                ptr::null()
            },
            view_buf.as_mut_ptr().cast(),
            err,
        );
        return_on_error!(err, ptr::null());
        let mut remove_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
        let mut insert_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
        let mut nr: c_int = 0;
        let mut ni: c_int = 0;
        let remove_ptr: *const u16;
        if partial {
            if !eval_predicate_rows(EvalPredicateRowsArgs {
                pa: pa.cast(),
                o: &*(o),
                prior_patch,
                view: view_buf.as_ptr().cast(),
                rows: &rows[..usize::from(n)],
                dead: &dead,
                remove: &mut remove_buf,
                nr: &mut nr,
                insert: &mut insert_buf,
                ni: &mut ni,
                err,
            }) || has_err(err)
            {
                return if has_err(err) {
                    ptr::null()
                } else {
                    SLUG_UNSUPPORTED_PRED.as_ptr().cast()
                };
            }
            remove_ptr = remove_buf.as_ptr();
        } else {
            nr = c_int::from(n);
            remove_ptr = rows.as_ptr();
            ni = filter_non_dead_rows(&rows[..usize::from(n)], &dead, &mut insert_buf) as i32;
        }
        let mut peak = 0usize;
        reads.prior_patch = prior_patch;
        reads.peak_bytes = &mut peak;
        let mut apply_step =
            |target: &mut CLiveGran, cap_io: &mut u32, errp: *mut SiftErrBuf| -> *const c_char {
                sift_pg_pp_note_stat(110);
                if nr > 0 {
                    let all_cells = target.ncells;
                    target.ncells = base_cells;
                    let ok = sift_pg_pp_call_c(
                        43,
                        ptr::from_ref(cd).cast_mut().cast(),
                        ptr::from_mut(target).cast(),
                        view_buf.as_mut_ptr().cast(),
                        remove_ptr.cast_mut().cast(),
                        nr as u64,
                        crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                            u1: (ptr::from_ref(&reads).cast_mut().cast::<c_void>()) as usize as u64,
                            err: errp,
                        },
                    );
                    return_on_error!(errp, ptr::null());
                    if !ok {
                        return if reads.minmax != 0 {
                            SLUG_EXTREMUM_INVAL.as_ptr().cast()
                        } else {
                            SLUG_UNSUBTRACTABLE.as_ptr().cast()
                        };
                    }
                    target.ncells = all_cells;
                    peak = peak.max(pg_mcxt_mem(par.gcx.cast()));
                    if masks + peak > limit {
                        return SLUG_MEM_LIMIT.as_ptr().cast();
                    }
                }
                if ni > 0 {
                    if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
                        let mut ccap = if *cap_io > 0 { *cap_io } else { target.ncells };
                        for &irow in insert_buf.iter().take(ni as usize) {
                            let mut ok = false;
                            sift_r3_rs_preagg_elem_live_replay_row(
                                crate::preagg::live_elem::SiftR3RsPreaggElemLiveReplayRowArgs {
                                    o,
                                    v: view_buf.as_ptr().cast(),
                                    cd_ptr: ptr::from_ref(cd),
                                    dicts: par.pb.dict.as_ptr(),
                                    gran_ptr: ptr::from_mut(target).cast(),
                                    cell_cap: &mut ccap,
                                    row: irow,
                                    out: &mut ok,
                                    err: errp,
                                },
                            );
                            if !ok || has_err(errp) {
                                return if has_err(errp) {
                                    ptr::null()
                                } else {
                                    SLUG_UNSUPPORTED_PATCH.as_ptr().cast()
                                };
                            }
                        }
                        *cap_io = ccap;
                    } else {
                        for &irow in insert_buf.iter().take(ni as usize) {
                            if !append_live_row(crate::preagg::live::elem::AppendLiveRowArgs {
                                pa: par,
                                o: or,
                                v: view_buf.as_ptr().cast(),
                                cd,
                                reads: &reads,
                                gran: target,
                                row: irow,
                                err: errp,
                            }) || has_err(errp)
                            {
                                return if has_err(errp) {
                                    ptr::null()
                                } else {
                                    SLUG_UNSUPPORTED_PATCH.as_ptr().cast()
                                };
                            }
                        }
                    }
                    peak = peak.max(pg_mcxt_mem(par.gcx.cast()));
                    if masks + peak > limit {
                        return SLUG_MEM_LIMIT.as_ptr().cast();
                    }
                }
                ptr::null()
            };
        let reason: *const c_char;
        if !work_cap.is_null() {
            let need = gr.ncells + (ni as u32);
            if *work_cap == 0 {
                let ncap = need.max(gr.ncells + 64);
                let copy = host_alloc_in(
                    ptr::null_mut::<HostMemCtx>(),
                    (ncap as usize) * csize,
                    8,
                    false,
                )
                .cast::<u8>();
                if copy.is_null() {
                    return SLUG_MEM_LIMIT.as_ptr().cast();
                }
                ptr::copy_nonoverlapping(gr.cells, copy, (gr.ncells as usize) * csize);
                let mut dist = CLivePartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                if gr.dist.len > 0 {
                    sift_r3_part_buf_append(
                        ptr::addr_of_mut!(dist).cast(),
                        gr.dist.data.cast(),
                        gr.dist.len,
                        err,
                    );
                    return_on_error!(err, ptr::null());
                }
                gr.cells = copy;
                gr.dist = dist;
                *work_cap = ncap;
            } else if need > *work_cap {
                let ncap = need.max((*work_cap) * 2);
                let grown = host_realloc_ptr(gr.cells.cast(), (ncap as usize) * csize).cast::<u8>();
                if grown.is_null() {
                    return SLUG_MEM_LIMIT.as_ptr().cast();
                }
                gr.cells = grown;
                *work_cap = ncap;
            }
            let mut ccap = *work_cap;
            reason = apply_step(gr, &mut ccap, err);
            if ccap > *work_cap {
                *work_cap = ccap;
            }
        } else {
            let mut work = *gr;
            work.cells = host_alloc_in(ptr::null_mut::<HostMemCtx>(), bytes, 8, false).cast::<u8>();
            if work.cells.is_null() {
                return SLUG_MEM_LIMIT.as_ptr().cast();
            }
            ptr::copy_nonoverlapping(gr.cells, work.cells, (gr.ncells as usize) * csize);
            work.dist = CLivePartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            if gr.dist.len > 0 {
                sift_r3_part_buf_append(
                    ptr::addr_of_mut!(work.dist).cast(),
                    gr.dist.data.cast(),
                    gr.dist.len,
                    err,
                );
                return_on_error!(err, ptr::null());
            }
            let mut ccap = gr.ncells + u32::from(add);
            reason = apply_step(&mut work, &mut ccap, err);
            if reason.is_null() && !has_err(err) {
                *gr = work;
            }
        }
        cr.peak = cr.peak.max((masks + peak) as u64);
        if !reason.is_null() || has_err(err) {
            return reason;
        }
        cr.updates += u64::from(add);
        cr.deletes += u64::from(n - add);
        cr.granules += 1;
        ptr::null()
    }
}
pub(super) unsafe fn live_filter_pred_dead(
    stored: *const CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    rows: *mut u16,
    np: &mut u16,
    pred_ok: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if stored.is_null() {
            *pred_ok = true;
            return true;
        }
        let sr = &*stored;
        let ri = pg_rel_info(sr.index, false, err);
        if has_err(err) {
            *pred_ok = false;
            return false;
        }
        if ri.indpred.is_null() {
            *pred_ok = true;
            return true;
        }
        if !sr.live || sr.heap.is_null() || sr.binding.store.is_null() {
            *pred_ok = false;
            return false;
        }
        let base = &sr.binding;
        let mut pred = CSiftDerivedPredicate::default();
        sift_pg_pp_pred_ctx_op(crate::leaf::ops::preagg_planning::SiftPgPpPredCtxOpArgs {
            op: 0,
            heap: sr.heap,
            indpred: ri.indpred,
            pred: &mut pred,
            base,
            cells: ptr::null(),
            atts: ptr::null(),
            leaves: ptr::null(),
            n: 0,
            err: &mut *err,
        });
        if has_err(err) {
            *pred_ok = false;
            return false;
        }
        let (ncols, _) = part_hdr_dims((*o).part.cast());
        let want = pg_alloc_cur(ncols as usize, true).cast::<bool>();
        let (atts, leaves, mut ok) = match collect_pred_attrs(pred.attrs, base, Some((ncols, want)))
        {
            Some((a, l, _)) => (a, l, true),
            None => (Vec::new(), Vec::new(), false),
        };
        let mut kept = 0u16;
        if ok {
            let mut view = [0u64; 32];
            sift_pg_pp_call_c(
                6,
                o.cast_mut().cast(),
                want.cast(),
                view.as_mut_ptr().cast(),
                ptr::null_mut(),
                0,
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs { u1: 0, err },
            );
            let mut cells: Vec<CSiftCell> = vec![FromZeros::new_zeroed(); atts.len()];
            let n = usize::from(*np);
            for i in 0..n {
                if has_err(err) {
                    ok = false;
                    break;
                }
                let row = *rows.add(i);
                let Some(pass) = eval_pred_row_once(EvalPredRowOnceArgs {
                    pred: &mut pred,
                    base,
                    pmap: (*o).patch.cast::<CLiveGranMap>(),
                    view: view.as_ptr().cast(),
                    row,
                    atts: &atts,
                    leaves: &leaves,
                    kinds: &[],
                    cells: &mut cells,
                    err,
                }) else {
                    ok = false;
                    break;
                };
                if pass {
                    *rows.add(usize::from(kept)) = row;
                    kept += 1;
                }
            }
        }
        sift_derived_predicate_end(ptr::addr_of_mut!(pred).cast());
        if ok && !has_err(err) {
            *np = kept;
            *pred_ok = true;
            true
        } else {
            *pred_ok = false;
            false
        }
    }
}
