use super::abi::{
    CPaAggBind, CPartBind, CSiftAggPreagg, CSiftF2StoreView, CSiftPreaggCostInput,
    CSiftPreaggCubeStats, CSiftPreaggGran, CSiftPreaggIndexSpec, SEC_VARIANT_EXC,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_GRANULE,
};
use super::host::{
    cube_stat_at, offer_leaf_of, part_cube_bytes, pg_alloc_cur, pg_env, pg_snapshot_is_mvcc,
    pp_agg_correction_view, pp_preagg_cd_read, pp_preagg_cond_open, pp_preagg_family_meta_read,
    pp_preagg_gran_read, pp_preagg_rows_known, pp_preagg_v2_subtract,
    pp_serializable_conflict_out_needed, run_pg_res, sift_host_check_interrupts,
    sift_preagg_physical_cost,
};
use super::pred::{
    sift_agg_preagg_leaf_exact, sift_agg_preagg_preds_answerable, sift_agg_preagg_quals_exact,
};
use super::source_ledger::open_derived_part;
use super::source_live::sift_preagg_record_open;
use super::stored::try_stored_inner;
use super::{
    ASRC_RESIDUAL, SIFT_GVIS_HEAP, SIFT_GVIS_SETTLED, SIFT_PREAGG_DEAD_MAX, SLUG_COL_DELTA_PATCH,
    SLUG_DEAD_UNSUB, SLUG_L0_PART, SLUG_NO_MATCHING_CUBE, SLUG_NO_PREAGG, SLUG_PRED_NOT_IN_CUBE,
    SLUG_TOO_MANY_DEAD, SLUG_UNSETTLED_VIS, bind_cube, col_def_info, preagg_begin_inner,
    preagg_dict_dim, preagg_end_inner, sift_preagg_note_miss,
};
use crate::abi_readers::part_hdr_dims;
use crate::common::{call_eb, sift_host_pg_mcxt_reset};
use crate::preagg::cells::sift_agg_preagg_fold_cells;
use crate::preagg::count::sift_agg_preagg_count;
use crate::preagg::elem::dicts::{sift_agg_preagg_dim_dicts, sift_agg_preagg_dist_dict};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::filter::zone::{sift_agg_preagg_residual_empty, sift_agg_preagg_residual_frac};
use crate::preagg::map::sift_agg_preagg_fold_map;
use crate::preagg::patch::{sift_agg_preagg_patch_answerable, sift_agg_preagg_repatch_cells};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::soa::{SoaReadSpecScratch, sift_agg_preagg_build_read_spec};
use crate::preagg::time::sift_agg_preagg_quals_safe;
use crate::source::totals::sift_agg_totals_try_granule;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_EXT_PREAGG;
use sift_f2_agg::preagg::core_bind::{
    ASRC_DIST, hybrid_range_pred_ok, preagg_excl_subtractable, preagg_part_cube_better,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_agg_exec::misc::sift_agg_exact_float;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::delta::sift_rs_preagg_v2_subtract_cols;
use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_excl_rows;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::meta::{
    SiftPreaggFamilyMeta, SiftPreaggRouteInput, sift_preagg_cube_route_cost,
    sift_preagg_family_meta_synth,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::part::base::read::sift_r3_part_read_section;
pub(crate) unsafe fn preagg_matches_inner(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    base: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    def: *const CSiftPreaggIndexSpec,
    cube_stats: *const CSiftPreaggCubeStats,
    family_meta: *const SiftPreaggFamilyMeta,
    preds: *const SiftColPred,
    npreds: c_int,
    hybrid_range: bool,
    hybrid_used: *mut bool,
    matched_cube: *mut c_int,
    residual_frac: *mut f64,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(hybrid_used, false);
        sift_pg_base::guard::write_opt(matched_cube, 0);
        sift_pg_base::guard::write_opt(residual_frac, 0.0);
        let stv = &*store.cast::<CSiftF2StoreView>();
        let pa = preagg_begin_inner(
            spec,
            ptr::null_mut(),
            stv.att_first,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        let Some(par) = pa.as_ref() else {
            return Ok(false);
        };
        if par.quals_unusable {
            let _ = preagg_end_inner(pa);
            return Ok(false);
        }
        let body = (|| -> Result<bool, SiftError> {
            let sr = &*spec;
            let dr = &*def;
            let offer = CSiftF2GranOffer {
                rel: base.cast(),
                schema: stv.schema,
                preds,
                npreds,
                ..Default::default()
            };
            let mut pb: CPartBind = sift_pg_base::zero::FromZeros::new_zeroed();
            pb.agg =
                pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CPaAggBind>(), true).cast();
            pb.agg_cell_mode = pg_alloc_cur(sr.naggs.max(1) as usize, false);
            pb.first = stv.att_first;
            pb.pred_dim = pg_alloc_cur((npreds.max(1) as usize) * size_of::<c_int>(), false).cast();
            pb.fcol_dim =
                pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false).cast();
            pb.quals = par.quals;
            pb.nquals = par.nquals;
            pb.nqual_leaves = par.nqual_leaves;
            pb.qual_dim = pg_alloc_cur(
                (par.nqual_leaves.max(1) as usize) * size_of::<c_int>(),
                false,
            )
            .cast();
            pb.cond_streams = if dr.ncond_streams > 0 {
                dr.cond_streams.as_ptr().cast()
            } else {
                ptr::null()
            };
            pb.ncond_streams = dr.ncond_streams;
            let mut best: c_int = -1;
            let mut best_cost = f64::MAX;
            let mut best_hybrid = false;
            let mut best_rfrac = 0.0;
            let schema = &*stv.schema;
            let ncols = schema.ncols;
            let cols = schema.cols;
            let gran_rows = f64::from(pg_env().gran_rows.max(1));
            for k in 0..(dr.plan.ncubes.max(0) as usize) {
                let cd = &dr.plan.cube[k];
                let score = bind_cube(
                    pa,
                    &offer,
                    cd,
                    dr.plan.sketches[k].as_ptr(),
                    hybrid_range,
                    &mut pb,
                )?;
                let mut cube_hybrid = false;
                let mut ok = score == c_int::from(cd.ndims);
                let mut rfrac = 0.0;
                if !ok && hybrid_range && score > c_int::from(cd.ndims) {
                    let mut all_h = true;
                    for p in 0..(npreds.max(0) as usize) {
                        if *pb.pred_dim.add(p) < 0 {
                            let pr = &*preds.add(p);
                            let ok_p = pr.col >= 0
                                && pr.col < ncols
                                && pr.nvals == 1
                                && !pr.vals.is_null()
                                && {
                                    let v0 = &*pr.vals;
                                    hybrid_range_pred_ok(
                                        pr.op,
                                        pr.nvals,
                                        v0.isnull,
                                        v0.overflow,
                                        v0.v.f,
                                        col_def_info(&*cols.add(pr.col as usize)),
                                    )
                                };
                            if !ok_p {
                                all_h = false;
                                break;
                            }
                        }
                    }
                    ok = all_h;
                    cube_hybrid = ok;
                }
                if ok && pb.residual_fclause_mask != 0 {
                    rfrac = sift_agg_preagg_residual_frac(
                        pa.cast(),
                        heap,
                        base.cast(),
                        store,
                        pb.residual_fclause_mask,
                    );
                    if rfrac >= 1.0 {
                        ok = false;
                    }
                }
                if ok {
                    let res_rows = rfrac * gran_rows * 8.0;
                    let cost = if let Some(fm) = family_meta.as_ref()
                        && (k as c_int) < c_int::from(fm.hdr.ncubes)
                    {
                        let rin = SiftPreaggRouteInput {
                            selectivity: 1.0,
                            groups: 0.0,
                            uncovered_rows: (if cube_hybrid { gran_rows } else { 0.0 }) + res_rows,
                            granule_grain: dr.granularity == SIFT_PREAGG_GRANULE,
                            has_scope: !sr.scope_weights.is_null(),
                            has_lookup: !sr.ext.is_null(),
                            uncovered_preds: score - c_int::from(cd.ndims),
                        };
                        sift_preagg_cube_route_cost(&fm.cube[k], &rin)
                    } else {
                        let cs = cube_stat_at(cube_stats, k);
                        let ci = CSiftPreaggCostInput {
                            cube_bytes: cs.map_or(0.0, |s| s.bytes as f64),
                            est_cells: cs.map_or(0.0, |s| s.est_cells),
                            uncovered_rows: res_rows,
                            boundary_rows: if cube_hybrid { gran_rows } else { 0.0 },
                            fallback_work: 0.0,
                            cell_size: cs.map_or_else(|| cd.cell_size() as u32, |s| s.cell_size),
                            ndims: cd.ndims,
                        };
                        sift_preagg_physical_cost(&ci)
                    };
                    if cost < best_cost {
                        best = k as c_int;
                        best_cost = cost;
                        best_hybrid = cube_hybrid;
                        best_rfrac = rfrac;
                    }
                }
            }
            if best >= 0 {
                sift_pg_base::guard::write_opt(hybrid_used, best_hybrid);
                sift_pg_base::guard::write_opt(matched_cube, best);
                sift_pg_base::guard::write_opt(residual_frac, best_rfrac);
            }
            Ok(best >= 0)
        })();
        let end_res = preagg_end_inner(pa);
        let matched = body?;
        end_res?;
        Ok(matched)
    }
}
pub(crate) unsafe fn preagg_bind_part_inner(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
) -> Result<bool, SiftError> {
    unsafe {
        let par = &mut *pa;
        let (or, sr) = (&*o, &*par.spec);
        let Some(desc) = or.desc.as_ref() else {
            return Ok(false);
        };
        if if !record.is_null() {
            par.stored_quals_unusable
        } else {
            par.quals_unusable
        } {
            return Ok(false);
        }
        pg_try(|eb| sift_host_pg_mcxt_reset(par.pcx, eb))?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.pcx);
        let bind_res = (|| -> Result<bool, SiftError> {
            let pb = &mut par.pb;
            *pb = sift_pg_base::zero::FromZeros::new_zeroed();
            pb.r#gen = desc.part_gen;
            pb.bound = true;
            pb.derived = !record.is_null();
            let allow_residual = record.is_null() || par.stored.granularity == SIFT_PREAGG_GRANULE;
            pb.agg =
                pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CPaAggBind>(), true).cast();
            pb.agg_cell_mode = pg_alloc_cur(sr.naggs.max(1) as usize, false);
            pb.dist_dict =
                pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CSiftKeyDict>(), true).cast();
            pb.pred_dim =
                pg_alloc_cur((or.npreds.max(1) as usize) * size_of::<c_int>(), false).cast();
            pb.quals = if !record.is_null() {
                par.stored_quals
            } else {
                par.quals
            };
            pb.nquals = if !record.is_null() {
                par.stored_nquals
            } else {
                par.nquals
            };
            pb.nqual_leaves = if !record.is_null() {
                par.stored_nqual_leaves
            } else {
                par.nqual_leaves
            };
            pb.first = par.first;
            pb.qual_dim = if pb.nqual_leaves > 0 {
                pg_alloc_cur((pb.nqual_leaves as usize) * size_of::<c_int>(), false).cast()
            } else {
                ptr::null_mut()
            };
            pb.fcol_dim =
                pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false).cast();
            pb.rel = if !record.is_null() {
                par.stored.index
            } else {
                or.rel
            };
            pb.part = if let Some(rr) = record.as_ref() {
                open_derived_part(par.stored.index, &rr.part)?
            } else {
                or.part.cast()
            };
            if let Some(rr) = record.as_ref()
                && (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            {
                if let Some(p) = call_eb(|eb| {
                    pp_preagg_cd_read(
                        par.stored.index.cast(),
                        record.cast_mut().cast(),
                        pb.part.cast_mut().cast(),
                        eb,
                    )
                })? {
                    pb.cd = p.cast();
                }
            }
            pb.pp = sift_preagg_record_open(&par.stored, pb.rel, pb.part.cast(), record, o).cast();
            if !pb.pp.is_null() {
                if let Some(cond) =
                    call_eb(|eb| pp_preagg_cond_open(pb.rel.cast(), pb.part.cast_mut().cast(), eb))?
                {
                    pb.cond = cond.cast();
                }
                if let Some(cond_ref) = pb.cond.as_ref() {
                    pb.cond_streams = cond_ref.streams;
                    pb.ncond_streams = c_int::from(cond_ref.nstreams);
                }
                let fm_ok = call_eb(|eb| {
                    pp_preagg_family_meta_read(
                        pb.rel.cast(),
                        pb.part.cast_mut().cast(),
                        ptr::addr_of_mut!(pb.family_meta).cast(),
                        eb,
                    )
                })?;
                if !fm_ok {
                    sift_preagg_family_meta_synth(pb.pp.cast(), 0, 0, 0, &mut pb.family_meta);
                }
            }
            let mut best: c_int = -1;
            let mut best_cost = f64::MAX;
            let pb_ptr: *mut CPartBind = &mut par.pb;
            if let Some(pp) = (*pb_ptr).pp.as_ref() {
                if !record.is_null() && sr.derived_preagg_cube1 > 0 {
                    let pinned = sr.derived_preagg_cube1 - 1;
                    if pinned < c_int::from(pp.ncubes)
                        && bind_cube(
                            pa,
                            o,
                            &pp.cube[pinned as usize],
                            pp.sketches[pinned as usize].as_ptr(),
                            allow_residual,
                            pb_ptr,
                        )? >= 0
                    {
                        best = pinned;
                    }
                }
                if best < 0 {
                    let mut best_has_res = true;
                    for k in 0..usize::from(pp.ncubes) {
                        if part_cube_bytes(pp, k) == 0 {
                            continue;
                        }
                        let score = bind_cube(
                            pa,
                            o,
                            &pp.cube[k],
                            pp.sketches[k].as_ptr(),
                            allow_residual,
                            pb_ptr,
                        )?;
                        if score >= 0 {
                            let pb_ref = &*pb_ptr;
                            let has_res = pb_ref.residual_fclause_mask != 0;
                            let fm = &pb_ref.family_meta;
                            let cost = if (k as c_int) < c_int::from(fm.hdr.ncubes) {
                                let rin = SiftPreaggRouteInput {
                                    selectivity: 1.0,
                                    groups: 0.0,
                                    uncovered_rows: 0.0,
                                    granule_grain: u32::from(fm.hdr.grain) == SIFT_PREAGG_GRANULE,
                                    has_scope: !sr.scope_weights.is_null(),
                                    has_lookup: !sr.ext.is_null(),
                                    uncovered_preds: score - c_int::from(pp.cube[k].ndims),
                                };
                                sift_preagg_cube_route_cost(&fm.cube[k], &rin)
                            } else {
                                f64::from(score)
                            };
                            if preagg_part_cube_better(
                                best >= 0,
                                best_has_res,
                                best_cost,
                                has_res,
                                cost,
                            ) {
                                best = k as c_int;
                                best_cost = cost;
                                best_has_res = has_res;
                            }
                        }
                    }
                }
                if best >= 0 {
                    let cd = &pp.cube[best as usize];
                    let mut dict = *or;
                    if let Some(rr) = record.as_ref()
                        && (rr.link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0
                    {
                        dict.rel = (*pa).stored.index;
                        dict.part = (*pb_ptr).part.cast();
                        dict.desc = ptr::addr_of!(rr.part).cast();
                    }
                    (*pb_ptr).cube = best;
                    let _ = bind_cube(
                        pa,
                        o,
                        cd,
                        pp.sketches[best as usize].as_ptr(),
                        allow_residual,
                        pb_ptr,
                    )?;
                    let pb_mut = &mut *pb_ptr;
                    pb_mut.usable = true;
                    let mut len = 0u64;
                    if record.is_null() {
                        let mut exc_p = ptr::null_mut();
                        call_eb(|eb| {
                            let _ = sift_r3_part_read_section(
                                or.rel,
                                or.part,
                                SEC_VARIANT_EXC,
                                &mut len,
                                &mut exc_p,
                                eb,
                            );
                        })?;
                        pb_mut.exc = exc_p;
                    } else {
                        pb_mut.exc = ptr::null();
                    }
                    pb_mut.nexc = if !pb_mut.exc.is_null() {
                        (len / 8) as c_int // sizeof(SiftVariantExcSummary) == 8
                    } else {
                        0
                    };
                    pb_mut.usable =
                        sift_agg_preagg_dim_dicts(&dict, cd, pb_mut.dict.as_mut_ptr(), ptr::null());
                    for j in 0..(sr.naggs.max(0) as usize) {
                        if !pb_mut.usable {
                            break;
                        }
                        let ab = &*pb_mut.agg.add(j);
                        if ab.src == ASRC_DIST {
                            pb_mut.usable = sift_agg_preagg_dist_dict(
                                &dict,
                                ab.leaf,
                                ab.dist_kind,
                                pb_mut.dist_dict.add(j),
                            );
                        }
                    }
                }
            }
            Ok((*pa).pb.usable)
        })();
        drop(old_mcxt);
        bind_res
    }
}
unsafe fn paths_exact(
    par: &crate::views::ParView<'_>,
    pb: &CPartBind,
    offer: &crate::views::OfferView<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        if pb.nexc == 0 {
            return Ok(true);
        }
        let pb_ptr = ptr::from_ref(pb);
        let mut hdr = ptr::null();
        let o = offer.as_ptr();
        for &kl in par.key_leaves() {
            if kl >= 0 && !sift_agg_preagg_leaf_exact(pb_ptr, o, kl, &mut hdr)? {
                return Ok(false);
            }
        }
        for (j, &al) in par.agg_leaves().iter().enumerate() {
            if (*pb.agg.add(j)).src != ASRC_RESIDUAL
                && al >= 0
                && !sift_agg_preagg_leaf_exact(pb_ptr, o, al, &mut hdr)?
            {
                return Ok(false);
            }
        }
        for pred in offer.preds() {
            if !sift_agg_preagg_leaf_exact(pb_ptr, o, pred.col, &mut hdr)? {
                return Ok(false);
            }
        }
        sift_agg_preagg_quals_exact(pb_ptr, o, &mut hdr)
    }
}
unsafe fn correct_cells(
    par: &crate::views::ParView<'_>,
    pb: &CPartBind,
    offer: &crate::views::OfferView<'_>,
    gran: *mut CSiftPreaggGran,
    excl: *const u16,
    nexcl: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let cd = &(*pb.pp).cube[pb.cube as usize];
        let (ncols, _) = part_hdr_dims(offer.part().cast());
        let want = pg_alloc_cur(ncols as usize, true).cast::<bool>();
        sift_rs_preagg_v2_subtract_cols(
            ptr::from_ref(cd),
            ptr::addr_of!(pb.reads).cast(),
            opt_slice_mut(want, (ncols as c_int).max(0) as usize),
        )?;
        if pb.map_dim >= 0
            && let Some(schema) = offer.schema()
        {
            let cols = schema.cols;
            for &al in par.agg_leaves() {
                if al >= 0 && (*cols.add(al as usize)).parent >= 0 {
                    let ll =
                        offer_leaf_of(offer.raw(), c_int::from((*cols.add(al as usize)).parent));
                    if ll >= 0 {
                        *want.add(ll as usize) = true;
                    }
                    break;
                }
            }
        }
        let mut view = [0u64; 32];
        call_eb(|eb| {
            pp_agg_correction_view(
                offer.as_ptr().cast_mut().cast(),
                want.cast(),
                view.as_mut_ptr().cast(),
                eb,
            )
        })?;
        call_eb(|eb| {
            pp_preagg_v2_subtract(
                ptr::from_ref(cd).cast_mut().cast(),
                gran.cast(),
                view.as_mut_ptr().cast(),
                excl.cast_mut().cast(),
                nexcl as u64,
                ptr::addr_of!(pb.reads) as usize as u64,
                eb,
            )
        })
    }
}
pub(crate) unsafe fn preagg_granule_visible_inner(
    pa: &CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(offer) = crate::views::OfferView::from_raw(o) else {
            return Ok(false);
        };
        if offer.vis() == SIFT_GVIS_HEAP as u32 {
            return call_eb(|eb| {
                pp_preagg_rows_known(
                    pa.vet.cast(),
                    pa.vis.cast(),
                    offer.as_ptr().cast_mut().cast(),
                    eb,
                )
            });
        }
        if offer.vis() == SIFT_GVIS_SETTLED {
            return Ok(true);
        }
        if !pg_snapshot_is_mvcc(offer.snap()) {
            return Ok(false);
        }
        if !pg_env().serializable {
            return Ok(true);
        }
        let conflict = call_eb(|eb| {
            pp_serializable_conflict_out_needed(offer.rel().cast(), offer.snap().cast(), eb)
        })?;
        Ok(!conflict)
    }
}
unsafe fn read_and_fold_inner(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    excl: *const u16,
    nexcl: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let par = &mut *pa;
        let or = &*o;
        pg_try(|eb| sift_host_pg_mcxt_reset(par.gcx, eb))?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let res = (|| -> Result<bool, SiftError> {
            let pb = &par.pb;
            let pb_ptr = ptr::from_ref(pb);
            let mut gran = CSiftPreaggGran::default();
            if nexcl == 0 && or.patch.is_null() {
                if (*pb.pp).wire_layout == SIFT_PAG_WIRE_SOA {
                    read_soa_gran(pa, pb, or.rel, o, &mut gran, or.g)?;
                } else {
                    call_pp_gran(or.rel, pb.pp, &mut gran, 1, pb.cube, or.g)?;
                }
            } else {
                call_pp_gran(or.rel, pb.pp, &mut gran, 2, pb.cube, or.g)?;
            }
            let par_view = crate::views::ParView::from_ref(par);
            let offer_view = crate::views::OfferView::from_ref(or);
            if gran.pruned_all {
                return Ok(true);
            }
            if gran.ncells == 0 {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    c"granule_skipped".as_ptr(),
                    false,
                );
                return Ok(false);
            }
            if !paths_exact(&par_view, pb, &offer_view)? {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    c"variant_overflow".as_ptr(),
                    false,
                );
                return Ok(false);
            }
            let ready = (nexcl == 0
                || correct_cells(&par_view, pb, &offer_view, &mut gran, excl, nexcl)?)
                && (!offer_view.has_patch()
                    || sift_agg_preagg_repatch_cells(
                        pa.cast(),
                        pb_ptr.cast(),
                        o,
                        ptr::addr_of_mut!(gran).cast(),
                        excl,
                        nexcl,
                    ));
            if !ready {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    c"subtract_fallback".as_ptr(),
                    false,
                );
                return Ok(false);
            }
            let ok = if pb.map_dim >= 0 {
                let (mut o_adj, mut gd_adj) = (*or, *or.gd);
                if pb.map_dim == 0 && nexcl > 0 {
                    gd_adj.nrows = gd_adj.nrows.saturating_sub(nexcl as u16);
                    o_adj.gd = &gd_adj;
                }
                sift_agg_preagg_fold_map(
                    pa.cast(),
                    par.spec.cast(),
                    pb_ptr.cast(),
                    &o_adj,
                    ptr::addr_of!(gran).cast(),
                )
            } else {
                sift_agg_preagg_fold_cells(pa.cast(), pb_ptr.cast(), o, ptr::addr_of!(gran).cast())
            };
            if !ok {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    c"subtract_fallback".as_ptr(),
                    false,
                );
            }
            Ok(ok)
        })();
        drop(old_mcxt);
        res
    }
}
pub unsafe extern "C" fn sift_agg_preagg_try_granule(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    let pa = arg.cast::<CSiftAggPreagg>();
    if pa.is_null() || o.is_null() {
        return false;
    }
    unsafe {
        run_pg_res(false, || {
            pg_try(|eb| sift_host_check_interrupts(eb))?;
            let par = &mut *pa;
            if par.spec.is_null()
                || par.group.is_null()
                || !sift_agg_group_takes_cells(par.group.cast())
            {
                return Ok(false);
            }
            if try_stored_inner(pa, o)?
                || sift_agg_preagg_count(par.spec.cast(), par.group, o)
                || sift_agg_totals_try_granule(par.totals.cast(), o)
            {
                (*par.stats).grans_preagg += 1;
                return Ok(true);
            }
            let sr = &*par.spec;
            if par.quals_unusable
                || (sr.derived_quals_implied && !sr.vqual.is_null())
                || (sr.derived_preagg != 0 && !sr.genref.is_null())
            {
                return Ok(false);
            }
            let or = &*o;
            let Some(desc) = or.desc.as_ref() else {
                return Ok(false);
            };
            let part_gen = desc.part_gen;
            if (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
                let slug = if desc.level == 0 {
                    SLUG_L0_PART
                } else {
                    SLUG_NO_PREAGG
                };
                sift_preagg_note_miss(&mut par.misses, or.rel.cast(), slug.as_ptr().cast(), true);
                return Ok(false);
            }
            if par.emb_unusable_gen != 0 && par.emb_unusable_gen == part_gen {
                return Ok(false);
            }
            if (!par.pb.bound || par.pb.derived || par.pb.r#gen != part_gen)
                && !preagg_bind_part_inner(pa, o, ptr::null())?
            {
                par.emb_unusable_gen = part_gen;
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_NO_MATCHING_CUBE.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            let pb = &par.pb;
            let pb_ptr = ptr::from_ref(pb);
            if !pb.usable {
                par.emb_unusable_gen = part_gen;
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_NO_MATCHING_CUBE.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            if !sift_agg_preagg_preds_answerable(pb_ptr.cast(), o)
                || !sift_agg_preagg_quals_safe(pb_ptr.cast(), o)
                || (pb.residual_fclause_mask != 0
                    && !sift_agg_preagg_residual_empty(pa.cast(), pb_ptr.cast(), o))
            {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_PRED_NOT_IN_CUBE.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            if !sift_agg_preagg_patch_answerable(pa.cast(), pb_ptr.cast(), o) {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_COL_DELTA_PATCH.as_ptr().cast(),
                    false,
                );
                return Ok(false);
            }
            if !preagg_granule_visible_inner(par, o)? {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_UNSETTLED_VIS.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            let mut excl = [0u16; SIFT_PREAGG_DEAD_MAX];
            let nexcl = sift_preagg_excl_rows(o.cast(), excl.as_mut_ptr());
            if nexcl < 0 {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_TOO_MANY_DEAD.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            let mut has_dict = false;
            if nexcl > 0 && pb.has_dist && !pb.agg.is_null() {
                for j in 0..(sr.naggs.max(0) as usize) {
                    let ab = &*pb.agg.add(j);
                    if ab.src == ASRC_DIST && preagg_dict_dim(ab.dist_kind) {
                        has_dict = true;
                        break;
                    }
                }
            }
            let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
            if !preagg_excl_subtractable(
                nexcl,
                pb.has_dist,
                has_dict,
                pb.has_cond_stream,
                pb.reads.float_sum,
                exact_float,
            ) {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel.cast(),
                    SLUG_DEAD_UNSUB.as_ptr().cast(),
                    true,
                );
                return Ok(false);
            }
            let done = read_and_fold_inner(pa, o, excl.as_ptr(), nexcl)?;
            if done {
                (*par.stats).grans_preagg += 1;
                if nexcl > 0 {
                    (*par.stats).grans_preagg_delta += 1;
                }
            }
            Ok(done)
        })
    }
}
pub(super) unsafe fn read_soa_gran(
    pa: *mut CSiftAggPreagg,
    pb: &CPartBind,
    rel: *mut sift_abi::HostRel,
    o: *const CSiftF2GranOffer,
    gran: &mut CSiftPreaggGran,
    g: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut rspec = [0u8; 840];
        let mut rscratch = SoaReadSpecScratch::default();
        sift_agg_preagg_build_read_spec(
            pa.cast(),
            ptr::from_ref(pb).cast(),
            o,
            true,
            rspec.as_mut_ptr().cast(),
            &mut rscratch,
        );
        call_eb(|eb| {
            let _ = pp_preagg_gran_read(
                rel.cast(),
                pb.pp.cast_mut().cast(),
                rspec.as_mut_ptr().cast(),
                ptr::from_mut(gran).cast(),
                0,
                ((pb.cube as u64) << 32) | u64::from(g),
                eb,
            );
        })
    }
}
pub(super) unsafe fn call_pp_gran<T>(
    rel: *mut sift_abi::HostRel,
    pp: *const T,
    gran: *mut CSiftPreaggGran,
    mode: u64,
    cube: i32,
    g: u32,
) -> Result<(), SiftError> {
    call_eb(|eb| unsafe {
        let _ = pp_preagg_gran_read(
            rel.cast(),
            pp.cast_mut().cast(),
            ptr::null_mut(),
            gran.cast(),
            mode,
            ((cube as u64) << 32) | u64::from(g),
            eb,
        );
    })
}
