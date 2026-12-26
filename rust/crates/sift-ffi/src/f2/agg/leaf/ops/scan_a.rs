//! Rust leaf wrappers & migrated orchestration for F2E (`f2e`, `f2e_flt`, `f2e_tot`, `prim`).
//!
//! Routes all throwing PG C-API calls through `sift_f2agg_leaf_a` and `sift_f2agg_leaf_b`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaPatch;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftColValue, SiftZone};
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::card_mstats::CSiftCardJoint;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ERR_OP, A_LIST_OP, A_MCXT_CREATE, A_MCXT_QUERY, A_MEM_ALLOC, A_MEM_TRACKER, A_REL_OPEN_CLOSE,
    A_STAT_PHASE, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, pg_bms_is_member, pg_chunk_cx,
    pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_alloc_huge, pg_mcxt_switch, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_cells::{
    CCellsAggInfo, CPreaggCellsView, CSiftPreaggDistRef, CSiftPreaggMeasure,
};
use crate::f2e_f2agg_ffi::preagg_cost_hdr::CPreaggCubeStatsCache;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_soa::CSoaFoldView;
use crate::f2e_f2agg_ffi::preagg_source_preds::{
    CSiftPreaggPlanPredQuery, sift_rs_preagg_layout_cube_preds_ok,
};
use crate::f2e_f2agg_ffi::preagg_time::{CSiftPreaggQual, CTimeBoundOut};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_bridge::CF2ScanBridgeView;
use crate::f2e_f2agg_ffi::scan_chunk_filter::{CF2ScanDecodeView, sift_f2_cfilt_apply_res};
use crate::f2e_f2agg_ffi::scan_verdict::CF2ScanVerdictView;
use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
use crate::f2e_f2agg_ffi::sink_ext_image::{CPullImageView, CSiftStrCell};
use crate::f2e_f2agg_ffi::two_preagg_star_read::{CSiftPreaggReadSpec, CTwoStarReadView};
use crate::f2e_f2agg_ffi::unit_zones::{
    CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggScanStats;
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

use crate::abi::SIFT_CDCOL_IS_NULL;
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
use crate::f2::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
use crate::f2::storage::abi::consts::SIFT_CFILT_WORDS;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

#[inline]
pub(crate) unsafe fn sift_f2e_pg_bms_is_member(x: c_int, bms: *const c_void) -> bool {
    unsafe { pg_bms_is_member(x, bms) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_alloc_huge_in_cx(
    cx: *mut HostMemCtx,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { pg_mcxt_alloc_huge(cx, bytes, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_totals_merge_cells(
    group: *mut c_void,
    accs: *const CAggAcc,
    stats: *mut c_void,
    nrows: u32,
    do_merge: bool,
    err: *mut SiftErrBuf,
) {
    if do_merge {
        let mut a = F2AggLeafArgs::default().ps([group, accs.cast_mut().cast()]);
        if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
            return;
        }
    }
    if !stats.is_null() {
        // SAFETY: `stats` is a valid `CSiftAggScanStats`.
        unsafe { (*stats.cast::<CSiftAggScanStats>()).rows += u64::from(nrows) };
    }
}

// ---- preagg_dist / scan_bridge / preagg_time / two_star / sink_ext_image ----

pub(crate) unsafe fn sift_f2e_pg_part_read_zones_cached(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    err: *mut SiftErrBuf,
) -> *const SiftZone {
    let _pv = unsafe { F2AggLeafArgs::ws(0, 68).qa(A_STAT_PHASE) };

    let mut oa = F2AggLeafArgs::ws(4, 1).ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut oa, err) };
    let rel = oa.p[0];
    let part = oa.p[1];

    let mut sa = F2AggLeafArgs::default().ws_arr([0, SEC_ZONES]).ps([part]);
    if unsafe { call_b(102, &mut sa, err) } != SiftStatus::Ok || sa.p[0].is_null() {
        return ptr::null();
    }
    let zs = sa.p[0];
    // `SiftSecDirEntry.len` is at offset 16 (u16 tag, u16 flags, u32 pad, u64 off, u64 len).
    let zs_len = unsafe { *(zs.cast::<u8>().add(16).cast::<u64>()) };

    let mut za = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([2, phys])
        .ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut za, err) };
    let ncols = za.w[0];
    let ng = za.w[1];
    if phys < 0
        || (phys as u32) >= ncols
        || zs_len != u64::from(ncols) * u64::from(ng) * (size_of::<SiftZone>() as u64)
    {
        return ptr::null();
    }
    if !za.p[2].is_null() {
        return za.p[2].cast();
    }
    let cx = unsafe { pg_chunk_cx(za.p[0]) };
    if za.p[1].is_null() {
        let arr = unsafe {
            pg_mcxt_alloc(
                cx,
                (ncols as usize) * size_of::<*mut c_void>(),
                0,
                true,
                err,
            )
        };
        if arr.is_null() {
            return ptr::null();
        }
        let mut set = F2AggLeafArgs::ws(4, 2)
            .bs_arr([true])
            .ps([o.cast_mut().cast(), arr]);
        unsafe { call_b(106, &mut set, err) };
    }
    let bytes = (ng as usize) * size_of::<SiftZone>();
    let z = unsafe { pg_mcxt_alloc(cx, bytes, 0, false, err) };
    if z.is_null() {
        return ptr::null();
    }
    let mut rd = F2AggLeafArgs::ws(1, 0).ps([rel, part, zs, z]).us_arr([
        (phys as u64) * u64::from(ng) * (size_of::<SiftZone>() as u64),
        bytes as u64,
    ]);
    if unsafe { call_b(102, &mut rd, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let mut set = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([2, phys])
        .bs_arr([false, true])
        .ps([o.cast_mut().cast(), z]);
    unsafe { call_b(106, &mut set, err) };
    z.cast()
}

pub(crate) unsafe fn sift_f2e_pg_star_push_exact_exceeds_point(dim: *const c_void) -> bool {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(104, 3, 0, &[dim.cast_mut()]) };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_bridge_view(s: *const c_void, out: *mut CF2ScanBridgeView) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 0, &[s.cast_mut()]) };
    let [p0, p1, p2, p3, p4, p5, p6, ..] = a.p;
    unsafe {
        *out = CF2ScanBridgeView {
            bridge: p0,
            bridge_skipped: p1.cast(),
            bridge_parts_skipped: p2.cast(),
            tid_range: a.b[0],
            tid_lo: a.u[0],
            tid_hi: a.u[1],
            preloaded: p3,
            cx: p4.cast(),
            preds: p5.cast(),
            ext_preds: p6.cast(),
            n_ext_preds: a.s[0],
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_verdict_view(
    scan: *const c_void,
    out: *mut CF2ScanVerdictView,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 0, &[scan.cast_mut()]) };
    unsafe {
        *out = CF2ScanVerdictView {
            preds: a.p[5].cast(),
            psets: a.p[8].cast(),
            npreds: a.s[2],
            nsink_leaves: a.s[3],
            ext_recheck: a.b[1],
            rowwin: a.p[9].cast(),
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_decode_view(s: *const c_void, out: *mut CF2ScanDecodeView) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 1, &[s.cast_mut()]) };
    unsafe {
        let o = &mut *out;
        o.preds = a.p[0].cast();
        o.npreds = a.s[0];
        o.has_sink = a.b[0];
        o.nret = a.s[1];
        o.ret_leaf = a.p[1].cast();
        o.sink_leaves = a.p[2].cast();
        o.nsink_leaves = a.s[2];
        o.sink_dict = a.p[3].cast();
        o.bytes_decoded = a.p[4].cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_set_bscores(s: *mut c_void, bscores: *mut f32) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 2, &[s, bscores.cast()]) };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_note_pruned_search(s: *mut c_void) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 3, &[s]) };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_note_bridge_probe(
    s: *mut c_void,
    bytes_comp: u64,
    kept: c_int,
    no_bridge: bool,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([4, kept])
            .us_arr([bytes_comp])
            .bs_arr([false, no_bridge])
            .ps([s])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_preds(
    scan: *mut c_void,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .bs_arr([true])
            .ss_arr([5, npreds])
            .ps([scan, preds.cast_mut().cast(), parts_skipped.cast()])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_recheck(scan: *mut c_void) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .bs_arr([true])
            .ss_arr([6])
            .ps([scan])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_heap_decide(scan: *mut c_void) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .bs_arr([true])
            .ss_arr([7])
            .ps([scan])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_zones(
    scan: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .bs_arr([true])
            .ss_arr([8, nzones])
            .ps([scan, zones.cast_mut().cast()])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_dyn_preds(
    scan: *mut c_void,
    preds: *const c_void,
    npreds: c_int,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .bs_arr([true])
            .ss_arr([9, npreds])
            .ps([scan, preds.cast_mut()])
            .qb(105)
    };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_zones(
    s: *const c_void,
    zones_out: *mut *const CSiftColPrune,
    nzones_out: *mut c_int,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 0, &[s.cast_mut()]) };
    unsafe {
        *zones_out = a.p[7].cast();
        *nzones_out = a.s[1];
    }
}

pub(crate) unsafe fn sift_f2e_pg_lg_nrows(lg: *const c_void) -> c_int {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 2, 0, &[lg.cast_mut()]) };
    a.s[1]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_bridge_load_tids(
    rel: *mut c_void,
    cd_map: *const c_void,
    g: u32,
    lg: *mut c_void,
    v: *const c_void,
    dg: *const c_void,
    snap: *mut c_void,
    tids: *mut u64,
    dead: *mut u64,
    n_out: *mut c_int,
    bytes_out: *mut u64,
    any_dead_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *bytes_out = 0;
        *any_dead_out = false;
    }
    let n = unsafe { sift_f2e_pg_lg_nrows(lg) };
    unsafe { *n_out = n };
    let mut ld = F2AggLeafArgs::ws(13, 0).ps([rel, lg]);
    ld.s[0] = 0; // SIFT_COL_TID_IDX
    ld.s[1] = 1;
    if unsafe { call_b(102, &mut ld, err) } != SiftStatus::Ok {
        return;
    }
    unsafe { *bytes_out = ld.u[0] };
    let mut td = F2AggLeafArgs::default().ws_arr([14, g]).ss_arr([n]).ps([
        v.cast_mut(),
        tids.cast(),
        cd_map.cast_mut(),
        dg.cast_mut(),
        snap,
        dead.cast(),
    ]);
    if unsafe { call_b(102, &mut td, err) } == SiftStatus::Ok {
        unsafe { *any_dead_out = td.b[0] };
    }
}

