use crate::common::sift_host_pg_mcxt_delete;
use crate::consts::SEC_ZONES;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::preagg::scope::CSiftKeyDict;
use crate::source::totals::CAggAcc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};
use sift_pg_table::col::api::SiftColSchema;
pub(crate) unsafe fn sift_f2e_pg_fcols_alloc_init(
    spec: *const sift_abi::handles::SiftAggSpec,
    f: *mut SiftPreaggFcols,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        #[allow(unused_unsafe)]
        let (_, a9) = unsafe {
            (leaf::preaggregate::AggSpecNvec::new(
                9,
                ptr::null_mut(),
                ptr::null_mut::<u8>().cast(),
                spec.cast_mut().cast(),
            ))
            .with_status(err)
        };
        let nfcols = a9.index0;
        let nflt = a9.index1 as usize;
        let nvec = a9.index2.max(1) as usize;
        let fvec = a9.index3 as usize;
        let clause_sz = a9.value0 as usize;
        let filter_list = a9.arg1;
        let nf = nfcols.max(1) as usize;
        let vec_p = pg_mcxt_alloc(ptr::null_mut(), nf * size_of::<CSiftVec>(), 0, true, err);
        let val_p = pg_mcxt_alloc(
            ptr::null_mut(),
            nf * SIFT_VEC_WORDS * size_of::<u64>(),
            0,
            true,
            err,
        );
        let arg_p = pg_mcxt_alloc(
            ptr::null_mut(),
            nvec * size_of::<*mut CSiftVec>(),
            0,
            true,
            err,
        );
        let cl_p = pg_mcxt_alloc(ptr::null_mut(), nflt.max(1) * clause_sz, 0, true, err);
        let ok_p = pg_mcxt_alloc(
            ptr::null_mut(),
            nflt.max(1) * size_of::<bool>(),
            0,
            true,
            err,
        );
        if vec_p.is_null() || val_p.is_null() || arg_p.is_null() || cl_p.is_null() || ok_p.is_null()
        {
            return false;
        }
        (*f).vec = vec_p.cast();
        (*f).valid = val_p.cast();
        (*f).argvec = arg_p.cast();
        (*f).clauses = cl_p.cast();
        (*f).clause_ok = ok_p.cast();
        for c in 0..nfcols as usize {
            let data = pg_mcxt_alloc(
                ptr::null_mut(),
                SIFT_VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
                err,
            );
            if data.is_null() {
                return false;
            }
            (*(*f).vec.add(c)).data = data.cast();
            *(*f).argvec.add(fvec + c) = (*f).vec.add(c);
        }
        for (k, flt_expr) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(filter_list.cast())
            .take(nflt)
            .enumerate()
        {
            #[allow(unused_unsafe)]
            let Some(ba) = super::ok_opt(unsafe {
                (leaf::preaggregate::AggClauseBind::new(
                    flt_expr.cast(),
                    spec.cast_mut().cast(),
                    (cl_p.cast::<u8>().add(k * clause_sz)).cast(),
                ))
                .with_status(err)
            }) else {
                return false;
            };
            *(*f).clause_ok.add(k) = ba.flag0;
        }
        true
    }
}
pub(crate) unsafe fn sift_f2e_pg_clause_npred(
    clauses: *const sift_abi::PgList,
    fidx: c_int,
) -> c_int {
    let a =
        unsafe { leaf::preaggregate::Kind::new(1, 2, fidx, -1, clauses.cast_mut().cast()).query() };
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
    let a =
        unsafe { leaf::preaggregate::Kind::new(1, 2, fidx, p, clauses.cast_mut().cast()).query() };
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
        leaf::preaggregate::Set::new(idx, is_int, pred.cast_mut().cast(), out.cast()).query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_schema_defs(
    schema: *const SiftColSchema,
    defs_out: &mut *const SiftColDef,
    ndefs_out: &mut c_int,
) {
    let sc = unsafe { &*schema.cast::<SiftColSchema>() };
    *defs_out = sc.cols;
    *ndefs_out = sc.ncols;
}
pub(crate) unsafe fn sift_f2e_pg_col_def_flags(
    d: *const SiftColDef,
    is_wide_out: &mut bool,
    has_path_out: &mut bool,
) {
    let a = unsafe { leaf::preaggregate::ColDefIsWide::new(d.cast_mut().cast()).query() };
    *is_wide_out = a.flag0;
    *has_path_out = a.flag1;
}
pub(crate) unsafe fn sift_f2e_pg_filter_agg_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    out: &mut CFilterAggBindInfo,
) {
    let a0 = unsafe { leaf::preaggregate::Spec::new(pa.cast_mut(), pb.cast_mut().cast()).query() };
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa.cast_mut()).query() };
    let mut info = CFilterAggBindInfo {
        fc: a0.arg2.cast(),
        first: a2.arg9.cast(),
        ..Default::default()
    };
    if !pb.is_null() {
        let a1 = unsafe {
            leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut().cast()).query()
        };
        info.has_cond_streams = a1.flag0;
        info.fcol_dim = a1.arg7.cast();
    }
    if j >= 0 && j < a0.index0 {
        let aj = unsafe {
            leaf::preaggregate::AggClass::new(3, j, pa.cast_mut(), pb.cast_mut().cast()).query()
        };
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
    leaf: c_int,
    is_count_star: bool,
    out_agg_bind: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggCondParseExpr::new(
        fclause,
        leaf,
        is_count_star,
        pa.cast_mut().cast(),
        o.cast_mut().cast(),
        pb.cast_mut().cast(),
        out_agg_bind.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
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
        leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut().cast()).query()
    };
    *cd = a1.value2 as usize as *const CSiftPreaggCubeDesc;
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
    err: *mut SiftErrBuf,
) -> bool {
    #[allow(unused_unsafe)]
    let (_, oa) =
        unsafe { (leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast())).with_status(err) };
    *nrows_out = oa.oid1;
    *bloom_out = oa.value0;
    let part_ncols = oa.oid2;
    if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
        return false;
    }
    let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, oa.arg1.cast());
    if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
        return false;
    }
    #[allow(unused_unsafe)]
    let (_, za) =
        unsafe { (leaf::preaggregate::Unconstify::new(4, o.cast_mut().cast())).with_status(err) };
    let ng = za.oid1;
    let mut rd = leaf::preaggregate::PartReadSectionBytes::new(
        oa.arg0.cast(),
        oa.arg1,
        sa.arg0.cast(),
        z_out.cast(),
        ((phys_leaf as u64) * u64::from(ng) + u64::from(oa.oid0)) * (size_of::<SiftZone>() as u64),
        size_of::<SiftZone>() as u64,
    );
    unsafe { rd.call(err) == SiftStatus::Ok }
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
    err: *mut SiftErrBuf,
) -> f64 {
    let old = unsafe { pg_mcxt_current() };
    let mut ca = leaf::primitives::AllocSetContextCreateInternal::new(
        old.cast(),
        (c"sift preagg residual sample".as_ptr().cast_mut()).cast(),
    );
    if unsafe { ca.call(err) } != SiftStatus::Ok || ca.arg0.is_null() {
        return 1.0;
    }
    let scratch: *mut HostMemCtx = ca.arg0.cast();
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(scratch) };
    let mut sampled = 0u64;
    let mut residual = 0u64;
    let mut failed = false;
    let mut pa = leaf::preaggregate::PlanCacheGet::new(base.cast(), scratch.cast());
    if unsafe { pa.call(err) } != SiftStatus::Ok {
        failed = true;
    }
    let mut plan_ptr = pa.arg0;
    if !failed && heap == base.cast() && !plan_ptr.is_null() {
        let mut st_a = leaf::primitives::F2StoreOpen223::new(base.cast());
        if unsafe { st_a.call(err) } == SiftStatus::Ok {
            let mut sv = leaf::preaggregate::F2SlabView::new(
                base.cast(),
                st_a.arg0.cast(),
                plan_ptr.cast(),
                scratch.cast(),
            );
            if unsafe { sv.call(err) } == SiftStatus::Ok {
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
        let schema = if unsafe { sm.call(err) } == SiftStatus::Ok {
            sm.arg1
        } else {
            ptr::null_mut()
        };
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
                    store.cast_mut().cast(),
                    core::ptr::from_ref(desc).cast_mut().cast(),
                );
                if unsafe { po.call(err) } != SiftStatus::Ok {
                    failed = true;
                    break;
                }
                let part = po.arg0;
                if part.is_null() {
                    continue;
                }
                let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, part.cast());
                if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
                    continue;
                }
                let zs = sa.arg0;
                let mut gd = leaf::preaggregate::PartGranuleDir::new(base.cast(), part.cast());
                if unsafe { gd.call(err) } != SiftStatus::Ok || gd.arg0.is_null() {
                    continue;
                }
                let gdir: *const CSiftGranuleDesc = gd.arg0.cast();
                let ng = desc.ngranules;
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
                        let nrows = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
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
    unsafe {
        sift_host_pg_mcxt_delete(scratch, err);
    }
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
    err: *mut SiftErrBuf,
) {
    let mut bs = super::elem_soa::all_rows_sel(n);
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::AggGroupUpdateCellsProv::new(
            eval_mask,
            g.cast(),
            (&raw mut bs).cast(),
            keys.cast_mut().cast(),
            argvec.cast_mut().cast(),
            acc.cast_mut().cast(),
            agg_mode.cast_mut().cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_f2e_pg_group_dist_cells_prov(
    g: *mut c_void,
    agg: c_int,
    n: u16,
    keys: *const *mut CSiftVec,
    v: *mut CSiftVec,
    argvec: *mut *mut CSiftVec,
    eval_mask: u64,
    err: *mut SiftErrBuf,
) {
    if eval_mask == 0 {
        #[allow(unused_unsafe)]
        let (_, _) = unsafe {
            (leaf::preaggregate::AggGroupMergeDist::new(
                agg,
                u32::from(n),
                g.cast(),
                keys.cast_mut().cast(),
                v.cast(),
            ))
            .with_status(err)
        };
        return;
    }
    let mut bs = super::elem_soa::all_rows_sel(n);
    unsafe {
        *argvec.add(agg as usize) = v;
        #[allow(unused_unsafe)]
        let (_, _) = unsafe {
            (leaf::preaggregate::AggGroupUpdateDistCellsProv::new(
                agg,
                eval_mask,
                g.cast(),
                (&raw mut bs).cast(),
                keys.cast_mut().cast(),
                argvec.cast(),
            ))
            .with_status(err)
        };
        *argvec.add(agg as usize) = ptr::null_mut();
    }
}
