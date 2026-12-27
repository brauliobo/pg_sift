//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::common::sift_host_pg_mcxt_delete;
use crate::preagg::core::abi::CSiftPlanSnapshot;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::preagg::scope::CSiftKeyDict;
use crate::source::totals::CAggAcc;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::leaf_bridge::{
    F2AggLeafArgs, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch,
};
use sift_pg_table::col::api::SiftColSchema;

use crate::consts::SEC_ZONES;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};

// ---- preagg_filter & preagg_cells (migrated loops from f2_agg_pg_f2e_flt.c) ----

pub(crate) unsafe fn sift_f2e_pg_fcols_alloc_init(
    spec: *const c_void,
    f: *mut SiftPreaggFcols,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a9 = leaf::preaggregate_pg::AggSpecNvec::new(
        9,
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        spec.cast_mut().cast(),
    );
    unsafe { a9.call(err) };
    let nfcols = a9.index0;
    let nflt = a9.index1 as usize;
    let nvec = a9.index2.max(1) as usize;
    let fvec = a9.index3 as usize;
    let clause_sz = a9.value0 as usize;
    let filter_list = a9.arg1;
    let nf = nfcols.max(1) as usize;
    let vec_p = unsafe { pg_mcxt_alloc(ptr::null_mut(), nf * size_of::<CSiftVec>(), 0, true, err) };
    let val_p = unsafe {
        pg_mcxt_alloc(
            ptr::null_mut(),
            nf * SIFT_VEC_WORDS * size_of::<u64>(),
            0,
            true,
            err,
        )
    };
    let arg_p = unsafe {
        pg_mcxt_alloc(
            ptr::null_mut(),
            nvec * size_of::<*mut CSiftVec>(),
            0,
            true,
            err,
        )
    };
    let cl_p = unsafe { pg_mcxt_alloc(ptr::null_mut(), nflt.max(1) * clause_sz, 0, true, err) };
    let ok_p = unsafe {
        pg_mcxt_alloc(
            ptr::null_mut(),
            nflt.max(1) * size_of::<bool>(),
            0,
            true,
            err,
        )
    };
    if vec_p.is_null() || val_p.is_null() || arg_p.is_null() || cl_p.is_null() || ok_p.is_null() {
        return false;
    }
    unsafe {
        (*f).vec = vec_p.cast();
        (*f).valid = val_p.cast();
        (*f).argvec = arg_p.cast();
        (*f).clauses = cl_p;
        (*f).clause_ok = ok_p.cast();
    }
    for c in 0..nfcols as usize {
        let data = unsafe {
            pg_mcxt_alloc(
                ptr::null_mut(),
                SIFT_VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
                err,
            )
        };
        if data.is_null() {
            return false;
        }
        unsafe {
            (*(*f).vec.add(c)).data = data;
            *(*f).argvec.add(fvec + c) = (*f).vec.add(c);
        }
    }
    for k in 0..nflt {
        let mut ba = leaf::preaggregate_pg::AggClauseBind::new(
            (unsafe { pg_list_nth(filter_list, k as c_int) }).cast(),
            spec.cast_mut().cast(),
            (unsafe { cl_p.cast::<u8>().add(k * clause_sz) }).cast(),
        );
        if unsafe { ba.call(err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *(*f).clause_ok.add(k) = ba.flag0 };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_clause_npred(clauses: *const c_void, fidx: c_int) -> c_int {
    let a = unsafe {
        leaf::preaggregate_pg::Kind::new(1, 2, fidx, -1, clauses.cast_mut().cast()).query()
    };
    a.index0
}

pub(crate) unsafe fn sift_f2e_pg_clause_pred_at(
    clauses: *const c_void,
    fidx: c_int,
    p: c_int,
    pred_ptr_out: *mut *const c_void,
    group_out: &mut c_int,
    vec_out: &mut c_int,
) {
    let a = unsafe {
        leaf::preaggregate_pg::Kind::new(1, 2, fidx, p, clauses.cast_mut().cast()).query()
    };
    unsafe {
        *pred_ptr_out = a.arg0;
        *group_out = a.index1;
        *vec_out = a.index2;
    }
}

pub(crate) unsafe fn sift_f2e_pg_pred_info(pred: *const c_void, out: &mut CFilterPredInfo) {
    let a = unsafe {
        leaf::preaggregate_pg::Kind {
            oid0: 1,
            index0: 2,
            flag0: true,
            arg0: pred.cast_mut().cast(),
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
        leaf::preaggregate_pg::Set::new(idx, is_int, pred.cast_mut().cast(), out.cast()).query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_schema_defs(
    schema: *const c_void,
    defs_out: *mut *const SiftColDef,
    ndefs_out: &mut c_int,
) {
    let sc = unsafe { &*schema.cast::<SiftColSchema>() };
    unsafe {
        *defs_out = sc.cols;
        *ndefs_out = sc.ncols;
    }
}

pub(crate) unsafe fn sift_f2e_pg_col_def_flags(
    d: *const SiftColDef,
    is_wide_out: &mut bool,
    has_path_out: &mut bool,
) {
    let a = unsafe { leaf::preaggregate_pg::ColDefIsWide::new(d.cast_mut().cast()).query() };
    *is_wide_out = a.flag0;
    *has_path_out = a.flag1;
}

pub(crate) unsafe fn sift_f2e_pg_filter_agg_info(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    out: &mut CFilterAggBindInfo,
) {
    let a0 = unsafe { leaf::preaggregate_pg::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate_pg::Vec::new(pa.cast_mut()).query() };
    let mut info = CFilterAggBindInfo {
        fc: a0.arg2.cast(),
        first: a2.arg9.cast(),
        ..Default::default()
    };
    if !pb.is_null() {
        let a1 = unsafe {
            leaf::preaggregate_pg::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query()
        };
        info.has_cond_streams = a1.flag0;
        info.fcol_dim = a1.arg7.cast();
    }
    if j >= 0 && j < a0.index0 {
        let aj = unsafe {
            leaf::preaggregate_pg::AggClass::new(3, j, pa.cast_mut().cast(), pb.cast_mut().cast())
                .query()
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_bind_cond_stream(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    pb: *const c_void,
    fclause: c_int,
    leaf: c_int,
    is_count_star: bool,
    out_agg_bind: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate_pg::PreaggCondParseExpr::new(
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pb_set_agg_filter_state(
    pb: *mut c_void,
    j: c_int,
    set_has_cond: bool,
    set_res_bind: bool,
    bit: u64,
    is_eval: bool,
    is_res: bool,
    mode: u8,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([5, j])
            .ws_arr([0, u32::from(mode)])
            .us_arr([bit])
            .bs_arr([set_has_cond, set_res_bind, is_eval, is_res])
            .ptrs((ptr::null_mut::<core::ffi::c_void>(), pb))
            .qb(106)
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pb_fcols_info(
    pb: *const c_void,
    cd: *mut *const CSiftPreaggCubeDesc,
    fcol_dim: *mut *const c_int,
    dict: *mut *const CSiftKeyDict,
    eval_mask: &mut u64,
    res_mask: &mut u64,
    agg_mode: *mut *const u8,
) {
    let a1 =
        unsafe { leaf::preaggregate_pg::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    unsafe {
        *cd = a1.value2 as usize as *const CSiftPreaggCubeDesc;
        *fcol_dim = a1.arg7.cast();
        *dict = a1.arg2.cast();
        *eval_mask = a1.value0;
        *res_mask = a1.value1;
        *agg_mode = a1.arg8.cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_residual_part_zone_check(
    o: *const CSiftF2GranOffer,
    phys_leaf: c_int,
    z_out: *mut SiftZone,
    nrows_out: &mut u32,
    bloom_out: &mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut oa = leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast());
    unsafe { oa.call(err) };
    *nrows_out = oa.oid1;
    *bloom_out = oa.value0;
    let part_ncols = oa.oid2;
    if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
        return false;
    }
    let mut sa = leaf::preaggregate_pg::PartSection::new(SEC_ZONES as u32, (oa.arg1).cast());
    if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
        return false;
    }
    let mut za = leaf::preaggregate_pg::Unconstify::new(4, o.cast_mut().cast());
    unsafe { za.call(err) };
    let ng = za.oid1;
    let mut rd = leaf::preaggregate_pg::PartReadSectionBytes::new(
        (oa.arg0).cast(),
        (oa.arg1).cast(),
        (sa.arg0).cast(),
        z_out.cast(),
        ((phys_leaf as u64) * u64::from(ng) + u64::from(oa.oid0)) * (size_of::<SiftZone>() as u64),
        size_of::<SiftZone>() as u64,
    );
    unsafe { rd.call(err) == SiftStatus::Ok }
}

type F2eClauseEmptyCb = unsafe extern "C" fn(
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_residual_sample_frac(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    heap: *mut HostRel,
    base: *mut c_void,
    store: *const c_void,
    res_mask: u64,
    check_fn: F2eClauseEmptyCb,
    err: *mut SiftErrBuf,
) -> f64 {
    let old = unsafe { pg_mcxt_current() };
    let mut ca = leaf::primitives_pg::AllocSetContextCreateInternal::new(
        old.cast(),
        (c"sift preagg residual sample".as_ptr().cast_mut()).cast(),
    );
    if unsafe { ca.call(err) } != SiftStatus::Ok || ca.arg0.is_null() {
        return 1.0;
    }
    let scratch: *mut HostMemCtx = ca.arg0.cast();
    unsafe { pg_mcxt_switch(scratch) };
    let mut sampled = 0u64;
    let mut residual = 0u64;
    let mut failed = false;

    let mut pa = leaf::preaggregate_pg::PlanCacheGet::new(base.cast(), scratch.cast());
    if unsafe { pa.call(err) } != SiftStatus::Ok {
        failed = true;
    }
    let mut plan_ptr = pa.arg0;
    if !failed && heap == base.cast() && !plan_ptr.is_null() {
        let mut st_a = leaf::primitives_pg::F2StoreOpen223::new(base.cast());
        if unsafe { st_a.call(err) } == SiftStatus::Ok {
            let mut sv = leaf::preaggregate_pg::F2SlabView::new(
                base.cast(),
                (st_a.arg0).cast(),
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
    if !failed && !plan_ptr.is_null() {
        let plan = unsafe { &*plan_ptr.cast::<CSiftPlanSnapshot>() };
        // `store->schema` is the first field of `SiftF2Store`? Read safely via `leaf_a` op 22!
        let mut sm = leaf::primitives_pg::F2StoreOpen {
            flag0: true,
            arg0: base.cast(),
            ..Default::default()
        };
        let schema = if unsafe { sm.call(err) } == SiftStatus::Ok {
            sm.arg1
        } else {
            ptr::null_mut()
        };
        for p in 0..plan.npartitions.max(0) as usize {
            if sampled >= 64 || failed {
                break;
            }
            let pl = unsafe { &*plan.partlists.add(p) };
            let part_id = unsafe { (*plan.partitions.add(p)).part_id };
            for j in 0..pl.nparts as usize {
                if sampled >= 64 || failed {
                    break;
                }
                let desc = unsafe { &*pl.parts.add(j) };
                if desc.ngranules == 0 || desc.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                let mut po = leaf::preaggregate_pg::F2ViewPartOpen::new(
                    part_id as i32,
                    base.cast(),
                    store.cast_mut().cast(),
                    (desc as *const _ as *mut c_void).cast(),
                );
                if unsafe { po.call(err) } != SiftStatus::Ok {
                    failed = true;
                    break;
                }
                let part = po.arg0;
                if part.is_null() {
                    continue;
                }
                let mut sa = leaf::preaggregate_pg::PartSection::new(SEC_ZONES as u32, part.cast());
                if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
                    continue;
                }
                let zs = sa.arg0;
                let mut gd = leaf::preaggregate_pg::PartGranuleDir::new(base.cast(), part.cast());
                if unsafe { gd.call(err) } != SiftStatus::Ok || gd.arg0.is_null() {
                    continue;
                }
                let gdir: *const CSiftGranuleDesc = gd.arg0.cast();
                let ng = desc.ngranules;
                let step = if ng > 32 { (ng + 31) / 32 } else { 1 };
                let mut g = 0u32;
                while g < ng && sampled < 64 {
                    let mut mask = res_mask;
                    let mut all_empty = true;
                    while mask != 0 {
                        let fidx = mask.trailing_zeros() as c_int;
                        mask &= mask - 1;
                        let nrows = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
                        if !unsafe {
                            check_fn(f, first, schema, base.cast(), part, zs, g, nrows, fidx)
                        } {
                            all_empty = false;
                            break;
                        }
                    }
                    sampled += 1;
                    if !all_empty {
                        residual += 1;
                    }
                    g += step;
                }
            }
        }
    }
    unsafe {
        pg_mcxt_switch(old);
        sift_host_pg_mcxt_delete(scratch, err);
    }
    if failed || sampled == 0 {
        1.0
    } else {
        (residual as f64) / (sampled as f64)
    }
}

#[allow(clippy::too_many_arguments)]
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
    let mut a = leaf::preaggregate_pg::AggGroupUpdateCellsProv::new(
        eval_mask,
        g.cast(),
        (&raw mut bs).cast(),
        keys.cast_mut().cast(),
        argvec.cast_mut().cast(),
        acc.cast_mut().cast(),
        agg_mode.cast_mut().cast(),
    );
    unsafe { a.call(err) };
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
    err: *mut SiftErrBuf,
) {
    if eval_mask == 0 {
        let mut a = leaf::preaggregate_pg::AggGroupMergeDist::new(
            agg,
            u32::from(n),
            g.cast(),
            keys.cast_mut().cast(),
            v.cast(),
        );
        unsafe { a.call(err) };
        return;
    }
    let mut bs = super::elem_soa::all_rows_sel(n);
    unsafe { *argvec.add(agg as usize) = v };
    let mut a = leaf::preaggregate_pg::AggGroupUpdateDistCellsProv::new(
        agg,
        eval_mask,
        g.cast(),
        (&raw mut bs).cast(),
        keys.cast_mut().cast(),
        argvec.cast(),
    );
    unsafe { a.call(err) };
    unsafe { *argvec.add(agg as usize) = ptr::null_mut() };
}
