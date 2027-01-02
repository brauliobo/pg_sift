use super::abi::{
    CPaAggBind, CPartBind, CSiftAggPreagg, CSiftPreaggCostInput, CSiftPreaggCubeStats, CSiftPreaggIndexSpec,
    SEC_VARIANT_EXC, SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_GRANULE,
};
use super::host::{
    part_cube_bytes, pg_alloc_cur, pg_env, pg_snapshot_is_mvcc, pp_agg_correction_view, pp_preagg_cd_read,
    pp_preagg_cond_open, pp_preagg_family_meta_read, pp_preagg_rows_known, pp_preagg_v2_subtract,
    pp_serializable_conflict_out_needed, run_pg_res, sift_host_check_interrupts, sift_preagg_physical_cost,
};
use super::pred::{sift_agg_preagg_leaf_exact, sift_agg_preagg_preds_answerable, sift_agg_preagg_quals_exact};
use super::source_ledger::open_derived_part;
use super::source_live::sift_preagg_record_open;
use super::stored::try_stored_inner;
use super::{
    ASRC_RESIDUAL, SIFT_GVIS_HEAP, SIFT_GVIS_SETTLED, SIFT_PREAGG_DEAD_MAX, SLUG_COL_DELTA_PATCH, SLUG_DEAD_UNSUB,
    SLUG_L0_PART, SLUG_NO_MATCHING_CUBE, SLUG_NO_PREAGG, SLUG_PRED_NOT_IN_CUBE, SLUG_TOO_MANY_DEAD, SLUG_UNSETTLED_VIS,
    bind_cube, col_def_info, preagg_begin_inner, preagg_dict_dim, preagg_end_inner,
};
use crate::abi_readers::part_hdr_dims;
use crate::preagg::cells::sift_agg_preagg_fold_cells;
use crate::preagg::core::misses::Miss;
use crate::preagg::count::sift_agg_preagg_count;
use crate::preagg::elem::dicts::{sift_agg_preagg_dim_dicts, sift_agg_preagg_dist_dict};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::filter::zone::{sift_agg_preagg_residual_empty, sift_agg_preagg_residual_frac};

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
use sift_f2_preagg::delta_exec::mark_subtract_cols;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_agg_exec::misc::sift_agg_exact_float;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::host_mcxt_reset;

