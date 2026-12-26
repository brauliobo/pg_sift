//! Two-level preagg derived/stored cube binding, payload binding, and month/day combination.

use super::derived::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_f2_agg::two_preagg::derived_bind::{
    BindAggItem, BindDimsInput, NnCheckCubeCand, bind_derived_agg_item, bind_derived_dims,
};

use crate::f2::agg::common::err_failed;
use crate::f2::agg::preagg::dist::{
    sift_agg_preagg_bind_dist_attr, sift_agg_preagg_dist_score, sift_agg_preagg_elem_bind_cube,
    sift_agg_preagg_elem_bind_fdims, sift_agg_preagg_elem_bind_init,
    sift_agg_preagg_pred_bind_alloc, sift_agg_preagg_row_dim_leaf,
};
use crate::f2::agg::preagg::elem::{
    sift_agg_preagg_bind_nullflag_preds, sift_agg_preagg_dim_dicts, sift_agg_preagg_fn_map,
    sift_agg_preagg_range_month_aligned,
};
use crate::f2::agg::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS,
};
use crate::f2::agg::source::qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use crate::f2::agg::two::core::abi::{
    CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPartBind, CTwoPreaggCtx, TWO_COLOP_ISNULL,
    TWO_COLOP_NOTNULL, TWO_DIST_SRC_NONE, TWO_MAX_CUBES, TWO_MAX_MEAS, TWO_SAGG_C_TEXT,
    TWO_XELEM_COLS, agg_class, fallback_work, offer_leaf, physical_cost,
};
use crate::f2::agg::two::core::comp::{two_preagg_bind_ext_part, two_preagg_compile_bin_mask};
use crate::f2::agg::two::core::pg::{
    sift_f2d_granule_rows, sift_f2pg_two_cube_skipped_grans, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_part_cube_stats, sift_f2pg_two_stored_residual,
};
use crate::f2::agg::two::core::spine::two_preagg_bind_jexpr_part;
use crate::f2::preagg::derived_abi::SiftDerivedRecord;
use crate::f2::preagg::lookup_deps::SiftDerivedListPart;
use crate::f2::storage::preagg::v2_wire::CPreaggPart;
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_MINMAX,
    STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG, STWO_AGG_FACT_AVG, STWO_AGG_FACT_NONNULL,
};

unsafe fn add_derived_cube(ctx: &mut CTwoPreaggCtx, cube: &CTwoPartBind, err: *mut SiftErrBuf) {
    // SAFETY: `ctx.pcx` is active current memory context when called from `bind_cubes`.
    unsafe {
        let bind =
            sift_f2pg_two_mcxt_alloc(ptr::null_mut(), size_of::<CTwoPartBind>(), 0, false, err)
                .cast::<CTwoPartBind>();
        if bind.is_null() || err_failed(err) {
            return;
        }
        let mut at = &raw mut ctx.derived_cubes;
        while !(*at).is_null() && !two_part_bind_worse(&**at, cube) {
            at = &raw mut (**at).next;
        }
        *bind = *cube;
        (*bind).next = *at;
        *at = bind;
    }
}

