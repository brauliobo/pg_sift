use crate::consts::SEC_ZONES;
use crate::preagg::filter::SiftPreaggFcols;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};
use sift_pg_table::col::api::SiftColSchema;

pub(crate) unsafe fn sift_f2e_pg_fcols_alloc_init(
    spec: *const sift_abi::handles::SiftAggSpec,
    f: *mut SiftPreaggFcols,
) -> Result<(), SiftError> {
    unsafe {
        let spec_m = spec.cast_mut();
        let mut a9 =
            leaf::preaggregate::AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut::<u8>().cast(), spec_m.cast());
        pg_try(|eb| a9.call(eb))?;
        let nfcols = a9.index0;
        let nflt = a9.index1 as usize;
        let nvec = a9.index2.max(1) as usize;
        let fvec = a9.index3 as usize;
        let clause_sz = size_of::<sift_pg_agg_exec::filter_eval::CSiftClause>();
        let filter_list = a9.arg1;
        let nf = nfcols.max(1) as usize;
        let alloc = |bytes: usize, align: usize, zero: bool| {
            pg_mcxt_alloc(None, bytes, align, zero).map(|data| data.into_raw().cast::<core::ffi::c_void>())
        };
        let vec_p = alloc(nf * size_of::<CSiftVec>(), 0, true)?;
        let val_p = alloc(nf * SIFT_VEC_WORDS * size_of::<u64>(), 0, true)?;
        let arg_p = alloc(nvec * size_of::<*mut CSiftVec>(), 0, true)?;
        let cl_p = alloc(nflt.max(1) * clause_sz, 0, true)?;
        let ok_p = alloc(nflt.max(1) * size_of::<bool>(), 0, true)?;
        let fr = &mut *f;
        fr.vec = vec_p.cast();
        fr.valid = val_p.cast();
        fr.argvec = arg_p.cast();
        fr.clauses = cl_p.cast();
        fr.clause_ok = ok_p.cast();
        let vecs = opt_slice_mut(fr.vec, nfcols.max(0) as usize);
        let argvecs = opt_slice_mut(fr.argvec, nvec);
        for (c, v) in vecs.iter_mut().enumerate() {
            let data = alloc(SIFT_VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?;
            *v = CSiftVec::from_parts(CSiftVecParts { data: data.cast(), ..v.parts() })?;
            argvecs[fvec + c] = ptr::from_mut(v);
        }
        let clause_ok = opt_slice_mut(fr.clause_ok, nflt);
        for (k, (ok_slot, flt_expr)) in
            clause_ok.iter_mut().zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(filter_list.cast())).enumerate()
        {
            let mut ba = leaf::preaggregate::AggClauseBind::new(
                flt_expr.cast(),
                spec_m.cast(),
                cl_p.cast::<u8>().add(k * clause_sz).cast(),
            );
            pg_try(|eb| ba.call(eb))?;
            *ok_slot = ba.flag0;
        }
        Ok(())
    }
}

/// The columns of a schema.
///
/// # Safety
/// `schema` is valid for `'a`.
pub(crate) unsafe fn schema_defs<'a>(schema: *const SiftColSchema) -> &'a [SiftColDef] {
    unsafe { &*schema }.cols()
}

pub(crate) unsafe fn sift_f2e_pg_col_def_flags(d: *const SiftColDef, is_wide_out: &mut bool, has_path_out: &mut bool) {
    let a = unsafe { leaf::preaggregate::ColDefIsWide::new(crate::common::host_arg(d)).query() };
    *is_wide_out = a.flag0;
    *has_path_out = a.flag1;
}