use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_excl_rows;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::meta::{
    SiftPreaggFamilyMeta, SiftPreaggRouteInput, sift_preagg_cube_route_cost, sift_preagg_family_meta_synth,
};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::part::base::api::sift_r3_part_read_section;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(super) fn preagg_matches_inner(
    spec: super::views::AggSpecView<'_>,
    heap: &HostRel,
    base: &HostRel,
    store: super::views::StoreView<'_>,
    def: &CSiftPreaggIndexSpec,
    cube_stats: &[CSiftPreaggCubeStats],
    family_meta: Option<&SiftPreaggFamilyMeta>,
    preds: &[SiftColPred],
    hybrid_range: bool,
    matched: &mut super::cost::CubeMatch,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(mut pa) = preagg_begin_inner(spec.raw(), None, ptr::NonNull::new(store.att_first), None, None, None)?
        else {
            return Ok(false);
        };
        let par = pa.as_mut();
        if par.quals_unusable {
            preagg_end_inner(par)?;
            return Ok(false);
        }
        let body = (|| -> Result<bool, SiftError> {
            let sr = &*spec;
            let dr = &*def;
            let offer = GranuleOffer::new(CSiftF2GranOffer {
                rel: base.as_ptr().cast(),
                schema: store.schema.cast(),
                preds: preds.as_ptr(),
                npreds: preds.len() as c_int,
                ..Default::default()
            });
            let mut pb: CPartBind = CPartBind::zeroed();
            pb.agg = pg_alloc_cur(sr.calls.len().max(1) * size_of::<CPaAggBind>(), true)?.cast();
            pb.agg_cell_mode = pg_alloc_cur(sr.calls.len().max(1), false)?;
            pb.first = store.att_first;
            pb.pred_dim = pg_alloc_cur(preds.len().max(1) * size_of::<c_int>(), false)?.cast();
            pb.fcol_dim = pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false)?.cast();
            pb.quals = par.quals;
            pb.nquals = par.nquals;
            pb.nqual_leaves = par.nqual_leaves;
            pb.qual_dim = pg_alloc_cur((par.nqual_leaves.max(1) as usize) * size_of::<c_int>(), false)?.cast();
            pb.cond_streams = if dr.ncond_streams > 0 { dr.cond_streams.as_ptr().cast() } else { ptr::null() };
            pb.ncond_streams = dr.ncond_streams;
            let mut best: c_int = -1;
            let mut best_cost = f64::MAX;
            let mut best_hybrid = false;
            let mut best_rfrac = 0.0;
            let schema = &*store.schema.cast::<sift_pg_table::col::api::SiftColSchema>();
            let ncols = schema.ncols_raw();
            let cols = schema.cols_ptr();
            let gran_rows = f64::from(pg_env().gran_rows.max(1));
            for k in 0..(dr.plan.ncubes.max(0) as usize) {
                let cd = &dr.plan.cube[k];
                let score = bind_cube(par, &offer, cd, &dr.plan.sketches[k], hybrid_range, &mut pb)?;
                let mut cube_hybrid = false;
                let mut ok = score == c_int::from(cd.ndims);
                let mut rfrac = 0.0;
                if !ok && hybrid_range && score > c_int::from(cd.ndims) {
                    let mut all_h = true;
                    for (p, pr) in preds.iter().enumerate() {
                        if opt_slice(pb.pred_dim, p + 1)[p] < 0 {
                            let ok_p = pr.col >= 0 && pr.col < ncols && pr.nvals == 1 && !pr.vals.is_null() && {
                                let v0 = &*pr.vals;
                                hybrid_range_pred_ok(
                                    pr.op,
                                    pr.nvals,
                                    v0.isnull,
                                    v0.overflow,
                                    v0.v.f,
                                    col_def_info(&opt_slice(cols, pr.col as usize + 1)[pr.col as usize]),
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
                    rfrac =
                        sift_agg_preagg_residual_frac(par, heap, Some(base), Some(store), pb.residual_fclause_mask)?;
                    if rfrac >= 1.0 {
                        ok = false;
                    }
                }
                if ok {
                    let res_rows = rfrac * gran_rows * 8.0;
                    let cost = if let Some(fm) = family_meta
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
                        let cs = cube_stats.get(k);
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
                *matched = super::cost::CubeMatch { hybrid: best_hybrid, cube: best, residual: best_rfrac };
            }
            Ok(best >= 0)
        })();
        let end_res = preagg_end_inner(par);
        let matched = body?;
        end_res?;
        Ok(matched)
    }
}
pub(crate) fn preagg_bind_part_inner(
    par: &mut CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    record: Option<&SiftDerivedRecord>,
) -> Result<bool, SiftError> {
    unsafe {
        let (or, sr) = (o, &*par.spec);
        let Some(desc) = or.desc() else {
            return Ok(false);
        };
        if if record.is_some() { par.stored_quals_unusable } else { par.quals_unusable } {
            return Ok(false);
        }
        host_mcxt_reset(par.pcx)?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.pcx);
        let bind_res = (|| -> Result<bool, SiftError> {
            let mut binding: CPartBind = CPartBind::zeroed();
            let pb = &mut binding;
            pb.r#gen = desc.part_gen;
            pb.bound = true;
            pb.derived = record.is_some();
            let allow_residual = record.is_none() || par.stored.granularity == SIFT_PREAGG_GRANULE;
            pb.agg = pg_alloc_cur(sr.calls.len().max(1) * size_of::<CPaAggBind>(), true)?.cast();
            pb.agg_cell_mode = pg_alloc_cur(sr.calls.len().max(1), false)?;
            pb.dist_dict = pg_alloc_cur(sr.calls.len().max(1) * size_of::<CSiftKeyDict>(), true)?.cast();
            pb.pred_dim = pg_alloc_cur(or.preds().len().max(1) * size_of::<c_int>(), false)?.cast();
            pb.quals = if record.is_some() { par.stored_quals } else { par.quals };
            pb.nquals = if record.is_some() { par.stored_nquals } else { par.nquals };
            pb.nqual_leaves = if record.is_some() { par.stored_nqual_leaves } else { par.nqual_leaves };
            pb.first = par.first;
            pb.qual_dim = if pb.nqual_leaves > 0 {
                pg_alloc_cur((pb.nqual_leaves as usize) * size_of::<c_int>(), false)?.cast()
            } else {
                ptr::null_mut()
            };
            pb.fcol_dim = pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false)?.cast();
            pb.rel = if record.is_some() { par.stored.index } else { or.record().rel };
            pb.part = if let Some(rr) = record {
                open_derived_part(&*par.stored.index, &rr.part)?.map_or(ptr::null(), |part| part.as_ptr().cast())
            } else {
                or.record().part.cast()
            };
            if let Some(rr) = record
                && (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            {
                pb.cd = pp_preagg_cd_read(&*par.stored.index, rr, &*pb.part)?.cast();
            }
            pb.pp = sift_preagg_record_open(
                Some(&par.stored),
                &*pb.rel,
                pb.part.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPart>().as_ref(),
                record,
                o,
            )
            .cast();
            if !pb.pp.is_null() {
                pb.cond = pp_preagg_cond_open(&*pb.rel, &*pb.part)?.cast();
                if let Some(cond_ref) = pb.cond.as_ref() {
                    pb.cond_streams = cond_ref.streams;
                    pb.ncond_streams = c_int::from(cond_ref.nstreams);
                }
                let fm_ok = pp_preagg_family_meta_read(&*pb.rel, &*pb.part, &mut pb.family_meta)?;
                if !fm_ok {
                    sift_preagg_family_meta_synth(
                        pb.pp.cast::<sift_pg_f2_scope::preagg::meta::SiftPreaggPartView>().as_ref(),
                        0,
                        0,
                        0,
                        Some(&mut pb.family_meta),
                    );
                }
            }
            let mut best: c_int = -1;
            let mut best_cost = f64::MAX;

            if let Some(pp) = pb.pp.as_ref() {
                if record.is_some() && sr.derived_preagg_cube1 > 0 {
                    let pinned = sr.derived_preagg_cube1 - 1;
                    if pinned < c_int::from(pp.ncubes)
                        && bind_cube(
                            par,
                            o,
                            &pp.cube[pinned as usize],
                            &pp.sketches[pinned as usize],
                            allow_residual,
                            pb,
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
                        let score = bind_cube(par, o, &pp.cube[k], &pp.sketches[k], allow_residual, pb)?;
                        if score >= 0 {
                            let pb_ref = &*pb;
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
                            if preagg_part_cube_better(best >= 0, best_has_res, best_cost, has_res, cost) {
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
                    if let Some(rr) = record
                        && (rr.link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0
                    {
                        dict = dict.with_source(
                            <*mut sift_abi::HostRel>::as_ref(par.stored.index),
                            pb.part.cast::<sift_pg_col::host::types::CSiftPart>().as_ref(),
                            &rr.part,
                        );
                    }
                    pb.cube = best;
                    if bind_cube(par, o, cd, &pp.sketches[best as usize], allow_residual, pb)? < 0 {
                        return Err(SiftError::invariant("selected aggregate cube no longer binds"));
                    }

                    let (exc, nexc) = if record.is_none() {
                        let reader =
                            sift_pg_col::host::types::PartReader::borrow(&*or.record().rel, or.record().part.cast())?;
                        let sec = sift_r3_part_read_section(reader, SEC_VARIANT_EXC)?;
                        let nexc = sec.as_ref().map_or(0, |b| (b.len() / 8) as c_int);
                        (sec.map_or(ptr::null(), |b| b.into_raw().cast_const().cast()), nexc)
                    } else {
                        (ptr::null(), 0)
                    };
                    pb.exc = exc;
                    pb.nexc = nexc;
                    pb.usable = sift_agg_preagg_dim_dicts(&dict, cd, &mut pb.dict, None)?;
                    let na = sr.calls.len();
                    let aggs = opt_slice(pb.agg, na);
                    let dist_dicts = opt_slice_mut(pb.dist_dict, na);
                    for (ab, dd) in aggs.iter().zip(dist_dicts.iter_mut()) {
                        if !pb.usable {
                            break;
                        }
                        if ab.src == ASRC_DIST {
                            pb.usable = sift_agg_preagg_dist_dict(&dict, ab.leaf, ab.dist_kind, dd)?;
                        }
                    }
                }
            }
            par.pb = binding;
            Ok(par.pb.usable)
        })();
        drop(old_mcxt);
        bind_res
    }
}
fn paths_exact(par: &crate::views::ParView<'_>, pb: &CPartBind, offer: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        if pb.nexc == 0 {
            return Ok(true);
        }
        let mut hdr = super::host::GranuleHeader::default();
        for &kl in par.key_leaves() {
            if kl >= 0 && !sift_agg_preagg_leaf_exact(pb, offer, kl, &mut hdr)? {
                return Ok(false);
            }
        }
        let aggs = opt_slice(pb.agg, par.agg_leaves().len());
        for (ab, &al) in aggs.iter().zip(par.agg_leaves()) {
            if ab.src != ASRC_RESIDUAL && al >= 0 && !sift_agg_preagg_leaf_exact(pb, offer, al, &mut hdr)? {
                return Ok(false);
            }
        }
        for pred in offer.preds() {
            if !sift_agg_preagg_leaf_exact(pb, offer, pred.col, &mut hdr)? {
                return Ok(false);
            }
        }
        sift_agg_preagg_quals_exact(pb, offer, &mut hdr)
    }
}
fn correct_cells(
    par: &crate::views::ParView<'_>,
    pb: &CPartBind,
    offer: &GranuleOffer<'_>,
    mut gran: super::views::PreaggGranMut<'_>,
    excl: &[u16],
) -> Result<bool, SiftError> {
    unsafe {
        let cd = &(*pb.pp).cube[pb.cube as usize];
        let (ncols, _) = part_hdr_dims(&*offer.record().part.cast());
        let want = pg_alloc_cur(ncols as usize, true)?.cast::<bool>();
        let want_sl = opt_slice_mut(want, ncols as usize);
        let reads = &pb.reads;
        mark_subtract_cols(cd, &reads.into(), want_sl);
        if pb.map_dim >= 0
            && let Some(schema) = offer.schema()
        {
            let cols = schema.cols();
            for &al in par.agg_leaves() {
                if al >= 0 && cols[al as usize].parent >= 0 {
                    let ll = offer.leaf(c_int::from(cols[al as usize].parent));
                    if ll >= 0 {
                        want_sl[ll as usize] = true;
                    }
                    break;
                }
            }
        }
        let view = pp_agg_correction_view(offer, want_sl)?;
        pp_preagg_v2_subtract(
            cd,
            gran.raw(),
            &view,
            &*excl.as_ptr(),
            excl.len() as u64,
            ptr::addr_of!(pb.reads) as usize as u64,
        )
    }
}
pub(crate) fn preagg_granule_visible_inner(pa: &CSiftAggPreagg, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        if o.vis() == SIFT_GVIS_HEAP as u32 {
            return pp_preagg_rows_known(
                pa.vet.cast::<sift_abi::handles::SiftAggVet>().as_mut(),
                pa.vis.cast::<sift_abi::handles::AggVisMap>().as_mut(),
                o,
            );
        }
        if o.vis() == SIFT_GVIS_SETTLED {
            return Ok(true);
        }
        if !pg_snapshot_is_mvcc(o.snap()) {
            return Ok(false);
        }
        if !pg_env().serializable {
            return Ok(true);
        }
        let conflict = pp_serializable_conflict_out_needed(&*o.record().rel, o.snap())?;
        Ok(!conflict)
    }
}
fn read_and_fold_inner(par: &mut CSiftAggPreagg, o: &GranuleOffer<'_>, excl: &[u16]) -> Result<bool, SiftError> {
    unsafe {
        let pa = ptr::from_mut(par);
        host_mcxt_reset(par.gcx)?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let res = (|| -> Result<bool, SiftError> {
            let pb = &par.pb;
            let pb_ptr = ptr::from_ref(pb);
            let mut gran;
            if excl.is_empty() && !o.has_patch() {
                if (*pb.pp).wire_layout == SIFT_PAG_WIRE_SOA {
                    gran = read_soa_gran(par, &*o.record().rel, o, o.g())?;
                } else {
                    gran = PreaggSection::new(sift_pg_base::pg::held(o.record().rel), &*pb.pp.cast()).granule(
                        pb.cube,
                        o.g(),
                        true,
                        None,
                    )?;
                }
            } else {
                gran = PreaggSection::new(sift_pg_base::pg::held(o.record().rel), &*pb.pp.cast()).granule(
                    pb.cube,
                    o.g(),
                    false,
                    None,
                )?;
            }
            let par_view = crate::views::ParView::from_ref(par);
            if gran.pruned_all {
                return Ok(true);
            }
            if gran.ncells == 0 {
                par.misses.note(o.rel(), Miss::lasting(c"granule_skipped"));
                return Ok(false);
            }
            if !paths_exact(&par_view, pb, o)? {
                par.misses.note(o.rel(), Miss::lasting(c"variant_overflow"));
                return Ok(false);
            }
            let ready = (excl.is_empty()
                || correct_cells(&par_view, pb, &o, super::views::PreaggGranMut::new(&mut gran), excl)?)
                && (!o.has_patch()
                    || sift_agg_preagg_repatch_cells(par, o, super::views::PreaggGranMut::new(&mut gran), excl)?);
            if !ready {
                par.misses.note(o.rel(), Miss::lasting(c"subtract_fallback"));
                return Ok(false);
            }
            let ok = sift_agg_preagg_fold_cells(
                &*pa.cast(),
                &*pb_ptr.cast(),
                o,
                super::views::PreaggGranRef::new(&gran),
                excl.len() as u32,
            )?;
            if !ok {
                par.misses.note(o.rel(), Miss::lasting(c"subtract_fallback"));
            }
            Ok(ok)
        })();
        drop(old_mcxt);
        res
    }
}
pub unsafe extern "C" fn sift_agg_preagg_try_granule(arg: *mut c_void, o: &GranuleOffer<'_>) -> bool {
    let pa = arg.cast::<CSiftAggPreagg>();
    if pa.is_null() {
        return false;
    }
    unsafe {
        run_pg_res(false, || {
            pg_try(|eb| sift_host_check_interrupts(eb))?;
            let par = &mut *pa;
            if par.spec.is_null() || par.group.is_null() || !sift_agg_group_takes_cells(par.group.cast()) {
                return Ok(false);
            }
            if try_stored_inner(par, o)?
                || sift_agg_preagg_count(par, o)?
                || sift_agg_totals_try_granule(par.totals.cast::<crate::source::totals::SiftAggTotals>().as_mut(), o)?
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
            let Some(desc) = o.desc() else {
                return Ok(false);
            };
            let part_gen = desc.part_gen;
            if (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
                let slug = if desc.level == 0 { SLUG_L0_PART } else { SLUG_NO_PREAGG };
                par.misses.note(o.rel(), Miss::fixable(slug));
                return Ok(false);
            }
            if par.emb_unusable_gen != 0 && par.emb_unusable_gen == part_gen {
                return Ok(false);
            }
            let rebind = !par.pb.bound || par.pb.derived || par.pb.r#gen != part_gen;
            if (rebind && !preagg_bind_part_inner(par, o, None)?) || !par.pb.usable {
                par.emb_unusable_gen = part_gen;
                par.misses.note(o.rel(), Miss::fixable(SLUG_NO_MATCHING_CUBE));
                return Ok(false);
            }
            let pb = &par.pb;
            let rel = o.rel();
            let miss = if !sift_agg_preagg_preds_answerable(pb, o)
                || !sift_agg_preagg_quals_safe(pb, o)?
                || (pb.residual_fclause_mask != 0 && !sift_agg_preagg_residual_empty(par, o)?)
            {
                Some(Miss::fixable(SLUG_PRED_NOT_IN_CUBE))
            } else if !sift_agg_preagg_patch_answerable(par, o)? {
                Some(Miss::lasting(SLUG_COL_DELTA_PATCH))
            } else if !preagg_granule_visible_inner(par, o)? {
                Some(Miss::fixable(SLUG_UNSETTLED_VIS))
            } else {
                None
            };
            if let Some(miss) = miss {
                par.misses.note(rel, miss);
                return Ok(false);
            }
            let mut excl = [0u16; SIFT_PREAGG_DEAD_MAX];
            let Some(nexcl) = sift_preagg_excl_rows(core::ptr::from_ref(o.record()).cast(), &mut excl) else {
                par.misses.note(rel, Miss::fixable(SLUG_TOO_MANY_DEAD));
                return Ok(false);
            };
            let nexcl = nexcl as i32;
            let mut has_dict = false;
            if nexcl > 0 && pb.has_dist && !pb.agg.is_null() {
                for j in 0..sr.calls.len() {
                    let ab = &opt_slice(pb.agg, j + 1)[j];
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
                par.misses.note(rel, Miss::fixable(SLUG_DEAD_UNSUB));
                return Ok(false);
            }
            let done = read_and_fold_inner(par, o, &excl[..nexcl as usize])?;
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
pub(super) fn read_soa_gran(
    pa: &CSiftAggPreagg,
    rel: &sift_abi::HostRel,
    o: &GranuleOffer<'_>,
    g: u32,
) -> Result<CPreaggGran, SiftError> {
    unsafe {
        let pb = &pa.pb;
        let mut rscratch = SoaReadSpecScratch::default();
        let rspec = sift_agg_preagg_build_read_spec(pa, o, &mut rscratch);
        PreaggSection::new(rel, &*pb.pp.cast()).granule(pb.cube, g, true, Some(&rspec))
    }
}
