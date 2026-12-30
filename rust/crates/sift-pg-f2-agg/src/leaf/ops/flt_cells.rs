use crate::common::sift_host_pg_mcxt_delete;
use crate::consts::SEC_ZONES;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::preagg::scope::CSiftKeyDict;
use crate::source::totals::CAggAcc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};
use sift_pg_table::col::api::SiftColSchema;

pub(crate) unsafe fn sift_f2e_pg_fcols_alloc_init(
    spec: *const sift_abi::handles::SiftAggSpec,
    f: *mut SiftPreaggFcols,
) -> bool {
    unsafe {
        let spec_m = spec.cast_mut();
        let mut a9 = leaf::preaggregate::AggSpecNvec::new(
            9,
            ptr::null_mut(),
            ptr::null_mut::<u8>().cast(),
            spec_m.cast(),
        );
        let _ = pg_try(|eb| a9.call(eb));
        let nfcols = a9.index0;
        let nflt = a9.index1 as usize;
        let nvec = a9.index2.max(1) as usize;
        let fvec = a9.index3 as usize;
        let clause_sz = a9.value0 as usize;
        let filter_list = a9.arg1;
        let nf = nfcols.max(1) as usize;
        let alloc = |bytes: usize, align: usize, zero: bool| {
            crate::common::call_eb(|eb| pg_mcxt_alloc(ptr::null_mut(), bytes, align, zero, eb))
                .unwrap_or(ptr::null_mut())
        };
        let vec_p = alloc(nf * size_of::<CSiftVec>(), 0, true);
        let val_p = alloc(nf * SIFT_VEC_WORDS * size_of::<u64>(), 0, true);
        let arg_p = alloc(nvec * size_of::<*mut CSiftVec>(), 0, true);
        let cl_p = alloc(nflt.max(1) * clause_sz, 0, true);
        let ok_p = alloc(nflt.max(1) * size_of::<bool>(), 0, true);
        if vec_p.is_null() || val_p.is_null() || arg_p.is_null() || cl_p.is_null() || ok_p.is_null()
        {
            return false;
        }
        let fr = &mut *f;
        fr.vec = vec_p.cast();
        fr.valid = val_p.cast();
        fr.argvec = arg_p.cast();
        fr.clauses = cl_p.cast();
        fr.clause_ok = ok_p.cast();
        let vecs = opt_slice_mut(fr.vec, nfcols.max(0) as usize);
        let argvecs = opt_slice_mut(fr.argvec, nvec);
        for (c, v) in vecs.iter_mut().enumerate() {
            let data = alloc(
                SIFT_VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            );
            if data.is_null() {
                return false;
            }
            v.data = data.cast();
            argvecs[fvec + c] = ptr::from_mut(v);
        }
        let clause_ok = opt_slice_mut(fr.clause_ok, nflt);
        for (k, (ok_slot, flt_expr)) in clause_ok
            .iter_mut()
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(
                filter_list.cast(),
            ))
            .enumerate()
        {
            let mut ba = leaf::preaggregate::AggClauseBind::new(
                flt_expr.cast(),
                spec_m.cast(),
                cl_p.cast::<u8>().add(k * clause_sz).cast(),
            );
            if pg_try(|eb| ba.call(eb)).is_err() {
                return false;
            }
            *ok_slot = ba.flag0;
        }
        true
    }
}

pub(crate) unsafe fn sift_f2e_pg_clause_npred(
    clauses: *const sift_abi::PgList,
    fidx: c_int,
) -> c_int {
    let a = unsafe {
        leaf::preaggregate::Kind::new(1, 2, fidx, -1, crate::common::host_arg(clauses)).query()
    };
    a.index0
}

pub(crate) unsafe fn sift_f2e_pg_clause_pred_at(
    clauses: *const sift_abi::PgList,
    fidx: c_int,
    p: c_int,
    pred_ptr_out: &mut *const c_void,
    group_out: &mut c_int,
    vec_out: &mut c_int,
) {
    let a = unsafe {
        leaf::preaggregate::Kind::new(1, 2, fidx, p, crate::common::host_arg(clauses)).query()
    };
    *pred_ptr_out = a.arg0;
    *group_out = a.index1;
    *vec_out = a.index2;
}