pub(crate) unsafe fn sift_f2e_pg_bind_cond_stream(
    pa: *const c_void,
    o: &GranuleOffer<'_>,
    pb: *const sift_abi::HostPreaggBlock,
    fclause: c_int,
    leaf_idx: c_int,
    is_count_star: bool,
    out_agg_bind: *mut c_void,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::PreaggCondParseExpr::new(
        fclause,
        leaf_idx,
        is_count_star,
        crate::common::host_arg(pa),
        crate::common::host_arg(o),
        crate::common::host_arg(pb),
        out_agg_bind.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn sift_f2e_pg_residual_part_zone_check(
    o: &GranuleOffer<'_>,
    phys_leaf: c_int,
    z_out: *mut SiftZone,
    nrows_out: &mut u32,
    bloom_out: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let o_m = core::ptr::from_ref(o.record()).cast_mut();
        let mut oa = leaf::preaggregate::Rel1064::new(4, o_m.cast());
        pg_try(|eb| oa.call(eb))?;
        *nrows_out = oa.oid1;
        *bloom_out = oa.value0;
        let part_ncols = oa.oid2;
        if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
            return Ok(false);
        }
        let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, oa.arg1.cast());
        pg_try(|eb| sa.call(eb))?;
        if sa.arg0.is_null() {
            return Ok(false);
        }
        let mut za = leaf::preaggregate::Unconstify::new(4, o_m.cast());
        pg_try(|eb| za.call(eb))?;
        let ng = za.oid1;
        let mut rd = leaf::preaggregate::PartReadSectionBytes::new(
            oa.arg0.cast(),
            oa.arg1,
            sa.arg0.cast(),
            z_out.cast(),
            ((phys_leaf as u64) * u64::from(ng) + u64::from(oa.oid0)) * (size_of::<SiftZone>() as u64),
            size_of::<SiftZone>() as u64,
        );
        pg_try(|eb| rd.call(eb))?;
        Ok(true)
    }
}

pub(crate) fn sift_f2e_pg_residual_sample_frac(
    heap: &HostRel,
    base: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    res_mask: u64,
    check: impl Fn(
        &[SiftColDef],
        sift_pg_f2_storage::storage::abi::PartSection<'_>,
        u32,
        u32,
        c_int,
    ) -> Result<bool, SiftError>,
) -> Result<f64, SiftError> {
    unsafe {
        let heap = heap.as_ptr();
        let base = base.as_ptr();
        let old = pg_mcxt_current();
        let mut ca = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift preagg residual sample".as_ptr().cast_mut(),
        );
        pg_try(|eb| ca.call(eb))?;
        let scratch = ca.arg0.cast();
        let _mcxt = PgMcxtGuard::switch(scratch);
        let counts = (|| -> Result<(u64, u64), SiftError> {
            let (mut sampled, mut residual) = (0u64, 0u64);
            let mut pa = leaf::preaggregate::PlanCacheGet::new(base.cast(), scratch.cast());
            pg_try(|eb| pa.call(eb))?;
            let mut plan_ptr = pa.arg0;
            if heap == base.cast() && !plan_ptr.is_null() {
                let mut st_a = leaf::primitives::F2StoreOpen223::new(base.cast());
                pg_try(|eb| st_a.call(eb))?;
                let mut sv =
                    leaf::preaggregate::F2SlabView::new(base.cast(), st_a.arg0.cast(), plan_ptr.cast(), scratch.cast());
                pg_try(|eb| sv.call(eb))?;
                plan_ptr = sv.arg0;
            }
            if let Some(plan) = crate::views::PlanView::from_optional(
                plan_ptr.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            ) {
                let mut sm = leaf::primitives::F2StoreOpen { flag0: true, arg0: base.cast(), ..Default::default() };
                pg_try(|eb| sm.call(eb))?;
                let defs = schema_defs(sm.arg1.cast());
                let store_m = ptr::from_ref(store).cast_mut();
                for (p, part_e) in plan.partitions().iter().enumerate() {
                    if sampled >= 64 {
                        break;
                    }
                    let part_id = part_e.part_id;
                    let _ = plan.try_visit_parts(&*base.cast::<sift_abi::HostRel>(), p, |desc| {
                        if sampled >= 64 {
                            return Ok(core::ops::ControlFlow::Break(()));
                        }
                        if desc.ngranules == 0 || desc.header_blk == INVALID_BLOCK_NUMBER {
                            return Ok(core::ops::ControlFlow::Continue(()));
                        }
                        let mut desc_copy = *desc;
                        let mut po = leaf::preaggregate::F2ViewPartOpen::new(
                            part_id as i32,
                            base.cast(),
                            store_m.cast(),
                            &raw mut desc_copy,
                        );
                        pg_try(|eb| po.call(eb))?;
                        let part = po.arg0;
                        if part.is_null() {
                            return Ok(core::ops::ControlFlow::Continue(()));
                        }
                        let Some(section) = (sift_pg_col::host::types::OpenPart::borrow(part.cast())
                            .ok()
                            .map(sift_pg_f2_storage::storage::abi::PartViewRef::from))
                        .and_then(crate::abi_readers::zone_section) else {
                            return Ok(core::ops::ControlFlow::Continue(()));
                        };
                        let mut gd = leaf::preaggregate::PartGranuleDir::new(base.cast(), part.cast());
                        pg_try(|eb| gd.call(eb))?;
                        if gd.arg0.is_null() {
                            return Ok(core::ops::ControlFlow::Continue(()));
                        }
                        let ng = desc.ngranules;
                        let gdir: *const CSiftGranuleDesc = gd.arg0.cast();
                        let gdirs = opt_slice(gdir, ng as usize);
                        let step = if ng > 32 { (ng + 31) / 32 } else { 1 };
                        for g in (0..ng).step_by(step as usize) {
                            if sampled >= 64 {
                                break;
                            }
                            let mut mask = res_mask;
                            let mut all_empty = true;
                            while mask != 0 {
                                let fidx = mask.trailing_zeros() as c_int;
                                mask &= mask - 1;
                                let nrows = u32::from(gdirs[g as usize].nrows);
                                if !check(defs, section, g, nrows, fidx)? {
                                    all_empty = false;
                                    break;
                                }
                            }
                            sampled += 1;
                            if !all_empty {
                                residual += 1;
                            }
                        }
                        Ok(core::ops::ControlFlow::Continue(()))
                    })?;
                }
            }
            Ok((sampled, residual))
        })();
        drop(_mcxt);
        let deleted = host_mcxt_delete(scratch);
        let (sampled, residual) = counts?;
        deleted?;
        Ok(if sampled == 0 { 1.0 } else { (residual as f64) / (sampled as f64) })
    }
}

