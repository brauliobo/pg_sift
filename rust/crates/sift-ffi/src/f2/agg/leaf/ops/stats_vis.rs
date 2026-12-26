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

// ---- colstat / visibility map ----

pub(crate) unsafe fn sift_f2e_pg_vis_init(m: *mut c_void, cx: *mut c_void) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 0, 0, &[m, cx]) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_fence(
    m: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    manifest_ver: u64,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::ws(1, 0)
        .ps([m, index, snap])
        .us_arr([manifest_ver]);
    unsafe { call_b(100, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_open_fields(
    v: *mut c_void,
    heap_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    cur_cx_out: *mut *mut c_void,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 2, 0, &[v]) };
    unsafe {
        *heap_out = a.p[0];
        *snap_out = a.p[1];
        *cur_cx_out = a.p[2];
    }
}

pub(crate) unsafe fn sift_f2e_pg_vis_set_sparse(m: *mut c_void, sparse: bool) {
    let _a = unsafe { F2AggLeafArgs::ws(3, 0).bs_arr([sparse]).ps([m]).qb(100) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_part_settled(v: *const c_void, d: *const c_void) -> bool {
    let a =
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 4, 0, &[v.cast_mut(), d.cast_mut()]) };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_vis_vet_heap(v: *const c_void) -> *mut c_void {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 2, 0, &[v.cast_mut()]) };
    a.p[0]
}

