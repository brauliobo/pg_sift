#![allow(unused_imports)]
//! Rust port of `excl_host.c` + `excl_proj.c` (`proj/host.c`, `store/scan_plan.c`,
//! `store/quals.c`, `proj/ctx.c`, `proj/key.c`) backed by `sift_f2as_pg_op` and
//! `sift_f2as_pg_ext_op`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::DATEOID;
use sift_abi::pg::{BLCKSZ, BOOLOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub use super::migrated_proj_sort::*;
use super::pg_bridge_a::{sift_f2as_pg_mcxt_delete, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use super::pg_leaf::CF2Batch;
use super::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1,
    f2_ext2, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in,
    f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid,
    ptr_off_mut, rd_off, sift_f2as_pg_phase, wr_off,
};
use super::proj_ctx_key::{CKeyScanMeta, CSiftAggBaseParts};
use super::proj_host_store::sift_r3_rs_cell_of_view;
use super::trampolines::{
    sift_agg_host_base, sift_agg_proj_ctx_open_ro, sift_agg_proj_rest_size,
    sift_f2_scan_sink_maybe, sift_f2_store_key_preds,
};
use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::agg_exec_f2_ffi::f2_proj::{CSiftProjConst, CSiftProjPred};
use crate::agg_exec_f2_ffi::f2_proj_pred::{sift_proj_preds_decidable, sift_proj_preds_pass};
use crate::f2_derived_compact_ffi::derived::sift_proj_vis_class;
use crate::f2_storage::store::scan::sift_store_part_wanted;
use crate::f2_storage::store::scan_rows::{
    sift_store_partition_dirty, sift_store_partition_in_window,
};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::part_vis_ffi::{
    sift_vis_part_class, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
use crate::f2e_f2agg_ffi::colstat::{sift_agg_vis_init, sift_agg_vis_trusted};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftAggProjHost;
use crate::r3_f2_fm_ffi::core_ext_vis::sift_vis_f2_begin;
use crate::r3_f2_fm_ffi::fm_entry_ffi::sift_vis_f2_desc;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_ndead;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::scan_fetch_part::{sift_f2_scan_set_plan, sift_f2_scan_skip_parts};
use crate::r3_tbl2_ffi::col_am_preds_core::CColKeys;

const SIFT_PART_ID_ANY: u32 = u32::MAX;
const SIFT_VIS_PART_SETTLED_DV: c_int = 2;
const SPO_IN: i32 = 6;
const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const SK_SEARCHNULL: c_int = 0x0040;
const SK_SEARCHNOTNULL: c_int = 0x0080;
const UUID_LEN: u32 = 16;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn MemoryContextReset(cx: *mut HostMemCtx);
    fn RecoveryInProgress() -> bool;
    fn TransactionIdDidCommit(xid: u32) -> bool;
}

#[repr(C)]
struct CSiftProjVisIn {
    inserts_settled: bool,
    has_dv: bool,
    dv_settled: bool,
    heap_host: bool,
    sort_kind: bool,
    has_envelope: bool,
    dirty_vm: bool,
}

pub use super::migrated_proj_ctx::*;
pub use super::migrated_store_plan::*;
unsafe fn f2as_excl_part_vis(
    h: &CSiftAggProjHost,
    d: &CSiftPartDesc,
    sort_kind: bool,
    heard: bool,
    xmin: u64,
    vis: *mut c_void,
    err: *mut SiftErrBuf,
) -> u32 {
    let c = unsafe { sift_vis_part_class((&raw const *d).cast(), false, xmin) };
    let mut vin = CSiftProjVisIn {
        inserts_settled: unsafe { sift_vis_part_inserts_settled((&raw const *d).cast(), xmin) },
        has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
        dv_settled: c == SIFT_VIS_PART_SETTLED_DV,
        heap_host: !h.heap.is_null(),
        sort_kind,
        has_envelope: heard || d.tid_max != 0,
        dirty_vm: false,
    };
    if h.live && heard && !vin.inserts_settled && d.level > 0 {
        let mut por = SiftF2AsPgReq::sub(8)
            .b(0, false)
            .u(0, SIFT_PART_ID_ANY)
            .p(0, h.rel)
            .p(1, (&raw const *d).cast_mut().cast());
        if unsafe { f2_op_err(5, &mut por, err) } == SiftStatus::Ok {
            let mut ir = SiftF2AsPgReq::sub(16)
                .p(0, h.rel)
                .p(1, por.p[3])
                .p(2, h.snap);
            if unsafe { f2_op_err(5, &mut ir, err) } == SiftStatus::Ok {
                vin.inserts_settled = ir.b[0];
            }
        }
    }
    if !vin.inserts_settled
        && !vin.heap_host
        && !sort_kind
        && !vin.has_dv
        && xmin != 0
        && d.max_xid != 0
        && d.min_xid == d.max_xid
        && d.max_xid < xmin
        && unsafe { TransactionIdDidCommit(d.max_xid as u32) }
    {
        vin.inserts_settled = true;
    }
    if vin.inserts_settled && vin.heap_host && !sort_kind && !heard && vin.has_envelope {
        let mut vr = SiftF2AsPgReq::sub(9)
            .p(0, vis)
            .p(1, h.heap)
            .p(2, (&raw const *d).cast_mut().cast());
        if unsafe { f2_op_err(10, &mut vr, err) } == SiftStatus::Ok {
            vin.dirty_vm = !vr.b[0];
        }
        let all_dirty: bool = unsafe { rd_off(vis, 24) };
        let nheap_blks: u32 = unsafe { rd_off(vis, 0) };
        let remapped: bool = unsafe { rd_off(vis, 48 + 97) };
        vin.has_envelope = !all_dirty
            && ((d.tid_max >> 16) as u32) < nheap_blks
            && !remapped
            && unsafe { sift_agg_vis_trusted(vis) };
    }
    unsafe { sift_proj_vis_class((&raw const vin).cast()) as u32 }
}

pub unsafe fn sift_r3_pg_host_base_build(
    h_p: *const c_void,
    plan_p: *mut *const c_void,
    sort_kind: bool,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    let xmin = unsafe { sift_vis_snap_xmin(h.snap) };
    let mut b = MaybeUninit::<CSiftAggBaseParts>::zeroed();
    let bp = b.as_mut_ptr();
    let mut keys = [0u8; 1816];
    let mut time = [0u8; 40];
    let mut vm = [0u64; 19]; // AggVisMap 152 bytes
    let mut vis = [0u64; 73]; // SiftTblVis 584 bytes
    let mut nstaged = 0 as c_int;
    let staged = if !h.heap.is_null() {
        let mut dr = SiftF2AsPgReq::sub(1).p(0, h.rel).p(2, h.snap);
        if unsafe { f2_op_err(4, &mut dr, err) } != SiftStatus::Ok {
            return;
        }
        nstaged = dr.i32s[1];
        dr.p[1]
    } else {
        ptr::null_mut()
    };
    let mut str_r = SiftF2AsPgReq::sub(4).i(1, nstaged).p(0, staged);
    if unsafe { f2_op_err(4, &mut str_r, err) } != SiftStatus::Ok {
        return;
    }
    let staged_px = str_r.p[1];
    let heard = if !h.heap.is_null() && !sort_kind {
        let mut hr = SiftF2AsPgReq::sub(12).p(0, h.rel).p(1, h.heap).p(2, h.snap);
        if unsafe { f2_op_err(10, &mut hr, err) } != SiftStatus::Ok {
            return;
        }
        hr.b[0]
    } else {
        false
    };
    let mut ok = true;
    if !h.filter.is_null() {
        let mut f_buf = [0u8; 312];
        let mut srr = SiftF2AsPgReq::sub(5)
            .p(0, h.store)
            .p(1, f_buf.as_mut_ptr().cast());
        if unsafe { f2_op_err(3, &mut srr, err) } != SiftStatus::Ok {
            return;
        }
        let preds: *mut c_void = unsafe { rd_off(h.filter, 64) };
        let npreds: c_int = unsafe { rd_off(h.filter, 80) };
        let mut kr = SiftF2AsPgReq::sub(13)
            .i(1, npreds)
            .p(0, h.rel)
            .p(1, f_buf.as_mut_ptr().cast())
            .p(2, preds)
            .p(3, keys.as_mut_ptr().cast());
        let mut tr = SiftF2AsPgReq::sub(15)
            .i(1, npreds)
            .p(0, f_buf.as_mut_ptr().cast())
            .p(1, preds)
            .p(2, time.as_mut_ptr().cast());
        if unsafe { f2_ext_err(3, &mut kr, err) } != SiftStatus::Ok
            || unsafe { f2_ext_err(3, &mut tr, err) } != SiftStatus::Ok
        {
            return;
        }
        ok = kr.b[0] && tr.b[0];
    }
    if ok {
        let cur_cx = unsafe { f2_cur_mcxt() };
        let mut ehr = SiftF2AsPgReq::sub(6)
            .p(0, h.rel)
            .p(1, plan_p.cast())
            .p(2, cur_cx);
        if unsafe { f2_op_err(4, &mut ehr, err) } != SiftStatus::Ok {
            return;
        }
        let plan = unsafe { *plan_p };
        let nseg: c_int = unsafe { rd_off(plan, 84) };
        let parts_arr: *const CSiftPartitionEntry = unsafe { rd_off(plan, 88) };
        let plists: *const u8 = unsafe { rd_off(plan, 96) };
        let tails: *const CSiftPartTailView = unsafe { rd_off(plan, 104) };
        let mver: u64 = unsafe { rd_off(plan, 16) };
        let mut total = 0usize;
        for i in 0..nseg.max(0) as usize {
            total += unsafe { rd_off::<c_int>(plists.add(i * 32).cast(), 16) }.max(0) as usize;
        }
        let cap = total.max(1);
        let nseg_u = nseg.max(0) as usize;
        unsafe {
            let b_ref = &mut *bp;
            b_ref.nseg = nseg;
            b_ref.part = f2_palloc_in(
                ptr::null_mut(),
                cap * size_of::<CSiftPartDesc>(),
                false,
                err,
            )
            .cast();
            b_ref.part_id = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
            b_ref.part_seg = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
            b_ref.vis = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
            b_ref.cd_bloom = f2_palloc_in(ptr::null_mut(), cap * 8, true, err).cast();
            b_ref.seg_start = f2_palloc_in(ptr::null_mut(), (nseg_u + 1) * 4, false, err).cast();
            b_ref.seg_pdel = f2_palloc_in(ptr::null_mut(), nseg_u.max(1) * 8, false, err).cast();
        }
        if super::err_failed(err) {
            return;
        }
        unsafe { sift_agg_vis_init(vm.as_mut_ptr().cast(), cur_cx.cast()) };
        if !h.live {
            let mut tvr = SiftF2AsPgReq::sub(11)
                .p(0, vis.as_mut_ptr().cast())
                .p(1, h.rel)
                .p(2, h.snap);
            if unsafe { f2_op_err(10, &mut tvr, err) } != SiftStatus::Ok {
                return;
            }
        }
        if !h.heap.is_null() {
            let mut fr = SiftF2AsPgReq::sub(6)
                .p(0, vm.as_mut_ptr().cast())
                .p(1, h.rel)
                .p(2, h.snap)
                .u64v(0, mver);
            if unsafe { f2_op_err(10, &mut fr, err) } != SiftStatus::Ok {
                return;
            }
        }
        let b_ref = unsafe { &mut *bp };
        for i in 0..nseg_u {
            let e = unsafe { parts_arr.add(i) };
            let tv = unsafe { tails.add(i) };
            let plist = unsafe { plists.add(i * 32) };
            let nparts: c_int = unsafe { rd_off(plist.cast(), 16) };
            let lparts: *const CSiftPartDesc = unsafe { rd_off(plist.cast(), 24) };
            let mut win = [0u8; 40];
            unsafe {
                *b_ref.seg_start.add(i) = b_ref.n;
                *b_ref.seg_pdel.add(i) = ptr::null();
            }
            if !h.filter.is_null() {
                let mut sel = SiftF2AsPgReq::sub(6)
                    .p(0, e.cast_mut().cast())
                    .p(1, tv.cast_mut().cast())
                    .p(2, keys.as_mut_ptr().cast())
                    .p(3, time.as_mut_ptr().cast())
                    .p(4, win.as_mut_ptr().cast());
                let mut etr = SiftF2AsPgReq::sub(7)
                    .p(0, e.cast_mut().cast())
                    .p(1, win.as_mut_ptr().cast());
                if unsafe { f2_ext_err(3, &mut sel, err) } != SiftStatus::Ok
                    || !sel.b[0]
                    || unsafe { f2_ext_err(3, &mut etr, err) } != SiftStatus::Ok
                    || !etr.b[0]
                {
                    if super::err_failed(err) {
                        return;
                    }
                    continue;
                }
            }
            for k in 0..nparts.max(0) as usize {
                let lp = unsafe { lparts.add(k) };
                if !h.filter.is_null() {
                    let mut ovr = SiftF2AsPgReq::sub(9)
                        .p(0, lp.cast_mut().cast())
                        .p(1, keys.as_mut_ptr().cast());
                    let mut mtr = SiftF2AsPgReq::sub(8)
                        .p(0, lp.cast_mut().cast())
                        .p(1, win.as_mut_ptr().cast());
                    if unsafe { f2_ext_err(3, &mut ovr, err) } != SiftStatus::Ok
                        || !ovr.b[0]
                        || unsafe { f2_ext_err(3, &mut mtr, err) } != SiftStatus::Ok
                        || !mtr.b[0]
                    {
                        if super::err_failed(err) {
                            return;
                        }
                        continue;
                    }
                }
                if b_ref.n == unsafe { *b_ref.seg_start.add(i) } {
                    let mut phr = SiftF2AsPgReq::sub(0)
                        .b(0, h.heap.is_null())
                        .u64v(0, unsafe { (*e).part_id })
                        .u(0, unsafe { (*tv).pd_head })
                        .p(0, h.rel)
                        .p(1, h.snap)
                        .p(2, staged_px);
                    if unsafe { f2_op_err(5, &mut phr, err) } != SiftStatus::Ok {
                        return;
                    }
                    unsafe { *b_ref.seg_pdel.add(i) = phr.p[3] };
                }
                let bn = b_ref.n as usize;
                let dst = unsafe { b_ref.part.add(bn).cast::<CSiftPartDesc>() };
                unsafe { *dst = *lp };
                let mut rdr = SiftF2AsPgReq::sub(11).p(0, h.rel).p(1, dst.cast());
                if unsafe { f2_op_err(6, &mut rdr, err) } != SiftStatus::Ok {
                    return;
                }
                let pv = unsafe {
                    f2as_excl_part_vis(
                        h,
                        &*dst,
                        sort_kind,
                        heard,
                        xmin,
                        vm.as_mut_ptr().cast(),
                        err,
                    )
                };
                if super::err_failed(err) {
                    return;
                }
                unsafe {
                    *b_ref.part_id.add(bn) = (*e).part_id as u32;
                    *b_ref.part_seg.add(bn) = i as c_int;
                    *b_ref.vis.add(bn) = pv;
                }
                if !h.live
                    && unsafe { (*tv).has_col_delta }
                    && (unsafe { (*lp).ext_flags } & SIFT_PART_EXT_SLAB) == 0
                {
                    let mut br = SiftF2AsPgReq::sub(6)
                        .p(0, h.rel)
                        .p(1, e.cast_mut().cast())
                        .p(2, tv.cast_mut().cast())
                        .p(3, lp.cast_mut().cast())
                        .p(4, vis.as_mut_ptr().cast())
                        .u64v(0, mver)
                        .b(0, h.preagg_inputs != 0);
                    if unsafe { f2_op_err(6, &mut br, err) } != SiftStatus::Ok {
                        return;
                    }
                    let bl = br.u64s[1];
                    let out_bl = if !h.heap.is_null() && h.preagg_inputs == 0 && bl != 0 {
                        u64::MAX
                    } else {
                        bl
                    };
                    unsafe { *b_ref.cd_bloom.add(bn) = out_bl };
                }
                b_ref.n += 1;
            }
        }
        unsafe {
            *b_ref.seg_start.add(nseg_u) = b_ref.n;
            ptr::copy_nonoverlapping(vm.as_ptr(), b_ref.dirty_pad.as_mut_ptr(), 4);
        }
    }
    unsafe {
        ptr::copy_nonoverlapping(
            bp.cast::<u8>(),
            out.cast::<u8>(),
            size_of::<CSiftAggBaseParts>(),
        )
    };
}

pub unsafe fn sift_r3_pg_host_dv_dead(
    h_p: *const c_void,
    b_p: *const c_void,
    i: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    let b = unsafe { &*b_p.cast::<CSiftAggBaseParts>() };
    let d = unsafe { b.part.add(i as usize) };
    let pid = unsafe { *b.part_id.add(i as usize) };
    let rel = if !h.heap.is_null() { h.heap } else { h.rel };
    let mut snr = SiftF2AsPgReq::sub(2).p(0, h.snap).p(2, rel);
    if unsafe { f2_ext_err(2, &mut snr, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let ssi = if snr.b[3] { rel } else { ptr::null_mut() };
    let mut por = SiftF2AsPgReq::sub(8)
        .b(0, false)
        .u(0, pid)
        .p(0, h.rel)
        .p(1, d.cast());
    if unsafe { f2_op_err(5, &mut por, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let part = por.p[3].cast::<CSiftPart>();
    let mut gdr = SiftF2AsPgReq::sub(9).p(0, h.rel).p(1, part.cast());
    if unsafe { f2_op_err(5, &mut gdr, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let dir = gdr.p[2].cast::<CGranuleDesc>();
    let ngran = unsafe { (*part).hdr.ngranules };
    let grows = unsafe { f2_palloc_in(ptr::null_mut(), ngran.max(1) as usize * 2, false, err) }
        .cast::<u16>();
    if super::err_failed(err) {
        return ptr::null_mut();
    }
    for g in 0..ngran as usize {
        unsafe { *grows.add(g) = (*dir.add(g)).nrows };
    }
    let mut dvr = SiftF2AsPgReq::sub(8)
        .u(0, pid)
        .p(0, h.rel)
        .p(1, d.cast())
        .p(2, grows.cast());
    if unsafe { f2_op_err(6, &mut dvr, err) } != SiftStatus::Ok {
        unsafe { pfree(grows.cast()) };
        return ptr::null_mut();
    }
    let dv = dvr.p[3];
    let ndead = unsafe { sift_dv_ndead(dv.cast()) }.max(1) as usize;
    let dead = unsafe { f2_palloc_in(ptr::null_mut(), ndead * 8, false, err) }.cast::<u64>();
    if super::err_failed(err) {
        unsafe { pfree(grows.cast()) };
        return ptr::null_mut();
    }
    let mut rows = [0u16; SIFT_GRANULE_ROWS];
    let mut n = 0usize;
    let ndirty: c_int = unsafe { rd_off(dv, 20) };
    let gran_arr: *mut u8 = unsafe { rd_off(dv, 40) };
    for k in 0..ndirty.max(0) as usize {
        let dg = unsafe { gran_arr.add(k * 40).cast::<c_void>() };
        if !ssi.is_null() {
            let mut cr = SiftF2AsPgReq::sub(9).p(0, dg).p(1, ssi).p(2, h.snap);
            if unsafe { f2_op_err(6, &mut cr, err) } != SiftStatus::Ok {
                unsafe { pfree(grows.cast()) };
                return ptr::null_mut();
            }
        }
        let mut vr = SiftF2AsPgReq::sub(10)
            .u(1, SIFT_GRANULE_ROWS as u32)
            .p(0, dg)
            .p(1, h.snap)
            .p(2, rows.as_mut_ptr().cast());
        if unsafe { f2_op_err(6, &mut vr, err) } != SiftStatus::Ok {
            unsafe { pfree(grows.cast()) };
            return ptr::null_mut();
        }
        let nr = vr.u32s[0] as usize;
        let tids = if nr > 0 {
            let mut tr = SiftF2AsPgReq::sub(10)
                .u(0, unsafe { rd_off(dg, 0) })
                .p(0, h.rel)
                .p(1, part.cast())
                .p(2, dir.cast());
            if unsafe { f2_op_err(5, &mut tr, err) } != SiftStatus::Ok {
                unsafe { pfree(grows.cast()) };
                return ptr::null_mut();
            }
            tr.p[3].cast::<u64>()
        } else {
            ptr::null_mut()
        };
        let mut cf = SiftF2AsPgReq::sub(3);
        if unsafe { f2_ext_err(2, &mut cf, err) } != SiftStatus::Ok {
            if !tids.is_null() {
                unsafe { pfree(tids.cast()) };
            }
            unsafe { pfree(grows.cast()) };
            return ptr::null_mut();
        }
        for r in 0..nr {
            unsafe {
                *dead.add(n) = *tids.add(usize::from(rows[r]));
                n += 1;
            }
        }
        if !tids.is_null() {
            unsafe { pfree(tids.cast()) };
        }
    }
    unsafe { pfree(grows.cast()) };
    if n == 0 {
        return ptr::null_mut();
    }
    let mut pbr = SiftF2AsPgReq::sub(1).i(1, n as c_int).p(0, dead.cast());
    if unsafe { f2_op_err(5, &mut pbr, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    pbr.p[1]
}

#[repr(C)]
struct F2AsRestScan {
    h: *const CSiftAggProjHost,
    leaves: *const c_int,
    nleaves: c_int,
    _pad0: u32,
    fn_cb: *const c_void,
    arg: *mut c_void,
    row: *mut CSiftCell,
    vet: [u64; 10], // SiftAggVet 80 bytes
    vm_blk: u32,
    vm_visible: bool,
    _pad1: [u8; 3],
    guard: [u64; 13], // SiftVisF2Guard 104 bytes
}

pub(crate) unsafe fn f2as_excl_rest_sink_rs(arg: *mut c_void, b_p: *mut c_void) {
    let s = unsafe { &mut *arg.cast::<F2AsRestScan>() };
    let h = unsafe { &*s.h };
    let b = unsafe { &*b_p.cast::<CF2Batch>() };
    if !h.heap.is_null() {
        let g_pgen: u64 = unsafe { rd_off(s.guard.as_ptr().cast(), 72) };
        if b.part.is_null() || g_pgen != unsafe { (*b.part).part_gen } {
            unsafe { sift_vis_f2_desc(s.guard.as_mut_ptr().cast(), b.part.cast()) };
            s.vm_blk = INVALID_BLOCK_NUMBER;
        }
    }
    for r in 0..b.n.max(0) as usize {
        let w = r >> 6;
        let bit = 1u64 << (r & 63);
        let live = unsafe { (*b.live.add(w) & bit) != 0 };
        let maybe = unsafe { (*b.maybe.add(w) & bit) != 0 };
        if !(live || maybe) {
            continue;
        }
        let tid = unsafe { *b.tid.add(r) };
        if !h.heap.is_null() {
            let mut vr = SiftF2AsPgReq::sub(4)
                .p(0, s.vet.as_mut_ptr().cast())
                .p(1, s.guard.as_mut_ptr().cast())
                .p(2, (&raw mut s.vm_blk).cast())
                .p(3, (&raw mut s.vm_visible).cast())
                .u64v(0, tid);
            unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(10, &mut vr, eb)) };
            if !vr.b[0] {
                continue;
            }
        }
        for i in 0..s.nleaves.max(0) as usize {
            let lf = unsafe { *s.leaves.add(i) } as usize;
            unsafe { *s.row.add(lf) = sift_r3_rs_cell_of_view(b.views.add(lf), r as c_int) };
        }
        let pass = unsafe {
            sift_proj_preds_pass(h.preds.cast(), h.npreds, s.row.cast())
                || !sift_proj_preds_decidable(h.preds.cast(), h.npreds, s.row.cast())
        };
        if pass {
            let mut cr = SiftF2AsPgReq::sub(12)
                .p(0, s.fn_cb.cast_mut())
                .p(1, s.arg)
                .u64v(0, tid)
                .p(2, s.row.cast());
            unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_ext_err(10, &mut cr, eb)) };
        }
    }
}

pub unsafe fn sift_r3_pg_host_assert_plan_hydrated(plan: *const c_void, err: *mut SiftErrBuf) {
    if plan.is_null() || unsafe { rd_off::<*const c_void>(plan, 104) }.is_null() {
        let mut er = SiftF2AsPgReq::sub(2);
        er.p[0] = c"projection remainder scan requires a hydrated manifest snapshot"
            .as_ptr()
            .cast_mut()
            .cast();
        let _ = unsafe { f2_ext_err(10, &mut er, err) };
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn f2as_excl_scan_rest(
    h_p: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    is_col: bool,
    err: *mut SiftErrBuf,
) -> bool {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    let ncols: c_int = unsafe { rd_off(h.store, 180) };
    let row = unsafe {
        f2_palloc_in(
            ptr::null_mut(),
            ncols.max(1) as usize * size_of::<CSiftCell>(),
            true,
            err,
        )
    }
    .cast::<CSiftCell>();
    if super::err_failed(err) {
        return false;
    }
    for c in 0..ncols.max(0) as usize {
        unsafe { (*row.add(c)).isnull = true };
    }
    let mut s = F2AsRestScan {
        h,
        leaves,
        nleaves,
        _pad0: 0,
        fn_cb,
        arg,
        row,
        vet: [0; 10],
        vm_blk: INVALID_BLOCK_NUMBER,
        vm_visible: false,
        _pad1: [0; 3],
        guard: [0; 13],
    };
    let rest_cb = unsafe { cbs_ext().p[1] }; // f2as_rest_sink_cb
    if is_col {
        let mut vbr = SiftF2AsPgReq::sub(0)
            .p(0, s.vet.as_mut_ptr().cast())
            .p(1, h.heap)
            .p(2, h.snap);
        if unsafe { f2_op_err(10, &mut vbr, err) } != SiftStatus::Ok {
            unsafe { pfree(row.cast()) };
            return false;
        }
        let mver: u64 = unsafe { rd_off(plan, 16) };
        unsafe { sift_vis_f2_begin(s.guard.as_mut_ptr().cast(), h.rel, mver) };
        let mut bsr = SiftF2AsPgReq::sub(0)
            .i(1, h.nkeys)
            .p(0, h.heap)
            .p(1, h.rel)
            .p(2, h.snap);
        if unsafe { f2_op_err(9, &mut bsr, err) } != SiftStatus::Ok {
            unsafe { pfree(row.cast()) };
            return false;
        }
        let scan = bsr.p[3];
        let mut rsr = SiftF2AsPgReq::sub(1).i(1, h.nkeys).p(0, scan).p(1, h.keys);
        if unsafe { f2_op_err(9, &mut rsr, err) } != SiftStatus::Ok {
            unsafe { pfree(row.cast()) };
            return false;
        }
        unsafe {
            sift_f2_scan_skip_parts(scan, skip, nskip);
            sift_f2_scan_set_plan(scan, plan);
            let _ = super::scan_fetch_part::sift_r3_rs_scan_sink_run(
                scan,
                rest_cb,
                (&raw mut s).cast(),
                leaves,
                nleaves,
                true,
                err,
            );
        }
        let mut esr = SiftF2AsPgReq::sub(2).p(0, scan);
        let _ = unsafe { f2_op_err(9, &mut esr, err) };
        let mut ver = SiftF2AsPgReq::sub(1).p(0, s.vet.as_mut_ptr().cast());
        let _ = unsafe { f2_op_err(10, &mut ver, err) };
    } else {
        let mut q = [0u8; 56];
        let cur_cx = unsafe { f2_cur_mcxt() };
        unsafe {
            sift_r3_pg_store_key_preds(
                h.rel,
                h.store.cast(),
                h.keys,
                h.nkeys,
                cur_cx,
                q.as_mut_ptr().cast(),
                err,
            );
        }
        if super::err_failed(err) {
            unsafe { pfree(row.cast()) };
            return false;
        }
        let possible: bool = unsafe { rd_off(q.as_ptr().cast(), 28) };
        if possible {
            let mut o = [0u8; 280];
            let op = o.as_mut_ptr().cast::<c_void>();
            unsafe {
                wr_off(op, 0, h.rel);
                wr_off(op, 8, h.store);
                wr_off(op, 16, h.snap);
                wr_off(op, 32, rd_off::<*const c_void>(q.as_ptr().cast(), 16));
                wr_off(op, 40, rd_off::<c_int>(q.as_ptr().cast(), 24));
                wr_off(op, 48, leaves);
                wr_off(op, 64, nleaves);
                wr_off(op, 72, skip);
                wr_off(op, 80, nskip);
                wr_off(op, 152, plan);
                wr_off(op, 162, true);
            }
            let mut sr = SiftF2AsPgReq::sub(7)
                .p(0, op)
                .p(1, rest_cb)
                .p(2, (&raw mut s).cast());
            let _ = unsafe { f2_op_err(9, &mut sr, err) };
        }
    }
    unsafe { pfree(row.cast()) };
    !super::err_failed(err)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_host_scan_rest_col(
    h: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { f2as_excl_scan_rest(h, plan, skip, nskip, leaves, nleaves, fn_cb, arg, true, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_host_scan_rest_table(
    h: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        f2as_excl_scan_rest(
            h, plan, skip, nskip, leaves, nleaves, fn_cb, arg, false, err,
        )
    }
}
