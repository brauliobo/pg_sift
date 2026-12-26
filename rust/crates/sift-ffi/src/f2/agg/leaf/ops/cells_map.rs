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

// ---- preagg_cells ----

pub(crate) unsafe fn sift_f2e_pg_cells_f64_sum_acc(hi: f64, lo: f64, n: i64, out: *mut CAggAcc) {
    let _a = unsafe {
        F2AggLeafArgs::ws(4, 7)
            .fs_arr([hi, lo])
            .is_arr([n])
            .ps([out.cast()])
            .qb(103)
    };
}

pub(crate) unsafe fn sift_f2e_pg_cells_view(
    pa: *mut c_void,
    pb: *const c_void,
    gran: *const c_void,
    out: *mut CPreaggCellsView,
) {
    let (a0, a1, a2, ag) = unsafe {
        (
            crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa, pb.cast_mut()]),
            crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()]),
            crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 2, &[pa]),
            crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 4, 0, &[gran.cast_mut()]),
        )
    };
    unsafe {
        let o = &mut *out;
        o.spec = a0.p[0];
        o.group = a0.p[1];
        o.fc = a0.p[2].cast();
        o.star = a0.p[3];
        o.cd = a0.p[4].cast();
        o.naggs = a0.s[0];
        o.nkeys = a0.s[1];
        o.has_ext = a0.b[0];
        o.ext_ndims = a0.s[2];
        o.has_dist = a0.b[1];
        o.eval_fclause_mask = a1.u[0];
        o.scope_mode = a1.w[0];
        o.key_dim = a1.p[0].cast();
        o.key_scale = a1.p[1].cast();
        o.key_type = a0.p[9].cast();
        o.dict = a1.p[2].cast();
        o.dist_dict = a1.p[3].cast();
        o.kb_n = a2.p[0].cast();
        o.kb_vec = a2.p[1].cast();
        o.kb_vp = a2.p[2].cast();
        o.kb_data = a2.p[3].cast();
        o.kb_valid = a2.p[4].cast();
        o.kb_any_null = a2.p[5].cast();
        o.dvec = a0.p[6].cast();
        o.ddata = a0.p[7];
        o.scratch = a0.p[8].cast();
        o.gran_ncells = ag.w[0];
        o.gran_granule = ag.w[1];
        o.gran_cells = ag.p[0];
        o.gran_pruned_all = ag.b[0];
        o.gran_soa = ag.p[1];
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_agg_info(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    out: *mut CCellsAggInfo,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([3, j])
            .ps([pa.cast_mut(), pb.cast_mut()])
            .qb(106)
    };
    unsafe {
        *out = CCellsAggInfo {
            src: a.w[1],
            idx: a.s[3],
            dist_kind: a.w[4] as u8,
            linear: a.b[0],
            agg_kind: a.w[0],
            arg_typid: a.w[2],
            arg_scale: a.u[1] as c_int,
            arg_class: a.w[3],
            agg_call: a.p[0],
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_line_acc(
    pb: *const c_void,
    j: c_int,
    pm: *const CSiftPreaggMeasure,
    out: *mut CAggAcc,
) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([4])
            .ss_arr([3, j])
            .ps([pb.cast_mut(), pm.cast_mut().cast(), out.cast()])
            .qb(104)
    };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_cells_hll_acc<R>(
    pb: *const c_void,
    gran: *const c_void,
    sk_idx: c_int,
    r: *const R,
    out: *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([3, sk_idx])
        .ps([
            pb.cast_mut(),
            gran.cast_mut(),
            r.cast_mut().cast(),
            out.cast(),
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_cells_cond_lookup(
    pb: *const c_void,
    granule: u32,
    cell_idx: u32,
    sidx: u16,
    rc: *mut u64,
    meas: *mut CSiftPreaggMeasure,
) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([4, granule, cell_idx, u32::from(sidx)])
            .ss_arr([4])
            .ps([pb.cast_mut(), meas.cast()])
            .qb(103)
    };
    if a.b[0] {
        unsafe { *rc = a.u[0] };
    }
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_cells_has_bin_out(pa: *const c_void, i: c_int) -> bool {
    let a2 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 2, &[pa.cast_mut()]) };
    let bin_out: *const *mut i64 = a2.p[8].cast();
    unsafe { !(*bin_out.add(i as usize)).is_null() }
}

pub(crate) unsafe fn sift_f2e_pg_cells_kb_bin_key(
    pa: *mut c_void,
    pb: *const c_void,
    i: c_int,
    vec: *mut CSiftVec,
    err: *mut SiftErrBuf,
) {
    let mut a =
        F2AggLeafArgs::default()
            .ws_arr([4])
            .ss_arr([4, i])
            .ps([pa, pb.cast_mut(), vec.cast()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_cells_dist_batch_read(
    gran: *const c_void,
    refs: *const *const CSiftPreaggDistRef,
    ncells: c_int,
    payloads: *mut *const u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([1, ncells])
        .ps([gran.cast_mut(), refs.cast_mut().cast(), payloads.cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok }
}

pub(crate) unsafe fn sift_f2e_pg_cells_ensure_fold_bufs(
    pa: *mut c_void,
    need: u32,
    naggs: c_int,
    cells_out: *mut *mut c_int,
    acc_out: *mut *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a0 = F2AggLeafArgs::default().ps([pa]);
    unsafe { call_b(106, &mut a0, err) };
    let mut a2 = F2AggLeafArgs::ws(0, 2).ps([pa]);
    unsafe { call_b(106, &mut a2, err) };
    let fold_cap = a0.s[3] as u32;
    let mut fold_cells: *mut c_int = a2.p[6].cast();
    let mut fold_acc: *mut CAggAcc = a2.p[7].cast();
    if need > fold_cap {
        let owner = unsafe { pg_chunk_cx(pa) };
        let ncap = need.max(fold_cap.saturating_mul(2));
        let nc =
            unsafe { pg_mcxt_alloc(owner, (ncap as usize) * size_of::<c_int>(), 0, false, err) };
        let na = unsafe {
            pg_mcxt_alloc(
                owner,
                (ncap as usize) * (naggs.max(1) as usize) * size_of::<CAggAcc>(),
                0,
                false,
                err,
            )
        };
        if nc.is_null() || na.is_null() {
            return false;
        }
        unsafe {
            pg_pfree(fold_cells.cast());
            pg_pfree(fold_acc.cast());
        }
        fold_cells = nc.cast();
        fold_acc = na.cast();
        let mut st = F2AggLeafArgs::ws(0, 4)
            .ws_arr([0, ncap])
            .ps([pa, ptr::null_mut(), nc, na]);
        unsafe { call_b(106, &mut st, err) };
        let mut rs = F2AggLeafArgs::ws(4, 0);
        rs.s[0] = 6; // fold_scratch_allocs
        rs.u[0] = 1;
        unsafe { call_a(A_STAT_PHASE, &mut rs, ptr::null_mut()) };
    }
    unsafe {
        *cells_out = fold_cells;
        *acc_out = fold_acc;
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_cells_scope_mult_scale<G>(
    _pa: *const c_void,
    pb: *const c_void,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const G,
    mult_out: *mut u32,
) -> bool {
    let a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(
            104,
            4,
            1,
            &[pb.cast_mut(), cd.cast_mut().cast(), grp.cast_mut().cast()],
        )
    };
    unsafe { *mult_out = a.u[0] as u32 };
    true
}

pub(crate) unsafe fn sift_f2e_pg_cells_scope_scale(
    pa: *const c_void,
    pb: *const c_void,
    acc: *mut CAggAcc,
    mult: u32,
) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([4, mult])
            .ss_arr([2])
            .ps([pb.cast_mut(), pa.cast_mut(), acc.cast()])
            .qb(104)
    };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_open(
    pa: *const c_void,
    dims_out: *mut *const c_void,
    ndims_out: *mut c_int,
) -> bool {
    let a0 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa.cast_mut()]) };
    let nd = a0.s[2];
    unsafe { *ndims_out = nd };
    let star = a0.p[3];
    if star.is_null() {
        return false;
    }
    let op = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(104, 3, 1, &[star]) };
    if !op.b[0] {
        return false;
    }
    for d in 0..nd {
        let dt = unsafe {
            F2AggLeafArgs::default()
                .ws_arr([3])
                .ss_arr([2, d])
                .ps([star])
                .qb(104)
        };
        if dt.p[0].is_null() {
            return false;
        }
        unsafe { *dims_out.add(d as usize) = dt.p[0] };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_dim_info(
    pa: *const c_void,
    pb: *const c_void,
    d: c_int,
    mode: *mut u32,
    nk: *mut c_int,
    kd: *mut c_int,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([8, d])
            .ps([pa.cast_mut(), pb.cast_mut()])
            .qb(106)
    };
    unsafe {
        *mode = a.w[0];
        *nk = a.s[0];
        let src: *const c_int = a.p[0].cast();
        for k in 0..a.s[0] as usize {
            *kd.add(k) = *src.add(k);
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_expand_all(
    dim: *const c_void,
    n: u16,
    active: *const u64,
    nkeys: c_int,
    kvecs: *const CSiftVec,
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u16, *const u32),
    cb_arg: *mut c_void,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3, u32::from(n)])
            .ss_arr([3, nkeys])
            .ps([
                dim.cast_mut(),
                active.cast_mut().cast(),
                kvecs.cast_mut().cast(),
                cb as usize as *mut c_void,
                cb_arg,
            ])
            .qb(104)
    };
}

// ---- preagg_map (migrated loops from f2_agg_pg_f2e_tot.c) ----

pub(crate) unsafe fn sift_f2e_pg_bind_map_aggs(
    spec_p: *const c_void,
    agg_leaf: *const c_int,
    o: *const CSiftF2GranOffer,
    pb_p: *mut c_void,
    parent_out: *mut c_int,
) -> bool {
    let sp = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    let oa = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 4, 1, &[o.cast_mut().cast()]) };
    let sc = unsafe { &*oa.p[5].cast::<SiftColSchema>() };
    let cols: *const SiftColDef = sc.cols.cast();
    let mut parent = -1i32;
    for j in 0..sp.naggs as usize {
        let ac = unsafe { &*sp.agg.add(j) };
        if ac.kind == SAGG_COUNT_STAR {
            continue;
        }
        let al = unsafe { *agg_leaf.add(j) };
        let p = if al < 0 {
            -1
        } else {
            i32::from(unsafe { (*cols.add(al as usize)).parent })
        };
        let aj = unsafe {
            F2AggLeafArgs::default()
                .ss_arr([3, j as c_int])
                .ps([ptr::null_mut(), pb_p, spec_p.cast_mut()])
                .qb(106)
        };
        if ac.arg.jmember == 0 || p < 0 || (parent >= 0 && p != parent) || aj.w[1] != ASRC_MEAS {
            return false;
        }
        parent = p;
        let mp = unsafe {
            F2AggLeafArgs::default()
                .ws_arr([4])
                .ss_arr([8, i32::from(ac.arg.jmember)])
                .ps([spec_p.cast_mut()])
                .qb(104)
        };
        let path = mp.p[0];
        let plen = unsafe { pg_list_len(path) };
        let last = unsafe { pg_list_nth(path, plen - 1) };
        let sv = unsafe { F2AggLeafArgs::default().ps([last]).qa(12) };
        let _sm = unsafe {
            F2AggLeafArgs::default()
                .ss_arr([7, j as c_int])
                .ps([ptr::null_mut(), pb_p, sv.p[0]])
                .qb(106)
        };
        unsafe { pg_list_free(path) };
    }
    unsafe { *parent_out = parent };
    true
}