pub(crate) unsafe fn sift_f2e_pg_pred_info(pred: *const c_void, out: &mut CFilterPredInfo) {
    let a = unsafe {
        leaf::preaggregate::Kind {
            oid0: 1,
            index0: 2,
            flag0: true,
            arg0: pred.cast_mut(),
            ..Default::default()
        }
        .query()
    };
    *out = CFilterPredInfo {
        op: a.oid0,
        kind: a.oid1,
        group: a.index1,
        vec: a.index2,
        i: a.number0,
        f: a.cost0,
        empty_array: a.flag0,
        set_empty: a.flag1,
        set_has_nan: a.flag2,
        set_n: a.oid2,
    };
}

pub(crate) unsafe fn sift_f2e_pg_pred_set_val(
    pred: *const c_void,
    idx: u32,
    is_int: bool,
    out: *mut SiftColValue,
) {
    let _a = unsafe {
        leaf::preaggregate::Set::new(idx, is_int, crate::common::host_arg(pred), out.cast()).query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_schema_defs(
    schema: *const SiftColSchema,
    defs_out: &mut *const SiftColDef,
    ndefs_out: &mut c_int,
) {
    let sc = unsafe { &*schema };
    *defs_out = sc.cols;
    *ndefs_out = sc.ncols;
}

pub(crate) unsafe fn sift_f2e_pg_col_def_flags(
    d: *const SiftColDef,
    is_wide_out: &mut bool,
    has_path_out: &mut bool,
) {
    let a = unsafe { leaf::preaggregate::ColDefIsWide::new(crate::common::host_arg(d)).query() };
    *is_wide_out = a.flag0;
    *has_path_out = a.flag1;
}

pub(crate) unsafe fn sift_f2e_pg_filter_agg_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    out: &mut CFilterAggBindInfo,
) {
    let (pa_m, pb_m) = (pa.cast_mut(), pb.cast_mut());
    let a0 = unsafe { leaf::preaggregate::Spec::new(pa_m, pb_m.cast()).query() };
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa_m).query() };
    let mut info = CFilterAggBindInfo {
        fc: a0.arg2.cast(),
        first: a2.arg9.cast(),
        ..Default::default()
    };
    if !pb.is_null() {
        let a1 = unsafe { leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb_m.cast()).query() };
        info.has_cond_streams = a1.flag0;
        info.fcol_dim = a1.arg7.cast();
    }
    if j >= 0 && j < a0.index0 {
        let aj = unsafe { leaf::preaggregate::AggClass::new(3, j, pa_m, pb_m.cast()).query() };
        info.agg_kind = aj.oid0;
        info.fclause = aj.index0;
        info.arg_jleaf = aj.index1;
        info.arg_derive = aj.index2;
        info.agg_leaf = aj.value0 as c_int;
        info.pb_src = aj.oid1;
    }
    *out = info;
}

pub(crate) unsafe fn sift_f2e_pg_bind_cond_stream(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    pb: *const sift_abi::HostPreaggBlock,
    fclause: c_int,
    leaf_idx: c_int,
    is_count_star: bool,
    out_agg_bind: *mut c_void,
) -> bool {
    let mut a = leaf::preaggregate::PreaggCondParseExpr::new(
        fclause,
        leaf_idx,
        is_count_star,
        crate::common::host_arg(pa),
        crate::common::host_arg(o),
        crate::common::host_arg(pb),
        out_agg_bind.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) }).is_ok() && a.flag0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pb_set_agg_filter_state(
    pb: *mut sift_abi::HostPreaggBlock,
    j: c_int,
    set_has_cond: bool,
    set_res_bind: bool,
    bit: u64,
    is_eval: bool,
    is_res: bool,
    mode: u8,
) {
    let _a = unsafe {
        leaf::preaggregate::builtin_ctzll(
            pb.cast(),
            bit,
            u32::from(mode),
            j,
            set_has_cond,
            set_res_bind,
            is_eval,
            is_res,
            ptr::null_mut(),
        )
    };
}

