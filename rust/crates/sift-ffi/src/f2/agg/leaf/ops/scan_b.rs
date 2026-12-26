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

// ---- Migrated `sift_agg_map_month_day_pair` & `sift_preagg_plan_layout_preds_ok` ----

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_map_month_day_pair(
    root: *mut c_void,
    rel: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    spec: *const c_void,
    indexes: *mut c_void,
    rows: f64,
    veto_io: *mut *mut c_void,
    cover_share_out: *mut f64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = 0 };
    if rows <= 0.0 || spec.is_null() {
        return SiftStatus::Ok;
    }
    // `spec->is_table` is in SiftAggSpec; read via spec_is_table or check base_idx.
    let spec_ref = unsafe { &*spec.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>() };
    let base_idx = if spec_ref.is_table {
        ptr::null_mut()
    } else {
        base
    };
    let mut rd = F2AggLeafArgs::ws(6, 8).ps([root, rel, heap, base_idx, spec.cast_mut()]);
    let st = unsafe { call_b(103, &mut rd, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let (full_days, window_days) = (rd.f[0], rd.f[1]);
    if !rd.b[0]
        || window_days <= 0.0
        || full_days <= 0.0
        || full_days >= window_days
        || full_days <= (window_days - full_days)
    {
        return SiftStatus::Ok;
    }
    let group_leaf = unsafe {
        let ext = spec_ref
            .ext
            .cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>();
        (*ext).elem.group_leaf
    };
    let mut month_oid = 0u32;
    let mut day_oid = 0u32;
    let nix = unsafe { pg_list_len(indexes) };
    for i in 0..nix {
        if month_oid != 0 && day_oid != 0 {
            break;
        }
        let ix = unsafe { pg_list_nth(indexes, i) };
        let mut ix_a = F2AggLeafArgs::default();
        // `IndexOptInfo.indexoid` via leaf_a or preagg_proj; open directly by reading IndexOptInfo.
        // `NodeTag` (4 bytes) + `indexoid` (Oid, 4 bytes) -> offset 4.
        let ix_oid = unsafe { *ix.cast::<u32>().add(1) };
        ix_a.w[0] = 1;
        ix_a.w[1] = ix_oid;
        ix_a.s[0] = 1; // AccessShareLock
        let st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut ix_a, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let idx_rel = ix_a.p[0];
        let mut da = F2AggLeafArgs::ws(6, 7).ps([heap, idx_rel, base]);
        let st = unsafe { call_b(103, &mut da, err) };
        let def = da.p[0];
        let mut cl = F2AggLeafArgs::ws(7, 1).ps([idx_rel]);
        unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if !def.is_null() {
            let def_r = unsafe {
                &*def.cast::<crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPreaggIndexSpec>()
            };
            if def_r.plan.ncubes > 0
                && def_r.lookup_decl.is_null()
                && def_r.group_leaf == group_leaf
            {
                let mut ma = F2AggLeafArgs::ws(5, 21).ps([def]);
                unsafe { call_b(103, &mut ma, err) };
                if month_oid == 0 && ma.b[0] {
                    month_oid = ix_oid;
                } else if day_oid == 0 && !ma.b[0] {
                    day_oid = ix_oid;
                }
            }
        }
    }
    if month_oid == 0 || day_oid == 0 {
        return SiftStatus::Ok;
    }
    if !veto_io.is_null() && unsafe { !(*veto_io).is_null() } {
        let vl = unsafe { *veto_io };
        for check_oid in [month_oid, day_oid] {
            let mut va = F2AggLeafArgs::default()
                .ws_arr([5, check_oid])
                .ss_arr([20])
                .ps([vl]);
            unsafe { call_b(103, &mut va, err) };
            if !va.p[0].is_null()
                && unsafe { core::ffi::CStr::from_ptr(va.p[0].cast::<c_char>()).to_bytes() }
                    == b"cube_cost_exceeds_raw"
            {
                return SiftStatus::Ok;
            }
        }
        let mut kept: *mut c_void = ptr::null_mut();
        let n = unsafe { pg_list_len(vl) };
        for i in 0..n {
            let entry = unsafe { pg_list_nth(vl, i) };
            let mut iv = F2AggLeafArgs::ws(1, 0).ps([unsafe { pg_list_nth(entry, 0) }]);
            unsafe { call_a(12, &mut iv, err) };
            let oid = iv.s[0] as u32;
            if oid == month_oid || oid == day_oid {
                continue;
            }
            let mut ap = F2AggLeafArgs::ws(5, 0).ps([kept, entry]);
            let st = unsafe { call_a(A_LIST_OP, &mut ap, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            kept = ap.p[0];
        }
        unsafe { *veto_io = kept };
    }
    if !cover_share_out.is_null() {
        unsafe { *cover_share_out = full_days / window_days };
    }
    unsafe { *out = month_oid };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_rs_preagg_plan_layout_preds_ok(
    q: *const CSiftPreaggPlanPredQuery,
) -> bool {
    if q.is_null() {
        return false;
    }
    let qr = unsafe { &*q };
    if qr.layout.is_null() {
        return false;
    }
    let lay = unsafe { &*qr.layout };
    for c in 0..lay.ncubes {
        if let Some(cb) = qr.cube_ok {
            let mut ca = F2AggLeafArgs::ws(2, 5).ps([
                cb as usize as *mut c_void,
                (&raw const lay.cube[c as usize]).cast_mut().cast(),
                qr.cube_arg,
            ]);
            if unsafe { call_b(105, &mut ca, ptr::null_mut()) } != SiftStatus::Ok || !ca.b[0] {
                continue;
            }
        }
        if unsafe { sift_rs_preagg_layout_cube_preds_ok(q, c) } {
            return true;
        }
    }
    false
}

// ---- GranuleFilter callbacks migrated from `f2_agg_pg_f2e.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_load_cols(
    ctx: *mut c_void,
    _g: u32,
    cols: *const c_int,
    ncols: c_int,
) -> u64 {
    let ga = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 0, &[ctx]) };
    let mut stack = [0i32; 64];
    let mut heap_v = Vec::new();
    let chunks_ptr = if (ncols as usize) <= stack.len() {
        for i in 0..ncols.max(0) as usize {
            stack[i] = unsafe { *cols.add(i) } + 1;
        }
        stack.as_ptr()
    } else {
        heap_v.resize(ncols as usize, 0);
        for i in 0..ncols as usize {
            heap_v[i] = unsafe { *cols.add(i) } + 1;
        }
        heap_v.as_ptr()
    };
    let ld = unsafe {
        F2AggLeafArgs::ws(13, 0)
            .ps([ga.p[0], ga.p[2], chunks_ptr.cast_mut().cast()])
            .ss_arr([0, ncols])
            .qb(102)
    };
    let bytes = ld.u[0];
    let _nb = unsafe { F2AggLeafArgs::ws(1, 1).ps([ctx]).us_arr([bytes]).qb(105) };
    bytes
}

use crate::f2::storage::abi::granule::CChunkRef;

#[inline]
unsafe fn gran_chunk_ref(rec: *const u8, idx: usize) -> CChunkRef {
    // `offsetof(SiftGranuleHeader, chunks) == 16`, `sizeof(SiftChunkRef) == 16`.
    unsafe { *rec.add(16).cast::<CChunkRef>().add(idx) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_load_whole(
    ctx: *mut c_void,
    _g: u32,
    dense: bool,
    bytes: *mut u64,
) -> bool {
    let ga = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 0, &[ctx]) };
    let rel = ga.p[0];
    let scan = ga.p[1];
    let lg = ga.p[2];
    let decided: *const bool = ga.p[6].cast();
    let rec: *const u8 = ga.p[7].cast();
    let loaded: *const bool = ga.p[8].cast();
    let lg_base = ga.u[0];
    let prefix_len = ga.u[1] as u32;
    let n = ga.s[0].max(0) as usize;

    let sv = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 0, 0, &[scan]) };
    let preds: *const SiftColPred = sv.p[5].cast();
    let mut first = u64::MAX;
    let mut last = 0u64;
    let mut want = Vec::with_capacity(n);
    let pay_sz = SIFT_PAGE_PAYLOAD as u64;
    for k in 0..n {
        let c = unsafe { (*preds.add(k)).col } + 1;
        if unsafe { *decided.add(k) || *loaded.add(c as usize) } {
            continue;
        }
        want.push(c);
        let cref = unsafe { gran_chunk_ref(rec, c as usize) };
        let end = u64::from(cref.off) + u64::from(cref.len);
        let from = u64::from(cref.off.max(prefix_len));
        if from < end {
            first = first.min((lg_base + from) / pay_sz);
            last = last.max((lg_base + end - 1) / pay_sz);
        }
    }
    if want.is_empty() || (!dense && first != u64::MAX && last - first > 1) {
        return false;
    }
    let ld = unsafe {
        F2AggLeafArgs::ws(13, 0)
            .ps([rel, lg, want.as_ptr().cast_mut().cast()])
            .ss_arr([0, want.len() as c_int])
            .qb(102)
    };
    unsafe { *bytes = ld.u[0] };
    let _nb = unsafe { F2AggLeafArgs::ws(1, 1).ps([ctx]).us_arr([ld.u[0]]).qb(105) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_runnable(ctx: *mut c_void, _g: u32, slot: c_int) -> bool {
    let ga = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 0, &[ctx]) };
    let s = slot as usize;
    unsafe {
        !*ga.p[6].cast::<bool>().add(s)
            && !*ga.p[5].cast::<bool>().add(s)
            && *ga.p[9].cast::<bool>().add(s)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_eval(
    ctx: *mut c_void,
    _g: u32,
    slot: c_int,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    let ga = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 0, &[ctx]) };
    let decided: *mut bool = ga.p[6].cast();
    let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
    let mut recheck = [0u64; SIFT_CFILT_WORDS + 2];
    let ev = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([2, slot])
            .ps([
                ctx,
                active.cast(),
                mask.as_mut_ptr().cast(),
                recheck.as_mut_ptr().cast(),
            ])
            .qb(105)
    };
    if !unsafe {
        sift_f2_cfilt_apply_res(
            ev.w[0],
            mask.as_mut_ptr(),
            recheck.as_ptr(),
            ev.b[0],
            nrows,
            active,
            nactive,
            decided.add(slot as usize),
        )
    } {
        return false;
    }
    let _st = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 3, &[ctx]) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_chunk_len(ctx: *mut c_void, _g: u32, col: c_int) -> u32 {
    let ga = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 1, 0, &[ctx]) };
    unsafe { gran_chunk_ref(ga.p[7].cast::<u8>(), (col + 1) as usize).len }
}