pub(crate) unsafe fn sift_f2e_pg_vis_part(m: *mut c_void, d: *const c_void, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(5, 0).ps([m, d.cast_mut()]);
    unsafe { call_b(100, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_trusted(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 0).ps([m]);
    unsafe { call_b(100, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index(
    v: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::ws(7, 0).ps([v, index]);
    unsafe { call_b(100, &mut a, err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index_ver(
    v: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a = F2AggLeafArgs::ws(8, 0).ps([v, index]);
    if unsafe { call_b(100, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.u[0]
}

pub(crate) unsafe fn sift_f2e_pg_vet_f2_row(
    v: *mut c_void,
    guard: *mut c_void,
    vm_blk: *mut u32,
    vm_visible: *mut bool,
    addr: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let blk = (addr >> 16) as u32;
    if blk != unsafe { *vm_blk } {
        unsafe { *vm_blk = blk };
        let mut a = F2AggLeafArgs::default().ws_arr([9, blk]).ps([v, guard]);
        if unsafe { call_b(100, &mut a, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *vm_visible = a.b[0] };
    }
    if unsafe { *vm_visible } {
        return true;
    }
    let mut f = F2AggLeafArgs::ws(10, 0).us_arr([addr]).ps([v]);
    unsafe { call_b(100, &mut f, err) == SiftStatus::Ok && f.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_vis_range_all_visible(
    m: *mut c_void,
    heap: *mut c_void,
    d: *const c_void,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { sift_f2e_pg_vis_part(m, d, err) };
    if tid_max == 0 || tid_max < tid_min {
        return false;
    }
    let lo = (tid_min >> 16) as u32;
    let hi = (tid_max >> 16) as u32;
    let st_a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 14, 0, &[m]) };
    let sparse = st_a.b[0];
    let remapped = st_a.b[1];
    let ok = if sparse {
        if heap.is_null() || hi < lo || hi - lo > sparse_max {
            false
        } else {
            let mut rm = F2AggLeafArgs::default().ps([heap]);
            if unsafe { call_a(21, &mut rm, err) } != SiftStatus::Ok || rm.w[1] != HEAP_TABLE_AM_OID
            {
                false
            } else {
                let mut all_vis = true;
                let mut b = lo;
                loop {
                    let mut va = F2AggLeafArgs::default().ws_arr([11, b]).ps([m, heap]);
                    if unsafe { call_b(100, &mut va, err) } != SiftStatus::Ok || !va.b[0] {
                        all_vis = false;
                        break;
                    }
                    if b == hi {
                        break;
                    }
                    b = b.wrapping_add(1);
                    if (b & 0xFFFF) == 0 {
                        let mut cfi = F2AggLeafArgs::default();
                        if unsafe { call_a(A_ERR_OP, &mut cfi, err) } != SiftStatus::Ok {
                            return false;
                        }
                    }
                }
                all_vis
            }
        }
    } else {
        let mut da = F2AggLeafArgs::default().ws_arr([12, lo, hi]).ps([m, heap]);
        unsafe { call_b(100, &mut da, err) == SiftStatus::Ok && da.b[0] }
    };
    ok && !remapped && unsafe { sift_f2e_pg_vis_trusted(m, err) }
}

pub(crate) unsafe fn sift_f2e_pg_vis_free(m: *mut c_void) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(100, 13, 0, &[m]) };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_rel_locator(
    index: *mut c_void,
    out: *mut CRelFileLocator,
) {
    let a = unsafe { F2AggLeafArgs::default().ps([index]).qa(21) };
    unsafe {
        *out = CRelFileLocator {
            spc_oid: a.w[3],
            db_oid: a.w[4],
            rel_number: a.w[5],
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_colstat_alloc_slots(
    bytes: usize,
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { *cx_out = ptr::null_mut() };
    let mut r = F2AggLeafArgs::default().us_arr([bytes as u64]);
    if unsafe { call_b(101, &mut r, err) } != SiftStatus::Ok || !r.b[0] {
        return ptr::null_mut();
    }
    let mut c = F2AggLeafArgs::ws(3, 0).ps([
        ptr::null_mut(),
        c"sift cache part column totals".as_ptr().cast_mut().cast(),
    ]);
    if unsafe { call_a(A_MCXT_CREATE, &mut c, err) } != SiftStatus::Ok || c.p[0].is_null() {
        return ptr::null_mut();
    }
    let cx = c.p[0];
    let p = unsafe { pg_mcxt_alloc(cx.cast(), bytes, 32, true, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    unsafe { *cx_out = cx };
    p
}

pub(crate) unsafe fn sift_f2e_pg_colstat_register_cache(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
) {
    let _a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(
            101,
            1,
            0,
            &[
                oldest as usize as *mut c_void,
                evict_one as usize as *mut c_void,
            ],
        )
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_cache_commit() -> bool {
    let a = unsafe { F2AggLeafArgs::ws(2, 0).qb(101) };
    a.b[0]
}

pub(crate) unsafe fn sift_f2e_pg_colstat_combine_acc(
    spec: *const c_void,
    group: *mut c_void,
    j: c_int,
    acc: *const CAggAcc,
) {
    let _a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(
            101,
            3,
            j,
            &[spec.cast_mut(), group, acc.cast_mut().cast()],
        )
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_info(
    b: *const c_void,
    part_gen_out: *mut u64,
    has_part_out: *mut bool,
    n_out: *mut c_int,
    live_out: *mut *const u64,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(101, 4, -1, &[b.cast_mut()]) };
    unsafe {
        *has_part_out = a.b[0];
        *part_gen_out = a.u[0];
        *n_out = a.s[0];
        *live_out = a.p[0].cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_leaf_view(
    b: *const c_void,
    leaf: c_int,
    ints_out: *mut *const i64,
    isnull_out: *mut *const bool,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(101, 4, leaf, &[b.cast_mut()]) };
    unsafe {
        *ints_out = a.p[1].cast();
        *isnull_out = a.p[2].cast();
    }
}

// ---- synopsis ----

fn fill_syn_meta(a: &F2AggLeafArgs, mo: *mut CSynMetaInfo) {
    unsafe {
        *mo = CSynMetaInfo {
            compat_flags: a.u[2],
            format_minor: a.w[0] as u16,
            manifest_version: a.u[3],
            total_rows: a.u[4],
            total_dead: a.u[5],
            nscopes: a.w[1],
            npartitions: a.w[2],
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_syn_read_tail_inline(
    rel: *mut c_void,
    ents_out: *mut *mut c_void,
    nents_out: *mut c_int,
    raw: *mut u8,
    cap: usize,
    tlen: *mut usize,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *ents_out = ptr::null_mut();
        *nents_out = 0;
        *tlen = 0;
        *mo = CSynMetaInfo::default();
    }
    let (st, a) = unsafe {
        F2AggLeafArgs::ws(5, 0)
            .us_arr([cap as u64])
            .ps([rel, ptr::null_mut(), raw.cast()])
            .run_b(101, err)
    };
    if st == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        unsafe {
            *ents_out = a.p[1];
            *nents_out = a.s[1];
            *tlen = a.u[1] as usize;
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_tail(
    rel: *mut c_void,
    raw: *mut u8,
    cap: usize,
    tlen: *mut usize,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *tlen = 0;
        *mo = CSynMetaInfo::default();
    }
    let mut a = F2AggLeafArgs::ws(5, 1)
        .us_arr([cap as u64])
        .ps([rel, ptr::null_mut(), raw.cast()]);
    if unsafe { call_b(101, &mut a, err) } == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        unsafe { *tlen = a.u[1] as usize };
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_inline_only(
    rel: *mut c_void,
    ents_out: *mut *mut c_void,
    nents_out: *mut c_int,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *ents_out = ptr::null_mut();
        *nents_out = 0;
        *mo = CSynMetaInfo::default();
    }
    let mut a = F2AggLeafArgs::ws(5, 2).ps([rel]);
    if unsafe { call_b(101, &mut a, err) } == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        unsafe {
            *ents_out = a.p[1];
            *nents_out = a.s[1];
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_plan_info(plan: *const c_void, out: *mut CSynPlanInfo) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(101, 6, 0, &[plan.cast_mut()]) };
    let nparts = a.s[0];
    let pls: *const CSiftPlanPartList = a.p[1].cast();
    let mut total = 0u32;
    for i in 0..nparts.max(0) as usize {
        total += unsafe { (*pls.add(i)).nparts } as u32;
    }
    unsafe {
        *out = CSynPlanInfo {
            manifest_version: a.u[0],
            total_rows: a.u[1],
            total_dead: a.u[2],
            total_bytes: a.u[3],
            npartitions: nparts,
            total_parts: total,
            partitions: a.p[0],
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_syn_alloc_view(
    rel: *mut c_void,
    syn: *const CSiftColPlanSynopsis,
    _parts: *const c_void,
    npartitions: c_int,
    live: u64,
    ncols: u32,
    _timed: bool,
    has_l0: bool,
    is_table: bool,
    card_cx: *mut c_void,
    cols_out: *mut *mut CSiftColCardStats,
    col_loaded_out: *mut *mut u8,
    parts_out: *mut *mut CSiftCardPartition,
    joints_dst_out: *mut *mut CSiftCardJoint,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let old = unsafe { pg_mcxt_switch(card_cx.cast()) };
    let mut al = F2AggLeafArgs::default()
        .ws_arr([7, ncols, npartitions as u32, 0])
        .ps([rel, card_cx]);
    let st = unsafe { call_b(101, &mut al, err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok || al.p[0].is_null() {
        return ptr::null_mut();
    }
    let fv = al.p[0];
    let sr = unsafe { &*syn };
    let mut wr = F2AggLeafArgs::default()
        .ws_arr([8, ncols, npartitions as u32, sr.hdr.nfiles])
        .ss_arr([0, i32::from(sr.hdr.njoints)])
        .us_arr([live, sr.hdr.total_granules, sr.hdr.column_bytes, live])
        .bs_arr([
            false,
            is_table,
            (sr.hdr.flags & SIFT_CSYN_ALL_PARTS) != 0 && !has_l0,
            false,
            has_l0,
        ])
        .ps([fv]);
    unsafe { call_b(101, &mut wr, err) };
    let mut rd = F2AggLeafArgs::ws(8, 0).bs_arr([true]).ps([fv]);
    unsafe { call_b(101, &mut rd, err) };
    unsafe {
        *cols_out = rd.p[1].cast();
        *col_loaded_out = rd.p[5].cast();
        *parts_out = rd.p[2].cast();
        *joints_dst_out = rd.p[4].cast();
    }
    rd.p[0]
}

pub(crate) unsafe fn sift_f2e_pg_syn_can_refresh(rel: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let mut a = F2AggLeafArgs::ws(9, 0).ps([rel]);
    unsafe { call_b(101, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_f2e_pg_syn_finish_build(scratch: *mut c_void, old_cx: *mut c_void) {
    unsafe {
        pg_mcxt_switch(old_cx.cast());
        sift_host_pg_mcxt_delete(scratch.cast(), ptr::null_mut());
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_build_view(
    rel: *mut c_void,
    is_table: bool,
    single_part: bool,
    out: *mut CSynBuiltView,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_current() };
    let mut mc = F2AggLeafArgs::ws(2, 0).ps([
        old.cast(),
        c"sift col plan synopsis".as_ptr().cast_mut().cast(),
    ]);
    if unsafe { call_a(A_MCXT_CREATE, &mut mc, err) } != SiftStatus::Ok || mc.p[0].is_null() {
        return;
    }
    let scratch = mc.p[0];
    unsafe { pg_mcxt_switch(scratch.cast()) };
    let plan = if single_part {
        let mut sp = F2AggLeafArgs::ws(10, 0).ps([rel, scratch]);
        if unsafe { call_b(101, &mut sp, err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
            return;
        }
        sp.p[0]
    } else {
        let mut pc = F2AggLeafArgs::ws(16, 0).ps([rel, scratch]);
        if unsafe { call_b(101, &mut pc, err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
            return;
        }
        pc.p[0]
    };
    if !plan.is_null() {
        let mut pi = F2AggLeafArgs::ws(6, 0).ps([plan]);
        unsafe { call_b(101, &mut pi, err) };
        if pi.u[1] > pi.u[2] {
            let mut bf = F2AggLeafArgs::ws(11, 0)
                .bs_arr([is_table])
                .ps([rel, plan, scratch]);
            if unsafe { call_b(101, &mut bf, err) } != SiftStatus::Ok {
                unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
                return;
            }
            let fv = bf.p[0];
            let sh = bf.w[0];
            if !fv.is_null() {
                let mut rd = F2AggLeafArgs::ws(8, 0).bs_arr([true]).ps([fv]);
                unsafe { call_b(101, &mut rd, err) };
                if rd.w[0] > 0 && rd.w[0] <= SIFT_COL_SYNOPSIS_MAX_COLS {
                    unsafe {
                        *out = CSynBuiltView {
                            ok: true,
                            all_parts: rd.b[0],
                            ncols: rd.w[0],
                            nfiles: rd.w[2],
                            n_joints: rd.s[1] as u32,
                            total_live_rows: rd.u[0],
                            total_granules: rd.u[1],
                            total_bytes: rd.u[2],
                            plan_total_bytes: pi.u[3],
                            manifest_version: pi.u[0],
                            schema_hash: sh,
                            cols: rd.p[1].cast(),
                            joints: rd.p[4].cast(),
                            scratch,
                            old_cx: old.cast(),
                        };
                    }
                    return;
                }
            }
        }
    }
    unsafe {
        (*out).scratch = scratch;
        (*out).old_cx = old.cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_publish_wire(
    rel: *mut c_void,
    target_ver: u64,
    wire: *mut u8,
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::ws(12, 0).ps([rel, wire.cast()]).us_arr([
        target_ver,
        syn_bytes as u64,
        crc_off as u64,
        crc_from as u64,
    ]);
    unsafe { call_b(101, &mut a, err) };
}