pub(crate) unsafe fn sift_f2e_pg_pb_fcols_info(
    pb: *const sift_abi::HostPreaggBlock,
    cd: &mut *const CSiftPreaggCubeDesc,
    fcol_dim: &mut *const c_int,
    dict: &mut *const CSiftKeyDict,
    eval_mask: &mut u64,
    res_mask: &mut u64,
    agg_mode: &mut *const u8,
) {
    let a1 = unsafe {
        leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), crate::common::host_arg(pb)).query()
    };
    *cd = core::ptr::with_exposed_provenance::<CSiftPreaggCubeDesc>(a1.value2 as usize);
    *fcol_dim = a1.arg7.cast();
    *dict = a1.arg2.cast();
    *eval_mask = a1.value0;
    *res_mask = a1.value1;
    *agg_mode = a1.arg8.cast();
}

pub(crate) unsafe fn sift_f2e_pg_residual_part_zone_check(
    o: *const CSiftF2GranOffer,
    phys_leaf: c_int,
    z_out: *mut SiftZone,
    nrows_out: &mut u32,
    bloom_out: &mut u64,
) -> bool {
    let o_m = o.cast_mut();
    let mut oa = leaf::preaggregate::Rel1064::new(4, o_m.cast());
    let _ = pg_try(|eb| unsafe { oa.call(eb) });
    *nrows_out = oa.oid1;
    *bloom_out = oa.value0;
    let part_ncols = oa.oid2;
    if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
        return false;
    }
    let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, oa.arg1.cast());
    if pg_try(|eb| unsafe { sa.call(eb) }).is_err() || sa.arg0.is_null() {
        return false;
    }
    let mut za = leaf::preaggregate::Unconstify::new(4, o_m.cast());
    let _ = pg_try(|eb| unsafe { za.call(eb) });
    let ng = za.oid1;
    let mut rd = leaf::preaggregate::PartReadSectionBytes::new(
        oa.arg0.cast(),
        oa.arg1,
        sa.arg0.cast(),
        z_out.cast(),
        ((phys_leaf as u64) * u64::from(ng) + u64::from(oa.oid0)) * (size_of::<SiftZone>() as u64),
        size_of::<SiftZone>() as u64,
    );
    pg_try(|eb| unsafe { rd.call(eb) }).is_ok()
}

type F2eClauseEmptyCb = unsafe fn(
    *const SiftPreaggFcols,
    *const c_int,
    *const c_void,
    *mut HostRel,
    *const c_void,
    *const c_void,
    u32,
    u32,
    c_int,
) -> bool;