pub(crate) unsafe fn sift_f2e_pg_pb_set_map_dim(pb: *mut c_void, dim: c_int) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([6, dim])
            .ps([ptr::null_mut(), pb])
            .qb(106)
    };
}

pub(crate) unsafe fn sift_f2e_pg_pb_map_fold_view(
    pb_p: *const c_void,
    spec_p: *const c_void,
    cd_out: *mut *const CSiftPreaggCubeDesc,
    dict_out: *mut *const CSiftKeyDict,
    map_dim_out: *mut c_int,
    naggs_out: *mut c_int,
) {
    let a1 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb_p.cast_mut()])
    };
    let map_dim = a1.s[3];
    let dict_base: *const CSiftKeyDict = a1.p[2].cast();
    unsafe {
        *cd_out = a1.u[2] as usize as *const CSiftPreaggCubeDesc;
        *map_dim_out = map_dim;
        *dict_out = if map_dim >= 0 {
            dict_base.add(map_dim as usize)
        } else {
            ptr::null()
        };
        *naggs_out = (*spec_p.cast::<CSiftAggSpec>()).naggs;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_map_match_cell<G>(
    spec_p: *const c_void,
    pb_p: *const c_void,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const G,
    key_bytes: *const c_char,
    key_len: u32,
    out: *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    let naggs = unsafe { (*spec_p.cast::<CSiftAggSpec>()).naggs };
    let kbytes = if key_len == 0 || key_bytes.is_null() {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(key_bytes.cast::<u8>(), key_len as usize) }
    };
    let mut matched = false;
    for j in 0..naggs {
        let mut aj = F2AggLeafArgs::default().ss_arr([3, j]).ps([
            ptr::null_mut(),
            pb_p.cast_mut(),
            spec_p.cast_mut(),
        ]);
        unsafe { call_b(106, &mut aj, err) };
        if aj.p[1].is_null() {
            continue;
        }
        let mbytes = unsafe { core::ffi::CStr::from_ptr(aj.p[1].cast::<c_char>()).to_bytes() };
        if mbytes == kbytes {
            let mut ma = F2AggLeafArgs::default()
                .ws_arr([4])
                .ss_arr([9, j, aj.s[3]])
                .ps([
                    spec_p.cast_mut(),
                    cd.cast_mut().cast(),
                    grp.cast_mut().cast(),
                    unsafe { out.add(j as usize) }.cast(),
                ]);
            if unsafe { call_b(104, &mut ma, err) } != SiftStatus::Ok {
                return false;
            }
            matched = true;
        }
    }
    matched
}

pub(crate) unsafe fn sift_f2e_pg_preagg_merge_cells<G>(
    pa: *mut c_void,
    pb: *const c_void,
    gran: *const G,
    cells: *const c_int,
    ncells: c_int,
    acc: *const CAggAcc,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ss_arr([6, ncells]).ps([
        pa,
        pb.cast_mut(),
        gran.cast_mut().cast(),
        cells.cast_mut().cast(),
        acc.cast_mut().cast(),
    ]);
    unsafe { call_b(104, &mut a, err) };
}