pub(crate) unsafe fn sift_f2e_pg_pbind_pred_class(pb: *const c_void) -> *const u8 {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 2, 2, &[pb.cast_mut()]) };
    a.p[0].cast()
}

pub(crate) unsafe fn sift_f2e_pg_eb_vqual_active(eb: *const c_void) -> *const c_void {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 2, 3, &[eb.cast_mut()]) };
    a.p[0]
}

pub(crate) unsafe fn sift_f2e_pg_tz_date_trunc_eq(
    d0: i32,
    d1: i32,
    stride: i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([6])
        .ss_arr([d0, d1])
        .is_arr([stride]);
    unsafe { call_a(33, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_time_bound_of(
    clause: *const c_void,
    out: *mut CTimeBoundOut,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(4, 0).ps([clause.cast_mut()]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
        return false;
    }
    unsafe {
        *out = CTimeBoundOut {
            vartype: a.w[0],
            attno: a.s[0],
            exact: a.b[1],
            empty: a.b[2],
            has_lo: a.b[3],
            has_hi: a.b[4],
            lo: a.i[0],
            hi: a.i[1],
            may_raise: a.b[5],
            safe_allow_inf: a.u[0] != 0,
            safe_lo: a.i[2],
            safe_hi: a.i[3],
        };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_partbind_quals_exc(
    pb: *const c_void,
    quals_out: *mut *const CSiftPreaggQual,
    nquals_out: *mut c_int,
    exc_out: *mut *const c_void,
    nexc_out: *mut c_int,
) {
    let a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()])
    };
    unsafe {
        *quals_out = a.p[6].cast();
        *nquals_out = a.s[0];
        *exc_out = a.p[9];
        *nexc_out = a.s[1];
    }
}

pub(crate) unsafe fn sift_f2e_pg_two_star_read_view(ctx: *mut c_void, out: *mut CTwoStarReadView) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 3, 0, &[ctx]) };
    unsafe {
        *out = CTwoStarReadView {
            pred: a.p[0].cast(),
            npred: a.s[0],
            pred_dim: a.p[1].cast(),
            dict: a.p[2].cast(),
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_two_star_in_values(
    ctx: *mut c_void,
    k: c_int,
    src: *const SiftColValue,
    nsrc: c_int,
    n_out: *mut u16,
    err: *mut SiftErrBuf,
) -> *const i64 {
    unsafe { *n_out = 0 };
    let mut a = F2AggLeafArgs::ws(3, 0).ps([ctx]);
    unsafe { call_b(106, &mut a, err) };
    let npred = a.s[0];
    let gcx: *mut HostMemCtx = a.p[4].cast();
    let vmem = a.p[5];
    if a.p[3].is_null() {
        // TwoStarIn is 24 bytes (src: ptr, nsrc: i32, n: u16, vals: ptr) -> 32 bytes aligned safely.
        let arr = unsafe { pg_mcxt_alloc(gcx, (npred.max(1) as usize) * 32, 0, true, err) };
        if arr.is_null() {
            return ptr::null();
        }
        let mut s = F2AggLeafArgs::ws(3, 1).ps([ctx, arr]);
        unsafe { call_b(106, &mut s, err) };
    }
    let mut cur = F2AggLeafArgs::default()
        .ws_arr([3])
        .ss_arr([2, k])
        .ps([ctx]);
    unsafe { call_b(106, &mut cur, err) };
    if cur.p[0] == src.cast_mut().cast() && cur.s[0] == nsrc {
        unsafe { *n_out = cur.w[0] as u16 };
        return cur.p[1].cast();
    }
    let bytes = (nsrc as usize) * size_of::<i64>();
    let mut we = F2AggLeafArgs::ws(2, 0).ps([vmem]).us_arr([bytes as u64]);
    unsafe { call_a(A_MEM_TRACKER, &mut we, err) };
    if we.b[0] {
        return ptr::null();
    }
    let mut al = F2AggLeafArgs::ws(3, 0).ps([vmem]).us_arr([bytes as u64]);
    if unsafe { call_a(A_MEM_TRACKER, &mut al, err) } != SiftStatus::Ok || al.p[0].is_null() {
        return ptr::null();
    }
    let v: *mut i64 = al.p[0].cast();
    for i in 0..nsrc as usize {
        unsafe { *v.add(i) = (*src.add(i)).v.i };
    }
    let mut su = F2AggLeafArgs::default()
        .ws_arr([6, nsrc as u32])
        .ss_arr([9])
        .ps([v.cast()]);
    unsafe { call_b(103, &mut su, err) };
    let uniq_n = su.u[0] as u16;
    let mut wr = F2AggLeafArgs::default()
        .ws_arr([3, u32::from(uniq_n)])
        .ss_arr([3, k, nsrc])
        .ps([ctx, src.cast_mut().cast(), v.cast()]);
    unsafe { call_b(106, &mut wr, err) };
    unsafe { *n_out = uniq_n };
    v
}

pub(crate) unsafe fn sift_f2e_pg_pull_image_view(
    p: *mut c_void,
    g: c_int,
    out: *mut CPullImageView,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([0, g])
            .ps([p])
            .qb(106)
    };
    unsafe {
        *out = CPullImageView {
            n: a.w[0],
            leaf: a.s[0],
            image_kind: a.w[1],
            poison: a.p[0].cast(),
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pull_image_finish(
    p: *mut c_void,
    g: c_int,
    n: u32,
    total: u32,
    doc_valid: *mut u64,
    blocks: *mut u32,
    lengths: *mut u32,
    offsets: *mut u32,
    data: *mut c_void,
    valid: *mut u64,
    child_type: u32,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([2, n, total, child_type])
            .ss_arr([1, g])
            .ps([
                p,
                doc_valid.cast(),
                blocks.cast(),
                lengths.cast(),
                offsets.cast(),
                data,
                valid.cast(),
            ])
            .qb(106)
    };
}

pub(crate) unsafe fn sift_f2e_pg_pull_read_and_patch_images(
    p: *mut c_void,
    leaf: c_int,
    img: *mut CSiftStrCell,
    tag: *mut u8,
    err: *mut SiftErrBuf,
) {
    let mut iv = F2AggLeafArgs::ws(2, 0).ps([p]);
    unsafe { call_b(106, &mut iv, err) };
    let gv = iv.p[1];
    let gm = iv.p[2];
    let mut rd = F2AggLeafArgs::ws(15, leaf).ps([gv, img.cast(), tag.cast()]);
    if unsafe { call_b(102, &mut rd, err) } != SiftStatus::Ok || gm.is_null() {
        return;
    }
    let mut it: CSiftColDeltaPatchIter = unsafe { core::mem::zeroed() };
    let mut init = F2AggLeafArgs::default()
        .ws_arr([18])
        .ss_arr([0, leaf + 1])
        .ps([(&raw mut it).cast(), gm]);
    unsafe { call_b(102, &mut init, err) };
    loop {
        let mut nx = F2AggLeafArgs::ws(18, 1).ps([(&raw mut it).cast()]);
        unsafe { call_b(102, &mut nx, err) };
        if nx.p[0].is_null() {
            break;
        }
        let pt = unsafe { &*nx.p[0].cast::<CSiftColDeltaPatch>() };
        let ord = usize::from(pt.row_ordinal);
        let isnull = (pt.flags & SIFT_CDCOL_IS_NULL) != 0;
        let vlen = u32::from(pt.vlen);
        unsafe {
            *tag.add(ord) = if (pt.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pt.tag
            } else {
                0
            };
            let copied = if isnull {
                ptr::null()
            } else {
                let dst = pg_mcxt_alloc(ptr::null_mut(), (vlen as usize).max(1), 0, false, err);
                if dst.is_null() {
                    return;
                }
                if vlen > 0 {
                    ptr::copy_nonoverlapping(
                        pt.val_bits as usize as *const u8,
                        dst.cast::<u8>(),
                        vlen as usize,
                    );
                }
                dst.cast::<c_char>()
            };
            *img.add(ord) = CSiftStrCell {
                p: copied,
                len: vlen,
                isnull,
            };
        }
    }
}
