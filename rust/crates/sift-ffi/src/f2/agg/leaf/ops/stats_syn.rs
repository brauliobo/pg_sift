//! Rust leaf wrappers & migrated orchestration for `colstat`, `synopsis`, `card_shm`, `preagg_patch`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaPatch;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::card_mstats::{CSiftCardJoint, CSiftColCardStats};
use crate::f2e_f2agg_ffi::card_shm::{
    CCardShmKey, CCardShmViewExport, CCardShmViewImport, CSiftSampleGranule,
};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ERR_OP, A_MCXT_CREATE, F2AggLeafArgs, call_a, call_b, pg_mcxt_alloc, pg_mcxt_current,
    pg_mcxt_switch,
};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPlanPartList;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_patch::{CPatchCheckView, CRepatchView};
use crate::f2e_f2agg_ffi::synopsis::CSiftCardPartition;
use crate::f2e_f2agg_ffi::synopsis::{
    CSiftColPlanSynopsis, CSynBuiltView, CSynMetaInfo, CSynPlanInfo,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;
use sift_abi::ffi::CSiftCardZone;

use crate::abi::SAGG_SRC_ATTR;
use crate::abi::SIFT_CDCOL_IS_NULL;
use crate::f2::agg::consts::HEAP_TABLE_AM_OID;
use crate::f2::agg::consts::SIFT_COL_SYNOPSIS_MAX_COLS;
use crate::f2::agg::consts::SIFT_CSYN_ALL_PARTS;

// ---- card_shm ----

pub(crate) unsafe fn sift_f2e_pg_card_shm_attach(
    rel: *mut c_void,
    bytes: usize,
    failed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { *failed_out = false };
    let mut a = F2AggLeafArgs::ws(13, 0).ps([rel]).us_arr([bytes as u64]);
    if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
        unsafe { *failed_out = true };
        return ptr::null_mut();
    }
    unsafe { *failed_out = a.b[0] };
    a.p[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_card_shm_make_key_inputs(
    rel: *mut c_void,
    cr: *const c_void,
    plan: *const c_void,
    slabs: *mut bool,
    ncols: *mut c_int,
    timed: *mut bool,
    shash: *mut u32,
    nparts: *mut c_int,
    loc: *mut CRelFileLocator,
    mver: *mut u64,
    trows: *mut u64,
    tdead: *mut u64,
    tbytes: *mut u64,
    fgen: *mut u64,
    fblk: *mut u32,
    tparts: *mut u32,
) {
    let ra = unsafe { F2AggLeafArgs::default().ps([rel]).qa(21) };
    let ca = unsafe {
        F2AggLeafArgs::ws(15, 0)
            .bs_arr([true])
            .ps([cr.cast_mut()])
            .qb(101)
    };
    let pa = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(101, 6, 0, &[plan.cast_mut()]) };
    let an = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(101, 14, 0, &[plan.cast_mut()]) };
    unsafe {
        *slabs = pa.b[0];
        *ncols = ca.s[0];
        *timed = ca.b[0];
        *shash = ca.w[0];
        *nparts = pa.s[0];
        *loc = CRelFileLocator {
            spc_oid: ra.w[3],
            db_oid: ra.w[4],
            rel_number: ra.w[5],
        };
        *mver = pa.u[0];
        *trows = pa.u[1];
        *tdead = pa.u[2];
        *tbytes = pa.u[3];
        *fgen = an.u[0];
        *fblk = an.w[0];
        *tparts = an.w[1];
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_view(
    rel: *mut c_void,
    card_cx: *mut c_void,
    key: *const CCardShmKey,
    tlr: u64,
    tg: u64,
    tb: u64,
    rrows: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    nchosen: u32,
    granules: u32,
    stride: u32,
    all_parts: bool,
    n_joints: u32,
    out: *mut CCardShmViewImport,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_switch(card_cx.cast()) };
    let mut al = F2AggLeafArgs::default()
        .ws_arr([7, ncols, nparts, n_sample])
        .ps([rel, card_cx]);
    let st = unsafe { call_b(101, &mut al, err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok || al.p[0].is_null() {
        return;
    }
    let fv = al.p[0];
    let kr = unsafe { &*key };
    let mut wr = F2AggLeafArgs::default()
        .ws_arr([8, ncols, nparts, nfiles, nchosen, granules])
        .ss_arr([stride as i32, n_joints as i32, n_sample as i32])
        .us_arr([tlr, tg, tb, rrows])
        .bs_arr([false, kr.is_table, all_parts, true, kr.has_l0])
        .ps([fv, key.cast_mut().cast()]);
    unsafe { call_b(101, &mut wr, err) };
    let mut rd = F2AggLeafArgs::ws(8, 0).bs_arr([true]).ps([fv]);
    unsafe { call_b(101, &mut rd, err) };
    unsafe {
        *out = CCardShmViewImport {
            view: rd.p[0],
            cols: rd.p[1].cast(),
            parts: rd.p[2].cast(),
            sample: rd.p[3].cast(),
            joints: rd.p[4].cast(),
            col_loaded: rd.p[5].cast(),
            col_zones: rd.p[6].cast(),
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_zones(
    card_cx: *mut c_void,
    n_sample: u32,
    src: *const CSiftCardZone,
    err: *mut SiftErrBuf,
) -> *const CSiftCardZone {
    let bytes = (n_sample as usize) * size_of::<CSiftCardZone>();
    let cz = unsafe { pg_mcxt_alloc(card_cx.cast(), bytes, 0, false, err) };
    if !cz.is_null() && bytes > 0 {
        unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), cz.cast::<u8>(), bytes) };
    }
    cz.cast()
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_export_view(
    fv: *const c_void,
    out: *mut CCardShmViewExport,
) {
    let rd = unsafe {
        F2AggLeafArgs::ws(8, 0)
            .bs_arr([true])
            .ps([fv.cast_mut()])
            .qb(101)
    };
    unsafe {
        let o = &mut *out;
        o.total_live_rows = rd.u[0];
        o.total_granules = rd.u[1];
        o.total_bytes = rd.u[2];
        o.represented_rows = rd.u[3];
        o.ncols = rd.w[0];
        o.nparts = rd.w[1];
        o.nfiles = rd.w[2];
        o.n_sample = rd.w[3];
        o.nchosen = rd.w[4];
        o.granules = rd.w[5];
        o.stride = rd.s[0] as u32;
        o.all_parts = rd.b[0];
        o.n_joints = rd.s[1] as u32;
        o.shm_key = *rd.p[7].cast::<CCardShmKey>();
        o.cols = rd.p[1].cast();
        o.parts = rd.p[2].cast();
        o.sample = rd.p[3].cast();
        o.joints = rd.p[4].cast();
        o.col_loaded = rd.p[5].cast();
        o.col_zones = rd.p[6].cast();
    }
}

// ---- preagg_patch (migrated loops from f2_agg_pg_f2e_stats.c) ----

pub(crate) unsafe fn sift_f2e_pg_patch_agg_at(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    src_out: *mut u32,
    idx_out: *mut c_int,
    jleaf_out: *mut c_int,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([3, j])
            .ps([pa.cast_mut(), pb.cast_mut()])
            .qb(106)
    };
    unsafe {
        *src_out = a.w[1];
        *idx_out = a.s[3];
        *jleaf_out = a.s[1];
    }
}

pub(crate) unsafe fn sift_f2e_pg_patch_check_view(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    out: *mut CPatchCheckView,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let a0 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa.cast_mut(), pb.cast_mut()])
    };
    let a1 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 1, &[ptr::null_mut(), pb.cast_mut()])
    };
    let a2 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 2, &[pa.cast_mut()]) };
    let oa = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 4, 1, &[o.cast_mut().cast()]) };

    let sp = unsafe { &*a0.p[0].cast::<CSiftAggSpec>() };
    let first: *const c_int = a2.p[9].cast();
    let fcol_dim: *const c_int = a1.p[7].cast();
    let ov = unsafe { &mut *out };
    ov.patch_attnum_bloom = oa.u[0];
    ov.patch_attno = oa.p[4].cast();
    ov.nkeys = sp.nkeys;
    ov.key_leaf = a2.u[0] as usize as *const c_int;
    ov.naggs = sp.naggs;
    ov.agg_leaf = a2.u[1] as usize as *const c_int;
    ov.cd = a0.p[4].cast();
    ov.reads_minmax = a1.w[1];
    if a0.b[0] {
        let ext = unsafe { &*sp.ext.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>() };
        for dim in 0..ext.ndims as usize {
            for k in 0..ext.dim[dim].nkeys as usize {
                if ov.star_leaves_n >= 64 {
                    break;
                }
                let att = ext.dim[dim].fatt[k] as usize;
                ov.star_leaves[ov.star_leaves_n as usize] = unsafe { *first.add(att) };
                ov.star_leaves_n += 1;
            }
        }
    }
    let has_cond = a1.b[2];
    let has_res = a1.u[1] != 0;
    for c in 0..sp.nfcols as usize {
        if ov.fcol_leaves_n >= 64 {
            break;
        }
        let fc = &sp.fcol[c];
        let fdim = if fcol_dim.is_null() {
            -1
        } else {
            unsafe { *fcol_dim.add(c) }
        };
        if fc.src == SAGG_SRC_ATTR && (fdim >= 0 || has_cond || has_res) {
            let leaf = if fc.jleaf > 0 {
                fc.jleaf - 1
            } else {
                unsafe { *first.add(fc.attno as usize) }
            };
            ov.fcol_leaves[ov.fcol_leaves_n as usize] = leaf;
            ov.fcol_leaves_n += 1;
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_repatch_view(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    out: *mut CRepatchView,
) {
    let a0 = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 0, &[pa.cast_mut(), pb.cast_mut()])
    };
    let a2 = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 0, 2, &[pa.cast_mut()]) };
    let oa = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 4, 1, &[o.cast_mut().cast()]) };
    unsafe {
        *out = CRepatchView {
            cd: a0.p[4].cast(),
            naggs: a0.s[0],
            agg_leaf: a2.u[1] as usize as *const c_int,
            nrows: oa.w[1],
            part_ncols: oa.w[2],
            patch_attnum_bloom: oa.u[0],
            patch_attno: oa.p[4].cast(),
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_patch_collect_int_meas(
    o: *const CSiftF2GranOffer,
    attno: i16,
    dead: *const u16,
    ndead: c_int,
    rows: *mut u16,
    values: *mut i64,
    isnull: *mut bool,
    n_out: *mut u16,
) -> bool {
    let oa = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 4, 1, &[o.cast_mut().cast()]) };
    let mut it: CSiftColDeltaPatchIter = unsafe { core::mem::zeroed() };
    let _init = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([18])
            .ss_arr([0, i32::from(attno)])
            .ps([(&raw mut it).cast(), oa.p[3]])
            .qb(102)
    };
    let mut n = 0u16;
    let mut d = 0i32;
    loop {
        let nx =
            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(102, 18, 1, &[(&raw mut it).cast()]) };
        if nx.p[0].is_null() {
            break;
        }
        let p = unsafe { &*nx.p[0].cast::<CSiftColDeltaPatch>() };
        while d < ndead && unsafe { *dead.add(d as usize) } < p.row_ordinal {
            d += 1;
        }
        if d < ndead && unsafe { *dead.add(d as usize) } == p.row_ordinal {
            continue;
        }
        let is_nl = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        let kind = u32::from((p.flags >> 1) & 0x07);
        if !is_nl && kind != SIFT_CELL_INT {
            unsafe { *n_out = n };
            return false;
        }
        unsafe {
            *rows.add(usize::from(n)) = p.row_ordinal;
            *values.add(usize::from(n)) = p.val_bits as i64;
            *isnull.add(usize::from(n)) = is_nl;
        }
        n += 1;
    }
    unsafe { *n_out = n };
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_repatch_apply(
    cd: *const CSiftPreaggCubeDesc,
    o: *const CSiftF2GranOffer,
    gran: *mut c_void,
    want: *const bool,
    m: c_int,
    rows: *const u16,
    values: *const i64,
    isnull: *const bool,
    n: u16,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4, u32::from(n)])
        .ss_arr([6, m])
        .ps([
            cd.cast_mut().cast(),
            o.cast_mut().cast(),
            gran,
            want.cast_mut().cast(),
            rows.cast_mut().cast(),
            values.cast_mut().cast(),
            isnull.cast_mut().cast(),
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}
