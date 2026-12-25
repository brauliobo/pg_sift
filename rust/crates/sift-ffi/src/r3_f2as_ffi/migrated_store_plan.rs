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

/* ---- store/scan_plan.c ---- */

struct F2AsUnitList {
    stream: *mut c_void,
    out: *mut c_void,
    cap: u32,
}

#[inline]
fn par_part_est_work(d: &CSiftPartDesc, ngran: u32) -> u64 {
    let ng = u64::from(ngran);
    let denom = if d.ngranules > 0 {
        u64::from(d.ngranules)
    } else {
        ng.max(1)
    };
    let rows = (d.nrows / denom) * ng + (d.nrows % denom) * ng / denom;
    let bytes = (d.nbytes / denom) * ng + (d.nbytes % denom) * ng / denom;
    ng.max(rows + bytes / 64)
}

unsafe fn f2as_excl_add_part_units(
    s: *mut c_void,
    u: &mut F2AsUnitList,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    tv: *const CSiftPartTailView,
    version: u64,
    cd_view_off: u32,
    err: *mut SiftErrBuf,
) {
    let mut p_ref = [0u8; 456];
    let rp = p_ref.as_mut_ptr().cast::<c_void>();
    unsafe {
        ptr::copy_nonoverlapping(
            d.cast::<u8>(),
            p_ref.as_mut_ptr().add(16),
            size_of::<CSiftPartDesc>(),
        );
        wr_off(rp, 452, cd_view_off);
        sift_f2as_pg_phase(4);
    }
    let mut ser = SiftF2AsPgReq::sub(13)
        .p(0, rp)
        .p(1, e.cast_mut().cast())
        .p(2, tv.cast_mut().cast())
        .u64v(0, version);
    if unsafe { f2_op_err(8, &mut ser, err) } != SiftStatus::Ok {
        return;
    }
    let o: *const c_void = unsafe { rd_off(s, 0) };
    let npreds: c_int = unsafe { rd_off(o, 40) };
    let ngran = unsafe { (*d).ngranules };
    let mut spans = [0u8; 136];
    let sp_p = spans.as_mut_ptr().cast::<c_void>();
    let local_p = unsafe { ptr_off_mut(sp_p, 8) };
    let nspans = if npreds == 0 && ngran > 0 {
        unsafe {
            wr_off(sp_p, 0, local_p);
            wr_off(sp_p, 8, 0u32);
            wr_off(sp_p, 12, ngran);
        }
        1 as c_int
    } else {
        let mut pr = SiftF2AsPgReq::sub(4)
            .b(0, false)
            .b(1, true)
            .u(0, unsafe { (*e).part_id as u32 })
            .p(0, unsafe { rd_off(o, 0) })
            .p(1, d.cast_mut().cast())
            .p(2, unsafe { rd_off(s, 8) });
        if unsafe { f2_op_err(5, &mut pr, err) } != SiftStatus::Ok {
            return;
        }
        let pin = pr.p[3].cast::<CSiftF2PartPin>();
        let mut gsr = SiftF2AsPgReq::sub(10)
            .p(0, unsafe { rd_off(o, 0) })
            .p(1, unsafe { (*pin).part.cast() })
            .p(2, unsafe { ptr_off_mut(s, 72) })
            .p(3, unsafe { ptr_off_mut(s, 384) })
            .p(4, unsafe { ptr_off_mut(s, 2200) })
            .p(5, sp_p)
            .p(6, unsafe { f2_cur_mcxt() });
        let st = unsafe { f2_op_err(8, &mut gsr, err) };
        let mut ur = SiftF2AsPgReq::sub(5).p(0, pin.cast());
        let _ = unsafe { f2_op_err(5, &mut ur, err) };
        if st != SiftStatus::Ok {
            return;
        }
        gsr.i32s[1]
    };
    if u.stream.is_null() {
        let nrefs: u32 = unsafe { rd_off(u.out, 16) };
        let need = nrefs + nspans.max(0) as u32;
        if need > u.cap {
            u.cap = (u.cap * 2).max(need);
            let mut rr = SiftF2AsPgReq::sub(4)
                .p(0, unsafe { rd_off(u.out, 0) })
                .u64v(0, u64::from(u.cap) * 456);
            if unsafe { f2_op_err(0, &mut rr, err) } != SiftStatus::Ok {
                return;
            }
            unsafe { wr_off(u.out, 0, rr.p[1]) };
        }
    }
    let items: *const [u32; 2] = unsafe { rd_off(sp_p, 0) };
    let desc_ref = unsafe { &*d };
    for i in 0..nspans.max(0) as usize {
        let pair = unsafe { *items.add(i) };
        let ng = pair[1] - pair[0];
        unsafe {
            wr_off(rp, 392, pair[0]);
            wr_off(rp, 0, ng);
            wr_off(rp, 8, par_part_est_work(desc_ref, ng));
        }
        if !u.stream.is_null() {
            let mut sr = SiftF2AsPgReq::sub(12).p(0, u.stream).p(1, rp);
            if unsafe { f2_op_err(8, &mut sr, err) } != SiftStatus::Ok {
                break;
            }
        } else {
            let refs: *mut u8 = unsafe { rd_off(u.out, 0) };
            let nrefs: u32 = unsafe { rd_off(u.out, 16) };
            unsafe {
                ptr::copy_nonoverlapping(p_ref.as_ptr(), refs.add(nrefs as usize * 456), 456);
                wr_off(u.out, 16, nrefs + 1);
            }
        }
    }
    if items.cast::<c_void>() != local_p {
        unsafe { pfree(items.cast_mut().cast()) };
    }
}