pub(crate) unsafe fn sift_f2e_pg_group_update_cells_prov(
    g: *mut c_void,
    n: u16,
    keys: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    acc: *const Acc,
    eval_mask: u64,
    agg_mode: *const u8,
) -> Result<(), SiftError> {
    let mut bs = super::elem_soa::all_rows_sel(n);
    let mut a = leaf::preaggregate::AggGroupUpdateCellsProv::new(
        eval_mask,
        g.cast(),
        (&raw mut bs).cast(),
        crate::common::host_arg(keys),
        crate::common::host_arg(argvec),
        crate::common::host_arg(acc),
        agg_mode.cast_mut(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_group_dist_cells_prov(
    g: *mut c_void,
    agg: c_int,
    n: u16,
    keys: *const *mut CSiftVec,
    v: *mut CSiftVec,
    argvec: *mut *mut CSiftVec,
    eval_mask: u64,
) -> Result<(), SiftError> {
    if eval_mask == 0 {
        let mut a = leaf::preaggregate::AggGroupMergeDist::new(
            agg,
            u32::from(n),
            g.cast(),
            crate::common::host_arg(keys),
            v.cast(),
        );
        return pg_try(|eb| unsafe { a.call(eb) });
    }
    let mut bs = super::elem_soa::all_rows_sel(n);
    unsafe {
        *argvec.add(agg as usize) = v;
        let mut a = leaf::preaggregate::AggGroupUpdateDistCellsProv::new(
            agg,
            eval_mask,
            g.cast(),
            (&raw mut bs).cast(),
            crate::common::host_arg(keys),
            argvec.cast(),
        );
        let res = pg_try(|eb| a.call(eb));
        *argvec.add(agg as usize) = ptr::null_mut();
        res
    }
}
