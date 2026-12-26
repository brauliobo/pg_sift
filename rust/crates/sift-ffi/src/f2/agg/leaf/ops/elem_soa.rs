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

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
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

pub(super) fn all_rows_sel(n: u16) -> CSiftBatchSel {
    let mut bs: CSiftBatchSel = unsafe { zeroed() };
    bs.n_raw = n;
    bs.n_active = n;
    bs.all_active = true;
    for r in 0..usize::from(n) {
        bs.mask[r >> 6] |= 1u64 << (r & 63);
    }
    bs
}

// ---- preagg_elem, preagg_elem_where, preagg_count, scan_chunk_filter, scan_zones ----

pub(crate) unsafe fn sift_f2e_pg_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    leaf: c_int,
    kind: u32,
    err: *mut SiftErrBuf,
) -> *const crate::f2e_f2agg_ffi::preagg_elem::CSiftPartDict {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, kind])
        .ss_arr([leaf])
        .ps([rel, part.cast_mut()]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast::<crate::f2e_f2agg_ffi::preagg_elem::CSiftPartDict>()
}

pub(crate) unsafe fn sift_f2e_pg_gran_hdr_chunk_no_overflow(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    hdr_io: *mut *const c_void,
    rec_io: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut hdr = unsafe { *hdr_io };
    if hdr.is_null() {
        let mut oa = F2AggLeafArgs::ws(4, 1).ps([o.cast_mut().cast()]);
        unsafe { call_b(106, &mut oa, err) };
        let mut op = F2AggLeafArgs::default()
            .ws_arr([12, oa.w[0]])
            .ps([oa.p[0], oa.p[1], oa.p[2]]);
        if unsafe { call_b(102, &mut op, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe {
            *rec_io = op.p[0];
            *hdr_io = op.p[1];
        }
        hdr = op.p[1];
    }
    let mut ov = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([1, phys])
        .ps([hdr.cast_mut()]);
    unsafe { call_b(105, &mut ov, err) == SiftStatus::Ok && !ov.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_part_gran_nrows(
    rel: *mut c_void,
    part: *const c_void,
    dir_io: *mut *const c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut dir = unsafe { *dir_io };
    if dir.is_null() {
        let mut a = F2AggLeafArgs::ws(3, 0).ps([rel, part.cast_mut()]);
        if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok || a.p[0].is_null() {
            return 0;
        }
        dir = a.p[0];
        unsafe { *dir_io = dir };
    }
    u32::from(unsafe { (*dir.cast::<CSiftGranuleDesc>().add(g as usize)).nrows })
}

pub(crate) unsafe fn sift_f2e_pg_elem_eval_one(
    eev: *mut c_void,
    ev1: *const CSiftVec,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ws_arr([1, 1]).ss_arr([1]).ps([
        eev,
        ev1.cast_mut().cast(),
        keep.cast(),
    ]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        unsafe { *keep = 0 };
    }
}

pub(crate) unsafe fn sift_f2e_pg_group_merge_count(
    group: *mut c_void,
    count: u32,
    err: *mut SiftErrBuf,
) {
    let mut acc: CAggAcc = unsafe { zeroed() };
    acc.n = i64::from(count);
    let mut a = F2AggLeafArgs::default().ps([group, (&raw mut acc).cast()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_decode_keyp(
    v: *const c_void,
    col: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *const bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([17])
        .ss_arr([0, col, n])
        .ps([v.cast_mut()]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_decode_view(
    def: *const SiftColDef,
    v: *const c_void,
    col: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([17])
        .ss_arr([1, col, n, nrows])
        .bs_arr([as_dict])
        .ps([
            def.cast_mut().cast(),
            v.cast_mut(),
            rows.cast_mut().cast(),
            out.cast(),
        ]);
    unsafe { call_b(102, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_decode_payloads(
    v: *const c_void,
    leaf: c_int,
    cv: *mut CColView,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([17])
        .ss_arr([2, leaf])
        .ps([v.cast_mut(), cv.cast()]);
    unsafe { call_b(102, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pin_range_zone(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    leaf: c_int,
    range_type: u32,
    nvalues_out: *mut u32,
    min_out: *mut i64,
    max_out: *mut i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([7, g, range_type])
        .ss_arr([leaf])
        .ps([rel, pin]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
        return false;
    }
    unsafe {
        *nvalues_out = a.w[0];
        *min_out = a.i[0];
        *min_out.add(1) = a.i[1];
        *max_out = a.i[2];
        *max_out.add(1) = a.i[3];
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_pin_zones(
    rel: *mut c_void,
    pin: *mut c_void,
    leaf: c_int,
    err: *mut SiftErrBuf,
) -> *const SiftZone {
    let mut a = F2AggLeafArgs::ws(6, leaf).ps([rel, pin]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

// ---- TopK mem tracker (proj_merge.rs) ----

pub(crate) unsafe fn sift_f2e_pg_topk_mem_new(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(8, 0);
    if unsafe { call_a(A_MEM_TRACKER, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_end(mem: *mut c_void) {
    let _a = unsafe { F2AggLeafArgs::ws(9, 0).ps([mem]).qa(A_MEM_TRACKER) };
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_would_exceed(mem: *mut c_void, extra: usize) -> bool {
    let a = unsafe {
        F2AggLeafArgs::ws(2, 0)
            .ps([mem])
            .us_arr([extra as u64])
            .qa(A_MEM_TRACKER)
    };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_alloc(
    mem: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(3, 0).ps([mem]).us_arr([bytes as u64]);
    if unsafe { call_a(A_MEM_TRACKER, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_pressure(mem: *mut c_void, exact: bool) -> u32 {
    let a = unsafe {
        F2AggLeafArgs::ws(4, 0)
            .ps([mem])
            .bs_arr([exact])
            .qa(A_MEM_TRACKER)
    };
    a.w[0]
}

// ---- card_mstats::sift_f2e_pg_granule_cell_inputs (migrated loops) ----

#[repr(C)]
struct CSiftCardStatsViewPrefix {
    total_live_rows: u64,
    total_granules: u64,
    total_bytes: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    has_l0: bool,
    rows_from_pg: bool,
    cols: *const CSiftColCardStats,
    parts: *const c_void,
    sample: *const c_void,
    sample_zones: *const c_void,
    col_zones: *const c_void,
    ensure_col: *const c_void,
    scope: *const c_void,
    n_scope: u32,
    scope_total_rows: u64,
    joints: *const CSiftCardJoint,
    n_joints: u32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_granule_cell_inputs(
    view_p: *const c_void,
    ix_p: *const c_void,
    spec_p: *const c_void,
    total_live_out: *mut u64,
    nkeys_out: *mut c_int,
    leaves_out: *mut u16,
    ndvs_out: *mut f64,
    n_out: *mut c_int,
    joints_out: *mut *const CSiftCardJoint,
    njoints_out: *mut u32,
    err: *mut SiftErrBuf,
) {
    let view = if view_p.is_null() {
        None
    } else {
        Some(unsafe { &*view_p.cast::<CSiftCardStatsViewPrefix>() })
    };
    let spec = if spec_p.is_null() {
        None
    } else {
        Some(unsafe { &*spec_p.cast::<CSiftAggSpec>() })
    };
    unsafe {
        *total_live_out = view.map_or(0, |v| v.total_live_rows);
        *nkeys_out = spec.map_or(0, |s| s.nkeys);
        *n_out = 0;
        *joints_out = view.map_or(ptr::null(), |v| v.joints);
        *njoints_out = view.map_or(0, |v| v.n_joints);
    }
    let (Some(v), Some(sp)) = (view, spec) else {
        return;
    };
    if sp.nkeys == 0 || ix_p.is_null() || v.total_live_rows == 0 {
        return;
    }
    // Read `IndexOptInfo.indexkeys` and `ncolumns` via `leaf_b`? No, call `sift_pg_pp_plan_op` or read via `leaf_b` op 101 w=15.
    // Actually `IndexOptInfo` layout varies across PG versions — get `indexkeys` + `ncolumns` safely from C or call leaf_b!
    let mut nk = 0i32;
    for i in 0..(sp.nkeys as usize) {
        if (nk as usize) >= SIFT_CARD_MAX_PREDS {
            break;
        }
        let key = unsafe { &*sp.key.add(i) };
        let mut leaf = -1i32;
        if key.jleaf > 0 {
            leaf = key.jleaf - 1;
        } else if key.attno > 0 {
            let mut ix_a = F2AggLeafArgs::ws(15, 0)
                .bs_arr([false, true])
                .ps([ptr::null_mut(), ix_p.cast_mut()]);
            unsafe { call_b(101, &mut ix_a, err) };
            let keys: *const i16 = ix_a.p[0].cast();
            let ncols_ix = ix_a.s[2];
            for c in 0..ncols_ix {
                if i32::from(unsafe { *keys.add(c as usize) }) == i32::from(key.attno) {
                    let mut cl = F2AggLeafArgs::ws(15, 0)
                        .ps([ptr::null_mut(), ix_p.cast_mut()])
                        .ss_arr([c]);
                    if unsafe { call_b(101, &mut cl, err) } != SiftStatus::Ok {
                        unsafe { *n_out = 0 };
                        return;
                    }
                    leaf = cl.s[0];
                    break;
                }
            }
        }
        if leaf >= 0 && (leaf as u32) < v.ncols {
            let mut ca = F2AggLeafArgs::default().ws_arr([15, leaf as u32]).ps([
                ptr::null_mut(),
                ix_p.cast_mut(),
                view_p.cast_mut(),
            ]);
            if unsafe { call_b(101, &mut ca, err) } != SiftStatus::Ok {
                nk = 0;
                break;
            }
            if !ca.p[0].is_null() {
                let cs = unsafe { &*ca.p[0].cast::<CSiftColCardStats>() };
                if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                    unsafe {
                        *leaves_out.add(nk as usize) = leaf as u16;
                        *ndvs_out.add(nk as usize) = cs.ndv_est;
                    }
                    nk += 1;
                }
            }
        }
    }
    unsafe { *n_out = nk };
}

// ---- preagg_soa (migrated 6 loops from f2_agg_pg_f2e.c) ----

static SOA_HAS_BIN: [AtomicBool; SIFT_AGG_MAX_KEYS] =
    [const { AtomicBool::new(false) }; SIFT_AGG_MAX_KEYS];

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_soa_build_read_spec_masks(
    pa: *const c_void,
    pb: *const c_void,
    _o: *const CSiftF2GranOffer,
    allow_soa_only: bool,
    spec: *mut CSiftPreaggReadSpec,
    cd_out: *mut *const CSiftPreaggCubeDesc,
    dict_out: *mut *const CSiftKeyDict,
    pred_dim_out: *mut *const c_int,
    quals_out: *mut *const CSiftPreaggQual,
    nquals_out: *mut c_int,
    qual_dim_out: *mut *const c_int,
) {
    let a0 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa.cast_mut(), pb.cast_mut()])
    };
    let a1 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()])
    };
    let a9 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 9, &[pa.cast_mut()]) };

    let naggs = a0.s[0];
    let nkeys = a0.s[1];
    let ext_ndims = a0.s[2];
    let has_ext = a0.b[0];
    let has_dist = a0.b[1];
    let has_fc = !a0.p[2].is_null();
    let nfcols = a9.s[0];
    let has_scope_w = a9.b[0];

    let key_dim: *const c_int = a1.p[0].cast();
    let qual_dim: *const c_int = a1.p[5].cast();
    let fcol_dim: *const c_int = a1.p[7].cast();
    let nqual_leaves = a1.s[2];
    let map_dim = a1.s[3];
    let is_wire_soa = a1.b[1];

    unsafe {
        *cd_out = a0.p[4].cast();
        *dict_out = a1.p[2].cast();
        *pred_dim_out = a1.p[4].cast();
        *quals_out = a1.p[6].cast();
        *nquals_out = a1.s[0];
        *qual_dim_out = qual_dim;
    }
    let sp = unsafe { &mut *spec };
    for i in 0..nkeys as usize {
        let d = unsafe { *key_dim.add(i) };
        if d >= 0 {
            sp.dim_mask |= 1u16 << d;
        }
    }
    for k in 0..nqual_leaves as usize {
        let d = unsafe { *qual_dim.add(k) };
        if d >= 0 {
            sp.dim_mask |= 1u16 << d;
        }
    }
    if has_fc && !fcol_dim.is_null() {
        for k in 0..nfcols as usize {
            let d = unsafe { *fcol_dim.add(k) };
            if d >= 0 {
                sp.dim_mask |= 1u16 << d;
            }
        }
    }
    let scope_dim = a1.w[2] as c_int;
    if scope_dim >= 0 {
        sp.dim_mask |= 1u16 << scope_dim;
    }
    if map_dim >= 0 {
        sp.dim_mask |= 1u16 << map_dim;
        sp.need_bins = true;
    }
    if has_ext {
        for d in 0..ext_ndims {
            let sd = unsafe {
                F2AggLeafArgs::default()
                    .ss_arr([8, d])
                    .ps([pa.cast_mut(), pb.cast_mut()])
                    .qb(106)
            };
            let skd: *const c_int = sd.p[0].cast();
            for k in 0..sd.s[0] as usize {
                let kd = unsafe { *skd.add(k) };
                if kd >= 0 {
                    sp.dim_mask |= 1u16 << kd;
                }
            }
        }
    }
    let mut has_hll = false;
    for j in 0..naggs {
        let aj = unsafe {
            F2AggLeafArgs::default()
                .ss_arr([3, j])
                .ps([pa.cast_mut(), pb.cast_mut()])
                .qb(106)
        };
        let src = aj.w[1];
        let idx = aj.s[3];
        match src {
            ASRC_MEAS => sp.meas_mask |= 1u16 << idx,
            ASRC_DIM | ASRC_DIM_DIST => sp.dim_mask |= 1u16 << idx,
            ASRC_DIST => sp.dist_mask |= 1u64 << idx,
            ASRC_HLL => {
                sp.sketch_mask |= 1u16 << idx;
                has_hll = true;
            }
            _ => {}
        }
    }
    sp.soa_only = allow_soa_only
        && is_wire_soa
        && map_dim < 0
        && !has_ext
        && !has_dist
        && !has_scope_w
        && !has_fc
        && !has_hll;
}

pub(crate) unsafe fn sift_f2e_pg_soa_fold_prepare(
    pa: *mut c_void,
    pb: *const c_void,
    out: *mut CSoaFoldView,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a0 = F2AggLeafArgs::default().ps([pa, pb.cast_mut()]);
    unsafe { call_b(106, &mut a0, err) };
    let naggs = a0.s[0];
    let nkeys = a0.s[1];
    let mut cells_p: *mut c_int = ptr::null_mut();
    let mut acc_p: *mut CAggAcc = ptr::null_mut();
    if !unsafe {
        super::cells_map::sift_f2e_pg_cells_ensure_fold_bufs(
            pa,
            SIFT_VEC_LEN as u32,
            naggs,
            &mut cells_p,
            &mut acc_p,
            err,
        )
    } {
        return false;
    }
    let mut a1 = F2AggLeafArgs::ws(0, 1).ps([ptr::null_mut(), pb.cast_mut()]);
    unsafe { call_b(106, &mut a1, err) };
    let mut a2 = F2AggLeafArgs::ws(0, 2).ps([pa]);
    unsafe { call_b(106, &mut a2, err) };
    let bin_out: *const *mut i64 = a2.p[8].cast();
    for i in 0..(nkeys as usize).min(SIFT_AGG_MAX_KEYS) {
        SOA_HAS_BIN[i].store(unsafe { !(*bin_out.add(i)).is_null() }, Ordering::Relaxed);
    }
    unsafe {
        *out = CSoaFoldView {
            cd: a0.p[4].cast(),
            naggs,
            nkeys,
            nquals: a1.s[0],
            quals: a1.p[6].cast(),
            pred_dim: a1.p[4].cast(),
            qual_dim: a1.p[5].cast(),
            key_dim: a1.p[0].cast(),
            key_scale: a1.p[1].cast(),
            key_type: a0.p[9].cast(),
            dict: a1.p[2].cast(),
            fold_acc: acc_p,
            kb_data: a2.p[3].cast(),
            kb_vec: a2.p[1].cast(),
            kb_vp: a2.p[2].cast(),
            kb_valid: a2.p[4].cast(),
            kb_any_null: a2.p[5].cast(),
            has_bin_out: SOA_HAS_BIN.as_ptr().cast::<bool>(),
        };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_soa_finish_batch(
    pa: *mut c_void,
    pb: *const c_void,
    _cd: *const CSiftPreaggCubeDesc,
    acc: *const CAggAcc,
    nout: u16,
    used_dict32: bool,
    err: *mut SiftErrBuf,
) {
    let mut a0 = F2AggLeafArgs::default().ps([pa, pb.cast_mut()]);
    unsafe { call_b(106, &mut a0, err) };
    let mut a1 = F2AggLeafArgs::ws(0, 1).ps([ptr::null_mut(), pb.cast_mut()]);
    unsafe { call_b(106, &mut a1, err) };
    let mut a2 = F2AggLeafArgs::ws(0, 2).ps([pa]);
    unsafe { call_b(106, &mut a2, err) };
    let nkeys = a0.s[1];
    let key_dim: *const c_int = a1.p[0].cast();
    let bin_out: *const *mut i64 = a2.p[8].cast();
    let kb_vec: *mut CSiftVec = a2.p[1].cast();
    for i in 0..nkeys as usize {
        if unsafe { *key_dim.add(i) >= 0 && !(*bin_out.add(i)).is_null() } {
            let mut ba = F2AggLeafArgs::default()
                .ws_arr([4])
                .ss_arr([4, i as c_int])
                .ps([pa, pb.cast_mut(), unsafe { kb_vec.add(i) }.cast()]);
            if unsafe { call_b(104, &mut ba, err) } != SiftStatus::Ok {
                return;
            }
        }
    }
    if used_dict32 {
        let _st = unsafe { F2AggLeafArgs::ws(5, 0).us_arr([1]).qa(A_STAT_PHASE) };
    }
    let mut ct = F2AggLeafArgs::ws(0, 7).ws_arr([0, u32::from(nout)]).ps([
        a0.p[1],
        pb.cast_mut(),
        a2.p[2],
        acc.cast_mut().cast(),
    ]);
    unsafe { call_b(104, &mut ct, err) };
}
