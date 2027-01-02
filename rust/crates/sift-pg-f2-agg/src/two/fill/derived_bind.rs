use super::derived::*;

use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::dist::{
    bind_dist_source, sift_agg_preagg_elem_bind_cube, sift_agg_preagg_elem_bind_fdims, sift_agg_preagg_elem_bind_init,
    sift_agg_preagg_pred_bind_alloc, sift_agg_preagg_row_dim_leaf,
};
use crate::preagg::elem::range::whole_months;
use crate::preagg::elem::{sift_agg_preagg_bind_nullflag_preds, sift_agg_preagg_dim_dicts, sift_agg_preagg_fn_map};
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::two::core::abi::{
    CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPartBind, CTwoPreaggCtx, TWO_COL_CMP_ISNULL, TWO_COL_CMP_NOTNULL,
    TWO_MAX_CUBES, TWO_MAX_MEAS, TWO_XELEM_COLS, agg_class, fallback_work, physical_cost,
};
use crate::two::core::comp::{two_preagg_bind_ext_part, two_preagg_compile_bin_mask};
use crate::two::core::pg::{sift_f2d_granule_rows, sift_f2pg_two_mcxt_alloc, sift_f2pg_two_part_cube_stats};
use crate::two::core::spine::two_preagg_bind_jexpr_part;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_agg::bound_agg::{BoundAgg, dist_score, dist_vtype};
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_MINMAX, STWO_AGG_ELEM_SUM,
    STWO_AGG_ELEM_SUM_AVG, STWO_AGG_FACT_AVG, STWO_AGG_FACT_NONNULL,
};
use sift_f2_agg::two_preagg::derived_bind::{
    BindAggItem, BindDimsInput, NnCheckCubeCand, bind_derived_agg_item, bind_derived_dims,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
crate::scan::pg_safe_fns! {
    add_derived_cube(ctx: &mut CTwoPreaggCtx, cube: &CTwoPartBind) -> Result<(), SiftError> => {
    {
        let bind = sift_f2pg_two_mcxt_alloc(None, size_of::<CTwoPartBind>(), 0, false)?
            .into_raw()
            .cast::<core::ffi::c_void>()
            .cast::<CTwoPartBind>();
        let Some(br) = bind.as_mut() else {
            return Ok(());
        };
        let mut at = &raw mut ctx.derived_cubes;
        loop {
            let cur_p = *at;
            let Some(cur) = cur_p.as_mut() else {
                break;
            };
            if two_part_bind_worse(cur, cube) {
                break;
            }
            at = &raw mut cur.next;
        }
        *br = *cube;
        br.next = *at;
        *at = bind;
        Ok(())
    }
    };
}
fn bind_dims(
    ctx: &CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    pp: &CPreaggPart,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
    nf_covered: &mut c_int,
) -> bool {
    *nf_covered = 0;
    unsafe {
        let is_map = sift_agg_preagg_fn_map((&*(&*ctx.inner_spec).ext).elem.r#fn);
        let cdr = cd;
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let mut dim_is_row = [false; SIFT_PREAGG_MAX_DIMS];
        for d in 0..nd {
            dim_is_row[d] = sift_agg_preagg_row_dim_leaf(o, cdr.dim_leaf[d]);
        }
        let nc = (pp.hdr.ncubes as usize).min(TWO_MAX_CUBES);
        let mut cands = Vec::with_capacity(nc);
        {
            let ppr = pp;
            for k in 0..nc {
                let mut st = CSiftPreaggCubeStats::default();
                sift_f2pg_two_part_cube_stats(&*pp, k as i32, &mut st);
                let c = &*(&ppr.cube[k] as *const _ as *const CSiftPreaggCubeDesc);
                let cnd = usize::from(c.ndims).min(SIFT_PREAGG_MAX_DIMS);
                cands.push(NnCheckCubeCand { flags: c.flags, has_bytes: st.bytes > 0, dim_leaves: &c.dim_leaf[..cnd] });
            }
        }
        let u = &*ctx.u;
        let nel = u.nel.clamp(0, TWO_XELEM_COLS as i32) as usize;
        let mut elem_leaves = [0i32; TWO_XELEM_COLS];
        let mut elem_vtypes = [0u32; TWO_XELEM_COLS];
        for c in 0..nel {
            elem_leaves[c] =
                sift_derived_list_elem_leaf(ctx.u.as_ref(), ctx.ext.as_ref(), o, pb.derived.as_ref(), c as i32);
            elem_vtypes[c] = ctx.ev[c].ty();
        }
        let ext_opt = ctx.ext.as_ref();
        let inp = BindDimsInput {
            is_map,
            cd_flags: cdr.flags,
            dim_leaves: &cdr.dim_leaf[..nd],
            dim_kinds: &cdr.dim_kind[..nd],
            dim_is_row_leaf: &dim_is_row[..nd],
            inner_elem_dims: (&*ctx.plan).inner_elem_dims,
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
        let part_flags = pp.hdr.flags;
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
            cdr,
            sift_pg_base::guard::opt_slice(u.ps.pred, u.ps.npred.max(0) as usize),
            res.nf_dim,
            &mut pb.pbind,
            nf_covered,
        );
        pb.pbind.nf_dim < 0 || pb.pbind.nf_want != 2
    }
}
fn bind_aggs(
    ctx: &CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    dict: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
) -> Result<bool, SiftError> {
    unsafe {
        let ispec = &*ctx.inner_spec;
        let e = &(&*ispec.ext).elem;
        let plan = &*ctx.plan;
        let ext = ctx.ext.as_ref();
        let fact_agg_blocked = pb.elem_only
            || ext.is_some_and(|ex| {
                (((ex.mapped_notnull_elem_mask & !pb.gran_nn_mask) | ex.mapped_null_elem_mask) & !plan.inner_elem_dims)
                    != 0
            });
        pb.has_dist = false;
        let cdr = cd;
        let nm = usize::from(cdr.nmeasures).min(TWO_MAX_MEAS);
        let u = &*ctx.u;
        let nel = u.nel.clamp(0, TWO_XELEM_COLS as i32) as usize;
        let naggs = plan.naggs.max(0) as usize;
        let outer_aggs = &(&*ctx.outer_spec).calls[..naggs];
        let ucols = opt_slice(u.cols, u.ncols.max(0) as usize);
        let key_slots = opt_slice((&*u.pipe).key_slot, ispec.keys.len());
        for (j, oa) in outer_aggs.iter().enumerate() {
            let am = &plan.agg[j];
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
            let compiled_ok = needs_bin && two_preagg_compile_bin_mask(cdr, &*&raw const am.bin, &mut compiled_mask);
            let item = BindAggItem {
                src,
                outer_kind: oa.kind,
                arg_cls: agg_class(oa.arg.typid),
                ecol: am.ecol,
                agg_fclause: ext.map_or(0, |ex| ex.agg_fclause[j]),
                meas_phys_leaf: if needs_meas { o.leaf(e.col_leaf[am.ecol as usize]) } else { -1 },
                bin_phys_leaf: if needs_bin { o.leaf(e.col_leaf[am.bin.ecol as usize]) } else { -1 },
                has_bin: am.has_bin,
                map_only_bin: am.map_only_bin,
                compiled_bin_ok: compiled_ok,
                compiled_bin_mask: compiled_mask,
            };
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
                return Ok(false);
            };
            let vtype = dist_vtype(agg_class(oa.arg.typid));
            let enum_hash = pb.aggs[j].enum_hash;
            let mut agg = BoundAgg { meas, bin_mask: bmask, vtype, enum_hash, nn_meas: -1, ..BoundAgg::default() };
            if src == STWO_AGG_DIST_ATTR {
                let Some(&slot) = key_slots.get(am.inner_key as usize) else {
                    return Ok(false);
                };
                let Some(uc) = usize::try_from(slot).ok().and_then(|s| ucols.get(s)) else {
                    return Ok(false);
                };
                let leaf = o.leaf(uc.leaf);
                let col_zone_ok = !uc.month && !uc.json && !uc.member && uc.mask == 0 && !uc.jtype;
                let ddict = (!am.has_bin || !pb.is_list).then_some(&mut pb.ddict[..]);
                let Some(dist) = bind_dist_source(&*dict, cdr, uc.leaf, leaf, agg.is_text(), col_zone_ok, ddict)?
                else {
                    return Ok(false);
                };
                agg.dist = dist;
                pb.has_dist = true;
            }
            pb.aggs[j] = agg;
        }
        Ok(true)
    }
}
pub(super) fn bind_cubes(
    ctx: &mut CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    dict: &GranuleOffer<'_>,
    pp: Option<&CPreaggPart>,
    derived: Option<ptr::NonNull<SiftDerivedListPart>>,
    stored: Option<ptr::NonNull<CSiftPreaggStored>>,
    record: Option<ptr::NonNull<SiftDerivedRecord>>,
) -> Result<bool, SiftError> {
    let Some(pp) = pp else { return Ok(false) };
    unsafe {
        let u = &*ctx.u;
        let plan = &*ctx.plan;
        let rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim =
            if ctx.range_dim >= 0 { (&*u.pipe).dim[ctx.range_dim as usize].cast() } else { ptr::null() };
        let spec = if let Some(st) = stored {
            crate::preagg::core::source_ledger::stored_residual_inner(st.as_ref(), &*ctx.inner_spec)?
        } else {
            &*ctx.inner_spec
        };
        let mut implied = ptr::null_mut();
        if let Some(stored) = stored {
            implied = sift_r3_pg_preagg_stored_implied_preds(
                stored.as_ptr().cast(),
                o.record().rel.cast(),
                o.columns(),
                sift_pg_base::guard::opt_slice(u.ps.pred, u.ps.npred.max(0) as usize),
            )?;
        }
        let mut eb = FromZeros::new_zeroed();
        if !sift_agg_preagg_elem_bind_init(&mut eb, spec, o, rdim.as_ref(), ctx.range_leaf, u.ps.npred)? {
            return Ok(false);
        }
        let npred = u.ps.npred;
        let n_nf_preds = opt_slice(u.ps.pred, npred.max(0) as usize)
            .iter()
            .filter(|p| p.op == TWO_COL_CMP_ISNULL || p.op == TWO_COL_CMP_NOTNULL)
            .count() as i32;
        let ppr = &*pp;
        let ng = f64::from(ppr.hdr.ngranules).max(1.0);
        let gran_rows = sift_f2d_granule_rows() as f64;
        let mut schema_ok = false;
        for k in 0..(ppr.hdr.ncubes as usize) {
            let cd = &*ptr::from_ref(&ppr.cube[k]).cast::<CSiftPreaggCubeDesc>();
            let mut st = CSiftPreaggCubeStats::default();
            sift_f2pg_two_part_cube_stats(&*pp, k as i32, &mut st);
            let mut cand: CTwoPartBind = FromZeros::new_zeroed();
            cand.pp = pp;
            cand.derived = derived.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
            cand.stored = stored.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
            cand.record = record.map_or(ptr::null(), |r| r.as_ptr().cast_const());
            cand.eb = eb;
            cand.pbind.implied = implied;
            sift_agg_preagg_pred_bind_alloc(&mut cand.pbind, npred, false)?;
            cand.pbind.exc = ctx.pb.pbind.exc;
            cand.pbind.nexc = ctx.pb.pbind.nexc;
            cand.eb.pred_dim = sift_f2pg_two_mcxt_alloc(None, (npred.max(1) as usize) * size_of::<c_int>(), 0, false)?
                .into_raw()
                .cast::<core::ffi::c_void>()
                .cast::<c_int>();
            if cand.eb.pred_dim.is_null() {
                return Ok(false);
            }
            let mut nf_covered = 0;
            let mut fb = 0;
            if !bind_dims(ctx, o, pp, cd, &mut cand, &mut nf_covered) {
                continue;
            }
            cand.eb.range_day_only = ctx.range_dim >= 0 && !ctx.range_table().is_none_or(whole_months);
            cand.eb.cal_stride = ctx.cal_stride;
            cand.eb.cal_typid = ctx.cal_typid;
            cand.eb.cal_date_source = ctx.cal_date_source;
            sift_agg_preagg_elem_bind_cube(
                o,
                cd,
                sift_pg_base::guard::opt_slice(u.ps.pred, npred.max(0) as usize),
                &mut cand.pbind,
                ctx.range_leaf,
                ctx.month_leaf,
                &mut cand.eb,
                &mut fb,
            );
            if !sift_agg_preagg_elem_bind_fdims(o, cd, &ctx.fdims[..ctx.nfdims as usize], &mut cand.eb) {
                continue;
            }
            if !two_preagg_bind_ext_part(ctx, o, cd, &mut cand, &mut fb)?
                || !two_preagg_bind_jexpr_part(ctx, o, cd, &mut cand, &mut fb)?
            {
                continue;
            }
            cand.cov_miss = (n_nf_preds - nf_covered) + c_int::from(cand.elem_only) + fb;
            let uncov = if stored.is_some() || derived.is_some() {
                0.0
            } else {
                let sk = PreaggSection::new(sift_pg_base::pg::held(o.record().rel), &*pp).empty_granules(k as i32)?;
                (f64::from(sk) / ng) * gran_rows
            };
            let fbw = fallback_work(n_nf_preds - nf_covered, cand.elem_only, fb, gran_rows);
            cand.score =
                physical_cost((st.bytes as f64) / ng, st.est_cells / ng, uncov, 0.0, fbw, st.cell_size, st.ndims);
            if (derived.is_none() && two_part_bind_worse(&cand, &ctx.pb)) || !bind_aggs(ctx, o, dict, cd, &mut cand)? {
                continue;
            }
            schema_ok = true;
            if st.bytes == 0 {
                ctx.gran_data_rejected = true;
                continue;
            }
            let dscore = dist_score(&cand.aggs[..plan.naggs.max(0) as usize]);
            cand.score += fallback_work(0, false, dscore, gran_rows);
            if (derived.is_none() && two_part_bind_worse(&cand, &ctx.pb))
                || !sift_agg_preagg_dim_dicts(dict, cd, &mut cand.dict, cand.derived.as_ref())?
            {
                continue;
            }
            cand.usable = true;
            cand.cube = k as i32;
            cand.pbind.pred_zones = ctx.pb.pbind.pred_zones;
            cand.pbind.pred_zones_done = ctx.pb.pbind.pred_zones_done;
            if derived.is_some() {
                add_derived_cube(ctx, &cand)?;
            } else {
                ctx.pb = cand;
            }
        }
        Ok(schema_ok)
    }
}
