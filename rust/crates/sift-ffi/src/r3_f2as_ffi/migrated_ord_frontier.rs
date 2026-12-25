#![allow(unused_imports)]
//! Rust port of ordered-scan, scan_prepare, view_datum, sort, col_keys,
//! lead_range, amcanreturn, returned_tuple, and frontier walk/partition functions
//! previously in `f2_agg_pg_f2as_ord.c`, `_sink.c`, and `_scan.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::{SIFT_COLOP_GE, SIFT_COLOP_LE};
use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::pg::INT8OID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::pg_leaf::CF2Batch;
use super::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1,
    f2_ext2, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in,
    f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid,
    ptr_off_mut, rd_off, sift_f2as_pg_phase, wr_off,
};
use crate::f2_fsm_manifest_ffi::manifest_core::sift_manifest_overlaps;
use crate::f2d_storage_ffi::abi::{CColDef, CColValue};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2e_f2agg_ffi::pred::{CColView, sift_f2_net_lane_preds};
use crate::r3_ajsp_ffi::quar_orch::sift_index_known_out;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_tbl2_ffi::col_am_preds::sift_col_preds_keep;
use crate::r3_tbl2_ffi::col_am_preds_core::CColKeys;

const INT8LESS_OP: u32 = 412;
const UUID_LEN: usize = 16;
const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const SK_ROW_HEADER: c_int = 0x0004;
const SK_ROW_END: c_int = 0x0010;
const SK_SEARCHNULL: c_int = 0x0040;
const SK_SEARCHNOTNULL: c_int = 0x0080;
const BTLESS: u16 = 1;
const BTLESSEQUAL: u16 = 2;
const BTEQUAL: u16 = 3;
const BTGREATEREQUAL: u16 = 4;
const BTGREATER: u16 = 5;
const SIFT_KOP_LT: c_int = 2;
const SIFT_KOP_LE: c_int = 3;
const SIFT_KOP_GT: c_int = 4;
const SIFT_KOP_GE: c_int = 5;
const SIFT_COL_SHAPE_PREDS: usize = 4;
const SIFT_KEY_COLS_MAX: usize = 8;
const SIFT_ROW_BOUNDS_MAX: usize = 4;
const SIFT_KEY_PLAN_EMPTY: c_int = 1;
const SIFT_KEY_PLAN_FULL: c_int = 0;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn MemoryContextReset(cx: *mut HostMemCtx);
    fn bms_is_member(x: c_int, a: *const c_void) -> bool;
}

/* ---- Frontier walk_begin & partition_step ---- */