pub(crate) unsafe fn sift_f2e_pg_residual_sample_frac(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    heap: *mut HostRel,
    base: *mut u8,
    store: *const sift_pg_table::types::CSiftF2Store,
    res_mask: u64,
    check_fn: F2eClauseEmptyCb,
) -> f64 {
    let old = unsafe { pg_mcxt_current() };
    let mut ca = leaf::primitives::AllocSetContextCreateInternal::new(
        old.cast(),
        c"sift preagg residual sample".as_ptr().cast_mut(),
    );
    if pg_try(|eb| unsafe { ca.call(eb) }).is_err() || ca.arg0.is_null() {
        return 1.0;
    }
    let scratch = ca.arg0.cast();
    let _mcxt = unsafe { PgMcxtGuard::switch(scratch) };
    let (mut sampled, mut residual, mut failed) = (0u64, 0u64, false);
    let mut pa = leaf::preaggregate::PlanCacheGet::new(base.cast(), scratch.cast());
    if pg_try(|eb| unsafe { pa.call(eb) }).is_err() {
        failed = true;
    }
    let mut plan_ptr = pa.arg0;
    if !failed && heap == base.cast() && !plan_ptr.is_null() {
        let mut st_a = leaf::primitives::F2StoreOpen223::new(base.cast());
        if pg_try(|eb| unsafe { st_a.call(eb) }).is_ok() {
            let mut sv = leaf::preaggregate::F2SlabView::new(
                base.cast(),
                st_a.arg0.cast(),
                plan_ptr.cast(),
                scratch.cast(),
            );
            if pg_try(|eb| unsafe { sv.call(eb) }).is_ok() {
                plan_ptr = sv.arg0;
            } else {
                failed = true;
            }
        } else {
            failed = true;
        }
    }
    if !failed && let Some(plan) = unsafe { crate::views::PlanView::from_raw(plan_ptr.cast()) } {
        let mut sm = leaf::primitives::F2StoreOpen {
            flag0: true,
            arg0: base.cast(),
            ..Default::default()
        };
        let schema = if pg_try(|eb| unsafe { sm.call(eb) }).is_ok() {
            sm.arg1
        } else {
            ptr::null_mut()
        };
        let store_m = store.cast_mut();
        for (p, part_e) in plan.partitions().iter().enumerate() {
            if sampled >= 64 || failed {
                break;
            }
            let part_id = part_e.part_id;
            for desc in unsafe { plan.part_descs(p) } {
                if sampled >= 64 || failed {
                    break;
                }
                if desc.ngranules == 0 || desc.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                let mut po = leaf::preaggregate::F2ViewPartOpen::new(
                    part_id as i32,
                    base.cast(),
                    store_m.cast(),
                    ptr::from_ref(desc).cast_mut(),
                );
                if pg_try(|eb| unsafe { po.call(eb) }).is_err() {
                    failed = true;
                    break;
                }
                let part = po.arg0;
                if part.is_null() {
                    continue;
                }
                let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, part.cast());
                if pg_try(|eb| unsafe { sa.call(eb) }).is_err() || sa.arg0.is_null() {
                    continue;
                }
                let zs = sa.arg0;
                let mut gd = leaf::preaggregate::PartGranuleDir::new(base.cast(), part.cast());
                if pg_try(|eb| unsafe { gd.call(eb) }).is_err() || gd.arg0.is_null() {
                    continue;
                }
                let ng = desc.ngranules;
                let gdir: *const CSiftGranuleDesc = gd.arg0.cast();
                let gdirs = unsafe { opt_slice(gdir, ng as usize) };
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
                        if !unsafe {
                            check_fn(
                                f,
                                first,
                                schema.cast(),
                                base.cast(),
                                part.cast(),
                                zs,
                                g,
                                nrows,
                                fidx,
                            )
                        } {
                            all_empty = false;
                            break;
                        }
                    }
                    sampled += 1;
                    if !all_empty {
                        residual += 1;
                    }
                }
            }
        }
    }
    drop(_mcxt);
    let _ = pg_try(|eb| unsafe { sift_host_pg_mcxt_delete(scratch, eb) });
    if failed || sampled == 0 {
        1.0
    } else {
        (residual as f64) / (sampled as f64)
    }
}

pub(crate) unsafe fn sift_f2e_pg_group_update_cells_prov(
    g: *mut c_void,
    n: u16,
    keys: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    acc: *const CAggAcc,
    eval_mask: u64,
    agg_mode: *const u8,
) {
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
    let _ = pg_try(|eb| unsafe { a.call(eb) });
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
) {
    if eval_mask == 0 {
        let mut a = leaf::preaggregate::AggGroupMergeDist::new(
            agg,
            u32::from(n),
            g.cast(),
            crate::common::host_arg(keys),
            v.cast(),
        );
        let _ = pg_try(|eb| unsafe { a.call(eb) });
        return;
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
        let _ = pg_try(|eb| a.call(eb));
        *argvec.add(agg as usize) = ptr::null_mut();
    }
}
