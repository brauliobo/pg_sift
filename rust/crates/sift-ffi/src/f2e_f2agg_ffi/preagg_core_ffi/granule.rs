//! Part binding, granule matching, visibility, and folding for `preagg.c` Rust cutover.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PART_EXT_PREAGG;
use sift_f2_agg::preagg::core_bind::{
    ASRC_DIST, hybrid_range_pred_ok, preagg_excl_subtractable, preagg_part_cube_better,
};

use super::abi::{
    CPaAggBind, CPartBind, CSiftAggPreagg, CSiftF2StoreView, CSiftPreaggCostInput,
    CSiftPreaggCubeStats, CSiftPreaggGran, CSiftPreaggIndexSpec, SEC_VARIANT_EXC,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_GRANULE,
};
use super::host::{
    cube_stat_at, has_err, offer_leaf_of, pag_cell_size, part_cube_bytes, pg_alloc_cur, pg_env,
    pg_mcxt_switch, pg_snapshot_is_mvcc, run_pg_ret, sift_host_check_interrupts, sift_pg_pp_call_c,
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
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2c_preagg_derived_ffi::delta_rows_api::sift_preagg_excl_rows;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::preagg_delta_ffi::sift_rs_preagg_v2_subtract_cols;
use crate::f2c_preagg_derived_ffi::preagg_meta::{
    SiftPreaggFamilyMeta, SiftPreaggRouteInput, sift_preagg_cube_route_cost,
    sift_preagg_family_meta_synth,
};
use crate::f2e_f2agg_ffi::abi_readers::part_hdr_dims;
use crate::f2e_f2agg_ffi::agg_totals::sift_agg_totals_try_granule;
use crate::f2e_f2agg_ffi::preagg_cells::sift_agg_preagg_fold_cells;
use crate::f2e_f2agg_ffi::preagg_count::sift_agg_preagg_count;
use crate::f2e_f2agg_ffi::preagg_elem::dicts::{
    sift_agg_preagg_dim_dicts, sift_agg_preagg_dist_dict,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::preagg_filter::zone::{
    sift_agg_preagg_residual_empty, sift_agg_preagg_residual_frac,
};
use crate::f2e_f2agg_ffi::preagg_map::sift_agg_preagg_fold_map;
use crate::f2e_f2agg_ffi::preagg_patch::{
    sift_agg_preagg_patch_answerable, sift_agg_preagg_repatch_cells,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_soa::sift_agg_preagg_build_read_spec;
use crate::f2e_f2agg_ffi::preagg_time::sift_agg_preagg_quals_safe;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells;
use crate::r3_agv_ffi::misc::sift_agg_exact_float;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_reset;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn preagg_matches_inner(
    spec: *const CSiftAggSpec,
    heap: *mut c_void,
    base: *mut c_void,
    store: *const c_void,
    def: *const CSiftPreaggIndexSpec,
    cube_stats: *const CSiftPreaggCubeStats,
    family_meta: *const SiftPreaggFamilyMeta,
    preds: *const SiftColPred,
    npreds: c_int,
    hybrid_range: bool,
    hybrid_used: *mut bool,
    matched_cube: *mut c_int,
    residual_frac: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        if !hybrid_used.is_null() {
            *hybrid_used = false;
        }
        if !matched_cube.is_null() {
            *matched_cube = 0;
        }
        if !residual_frac.is_null() {
            *residual_frac = 0.0;
        }
        let stv = &*store.cast::<CSiftF2StoreView>();
        let pa = preagg_begin_inner(
            spec,
            ptr::null_mut(),
            stv.att_first,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) || pa.is_null() || (*pa).quals_unusable {
            if !pa.is_null() {
                let mut ce = SiftErrBuf::zeroed();
                preagg_end_inner(pa, &mut ce);
            }
            return false;
        }
        let sr = &*spec;
        let dr = &*def;
        let mut offer: CSiftF2GranOffer = core::mem::zeroed();
        offer.rel = base;
        offer.schema = stv.schema;
        offer.preds = preds;
        offer.npreds = npreds;
        let mut pb: CPartBind = core::mem::zeroed();
        pb.agg = pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CPaAggBind>(), false).cast();
        pb.agg_cell_mode = pg_alloc_cur(sr.naggs.max(1) as usize, false);
        pb.first = stv.att_first;
        pb.pred_dim = pg_alloc_cur((npreds.max(1) as usize) * size_of::<c_int>(), false).cast();
        pb.fcol_dim = pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false).cast();
        pb.quals = (*pa).quals;
        pb.nquals = (*pa).nquals;
        pb.nqual_leaves = (*pa).nqual_leaves;
        pb.qual_dim = pg_alloc_cur(
            ((*pa).nqual_leaves.max(1) as usize) * size_of::<c_int>(),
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
        let ncols = (*stv.schema).ncols;
        let cols = (*stv.schema).cols.cast::<SiftColDef>();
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
                err,
            );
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
                    base,
                    store,
                    pb.residual_fclause_mask,
                );
                if rfrac >= 1.0 {
                    ok = false;
                }
            }
            if ok {
                let res_rows = rfrac * gran_rows * 8.0;
                let cost = if !family_meta.is_null()
                    && (k as c_int) < c_int::from((*family_meta).hdr.ncubes)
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
                    sift_preagg_cube_route_cost(&(*family_meta).cube[k], &rin)
                } else {
                    let cs = cube_stat_at(cube_stats, k);
                    let ci = CSiftPreaggCostInput {
                        cube_bytes: cs.map_or(0.0, |s| s.bytes as f64),
                        est_cells: cs.map_or(0.0, |s| s.est_cells),
                        uncovered_rows: res_rows,
                        boundary_rows: if cube_hybrid { gran_rows } else { 0.0 },
                        fallback_work: 0.0,
                        cell_size: cs.map_or_else(|| pag_cell_size(cd), |s| s.cell_size),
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
            if !hybrid_used.is_null() {
                *hybrid_used = best_hybrid;
            }
            if !matched_cube.is_null() {
                *matched_cube = best;
            }
            if !residual_frac.is_null() {
                *residual_frac = best_rfrac;
            }
        }
        preagg_end_inner(pa, err);
        best >= 0 && !has_err(err)
    }
}