pub unsafe fn sift_f2as_pg_frontier_walk_begin(
    rel: *mut c_void,
    s: *mut c_void,
    mut plan: *const c_void,
    staged: *const u64,
    nstaged: c_int,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut fr = SiftF2AsPgReq::sub(0).p(0, rel);
    if unsafe { f2_op_err(3, &mut fr, err) } != SiftStatus::Ok {
        return 0;
    }
    let f = fr.p[1];
    let bound: *const c_void = unsafe { rd_off(s, 48) };
    let bleaf: c_int = if bound.is_null() {
        -1
    } else {
        unsafe { rd_off(bound, 0) }
    };
    let has_lo: bool = unsafe { rd_off(s, 176 + 1768) };
    let has_hi: bool = unsafe { rd_off(s, 176 + 1769) };
    let lo = if has_lo {
        unsafe { ptr_off_mut(s, 176 + 1688) }
    } else {
        ptr::null_mut()
    };
    let hi = if has_hi {
        unsafe { ptr_off_mut(s, 176 + 1728) }
    } else {
        ptr::null_mut()
    };
    let mut tails: *const c_void = unsafe { rd_off(plan, 104) };
    if tails.is_null() {
        let mut hr = SiftF2AsPgReq::sub(7)
            .p(0, rel)
            .p(1, (&raw mut plan).cast())
            .p(2, unsafe { rd_off(s, 128) });
        if unsafe { f2_op_err(4, &mut hr, err) } != SiftStatus::Ok {
            return 0;
        }
        tails = hr.p[3];
    }
    let mut r1 = SiftF2AsPgReq::sub(5)
        .b(0, true)
        .p(0, plan.cast_mut())
        .p(1, lo);
    if unsafe { f2_ext_err(3, &mut r1, err) } != SiftStatus::Ok {
        return 0;
    }
    let first = r1.i32s[1];
    let npart: c_int = unsafe { rd_off(plan, 84) };
    let parts: *const CSiftPartitionEntry = unsafe { rd_off(plan, 88) };
    let plists: *const u8 = unsafe { rd_off(plan, 96) };
    let mut total = 0 as c_int;
    for i in first.max(0)..npart {
        let pe = unsafe { &*parts.add(i as usize) };
        if !unsafe {
            sift_manifest_overlaps(
                pe.key_lo.as_ptr(),
                pe.key_hi.as_ptr(),
                ptr::null(),
                hi.cast(),
            )
        } {
            break;
        }
        let np: c_int = unsafe { rd_off(plists.add(i as usize * 32).cast(), 16) };
        total += np;
    }
    let mut str = SiftF2AsPgReq::sub(4)
        .i(1, nstaged)
        .p(0, staged.cast_mut().cast());
    if unsafe { f2_op_err(4, &mut str, err) } != SiftStatus::Ok {
        return 0;
    }
    let fnkey: c_int = unsafe { rd_off(f, 48) };
    let fkc: *const c_int = unsafe { super::pg_req::ptr_off(f, 32).cast() };
    let lead_key = fnkey > 0 && unsafe { *fkc } == bleaf;
    let sf0: u8 = unsafe { rd_off(f, 168) };
    let tc0: i16 = unsafe { rd_off(f, 228) };
    let tc1: i16 = unsafe { rd_off(f, 230) };
    let tslot: c_int = if i32::from(tc0) == bleaf + 1 {
        0
    } else if i32::from(tc1) == bleaf + 1 {
        1
    } else {
        -1
    };
    let mver: u64 = unsafe { rd_off(plan, 16) };
    // CFrontierWalkView layout in `scan_frontier.rs`:
    // bound(0), bleaf(8), lead_key(12), sort_flag0: u32(16), time_slot(20),
    // npartitions(24), first(28), manifest_ver(32), staged_px(40), tails(48), plan_hydrated(56)
    unsafe {
        wr_off(out, 0, bound);
        wr_off(out, 8, bleaf);
        wr_off(out, 12, lead_key);
        wr_off(out, 16, u32::from(sf0));
        wr_off(out, 20, tslot);
        wr_off(out, 24, npart);
        wr_off(out, 28, first);
        wr_off(out, 32, mver);
        wr_off(out, 40, str.p[1]);
        wr_off(out, 48, tails);
        wr_off(out, 56, plan);
    }
    total
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_frontier_partition_step(
    rel: *mut c_void,
    s: *mut c_void,
    plan: *const c_void,
    tails: *const c_void,
    snap: *mut c_void,
    staged_px: *const c_void,
    pi: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    nparts_out: *mut c_int,
    pinfo_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut fr = SiftF2AsPgReq::sub(0).p(0, rel);
    if unsafe { f2_op_err(3, &mut fr, err) } != SiftStatus::Ok {
        return 0;
    }
    let f = fr.p[1];
    let parts: *const CSiftPartitionEntry = unsafe { rd_off(plan, 88) };
    let plists: *const u8 = unsafe { rd_off(plan, 96) };
    let e = unsafe { parts.add(pi as usize) };
    let tv = unsafe { tails.cast::<CSiftPartTailView>().add(pi as usize) };
    let list = unsafe { plists.add(pi as usize * 32) };
    let nparts: c_int = unsafe { rd_off(list.cast(), 16) };
    let lparts: *const CSiftPartDesc = unsafe { rd_off(list.cast(), 24) };
    let has_hi: bool = unsafe { rd_off(s, 176 + 1769) };
    let hi = if has_hi {
        unsafe { ptr_off_mut(s, 176 + 1728) }
    } else {
        ptr::null_mut()
    };
    if !unsafe {
        sift_manifest_overlaps(
            (*e).key_lo.as_ptr(),
            (*e).key_hi.as_ptr(),
            ptr::null(),
            hi.cast(),
        )
    } {
        return -1;
    }
    let mut win = [0u8; 40];
    let mut sel = SiftF2AsPgReq::sub(6)
        .p(0, e.cast_mut().cast())
        .p(1, tv.cast_mut().cast())
        .p(2, unsafe { ptr_off_mut(s, 176) })
        .p(3, unsafe { ptr_off_mut(s, 2000) })
        .p(4, win.as_mut_ptr().cast());
    if unsafe { f2_ext_err(3, &mut sel, err) } != SiftStatus::Ok || !sel.b[0] {
        return 0;
    }
    let mut etr = SiftF2AsPgReq::sub(7)
        .p(0, e.cast_mut().cast())
        .p(1, win.as_mut_ptr().cast());
    let mut lbr = SiftF2AsPgReq::sub(12)
        .p(0, tv.cast_mut().cast())
        .p(1, unsafe { ptr_off_mut(s, 176) })
        .p(2, unsafe { ptr_off_mut(s, 2000) })
        .p(3, unsafe { ptr_off_mut(f, 136) });
    let mut mnr = SiftF2AsPgReq::sub(26)
        .i(1, 1)
        .b(0, false)
        .p(0, rel)
        .p(1, e.cast_mut().cast());
    if unsafe { f2_ext_err(3, &mut etr, err) } != SiftStatus::Ok
        || unsafe { f2_ext_err(3, &mut lbr, err) } != SiftStatus::Ok
        || unsafe { f2_ext_err(3, &mut mnr, err) } != SiftStatus::Ok
    {
        return 0;
    }
    let in_window = etr.b[0];
    let slab_ok = lbr.b[0];
    if !in_window && !slab_ok {
        let mut st1 = SiftF2AsPgReq::sub(7).i(1, 2);
        let _ = unsafe { f2_ext_err(2, &mut st1, err) };
        st1.i32s[1] = 3;
        st1.u64s[0] = nparts.max(0) as u64;
        let _ = unsafe { f2_ext_err(2, &mut st1, err) };
        return 0;
    }
    if slab_ok {
        let mut swr = SiftF2AsPgReq::sub(11)
            .p(0, rel)
            .p(1, s)
            .p(2, e.cast_mut().cast())
            .p(3, tv.cast_mut().cast());
        if unsafe { f2_ext_err(3, &mut swr, err) } != SiftStatus::Ok {
            return 0;
        }
        if swr.b[0] {
            let mut phr = SiftF2AsPgReq::sub(0)
                .b(0, false)
                .u64v(0, unsafe { (*e).part_id })
                .u(0, unsafe { (*tv).pd_head })
                .p(0, rel)
                .p(1, snap)
                .p(2, staged_px.cast_mut());
            if unsafe { f2_op_err(5, &mut phr, err) } != SiftStatus::Ok {
                return 0;
            }
            let px = phr.p[3];
            let mut ur = SiftF2AsPgReq::sub(11)
                .p(0, fn_cb.cast_mut())
                .p(1, s)
                .p(2, rel)
                .p(3, e.cast_mut().cast())
                .p(4, ptr::null_mut())
                .p(5, px)
                .p(6, tv.cast_mut().cast())
                .p(7, arg)
                .u64v(0, unsafe { rd_off(plan, 16) });
            let st = unsafe { f2_ext_err(10, &mut ur, err) };
            if !px.is_null() {
                let mut relr = SiftF2AsPgReq::sub(2).p(0, px).p(1, staged_px.cast_mut());
                let _ = unsafe { f2_op_err(5, &mut relr, err) };
            }
            if st != SiftStatus::Ok {
                return 0;
            }
        }
    }
    if nparts <= 0 {
        return 0;
    }
    // CFrontierPartInfo: desc(0), has_col_delta(8), cd_flags: u16(10), wanted(12), in_time(13), sizeof=16
    let arr = unsafe { f2_palloc_in(ptr::null_mut(), nparts as usize * 16, false, err) };
    if super::err_failed(err) {
        return 0;
    }
    let hcd = unsafe { (*tv).has_col_delta };
    let cd_flags: u16 = unsafe { rd_off(tv.cast(), 76) }; // tv->col_delta.flags
    for p in 0..nparts as usize {
        let d = unsafe { lparts.add(p) };
        let mut pwr = SiftF2AsPgReq::sub(10)
            .p(0, s)
            .p(1, tv.cast_mut().cast())
            .p(2, d.cast_mut().cast());
        if unsafe { f2_ext_err(3, &mut pwr, err) } != SiftStatus::Ok {
            return 0;
        }
        let wanted = pwr.b[0];
        let mut in_t = false;
        if wanted && in_window {
            let mut ptr_r = SiftF2AsPgReq::sub(8)
                .p(0, d.cast_mut().cast())
                .p(1, win.as_mut_ptr().cast());
            let _ = unsafe { f2_ext_err(3, &mut ptr_r, err) };
            in_t = ptr_r.b[0];
        }
        if wanted && !in_t {
            let mut st1 = SiftF2AsPgReq::sub(7).i(1, 3).u64v(0, 1);
            let _ = unsafe { f2_ext_err(2, &mut st1, err) };
        }
        let elem = unsafe { ptr_off_mut(arr, p * 16) };
        unsafe {
            wr_off(elem, 0, d);
            wr_off(elem, 8, hcd);
            wr_off(elem, 10, cd_flags);
            wr_off(elem, 12, wanted);
            wr_off(elem, 13, in_t);
        }
    }
    unsafe {
        *pinfo_out = arr;
        *nparts_out = nparts;
    }
    1
}
