//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::{CRelFileLocator, CSiftGranuleDesc};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColValue, SiftZone};
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::card_mstats::{CSiftCardJoint, CSiftColCardStats};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_MCXT_CREATE, A_MCXT_QUERY, A_MEM_TRACKER, A_STAT_PHASE, F2AggLeafArgs, call_a, call_b,
    pg_chunk_cx, pg_list_free, pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current,
    pg_mcxt_switch, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_cells::{
    CCellsAggInfo, CPreaggCellsView, CSiftPreaggDistRef, CSiftPreaggMeasure,
};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPlanSnapshot;
use crate::f2e_f2agg_ffi::preagg_cost_hdr::CPreaggCubeStatsCache;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_soa::CSoaFoldView;
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::f2e_f2agg_ffi::unit_zones::{
    CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaGranMap;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;

use crate::f2::agg::consts::ASRC_DIM;
use crate::f2::agg::consts::ASRC_DIM_DIST;
use crate::f2::agg::consts::ASRC_DIST;
use crate::f2::agg::consts::ASRC_HLL;
use crate::f2::agg::consts::ASRC_MEAS;
use crate::f2::agg::consts::SEC_ZONES;
use crate::f2::agg::consts::SIFT_CARD_MAX_PREDS;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_NDV;
use crate::f2::agg::consts::SIFT_DERIVED_READY;
use crate::f2::agg::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::agg::consts::SIFT_PSYN_HAS_CUBE_STATS;
use crate::f2::agg::consts::SIFT_PSYN_HAS_FAMILY_META;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_AGG_MAX_KEYS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GLOBAL_GEN;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

// ---- preagg_filter & preagg_cells (migrated loops from f2_agg_pg_f2e_flt.c) ----

pub(crate) unsafe fn sift_f2e_pg_fcols_alloc_init(
    spec: *const c_void,
    f: *mut SiftPreaggFcols,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a9 = F2AggLeafArgs::ws(0, 9).ps([ptr::null_mut(), ptr::null_mut(), spec.cast_mut()]);
    unsafe { call_b(106, &mut a9, err) };
    let nfcols = a9.s[0];
    let nflt = a9.s[1] as usize;
    let nvec = a9.s[2].max(1) as usize;
    let fvec = a9.s[3] as usize;
    let clause_sz = a9.u[0] as usize;
    let filter_list = a9.p[1];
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
        let mut ba = F2AggLeafArgs::ws(1, 0).ps([
            unsafe { pg_list_nth(filter_list, k as c_int) },
            spec.cast_mut(),
            unsafe { cl_p.cast::<u8>().add(k * clause_sz) }.cast(),
        ]);
        if unsafe { call_b(104, &mut ba, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *(*f).clause_ok.add(k) = ba.b[0] };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_clause_npred(clauses: *const c_void, fidx: c_int) -> c_int {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([2, fidx, -1])
            .ps([clauses.cast_mut()])
            .qb(106)
    };
    a.s[0]
}

pub(crate) unsafe fn sift_f2e_pg_clause_pred_at(
    clauses: *const c_void,
    fidx: c_int,
    p: c_int,
    pred_ptr_out: *mut *const c_void,
    group_out: *mut c_int,
    vec_out: *mut c_int,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([2, fidx, p])
            .ps([clauses.cast_mut()])
            .qb(106)
    };
    unsafe {
        *pred_ptr_out = a.p[0];
        *group_out = a.s[1];
        *vec_out = a.s[2];
    }
}

pub(crate) unsafe fn sift_f2e_pg_pred_info(pred: *const c_void, out: *mut CFilterPredInfo) {
    let a = unsafe {
        F2AggLeafArgs::ws(1, 2)
            .bs_arr([true])
            .ps([pred.cast_mut()])
            .qb(106)
    };
    unsafe {
        *out = CFilterPredInfo {
            op: a.w[0],
            kind: a.w[1],
            group: a.s[1],
            vec: a.s[2],
            i: a.i[0],
            f: a.f[0],
            empty_array: a.b[0],
            set_empty: a.b[1],
            set_has_nan: a.b[2],
            set_n: a.w[2],
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_pred_set_val(
    pred: *const c_void,
    idx: u32,
    is_int: bool,
    out: *mut SiftColValue,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([1, idx])
            .ss_arr([3])
            .bs_arr([is_int])
            .ps([pred.cast_mut(), out.cast()])
            .qb(106)
    };
}

pub(crate) unsafe fn sift_f2e_pg_schema_defs(
    schema: *const c_void,
    defs_out: *mut *const SiftColDef,
    ndefs_out: *mut c_int,
) {
    let sc = unsafe { &*schema.cast::<SiftColSchema>() };
    unsafe {
        *defs_out = sc.cols.cast();
        *ndefs_out = sc.ncols;
    }
}

pub(crate) unsafe fn sift_f2e_pg_col_def_flags(
    d: *const SiftColDef,
    is_wide_out: *mut bool,
    has_path_out: *mut bool,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 1, 4, &[d.cast_mut().cast()]) };
    unsafe {
        *is_wide_out = a.b[0];
        *has_path_out = a.b[1];
    }
}

pub(crate) unsafe fn sift_f2e_pg_filter_agg_info(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    out: *mut CFilterAggBindInfo,
) {
    let a0 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa.cast_mut(), pb.cast_mut()])
    };
    let a2 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 2, &[pa.cast_mut()]) };
    let mut info = CFilterAggBindInfo {
        fc: a0.p[2].cast(),
        first: a2.p[9].cast(),
        ..Default::default()
    };
    if !pb.is_null() {
        let a1 = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()])
        };
        info.has_cond_streams = a1.b[0];
        info.fcol_dim = a1.p[7].cast();
    }
    if j >= 0 && j < a0.s[0] {
        let aj = unsafe {
            F2AggLeafArgs::default()
                .ss_arr([3, j])
                .ps([pa.cast_mut(), pb.cast_mut()])
                .qb(106)
        };
        info.agg_kind = aj.w[0];
        info.fclause = aj.s[0];
        info.arg_jleaf = aj.s[1];
        info.arg_derive = aj.s[2];
        info.agg_leaf = aj.u[0] as c_int;
        info.pb_src = aj.w[1];
    }
    unsafe { *out = info };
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([5, fclause, leaf])
        .bs_arr([is_count_star])
        .ps([
            pa.cast_mut(),
            o.cast_mut().cast(),
            pb.cast_mut(),
            out_agg_bind,
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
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
            .ps([ptr::null_mut(), pb])
            .qb(106)
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pb_fcols_info(
    pb: *const c_void,
    cd: *mut *const CSiftPreaggCubeDesc,
    fcol_dim: *mut *const c_int,
    dict: *mut *const CSiftKeyDict,
    eval_mask: *mut u64,
    res_mask: *mut u64,
    agg_mode: *mut *const u8,
) {
    let a1 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()])
    };
    unsafe {
        *cd = a1.u[2] as usize as *const CSiftPreaggCubeDesc;
        *fcol_dim = a1.p[7].cast();
        *dict = a1.p[2].cast();
        *eval_mask = a1.u[0];
        *res_mask = a1.u[1];
        *agg_mode = a1.p[8].cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_residual_part_zone_check(
    o: *const CSiftF2GranOffer,
    phys_leaf: c_int,
    z_out: *mut SiftZone,
    nrows_out: *mut u32,
    bloom_out: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut oa = F2AggLeafArgs::ws(4, 1).ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut oa, err) };
    unsafe {
        *nrows_out = oa.w[1];
        *bloom_out = oa.u[0];
    }
    let part_ncols = oa.w[2];
    if phys_leaf < 0 || (phys_leaf as u32) >= part_ncols {
        return false;
    }
    let mut sa = F2AggLeafArgs::default()
        .ws_arr([0, SEC_ZONES])
        .ps([oa.p[1]]);
    if unsafe { call_b(102, &mut sa, err) } != SiftStatus::Ok || sa.p[0].is_null() {
        return false;
    }
    let mut za = F2AggLeafArgs::ws(4, 2).ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut za, err) };
    let ng = za.w[1];
    let mut rd = F2AggLeafArgs::ws(1, 0)
        .ps([oa.p[0], oa.p[1], sa.p[0], z_out.cast()])
        .us_arr([
            ((phys_leaf as u64) * u64::from(ng) + u64::from(oa.w[0]))
                * (size_of::<SiftZone>() as u64),
            size_of::<SiftZone>() as u64,
        ]);
    unsafe { call_b(102, &mut rd, err) == SiftStatus::Ok }
}