pub(crate) unsafe fn f2as_excl_store_unit_rs(
    arg: *mut c_void,
    stream: *mut c_void,
    e: *mut c_void,
    tv: *mut c_void,
    d: *const c_void,
) {
    let mut dirty = [false; 2];
    unsafe { sift_store_partition_dirty(tv.cast(), dirty.as_mut_ptr()) };
    if !unsafe { sift_store_partition_in_window(arg.cast(), tv.cast(), e.cast(), dirty.as_ptr()) } {
        return;
    }
    let mut slab = MaybeUninit::<CSiftPartDesc>::zeroed();
    let d_use = if d.is_null() {
        let mut lbr = SiftF2AsPgReq::sub(12)
            .p(0, tv)
            .p(1, unsafe { ptr_off_mut(arg, 384) })
            .p(2, unsafe { ptr_off_mut(arg, 3568) });
        let store: *mut c_void = unsafe { rd_off(arg, 8) };
        lbr.p[3] = unsafe { ptr_off_mut(store, 408) };
        unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_ext_err(3, &mut lbr, eb)) };
        if !lbr.b[0] {
            return;
        }
        let o: *const c_void = unsafe { rd_off(arg, 0) };
        let mut sdr = SiftF2AsPgReq::sub(19)
            .p(0, unsafe { rd_off(o, 0) })
            .p(1, store)
            .p(2, e)
            .u(0, unsafe { (*tv.cast::<CSiftPartTailView>()).l0_head })
            .p(3, slab.as_mut_ptr().cast());
        unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(5, &mut sdr, eb)) };
        if !sdr.b[0] {
            return;
        }
        slab.as_ptr()
    } else {
        d.cast::<CSiftPartDesc>()
    };
    let hcd = unsafe { (*tv.cast::<CSiftPartTailView>()).has_col_delta };
    if unsafe { sift_store_part_wanted(arg.cast(), hcd, d_use.cast(), dirty.as_ptr()) } {
        let mut u = F2AsUnitList {
            stream,
            out: ptr::null_mut(),
            cap: 0,
        };
        let cd_off: u32 = unsafe { rd_off(stream, 48) }; // SiftPlanStream.cd_view_off (6 ptrs/sizes = 48)
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                f2as_excl_add_part_units(arg, &mut u, e.cast(), d_use, tv.cast(), 0, cd_off, eb);
                super::err_status(eb)
            });
        }
    }
}