unsafe fn bind_dims(
    ctx: &CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    pp: *const CPreaggPart,
    cd: *const CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
    nf_covered: &mut c_int,
) -> bool {
    *nf_covered = 0;
    // SAFETY: `ctx`, `o`, `cd` are valid.
    unsafe {
        let is_map = sift_agg_preagg_fn_map((*(*ctx.inner_spec).ext).elem.r#fn);
        let cdr = &*cd;
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let mut dim_is_row = [false; SIFT_PREAGG_MAX_DIMS];
        for d in 0..nd {
            dim_is_row[d] = sift_agg_preagg_row_dim_leaf(o, cdr.dim_leaf[d]);
        }
        let nc = if pp.is_null() {
            0
        } else {
            ((*pp).hdr.ncubes as usize).min(TWO_MAX_CUBES)
        };
        let mut cands = Vec::with_capacity(nc);
        for k in 0..nc {
            let mut st = CSiftPreaggCubeStats::default();
            sift_f2pg_two_part_cube_stats(pp, k as c_int, &mut st);
            let c = &*(&(*pp).cube[k] as *const _ as *const CSiftPreaggCubeDesc);
            let cnd = usize::from(c.ndims).min(SIFT_PREAGG_MAX_DIMS);
            cands.push(NnCheckCubeCand {
                flags: c.flags,
                has_bytes: st.bytes > 0,
                dim_leaves: &c.dim_leaf[..cnd],
            });
        }
        let nel = (*ctx.u).nel.clamp(0, TWO_XELEM_COLS as c_int) as usize;
        let mut elem_leaves = [0i32; TWO_XELEM_COLS];
        let mut elem_vtypes = [0u32; TWO_XELEM_COLS];
        for c in 0..nel {
            elem_leaves[c] = sift_derived_list_elem_leaf(ctx.u, ctx.ext, o, pb.derived, c as c_int);
            elem_vtypes[c] = ctx.ev[c].r#type;
        }
        let ext_opt = if ctx.ext.is_null() {
            None
        } else {
            Some(&*ctx.ext)
        };
        let inp = BindDimsInput {
            is_map,
            cd_flags: cdr.flags,
            dim_leaves: &cdr.dim_leaf[..nd],
            dim_kinds: &cdr.dim_kind[..nd],
            dim_is_row_leaf: &dim_is_row[..nd],
            inner_elem_dims: (*ctx.plan).inner_elem_dims,
            elem_where_cols: ext_opt.map_or(0, |e| e.elem_where_cols),
            mapped_elem_where_cols: ext_opt.map_or(0, |e| e.mapped_elem_where_cols),
            mapped_notnull_elem_mask: ext_opt.map_or(0, |e| e.mapped_notnull_elem_mask),
            mapped_null_elem_mask: ext_opt.map_or(0, |e| e.mapped_null_elem_mask),
            elem_where_multi_cols: ext_opt.map_or(0, |e| e.elem_where_multi_cols),
            mapped_elem_multi_in_cols: ext_opt.map_or(0, |e| e.mapped_elem_multi_in_cols),
            eev_cols: ctx.eev_cols,
            elem_leaves: &elem_leaves[..nel],
            elem_vtypes: &elem_vtypes[..nel],
        };
        let part_flags = if pp.is_null() { 0 } else { (*pp).hdr.flags };
        let Some(res) = bind_derived_dims(&inp, part_flags, &cands, &mut pb.cdim[..nel]) else {
            return false;
        };
        pb.key_dim = res.key_dim;
        pb.elem_only = res.elem_only;
        pb.is_list = res.is_list;
        pb.reads_lookup = res.reads_lookup;
        pb.gran_nn_mask = res.gran_nn_mask;
        pb.nn_check_cube = res.nn_check_cube;
        pb.nn_check_dim_mask = res.nn_check_dim_mask;
        sift_agg_preagg_bind_nullflag_preds(
            o,
            cd,
            (*ctx.u).ps.pred,
            (*ctx.u).ps.npred,
            res.nf_dim,
            &mut pb.pbind,
            nf_covered,
        );
        pb.pbind.nf_dim < 0 || pb.pbind.nf_want != 2
    }
}

unsafe fn bind_aggs(
    ctx: &CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    dict: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
) -> bool {
    // SAFETY: `ctx`, `o`, `dict`, `cd` are valid.
    unsafe {
        let e = &(*(*ctx.inner_spec).ext).elem;
        let fact_agg_blocked = pb.elem_only
            || (!ctx.ext.is_null()
                && ((((*ctx.ext).mapped_notnull_elem_mask & !pb.gran_nn_mask)
                    | (*ctx.ext).mapped_null_elem_mask)
                    & !(*ctx.plan).inner_elem_dims)
                    != 0);
        pb.has_dist = false;
        let cdr = &*cd;
        let nm = usize::from(cdr.nmeasures).min(TWO_MAX_MEAS);
        let nel = (*ctx.u).nel.clamp(0, TWO_XELEM_COLS as c_int) as usize;
        let naggs = (*ctx.plan).naggs.max(0) as usize;
        for j in 0..naggs {
            let am = &(*ctx.plan).agg[j];
            let oa = &*(*ctx.outer_spec).agg.add(j);
            let src = am.src as u8;
            let needs_meas = matches!(
                src,
                STWO_AGG_FACT_NONNULL
                    | STWO_AGG_ELEM_CNT_COL
                    | STWO_AGG_FACT_AVG
                    | STWO_AGG_ELEM_SUM
                    | STWO_AGG_ELEM_SUM_AVG
                    | STWO_AGG_ELEM_MINMAX
            );
            let needs_bin = src == STWO_AGG_BIN_COUNT || (src == STWO_AGG_DIST_ATTR && am.has_bin);
            let mut compiled_mask = 63u8;
            let compiled_ok = needs_bin
                && two_preagg_compile_bin_mask(
                    cdr,
                    &*(&raw const am.bin).cast(),
                    &mut compiled_mask,
                );
            let item = BindAggItem {
                src,
                outer_kind: oa.kind,
                arg_cls: agg_class(oa.arg.typid),
                ecol: am.ecol,
                agg_fclause: if ctx.ext.is_null() {
                    0
                } else {
                    (*ctx.ext).agg_fclause[j]
                },
                meas_phys_leaf: if needs_meas {
                    offer_leaf(o, e.col_leaf[am.ecol as usize])
                } else {
                    -1
                },
                bin_phys_leaf: if needs_bin {
                    offer_leaf(o, e.col_leaf[am.bin.ecol as usize])
                } else {
                    -1
                },
                has_bin: am.has_bin,
                map_only_bin: am.map_only_bin,
                compiled_bin_ok: compiled_ok,
                compiled_bin_mask: compiled_mask,
            };
            pb.dist_mode[j] = TWO_DIST_SRC_NONE;
            pb.dist[j] = -1;
            pb.dist_str[j] = false;
            let Some((meas, bmask)) = bind_derived_agg_item(
                &item,
                fact_agg_blocked,
                pb.elem_only,
                pb.is_list,
                pb.comp_cube,
                pb.enum_used,
                pb.nn_meas,
                cdr.bin_meas,
                &pb.cdim[..nel],
                &cdr.meas_leaf[..nm],
                &cdr.meas_kind[..nm],
            ) else {
                return false;
            };
            pb.meas[j] = meas;
            pb.bin_mask[j] = bmask;
            if src == STWO_AGG_DIST_ATTR {
                let slot = *(*(*ctx.u).pipe).key_slot.add(am.inner_key as usize);
                let is_str = agg_class(oa.arg.typid) == TWO_SAGG_C_TEXT;
                if slot < 0 || slot >= (*ctx.u).ncols {
                    return false;
                }
                let uc = &*(*ctx.u).cols.add(slot as usize);
                let leaf = offer_leaf(o, uc.leaf);
                let col_zone_ok = !uc.month && !uc.json && !uc.member && uc.mask == 0 && !uc.jtype;
                if !sift_agg_preagg_bind_dist_attr(
                    dict,
                    cd,
                    uc.leaf,
                    leaf,
                    is_str,
                    col_zone_ok,
                    !(am.has_bin && pb.is_list),
                    pb.ddict.as_mut_ptr(),
                    &mut pb.dist_mode[j],
                    &mut pb.dist[j],
                ) {
                    return false;
                }
                pb.dist_str[j] = is_str;
                pb.has_dist = true;
            }
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn bind_cubes(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    dict: *const CSiftF2GranOffer,
    pp: *const CPreaggPart,
    derived: *mut SiftDerivedListPart,
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> bool {
    if pp.is_null() {
        return false;
    }
    // SAFETY: `ctx`, `o`, `dict`, `pp` are valid.
    unsafe {
        let offer = &*o;
        let rdim = if ctx.range_dim >= 0 {
            (*(*ctx.u).pipe).dim[ctx.range_dim as usize].cast::<c_void>()
        } else {
            ptr::null()
        };
        let spec = if !stored.is_null() {
            sift_f2pg_two_stored_residual(stored, ctx.inner_spec, err)
        } else {
            ctx.inner_spec
        };
        if err_failed(err) {
            return false;
        }
        let mut implied: *mut c_void = ptr::null_mut();
        if !stored.is_null() {
            let _ = sift_r3_rs_preagg_stored_implied_preds(
                stored.cast::<c_void>(),
                offer.rel,
                offer.schema.cast::<c_void>(),
                (*ctx.u).ps.pred.cast::<c_void>(),
                (*ctx.u).ps.npred,
                &mut implied,
                err,
            );
            if err_failed(err) {
                return false;
            }
        }
        let mut eb = core::mem::zeroed();
        if !sift_agg_preagg_elem_bind_init(
            &mut eb,
            spec.cast::<c_void>(),
            o,
            rdim,
            ctx.range_leaf,
            (*ctx.u).ps.npred,
        ) {
            return false;
        }
        let npred = (*ctx.u).ps.npred;
        let mut n_nf_preds = 0i32;
        for k in 0..(npred.max(0) as usize) {
            let op = (*(*ctx.u).ps.pred.add(k)).op;
            if op == TWO_COLOP_ISNULL || op == TWO_COLOP_NOTNULL {
                n_nf_preds += 1;
            }
        }
        let ppr = &*pp;
        let ng = f64::from(ppr.hdr.ngranules).max(1.0);
        let gran_rows = sift_f2d_granule_rows() as f64;
        let mut schema_ok = false;
        for k in 0..(ppr.hdr.ncubes as usize) {
            let cd = &ppr.cube[k] as *const _ as *const CSiftPreaggCubeDesc;
            let mut st = CSiftPreaggCubeStats::default();
            sift_f2pg_two_part_cube_stats(pp, k as c_int, &mut st);
            if st.bytes == 0 {
                continue;
            }
            let mut cand: CTwoPartBind = core::mem::zeroed();
            cand.pp = pp;
            cand.derived = derived;
            cand.stored = stored;
            cand.record = record;
            cand.eb = eb;
            cand.pbind.implied = implied.cast::<c_void>();
            sift_agg_preagg_pred_bind_alloc(&mut cand.pbind, npred, false);
            cand.pbind.exc = ctx.pb.pbind.exc;
            cand.pbind.nexc = ctx.pb.pbind.nexc;
            cand.eb.pred_dim = sift_f2pg_two_mcxt_alloc(
                ptr::null_mut(),
                (npred.max(1) as usize) * size_of::<c_int>(),
                0,
                false,
                err,
            )
            .cast::<c_int>();
            if cand.eb.pred_dim.is_null() || err_failed(err) {
                return false;
            }
            let mut nf_covered = 0;
            let mut fb = 0;
            if !bind_dims(ctx, o, pp, cd, &mut cand, &mut nf_covered) {
                continue;
            }
            cand.eb.range_day_only =
                ctx.range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim);
            cand.eb.cal_stride = ctx.cal_stride;
            cand.eb.cal_typid = ctx.cal_typid;
            cand.eb.cal_date_source = ctx.cal_date_source;
            sift_agg_preagg_elem_bind_cube(
                o,
                cd,
                (*ctx.u).ps.pred,
                npred,
                &mut cand.pbind,
                ctx.range_leaf,
                ctx.month_leaf,
                &mut cand.eb,
                &mut fb,
            );
            if !sift_agg_preagg_elem_bind_fdims(o, cd, ctx.fdims.as_ptr(), ctx.nfdims, &mut cand.eb)
            {
                continue;
            }
            if !two_preagg_bind_ext_part(ctx, o, cd, &mut cand, &mut fb, err)
                || err_failed(err)
                || !two_preagg_bind_jexpr_part(ctx, o, cd, &mut cand, &mut fb)
            {
                if err_failed(err) {
                    return false;
                }
                continue;
            }
            cand.cov_miss = (n_nf_preds - nf_covered) + c_int::from(cand.elem_only) + fb;
            let uncov = if !stored.is_null() || !derived.is_null() {
                0.0
            } else {
                let sk = sift_f2pg_two_cube_skipped_grans(offer.rel, pp, k as c_int, err);
                if err_failed(err) {
                    return false;
                }
                (f64::from(sk) / ng) * gran_rows
            };
            let fbw = fallback_work(n_nf_preds - nf_covered, cand.elem_only, fb, gran_rows);
            cand.score = physical_cost(
                (st.bytes as f64) / ng,
                st.est_cells / ng,
                uncov,
                0.0,
                fbw,
                st.cell_size,
                st.ndims,
            );
            if (derived.is_null() && two_part_bind_worse(&cand, &ctx.pb))
                || !bind_aggs(ctx, offer, dict, cd, &mut cand)
            {
                continue;
            }
            schema_ok = true;
            let dscore = sift_agg_preagg_dist_score(cand.dist_mode.as_ptr(), (*ctx.plan).naggs);
            cand.score += fallback_work(0, false, dscore, gran_rows);
            if (derived.is_null() && two_part_bind_worse(&cand, &ctx.pb))
                || !sift_agg_preagg_dim_dicts(
                    dict,
                    cd,
                    cand.dict.as_mut_ptr(),
                    derived.cast::<c_void>(),
                )
            {
                continue;
            }
            cand.usable = true;
            cand.cube = k as c_int;
            cand.pbind.pred_zones = ctx.pb.pbind.pred_zones;
            cand.pbind.pred_zones_done = ctx.pb.pbind.pred_zones_done;
            if !derived.is_null() {
                add_derived_cube(ctx, &cand, err);
                if err_failed(err) {
                    return false;
                }
            } else {
                ctx.pb = cand;
            }
        }
        schema_ok
    }
}