type F2eClauseEmptyCb = unsafe extern "C" fn(
    *const SiftPreaggFcols,
    *const c_int,
    *const c_void,
    *mut c_void,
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
    heap: *mut c_void,
    base: *mut c_void,
    store: *const c_void,
    res_mask: u64,
    check_fn: F2eClauseEmptyCb,
    err: *mut SiftErrBuf,
) -> f64 {
    let old = unsafe { pg_mcxt_current() };
    let mut ca = F2AggLeafArgs::ws(2, 0).ps([
        old.cast(),
        c"sift preagg residual sample".as_ptr().cast_mut().cast(),
    ]);
    if unsafe { call_a(A_MCXT_CREATE, &mut ca, err) } != SiftStatus::Ok || ca.p[0].is_null() {
        return 1.0;
    }
    let scratch: *mut HostMemCtx = ca.p[0].cast();
    unsafe { pg_mcxt_switch(scratch) };
    let mut sampled = 0u64;
    let mut residual = 0u64;
    let mut failed = false;

    let mut pa = F2AggLeafArgs::ws(16, 0).ps([base, scratch.cast()]);
    if unsafe { call_b(101, &mut pa, err) } != SiftStatus::Ok {
        failed = true;
    }
    let mut plan_ptr = pa.p[0];
    if !failed && heap == base && !plan_ptr.is_null() {
        let mut st_a = F2AggLeafArgs::ws(3, 0).ps([base]);
        if unsafe { call_a(22, &mut st_a, err) } == SiftStatus::Ok {
            let mut sv = F2AggLeafArgs::ws(16, 1).ps([base, st_a.p[0], plan_ptr, scratch.cast()]);
            if unsafe { call_b(101, &mut sv, err) } == SiftStatus::Ok {
                plan_ptr = sv.p[0];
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
        let mut sm = F2AggLeafArgs::default().bs_arr([true]).ps([base]);
        let schema = if unsafe { call_a(22, &mut sm, err) } == SiftStatus::Ok {
            sm.p[1]
        } else {
            ptr::null_mut()
        };
        for p in 0..plan.npartitions.max(0) as usize {
            if sampled >= 64 || failed {
                break;
            }
            let pl = unsafe { &*plan.partlists.add(p) };
            let part_id = unsafe {
                (*plan
                    .partitions
                    .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>()
                    .add(p))
                .part_id
            };
            for j in 0..pl.nparts as usize {
                if sampled >= 64 || failed {
                    break;
                }
                let desc = unsafe { &*pl.parts.add(j) };
                if desc.ngranules == 0 || desc.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                let mut po = F2AggLeafArgs::ws(19, 0)
                    .ps([base, store.cast_mut(), (desc as *const _ as *mut c_void)])
                    .ss_arr([part_id as i32]);
                if unsafe { call_b(102, &mut po, err) } != SiftStatus::Ok {
                    failed = true;
                    break;
                }
                let part = po.p[0];
                if part.is_null() {
                    continue;
                }
                let mut sa = F2AggLeafArgs::default().ws_arr([0, SEC_ZONES]).ps([part]);
                if unsafe { call_b(102, &mut sa, err) } != SiftStatus::Ok || sa.p[0].is_null() {
                    continue;
                }
                let zs = sa.p[0];
                let mut gd = F2AggLeafArgs::ws(3, 0).ps([base, part]);
                if unsafe { call_b(102, &mut gd, err) } != SiftStatus::Ok || gd.p[0].is_null() {
                    continue;
                }
                let gdir: *const CSiftGranuleDesc = gd.p[0].cast();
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
                        if !unsafe { check_fn(f, first, schema, base, part, zs, g, nrows, fidx) } {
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
        sift_host_pg_mcxt_delete(scratch.cast(), err);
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
    let mut a = F2AggLeafArgs::ws(0, 2).us_arr([eval_mask]).ps([
        g,
        (&raw mut bs).cast(),
        keys.cast_mut().cast(),
        argvec.cast_mut().cast(),
        acc.cast_mut().cast(),
        agg_mode.cast_mut().cast(),
    ]);
    unsafe { call_b(104, &mut a, err) };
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
        let mut a = F2AggLeafArgs::default()
            .ss_arr([3, agg])
            .ws_arr([0, u32::from(n)])
            .ps([g, keys.cast_mut().cast(), v.cast()]);
        unsafe { call_b(104, &mut a, err) };
        return;
    }
    let mut bs = super::elem_soa::all_rows_sel(n);
    unsafe { *argvec.add(agg as usize) = v };
    let mut a = F2AggLeafArgs::default()
        .ss_arr([4, agg])
        .us_arr([eval_mask])
        .ps([
            g,
            (&raw mut bs).cast(),
            keys.cast_mut().cast(),
            argvec.cast(),
        ]);
    unsafe { call_b(104, &mut a, err) };
    unsafe { *argvec.add(agg as usize) = ptr::null_mut() };
}