pub unsafe fn sift_r3_pg_store_par_plan(s: *mut c_void, out: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { sift_f2as_pg_phase(5) };
    let mut u = F2AsUnitList {
        stream: ptr::null_mut(),
        out,
        cap: 16,
    };
    let refs = unsafe { f2_palloc_in(ptr::null_mut(), 16 * 456, false, err) };
    if super::err_failed(err) {
        return;
    }
    unsafe {
        ptr::write_bytes(out.cast::<u8>(), 0, 56);
        wr_off(out, 0, refs);
        wr_off(out, 8, 456usize);
    }
    let o: *const c_void = unsafe { rd_off(s, 0) };
    let rel: *mut c_void = unsafe { rd_off(o, 0) };
    let snap: *mut c_void = unsafe { rd_off(o, 16) };
    let scx: *mut c_void = unsafe { rd_off(s, 24) };
    let mut view: *const c_void = unsafe { rd_off(s, 4496) };
    if view.is_null() {
        let oplan: *const c_void = unsafe { rd_off(o, 152) };
        if !oplan.is_null() {
            view = oplan;
        } else {
            let mut pvr = SiftF2AsPgReq::sub(10)
                .b(0, false)
                .p(0, rel)
                .p(1, unsafe { rd_off(s, 8) })
                .p(2, scx);
            if unsafe { f2_op_err(4, &mut pvr, err) } != SiftStatus::Ok {
                return;
            }
            view = pvr.p[3];
        }
        unsafe { wr_off(s, 4496, view) };
    }
    let mut ehr = SiftF2AsPgReq::sub(6)
        .p(0, rel)
        .p(1, unsafe { ptr_off_mut(s, 4496) })
        .p(2, scx);
    if unsafe { f2_op_err(4, &mut ehr, err) } != SiftStatus::Ok {
        return;
    }
    view = unsafe { rd_off(s, 4496) };
    let mut cdr = SiftF2AsPgReq::sub(7)
        .p(0, unsafe { rd_off(s, 4192) })
        .p(1, view.cast_mut());
    if unsafe { f2_op_err(6, &mut cdr, err) } != SiftStatus::Ok {
        return;
    }
    let mut dr = SiftF2AsPgReq::sub(1).p(0, rel).p(2, snap);
    if unsafe { f2_op_err(4, &mut dr, err) } != SiftStatus::Ok {
        return;
    }
    let nstaged = dr.i32s[1];
    let staged = dr.p[1];
    let count = nstaged as u64;
    let mut shared = [0u8; 24]; // StringInfoData
    let mut sr = SiftF2AsPgReq::sub(15)
        .b(0, true)
        .p(0, shared.as_mut_ptr().cast());
    if unsafe { f2_op_err(8, &mut sr, err) } != SiftStatus::Ok {
        return;
    }
    sr.b[0] = false;
    sr.p[1] = (&raw const count).cast_mut().cast();
    sr.i32s[1] = 8;
    let _ = unsafe { f2_op_err(8, &mut sr, err) };
    if nstaged > 0 {
        sr.p[1] = staged;
        sr.i32s[1] = nstaged * 8;
        let _ = unsafe { f2_op_err(8, &mut sr, err) };
    }
    if !staged.is_null() {
        unsafe { pfree(staged) };
    }
    let possible: bool = unsafe { rd_off(s, 4444) };
    if possible {
        let npart: c_int = unsafe { rd_off(view, 84) };
        let parts_arr: *const CSiftPartitionEntry = unsafe { rd_off(view, 88) };
        let plists: *const u8 = unsafe { rd_off(view, 96) };
        let tails: *const CSiftPartTailView = unsafe { rd_off(view, 104) };
        let mver: u64 = unsafe { rd_off(view, 16) };
        for i in 0..npart.max(0) as usize {
            let e = unsafe { parts_arr.add(i) };
            let tv = unsafe { tails.add(i) };
            let mut dirty = [false; 2];
            unsafe { sift_store_partition_dirty(tv.cast(), dirty.as_mut_ptr()) };
            if !unsafe {
                sift_store_partition_in_window(s.cast(), tv.cast(), e.cast(), dirty.as_ptr())
            } {
                continue;
            }
            let mut cd_view_off = 0u32;
            let plist = unsafe { plists.add(i * 32) };
            let np: c_int = unsafe { rd_off(plist.cast(), 16) };
            let lparts: *const CSiftPartDesc = unsafe { rd_off(plist.cast(), 24) };
            let hcd = unsafe { (*tv).has_col_delta };
            let ncd: c_int = unsafe { rd_off(tv.cast(), 232) };
            for j in 0..np.max(0) as usize {
                let lp = unsafe { lparts.add(j) };
                if unsafe { sift_store_part_wanted(s.cast(), hcd, lp.cast(), dirty.as_ptr()) } {
                    if cd_view_off == 0 && ncd > 0 {
                        let mut cr = SiftF2AsPgReq::sub(14)
                            .p(0, shared.as_mut_ptr().cast())
                            .p(1, tv.cast_mut().cast());
                        if unsafe { f2_op_err(8, &mut cr, err) } != SiftStatus::Ok {
                            return;
                        }
                        cd_view_off = cr.u32s[0];
                    }
                    unsafe {
                        f2as_excl_add_part_units(s, &mut u, e, lp, tv, mver, cd_view_off, err);
                    }
                    if super::err_failed(err) {
                        return;
                    }
                }
            }
        }
    }
    let sdata: *mut c_void = unsafe { rd_off(shared.as_ptr().cast(), 0) };
    let slen: c_int = unsafe { rd_off(shared.as_ptr().cast(), 8) };
    unsafe {
        wr_off(out, 24, sdata);
        wr_off(out, 32, (slen.max(0) as usize) / 8);
    }
}