pub(crate) unsafe fn preagg_bind_part_inner(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `pa` and `o` are valid.
    unsafe {
        let par = &mut *pa;
        let or = &*o;
        let sr = &*par.spec;
        if if !record.is_null() {
            par.stored_quals_unusable
        } else {
            par.quals_unusable
        } {
            return false;
        }
        sift_host_pg_mcxt_reset(par.pcx.cast(), err);
        if has_err(err) {
            return false;
        }
        let old = pg_mcxt_switch(par.pcx);
        let pb = &mut par.pb;
        *pb = core::mem::zeroed();
        pb.r#gen = (*or.desc).part_gen;
        pb.bound = true;
        pb.derived = !record.is_null();
        let allow_residual = record.is_null() || par.stored.granularity == SIFT_PREAGG_GRANULE;
        pb.agg = pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CPaAggBind>(), false).cast();
        pb.agg_cell_mode = pg_alloc_cur(sr.naggs.max(1) as usize, false);
        pb.dist_dict =
            pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<CSiftKeyDict>(), true).cast();
        pb.pred_dim = pg_alloc_cur((or.npreds.max(1) as usize) * size_of::<c_int>(), false).cast();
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
        pb.fcol_dim = pg_alloc_cur((sr.nfcols.max(1) as usize) * size_of::<c_int>(), false).cast();
        pb.rel = if !record.is_null() {
            par.stored.index
        } else {
            or.rel
        };
        pb.part = if !record.is_null() {
            open_derived_part(par.stored.index, &(*record).part, err)
        } else {
            or.part
        };
        if !has_err(err) && !record.is_null() && ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0
        {
            sift_pg_pp_call_c(
                12,
                par.stored.index,
                record.cast_mut().cast(),
                pb.part.cast_mut(),
                ptr::addr_of_mut!(pb.cd).cast(),
                0,
                0,
                err,
            );
        }
        if !has_err(err) {
            pb.pp = sift_preagg_record_open(&par.stored, pb.rel, pb.part, record, o).cast();
        }
        if !has_err(err) && !pb.pp.is_null() {
            sift_pg_pp_call_c(
                9,
                pb.rel,
                pb.part.cast_mut(),
                ptr::addr_of_mut!(pb.cond).cast(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
            if !has_err(err) && !pb.cond.is_null() {
                pb.cond_streams = (*pb.cond).streams;
                pb.ncond_streams = c_int::from((*pb.cond).nstreams);
            }
            let fm_ok = sift_pg_pp_call_c(
                10,
                pb.rel,
                pb.part.cast_mut(),
                ptr::addr_of_mut!(pb.family_meta).cast(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
            if !has_err(err) && !fm_ok {
                sift_preagg_family_meta_synth(pb.pp.cast(), 0, 0, 0, &mut pb.family_meta);
            }
        }
        let mut best: c_int = -1;
        let mut best_cost = f64::MAX;
        let pb_ptr: *mut CPartBind = &mut par.pb;
        if !has_err(err)
            && !record.is_null()
            && sr.derived_preagg_cube1 > 0
            && !(*pb_ptr).pp.is_null()
        {
            let pinned = sr.derived_preagg_cube1 - 1;
            let pp = &*(*pb_ptr).pp;
            if pinned < c_int::from(pp.ncubes)
                && bind_cube(
                    pa,
                    o,
                    &pp.cube[pinned as usize],
                    pp.sketches[pinned as usize].as_ptr(),
                    allow_residual,
                    pb_ptr,
                    err,
                ) >= 0
            {
                best = pinned;
            }
        }
        if !has_err(err) && best < 0 && !(*pb_ptr).pp.is_null() {
            let pp = &*(*pb_ptr).pp;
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
                    err,
                );
                if score >= 0 {
                    let has_res = (*pb_ptr).residual_fclause_mask != 0;
                    let fm = &(*pb_ptr).family_meta;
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
        if !has_err(err) && best >= 0 {
            let pp = &*(*pb_ptr).pp;
            let cd = &pp.cube[best as usize];
            let mut dict = *or;
            if !record.is_null() && ((*record).link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0 {
                dict.rel = (*pa).stored.index;
                dict.part = (*pb_ptr).part;
                dict.desc = ptr::addr_of!((*record).part).cast();
            }
            (*pb_ptr).cube = best;
            let _ = bind_cube(
                pa,
                o,
                cd,
                pp.sketches[best as usize].as_ptr(),
                allow_residual,
                pb_ptr,
                err,
            );
            (*pb_ptr).usable = true;
            let mut len = 0u64;
            if record.is_null() {
                let mut exc_p: *mut c_void = ptr::null_mut();
                sift_r3_part_read_section(
                    or.rel,
                    or.part,
                    SEC_VARIANT_EXC,
                    &mut len,
                    &mut exc_p,
                    err,
                );
                (*pb_ptr).exc = exc_p;
            } else {
                (*pb_ptr).exc = ptr::null();
            }
            (*pb_ptr).nexc = if !(*pb_ptr).exc.is_null() {
                (len / 8) as c_int // sizeof(SiftVariantExcSummary) == 8
            } else {
                0
            };
            if !has_err(err) {
                (*pb_ptr).usable =
                    sift_agg_preagg_dim_dicts(&dict, cd, (*pb_ptr).dict.as_mut_ptr(), ptr::null());
                for j in 0..(sr.naggs.max(0) as usize) {
                    if !(*pb_ptr).usable {
                        break;
                    }
                    let ab = &*(*pb_ptr).agg.add(j);
                    if ab.src == ASRC_DIST {
                        (*pb_ptr).usable = sift_agg_preagg_dist_dict(
                            &dict,
                            ab.leaf,
                            ab.dist_kind,
                            (*pb_ptr).dist_dict.add(j),
                        );
                    }
                }
            }
        }
        pg_mcxt_switch(old);
        !has_err(err) && (*pa).pb.usable
    }
}

unsafe fn paths_exact(
    pa: *const CSiftAggPreagg,
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        if (*pb).nexc == 0 {
            return true;
        }
        let mut hdr: *const c_void = ptr::null();
        let par = &*pa;
        let sr = &*par.spec;
        for i in 0..(sr.nkeys.max(0) as usize) {
            if par.key_leaf[i] >= 0
                && !sift_agg_preagg_leaf_exact(pb, o, par.key_leaf[i], &mut hdr, err)
            {
                return false;
            }
        }
        for j in 0..(sr.naggs.max(0) as usize) {
            let al = *par.agg_leaf.add(j);
            if (*(*pb).agg.add(j)).src != ASRC_RESIDUAL
                && al >= 0
                && !sift_agg_preagg_leaf_exact(pb, o, al, &mut hdr, err)
            {
                return false;
            }
        }
        let or = &*o;
        for k in 0..(or.npreds.max(0) as usize) {
            if !sift_agg_preagg_leaf_exact(pb, o, (*or.preds.add(k)).col, &mut hdr, err) {
                return false;
            }
        }
        sift_agg_preagg_quals_exact(pb, o, &mut hdr, err)
    }
}

unsafe fn correct_cells(
    pa: *const CSiftAggPreagg,
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    gran: *mut CSiftPreaggGran,
    excl: *const u16,
    nexcl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let pbr = &*pb;
        let or = &*o;
        let cd = &(*pbr.pp).cube[pbr.cube as usize];
        let (ncols, _) = part_hdr_dims(or.part);
        let want = pg_alloc_cur(ncols as usize, true).cast::<bool>();
        sift_rs_preagg_v2_subtract_cols(
            ptr::from_ref(cd).cast(),
            ptr::addr_of!(pbr.reads).cast(),
            want,
            ncols as c_int,
            err,
        );
        if has_err(err) {
            return false;
        }
        if pbr.map_dim >= 0 {
            let sr = &*(*pa).spec;
            let cols = (*or.schema).cols.cast::<SiftColDef>();
            for j in 0..(sr.naggs.max(0) as usize) {
                let al = *(*pa).agg_leaf.add(j);
                if al >= 0 && (*cols.add(al as usize)).parent >= 0 {
                    let ll = offer_leaf_of(or, c_int::from((*cols.add(al as usize)).parent));
                    if ll >= 0 {
                        *want.add(ll as usize) = true;
                    }
                    break;
                }
            }
        }
        let mut view = [0u64; 32];
        sift_pg_pp_call_c(
            6,
            o.cast_mut().cast(),
            want.cast(),
            view.as_mut_ptr().cast(),
            ptr::null_mut(),
            0,
            0,
            err,
        );
        if has_err(err) {
            return false;
        }
        let ok = sift_pg_pp_call_c(
            43,
            ptr::from_ref(cd).cast_mut().cast(),
            gran.cast(),
            view.as_mut_ptr().cast(),
            excl.cast_mut().cast(),
            nexcl as u64,
            ptr::addr_of!(pbr.reads) as usize as u64,
            err,
        );
        !has_err(err) && ok
    }
}

pub(crate) unsafe fn preagg_granule_visible_inner(
    pa: *const CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let or = &*o;
        if or.vis == SIFT_GVIS_HEAP {
            return sift_pg_pp_call_c(
                0,
                (*pa).vet.cast(),
                (*pa).vis,
                o.cast_mut().cast(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
        }
        if or.vis == SIFT_GVIS_SETTLED {
            return true;
        }
        if !pg_snapshot_is_mvcc(or.snap) {
            return false;
        }
        if !pg_env().serializable {
            return true;
        }
        let conflict = sift_pg_pp_call_c(
            1,
            or.rel,
            or.snap,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            err,
        );
        !has_err(err) && !conflict
    }
}

unsafe fn read_and_fold_inner(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    excl: *const u16,
    nexcl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let par = &mut *pa;
        let or = &*o;
        sift_host_pg_mcxt_reset(par.gcx.cast(), err);
        if has_err(err) {
            return false;
        }
        let old = pg_mcxt_switch(par.gcx);
        let pb_ptr: *const CPartBind = &par.pb;
        let mut gran: CSiftPreaggGran = core::mem::zeroed();
        if nexcl == 0 && or.patch.is_null() {
            if (*(*pb_ptr).pp).wire_layout == SIFT_PAG_WIRE_SOA {
                let mut rspec = [0u8; 840];
                sift_agg_preagg_build_read_spec(
                    pa.cast(),
                    pb_ptr.cast(),
                    o,
                    true,
                    rspec.as_mut_ptr().cast(),
                );
                sift_pg_pp_call_c(
                    44,
                    or.rel,
                    (*pb_ptr).pp.cast_mut().cast(),
                    rspec.as_mut_ptr().cast(),
                    ptr::addr_of_mut!(gran).cast(),
                    0,
                    (((*pb_ptr).cube as u64) << 32) | u64::from(or.g),
                    err,
                );
            } else {
                sift_pg_pp_call_c(
                    44,
                    or.rel,
                    (*pb_ptr).pp.cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::addr_of_mut!(gran).cast(),
                    1,
                    (((*pb_ptr).cube as u64) << 32) | u64::from(or.g),
                    err,
                );
            }
        } else {
            sift_pg_pp_call_c(
                44,
                or.rel,
                (*pb_ptr).pp.cast_mut().cast(),
                ptr::null_mut(),
                ptr::addr_of_mut!(gran).cast(),
                2,
                (((*pb_ptr).cube as u64) << 32) | u64::from(or.g),
                err,
            );
        }
        let done = if has_err(err) {
            false
        } else if gran.pruned_all {
            true
        } else if gran.ncells == 0 {
            sift_preagg_note_miss(&mut par.misses, or.rel, c"granule_skipped".as_ptr(), false);
            false
        } else if !paths_exact(pa, pb_ptr, o, err) {
            if !has_err(err) {
                sift_preagg_note_miss(&mut par.misses, or.rel, c"variant_overflow".as_ptr(), false);
            }
            false
        } else if (nexcl == 0 || correct_cells(pa, pb_ptr, o, &mut gran, excl, nexcl, err))
            && !has_err(err)
            && (or.patch.is_null()
                || sift_agg_preagg_repatch_cells(
                    pa.cast(),
                    pb_ptr.cast(),
                    o,
                    ptr::addr_of_mut!(gran).cast(),
                    excl,
                    nexcl,
                ))
        {
            let ok = if (*pb_ptr).map_dim >= 0 {
                let mut o_adj = *or;
                let mut gd_adj = *or.gd;
                if (*pb_ptr).map_dim == 0 && nexcl > 0 {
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
                    or.rel,
                    c"subtract_fallback".as_ptr(),
                    false,
                );
            }
            ok
        } else {
            if !has_err(err) {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    c"subtract_fallback".as_ptr(),
                    false,
                );
            }
            false
        };
        pg_mcxt_switch(old);
        done && !has_err(err)
    }
}

/// Direct C-ABI export of `sift_agg_preagg_try_granule` (`src/col/f2/agg/preagg.c`).
///
/// # Safety
/// `arg` must be a valid `SiftAggPreagg *`; `o` must be a valid `const SiftF2GranOffer *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_try_granule(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    let pa = arg.cast::<CSiftAggPreagg>();
    if pa.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            sift_host_check_interrupts(err);
            let par = &mut *pa;
            if has_err(err)
                || par.spec.is_null()
                || par.group.is_null()
                || !sift_agg_group_takes_cells(par.group.cast())
            {
                return false;
            }
            let fast = try_stored_inner(pa, o, err)
                || (!has_err(err)
                    && (sift_agg_preagg_count(par.spec.cast(), par.group, o)
                        || sift_agg_totals_try_granule(par.totals.cast(), o)));
            if has_err(err) {
                return false;
            }
            if fast {
                (*par.stats).grans_preagg += 1;
                return true;
            }
            let sr = &*par.spec;
            if par.quals_unusable
                || (sr.derived_quals_implied && !sr.vqual.is_null())
                || (sr.derived_preagg != 0 && !sr.genref.is_null())
            {
                return false;
            }
            let or = &*o;
            let part_gen = (*or.desc).part_gen;
            let level = (*or.desc).level;
            let ext_flags = (*or.desc).ext_flags;
            if (ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
                let slug = if level == 0 {
                    SLUG_L0_PART
                } else {
                    SLUG_NO_PREAGG
                };
                sift_preagg_note_miss(&mut par.misses, or.rel, slug.as_ptr().cast(), true);
                return false;
            }
            if par.emb_unusable_gen != 0 && par.emb_unusable_gen == part_gen {
                return false;
            }
            if (!par.pb.bound || par.pb.derived || par.pb.r#gen != part_gen)
                && (!preagg_bind_part_inner(pa, o, ptr::null(), err) || has_err(err))
            {
                if !has_err(err) {
                    par.emb_unusable_gen = part_gen;
                    sift_preagg_note_miss(
                        &mut par.misses,
                        or.rel,
                        SLUG_NO_MATCHING_CUBE.as_ptr().cast(),
                        true,
                    );
                }
                return false;
            }
            let pb_ptr: *const CPartBind = &par.pb;
            if !(*pb_ptr).usable {
                par.emb_unusable_gen = part_gen;
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    SLUG_NO_MATCHING_CUBE.as_ptr().cast(),
                    true,
                );
                return false;
            }
            if !sift_agg_preagg_preds_answerable(pb_ptr.cast(), o)
                || !sift_agg_preagg_quals_safe(pb_ptr.cast(), o)
                || ((*pb_ptr).residual_fclause_mask != 0
                    && !sift_agg_preagg_residual_empty(pa.cast(), pb_ptr.cast(), o))
            {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    SLUG_PRED_NOT_IN_CUBE.as_ptr().cast(),
                    true,
                );
                return false;
            }
            if !sift_agg_preagg_patch_answerable(pa.cast(), pb_ptr.cast(), o) {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    SLUG_COL_DELTA_PATCH.as_ptr().cast(),
                    false,
                );
                return false;
            }
            if !preagg_granule_visible_inner(pa, o, err) {
                if !has_err(err) {
                    sift_preagg_note_miss(
                        &mut par.misses,
                        or.rel,
                        SLUG_UNSETTLED_VIS.as_ptr().cast(),
                        true,
                    );
                }
                return false;
            }
            let mut excl = [0u16; SIFT_PREAGG_DEAD_MAX];
            let nexcl = sift_preagg_excl_rows(o.cast(), excl.as_mut_ptr());
            if nexcl < 0 {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    SLUG_TOO_MANY_DEAD.as_ptr().cast(),
                    true,
                );
                return false;
            }
            let mut has_dict = false;
            if nexcl > 0 && (*pb_ptr).has_dist && !(*pb_ptr).agg.is_null() {
                for j in 0..(sr.naggs.max(0) as usize) {
                    let ab = &*(*pb_ptr).agg.add(j);
                    if ab.src == ASRC_DIST && preagg_dict_dim(ab.dist_kind) {
                        has_dict = true;
                        break;
                    }
                }
            }
            let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
            if !preagg_excl_subtractable(
                nexcl,
                (*pb_ptr).has_dist,
                has_dict,
                (*pb_ptr).has_cond_stream,
                (*pb_ptr).reads.float_sum,
                exact_float,
            ) {
                sift_preagg_note_miss(
                    &mut par.misses,
                    or.rel,
                    SLUG_DEAD_UNSUB.as_ptr().cast(),
                    true,
                );
                return false;
            }
            let done = read_and_fold_inner(pa, o, excl.as_ptr(), nexcl, err) && !has_err(err);
            if done {
                (*par.stats).grans_preagg += 1;
                if nexcl > 0 {
                    (*par.stats).grans_preagg_delta += 1;
                }
            }
            done
        })
    }
}
