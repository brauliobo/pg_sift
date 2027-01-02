use crate::common::host_arg;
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
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};
use sift_pg_f2_storage::storage::leaf::{preaggregate, primitives};
use sift_pg_table::col::api::SiftColSchema;
pub(crate) fn sift_f2e_pg_fcols_alloc_init(
    spec: &sift_abi::handles::SiftAggSpec,
    f: &mut SiftPreaggFcols,
) -> Result<(), SiftError> {
    unsafe {
        let spec_m = ptr::from_ref(spec).cast_mut();
        let mut a9 = preaggregate::AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut::<u8>().cast(), spec_m.cast());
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
        f.vec = vec_p.cast();
        f.valid = val_p.cast();
        f.argvec = arg_p.cast();
        f.clauses = cl_p.cast();
        f.clause_ok = ok_p.cast();
        let vecs = opt_slice_mut(f.vec, nfcols.max(0) as usize);
        let argvecs = opt_slice_mut(f.argvec, nvec);
        for (c, v) in vecs.iter_mut().enumerate() {
            let data = alloc(SIFT_VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?;
            *v = CSiftVec::from_parts(CSiftVecParts { data: data.cast(), ..v.parts() })?;
            argvecs[fvec + c] = ptr::from_mut(v);
        }
        let clause_ok = opt_slice_mut(f.clause_ok, nflt);
        for (k, (ok_slot, flt_expr)) in
            clause_ok.iter_mut().zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(filter_list.cast())).enumerate()
        {
            *ok_slot = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_bind(
                    sift_pg_base::pg::mcxt_current().cast(),
                    flt_expr.cast(),
                    spec_m.cast(),
                    sift_pg_base::guard::opt_slice_mut(cl_p.cast::<u8>(), (k + 1) * clause_sz)[k * clause_sz..]
                        .as_mut_ptr()
                        .cast(),
                )
            })?;
        }
        Ok(())
    }
}
/// The columns of a schema.
///
/// # Safety
/// `schema` is valid for `'a`.
pub(crate) fn schema_defs<'a>(schema: &'a SiftColSchema) -> &'a [SiftColDef] {
    schema.cols()
}
pub(crate) fn sift_f2e_pg_col_def_flags(d: &SiftColDef, is_wide_out: &mut bool, has_path_out: &mut bool) {
    let a = unsafe { preaggregate::ColDefIsWide::new(host_arg(d)).query() };
    *is_wide_out = a.flag0;
    *has_path_out = a.flag1;
}
pub(crate) fn sift_f2e_pg_bind_cond_stream<P, B>(
    pa: &P,
    o: &GranuleOffer<'_>,
    pb: &sift_abi::HostPreaggBlock,
    fclause: c_int,
    leaf_idx: c_int,
    is_count_star: bool,
    out_agg_bind: &mut B,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let pa_r = &*ptr::from_ref(pa).cast::<crate::preagg::core::abi::CSiftAggPreagg>();
            let pb_r = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
            let rec = o.record();
            let flt = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(sift_pg_f2_storage::storage::leaf::pg_list_nth(
                (*pa_r.spec).filter.cast::<sift_abi::PgList>().as_ref(),
                fclause - 1,
            ));
            let mut pr: sift_pg_f2_scope::preagg::cond::SiftPreaggCondPred =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let si = if sift_pg_f2_scope::preagg::pdl::preagg::sift_preagg_cond_parse_expr(
                flt.cast(),
                rec.schema.cast(),
                pa_r.first,
                rec.phys,
                &raw mut pr,
            ) {
                sift_pg_f2_scope::preagg::cond_io::sift_preagg_cond_find_stream(
                    pb_r.cond_streams.cast(),
                    pb_r.ncond_streams,
                    &raw const pr,
                    leaf_idx,
                    is_count_star,
                )
            } else {
                -1
            };
            if si >= 0 {
                let mut ab = crate::preagg::core::abi::CPaAggBind::default();
                ab.src = 6; // ASRC_COND_STREAM
                ab.idx = si;
                ab.leaf = leaf_idx;
                ptr::from_mut(out_agg_bind).cast::<crate::preagg::core::abi::CPaAggBind>().write(ab);
            }
            si >= 0
        })
    }
}
pub(crate) fn sift_f2e_pg_residual_part_zone_check(
    o: &GranuleOffer<'_>,
    phys_leaf: c_int,
    z_out: &mut SiftZone,
    nrows_out: &mut u32,
    bloom_out: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let o_m = core::ptr::from_ref(o.record()).cast_mut();
        let mut oa = preaggregate::Rel1064::new(4, o_m.cast());
        pg_try(|eb| oa.call(eb))?;
        *nrows_out = oa.oid1;
        *bloom_out = oa.value0;
        let part_ncols = oa.oid2;
        if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
            return Ok(false);
        }
        let mut sa = preaggregate::PartSection::new(SEC_ZONES as u32, oa.arg1.cast());
        pg_try(|eb| sa.call(eb))?;
        if sa.arg0.is_null() {
            return Ok(false);
        }
        let mut za = preaggregate::Unconstify::new(4, o_m.cast());
        pg_try(|eb| za.call(eb))?;
        let ng = za.oid1;
        let mut rd = preaggregate::PartReadSectionBytes::new(
            oa.arg0.cast(),
            oa.arg1,
            sa.arg0.cast(),
            ptr::from_mut(z_out).cast(),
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
        let mut ca = primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift preagg residual sample".as_ptr().cast_mut(),
        );
        pg_try(|eb| ca.call(eb))?;
        let scratch = ca.arg0.cast();
        let _mcxt = PgMcxtGuard::switch(scratch);
        let counts = (|| -> Result<(u64, u64), SiftError> {
            let (mut sampled, mut residual) = (0u64, 0u64);
            let mut pa = preaggregate::PlanCacheGet::new(base.cast(), scratch.cast());
            pg_try(|eb| pa.call(eb))?;
            let mut plan_ptr = pa.arg0;
            if heap == base.cast() && !plan_ptr.is_null() {
                let mut st_a = primitives::F2StoreOpen223::new(base.cast());
                pg_try(|eb| st_a.call(eb))?;
                let mut sv =
                    preaggregate::F2SlabView::new(base.cast(), st_a.arg0.cast(), plan_ptr.cast(), scratch.cast());
                pg_try(|eb| sv.call(eb))?;
                plan_ptr = sv.arg0;
            }
            if let Some(plan) = crate::views::PlanView::from_optional(
                plan_ptr.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            ) {
                let mut sm = primitives::F2StoreOpen { flag0: true, arg0: base.cast(), ..Default::default() };
                pg_try(|eb| sm.call(eb))?;
                let defs = schema_defs(&*sm.arg1.cast());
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
                        let mut po = preaggregate::F2ViewPartOpen::new(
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
                        let Some(section) = (core::ptr::NonNull::new(part.cast())
                            .map(sift_pg_col::host::types::OpenPart::from_non_null)
                            .map(sift_pg_f2_storage::storage::abi::PartViewRef::from))
                        .and_then(crate::abi_readers::zone_section) else {
                            return Ok(core::ops::ControlFlow::Continue(()));
                        };
                        let mut gd = preaggregate::PartGranuleDir::new(base.cast(), part.cast());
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
    let bs = super::elem_soa::all_rows_sel(n);
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::entry::sift_agg_group_update_cells_prov(
                g.cast(),
                &raw const bs,
                keys.cast(),
                argvec.cast(),
                acc,
                eval_mask,
                agg_mode,
            );
        })
    }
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
    unsafe {
        if eval_mask == 0 {
            return sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_exec::abi::entry::sift_agg_group_merge_dist(g.cast(), agg, keys.cast(), v.cast(), n);
            });
        }
        let bs = super::elem_soa::all_rows_sel(n);
        sift_pg_base::guard::opt_slice_mut(argvec, agg as usize + 1)[agg as usize] = v;
        let res = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::entry::sift_agg_group_update_dist_cells_prov(
                g.cast(),
                agg,
                &raw const bs,
                keys.cast(),
                argvec.cast(),
                eval_mask,
            );
        });
        sift_pg_base::guard::opt_slice_mut(argvec, agg as usize + 1)[agg as usize] = ptr::null_mut();
        res
    }
}