pub unsafe fn sift_r3_pg_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> usize {
    let o: *const c_void = unsafe { rd_off(s, 0) };
    let cbs = unsafe { cbs_main() };
    let mut r = SiftF2AsPgReq::sub(11)
        .u64v(0, bytes as u64)
        .p(0, unsafe { rd_off(o, 0) })
        .p(1, unsafe { rd_off(o, 16) })
        .p(2, emit.cast_mut())
        .p(3, arg)
        .p(4, cbs[6])
        .p(5, s);
    if unsafe { f2_op_err(8, &mut r, err) } != SiftStatus::Ok {
        return 0;
    }
    r.u64s[1] as usize
}

/* ---- store/quals.c ---- */

unsafe fn f2as_excl_fill_preds(
    rel: *mut c_void,
    store: *const c_void,
    q: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut rr = SiftF2AsPgReq::sub(3).p(0, rel);
    if unsafe { f2_op_err(2, &mut rr, err) } != SiftStatus::Ok {
        return;
    }
    let schema: *const CSiftColSchema = unsafe { rd_off(store, 136) };
    let mut ck = CColKeys {
        defs: unsafe { (*schema).cols.cast() },
        ndefs: unsafe { (*schema).ncols },
        first: unsafe { rd_off(store, 192) },
        idesc: rr.p[1],
        bare_bytea: unsafe { rd_off(store, 275) },
        whole_jsonb: true,
        infix: false,
        key_leaf: None,
        key_leaf_arg: ptr::null(),
        recheck: false,
    };
    let nkeys: c_int = unsafe { rd_off(q, 8) };
    let preds = unsafe {
        f2_palloc_in(
            ptr::null_mut(),
            (nkeys.max(0) as usize * 5).max(1) * 32,
            false,
            err,
        )
    };
    if super::err_failed(err) {
        return;
    }
    let mut kp = SiftF2AsPgReq::sub(9)
        .i(1, nkeys)
        .p(0, unsafe { rd_off(q, 0) })
        .p(1, preds)
        .p(2, (&raw mut ck).cast());
    if unsafe { f2_ext_err(8, &mut kp, err) } != SiftStatus::Ok {
        return;
    }
    unsafe {
        wr_off(q, 16, preds);
        wr_off(q, 28, kp.b[0]);
        wr_off(q, 29, kp.b[1]);
        wr_off(q, 24, kp.i32s[2]);
    }
}

unsafe fn f2as_excl_key_of_op(
    store: *const c_void,
    opno: u32,
    collid: u32,
    flags: c_int,
    var_n: *const c_void,
    operand: *const c_void,
    out_sk: *mut u8,
    err: *mut SiftErrBuf,
) {
    let (_, vr) = unsafe { f2_ext1(6, 0, var_n.cast_mut(), err) };
    let attno = vr.i32s[2] as i16;
    unsafe {
        ptr::write_bytes(out_sk, 0, 72);
        wr_off(out_sk.cast(), 0, flags);
        wr_off(out_sk.cast(), 4, attno);
        wr_off(out_sk.cast(), 12, collid);
    }
    let (_, or) = unsafe { f2_ext1(6, 0, operand.cast_mut(), err) };
    if or.i32s[1] == 4 {
        unsafe { wr_off(out_sk.cast(), 64, or.u64s[0]) };
        if or.b[0] {
            unsafe { wr_off(out_sk.cast(), 0, flags | SK_ISNULL) };
        }
    }
    let opf_arr: *const u32 = unsafe { rd_off(store, 392) };
    let opf = unsafe { *opf_arr.add(attno as usize) };
    let sr_st = unsafe { f2_op_strat(opno, opf, err) };
    let mut sr = SiftF2AsPgReq::default();
    sr.i32s[1] = sr_st;
    let (strat, rt) = if sr.i32s[1] == 0 {
        let mut pr = SiftF2AsPgReq::sub(6).u(0, opno).u(1, opf);
        let _ = unsafe { f2_ext_err(5, &mut pr, err) };
        let mut er = SiftF2AsPgReq::sub(0).i(1, 1).p(0, operand.cast_mut());
        let _ = unsafe { f2_ext_err(5, &mut er, err) };
        (pr.i32s[1], er.u32s[1])
    } else {
        let mut pr = SiftF2AsPgReq::sub(2).u(0, opno).u(1, opf);
        let _ = unsafe { f2_ext_err(5, &mut pr, err) };
        (pr.i32s[1], pr.u32s[3])
    };
    unsafe {
        wr_off(out_sk.cast(), 6, strat as u16);
        wr_off(out_sk.cast(), 8, rt);
    }
}

pub unsafe fn sift_r3_pg_store_key_preds(
    rel: *mut c_void,
    store: *const c_void,
    keys: *const c_void,
    nkeys: c_int,
    cx: *mut c_void,
    out: *mut super::proj_host_store::CSiftStoreQuals,
    err: *mut SiftErrBuf,
) {
    let old = unsafe { f2_mcxt_switch(cx.cast()) };
    unsafe {
        ptr::write_bytes(out.cast::<u8>(), 0, 56);
        wr_off(out.cast(), 0, keys);
        wr_off(out.cast(), 8, nkeys);
        wr_off(out.cast(), 32, cx);
        f2as_excl_fill_preds(rel, store, out.cast(), err);
        let _ = f2_mcxt_switch(old);
    }
}

pub unsafe fn sift_r3_pg_store_compile_quals(
    rel: *mut c_void,
    store: *const c_void,
    quals: *const c_void,
    jsonqual: *mut c_void,
    cx: *mut c_void,
    out: *mut super::proj_host_store::CSiftStoreQuals,
    err: *mut SiftErrBuf,
) {
    let nq = unsafe { sift_r3_pg_list_len(quals) };
    let njq = unsafe { sift_r3_pg_list_len(jsonqual) };
    let keys = unsafe { f2_palloc_in(cx.cast(), ((nq + njq).max(1) as usize) * 72, false, err) }
        .cast::<u8>();
    if super::err_failed(err) {
        return;
    }
    let mut rt_indices = Vec::<c_int>::new();
    for i in 0..nq {
        let cl = unsafe { sift_r3_pg_list_nth(quals, i) };
        let sk = unsafe { keys.add(i as usize * 72) };
        let mut nr = SiftF2AsPgReq::sub(0).p(0, cl);
        if unsafe { f2_ext_err(6, &mut nr, err) } != SiftStatus::Ok {
            return;
        }
        let opnd = if nr.i32s[1] == 7 {
            let (_, vr) = unsafe { f2_ext1(6, 0, nr.p[1], err) };
            unsafe {
                ptr::write_bytes(sk, 0, 72);
                wr_off(sk.cast(), 4, vr.i32s[2] as i16);
                wr_off(
                    sk.cast(),
                    0,
                    SK_ISNULL
                        | if nr.b[0] {
                            SK_SEARCHNULL
                        } else {
                            SK_SEARCHNOTNULL
                        },
                );
            }
            ptr::null_mut()
        } else if nr.i32s[1] == 8 {
            let a0 = unsafe { sift_r3_pg_list_nth(nr.p[1], 0) };
            let a1 = unsafe { sift_r3_pg_list_nth(nr.p[1], 1) };
            unsafe {
                f2as_excl_key_of_op(
                    store,
                    nr.u32s[0],
                    nr.u32s[1],
                    SK_SEARCHARRAY,
                    a0,
                    a1,
                    sk,
                    err,
                );
            }
            a1
        } else {
            let a0 = unsafe { sift_r3_pg_list_nth(nr.p[1], 0) };
            let a1 = unsafe { sift_r3_pg_list_nth(nr.p[1], 1) };
            unsafe { f2as_excl_key_of_op(store, nr.u32s[0], nr.u32s[1], 0, a0, a1, sk, err) };
            a1
        };
        if super::err_failed(err) {
            return;
        }
        if !opnd.is_null() {
            let (_, or) = unsafe { f2_ext1(6, 0, opnd, err) };
            if or.i32s[1] != 4 {
                rt_indices.push(i);
            }
        }
    }
    let (_, rfr) = unsafe { f2_rel_fields(rel, false, err) };
    let mut nkeys = nq;
    let mut jr = SiftF2AsPgReq::sub(8)
        .u(0, rfr.u32s[0])
        .i(1, nkeys)
        .p(0, jsonqual)
        .p(1, keys.cast());
    if unsafe { f2_ext_err(8, &mut jr, err) } != SiftStatus::Ok {
        return;
    }
    nkeys = jr.i32s[1];
    if rt_indices.is_empty() {
        unsafe { sift_r3_pg_store_key_preds(rel, store, keys.cast(), nkeys, cx, out, err) };
    } else {
        let qcx = unsafe { f2_mcxt_create(2, cx.cast(), c"sift store quals", err) };
        let rt_arr = unsafe { f2_palloc_in(cx.cast(), rt_indices.len() * 24, false, err) };
        if super::err_failed(err) {
            return;
        }
        unsafe {
            ptr::write_bytes(out.cast::<u8>(), 0, 56);
            wr_off(out.cast(), 0, keys);
            wr_off(out.cast(), 8, nkeys);
            wr_off(out.cast(), 32, qcx);
            wr_off(out.cast(), 40, rt_indices.len() as c_int);
            wr_off(out.cast(), 48, rt_arr);
        }
        for (i, &k) in rt_indices.iter().enumerate() {
            let cl = unsafe { sift_r3_pg_list_nth(quals, k) };
            let (_, nr) = unsafe { f2_ext1(6, 0, cl, err) };
            let opnd = unsafe { sift_r3_pg_list_nth(nr.p[1], 1) };
            let mut ir = SiftF2AsPgReq::sub(12).p(0, opnd);
            let mut tr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, opnd);
            if unsafe { f2_ext_err(7, &mut ir, err) } != SiftStatus::Ok
                || unsafe { f2_ext_err(5, &mut tr, err) } != SiftStatus::Ok
            {
                return;
            }
            let elem = unsafe { ptr_off_mut(rt_arr, i * 24) };
            unsafe {
                wr_off(elem, 0, k);
                wr_off(elem, 8, ir.p[1]);
                wr_off(elem, 16, tr.u32s[1]);
            }
        }
    }
}

pub unsafe fn sift_r3_pg_store_bind_quals(
    rel: *mut c_void,
    store: *const c_void,
    q: *mut super::proj_host_store::CSiftStoreQuals,
    econtext: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let qcx: *mut HostMemCtx = unsafe { rd_off(q.cast(), 32) };
    unsafe { MemoryContextReset(qcx) };
    let mut ecr = SiftF2AsPgReq::sub(15).b(0, false).p(0, econtext);
    if unsafe { f2_ext_err(7, &mut ecr, err) } != SiftStatus::Ok {
        return;
    }
    let old = unsafe { f2_mcxt_switch(qcx.cast()) };
    let nrt: c_int = unsafe { rd_off(q.cast(), 40) };
    let rt_arr: *const u8 = unsafe { rd_off(q.cast(), 48) };
    let keys: *mut u8 = unsafe { rd_off(q.cast(), 0) };
    for i in 0..nrt.max(0) as usize {
        let rt = unsafe { rt_arr.add(i * 24).cast::<c_void>() };
        let kidx: c_int = unsafe { rd_off(rt, 0) };
        let expr: *mut c_void = unsafe { rd_off(rt, 8) };
        let typ: u32 = unsafe { rd_off(rt, 16) };
        let mut ev = SiftF2AsPgReq::sub(13).b(1, true).p(0, expr).p(1, econtext);
        let mut ty = SiftF2AsPgReq::sub(5).u(0, typ);
        if unsafe { f2_ext_err(7, &mut ev, err) } != SiftStatus::Ok
            || unsafe { f2_ext_err(5, &mut ty, err) } != SiftStatus::Ok
        {
            let _ = unsafe { f2_mcxt_switch(old) };
            return;
        }
        let sk = unsafe { keys.add(kidx as usize * 72).cast::<c_void>() };
        let cur_fl: c_int = unsafe { rd_off(sk, 0) };
        if ev.b[0] {
            unsafe {
                wr_off(sk, 64, 0u64);
                wr_off(sk, 0, cur_fl | SK_ISNULL);
            }
        } else {
            let mut dc = SiftF2AsPgReq::sub(9)
                .u64v(0, ev.u64s[0])
                .b(0, ty.b[0])
                .i(1, ty.i32s[1]);
            if unsafe { f2_ext_err(4, &mut dc, err) } != SiftStatus::Ok {
                let _ = unsafe { f2_mcxt_switch(old) };
                return;
            }
            unsafe {
                wr_off(sk, 64, dc.u64s[1]);
                wr_off(sk, 0, cur_fl & !SK_ISNULL);
            }
        }
    }
    unsafe {
        f2as_excl_fill_preds(rel, store, q.cast(), err);
        let _ = f2_mcxt_switch(old);
    }
}
