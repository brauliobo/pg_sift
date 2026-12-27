//! Rust port of `excl_host.c` + `excl_proj.c` (`proj/host.c`, `store/scan_plan.c`,
//! `store/quals.c`, `proj/ctx.c`, `proj/key.c`) backed by `sift_f2as_pg_op` and
//! the PostgreSQL leaves.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::{BLCKSZ, BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::consts::{
    SIFT_GVIS_SETTLED, SIFT_PART_ID_ANY, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL, SPO_IN,
};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, f2_cur_mcxt, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    ptr_off_mut, rd_off, sift_f2as_array_info, sift_f2as_attr_info, sift_f2as_consume,
    sift_f2as_detoast, sift_f2as_index_cost, sift_f2as_invariant, sift_f2as_numeric_bounds,
    sift_f2as_proj_columns, sift_f2as_snapshot, wr_off,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::CKeyScanMeta;
use sift_pg_agg_exec::f2_proj::{CSiftProjConst, CSiftProjPred};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};

use sift_pg_agg_plan::plan::scope::scan_shell::UUID_LEN;

use crate::common::RecoveryInProgress;

use crate::proj::host::sift_r3_pg_host_base_build;
/* ---- proj/ctx.c + proj/key.c ---- */

pub unsafe fn sift_r3_pg_proj_ctx_open_parts(
    c: *mut crate::proj::ctx_key::CSiftAggProjCtx,
    h_p: *const c_void,
    flush: bool,
    err: *mut SiftErrBuf,
) -> bool {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    unsafe {
        ptr::write_bytes(c.cast::<u8>(), 0, 152);
        wr_off(c.cast(), 0, h_p);
    }
    if h.derived.is_null() {
        return false;
    }
    if flush && !unsafe { RecoveryInProgress() } {
        let mut pr = SiftF2AsPgReq::sub(2).p(0, h.rel);
        if unsafe { f2_op_err(4, &mut pr, err) } != SiftStatus::Ok {
            return false;
        }
        if pr.b[0] {
            let mut fl = SiftF2AsPgReq::sub(0).p(0, h.rel);
            if unsafe { f2_op_err(4, &mut fl, err) } != SiftStatus::Ok {
                return false;
            }
        }
    }
    let cur_cx = unsafe { f2_cur_mcxt() };
    let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, h.rel).p(2, cur_cx);
    if unsafe { f2_op_err(4, &mut pgr, err) } != SiftStatus::Ok {
        return false;
    }
    let mut plan = pgr.p[3];
    if flush && h.heap.is_null() {
        let mut svr = SiftF2AsPgReq::sub(10)
            .b(0, true)
            .p(0, h.rel)
            .p(1, h.store)
            .p(2, cur_cx)
            .p(4, plan);
        if unsafe { f2_op_err(4, &mut svr, err) } != SiftStatus::Ok {
            return false;
        }
        plan = svr.p[3];
    }
    unsafe { wr_off(c.cast(), 24, plan) };
    let mut cr = SiftF2AsPgReq::default()
        .p(0, h.rel)
        .p(1, h.store)
        .p(2, unsafe { ptr_off_mut(c.cast(), 8) });
    if unsafe { sift_f2as_proj_columns(&mut cr, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        sift_r3_pg_host_base_build(
            h_p,
            ptr_off_mut(c.cast(), 24).cast(),
            true,
            ptr_off_mut(c.cast(), 32),
            err,
        );
    }
    if crate::common::err_failed(err) {
        return false;
    }
    let base_n: c_int = unsafe { rd_off(c.cast(), 32 + 40) };
    if base_n <= 0 {
        return false;
    }
    let src = unsafe { f2_palloc_in(ptr::null_mut(), 408, true, err) };
    if crate::common::err_failed(err) {
        return false;
    }
    unsafe { wr_off(c.cast(), 136, src) };
    unsafe { crate::proj::qual_store::f2_proj_am_source_err(c.cast(), src, err) }
}

pub unsafe fn sift_r3_pg_proj_ctx_choose_env(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    cost_out: *mut sift_pg_agg_exec::f2_proj::CSiftAggProjCost,
    base_order_out: *mut sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    ncols_out: *mut c_int,
) {
    let h: *const CSiftAggProjHost = unsafe { rd_off(c.cast(), 0) };
    let store = unsafe { (*h).store };
    let ce = unsafe { cbs_ext() };
    let mut icr = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();

    let _ = unsafe { sift_f2as_index_cost(&mut icr, &mut eb) };
    unsafe {
        wr_off(cost_out.cast(), 0, ce.f64s[0]);
        wr_off(cost_out.cast(), 8, ce.f64s[1]);
        wr_off(cost_out.cast(), 16, ce.f64s[2]);
        wr_off(cost_out.cast(), 24, ce.f64s[3]);
        wr_off(cost_out.cast(), 32, icr.f64s[0]);
        ptr::write_bytes(base_order_out.cast::<u8>(), 0, 268);
        let nkey: c_int = rd_off(store, 292);
        let kcols: *const c_int = crate::leaf::pg_req::ptr_off(store, 276).cast();
        wr_off(base_order_out.cast(), 0, nkey);
        for k in 0..nkey.max(0) as usize {
            let sf: u8 = rd_off(store, 440 + k);
            let kp = ptr_off_mut(base_order_out.cast(), 4 + k * 6);
            wr_off(kp, 0, *kcols.add(k) as i16);
            wr_off(kp, 2, (u32::from(sf) & SIFT_KEY_DESC) != 0);
            wr_off(kp, 3, (u32::from(sf) & SIFT_KEY_NULLS_FIRST) != 0);
        }
        *ncols_out = rd_off(store, 180);
    }
}

pub unsafe fn sift_r3_pg_proj_rest_stage_and_slabs(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    rows_io: *mut f64,
    bytes_io: *mut f64,
    err: *mut SiftErrBuf,
) {
    let h: *const CSiftAggProjHost = unsafe { rd_off(c.cast(), 0) };
    let rel = unsafe { (*h).rel };
    let mut sr = SiftF2AsPgReq::sub(3).p(0, rel);
    if unsafe { f2_op_err(4, &mut sr, err) } != SiftStatus::Ok {
        return;
    }
    unsafe { *rows_io += sr.u64s[0] as f64 };
    let plan: *const c_void = unsafe { rd_off(c.cast(), 24) };
    let npart: c_int = unsafe { rd_off(plan, 84) };
    let parts_arr: *const CSiftPartitionEntry = unsafe { rd_off(plan, 88) };
    let tails: *const CSiftPartTailView = unsafe { rd_off(plan, 104) };
    let slabs_in_mem: bool = unsafe { rd_off(plan, 512) };
    for i in 0..npart.max(0) as usize {
        let e = unsafe { parts_arr.add(i) };
        let l0_head = if !tails.is_null() {
            unsafe { (*tails.add(i)).l0_head }
        } else {
            let mut lr = SiftF2AsPgReq::sub(14).p(0, rel).p(1, e.cast_mut().cast());
            if unsafe { f2_op_err(5, &mut lr, err) } != SiftStatus::Ok {
                return;
            }
            lr.u32s[0]
        };
        if !slabs_in_mem && l0_head != INVALID_BLOCK_NUMBER {
            let mut str_r = SiftF2AsPgReq::sub(17)
                .p(0, rel)
                .u64v(0, unsafe { (*e).part_id })
                .u(0, l0_head);
            if unsafe { f2_op_err(5, &mut str_r, err) } != SiftStatus::Ok {
                return;
            }
            unsafe {
                *rows_io += str_r.u64s[1] as f64;
                *bytes_io += (str_r.u64s[2] as f64) * BLCKSZ as f64;
            }
        }
    }
}

pub unsafe fn sift_r3_pg_proj_plan_rest_rows(
    h_in: *const c_void,
    name: *const c_char,
    all: f64,
    err: *mut SiftErrBuf,
) -> f64 {
    let mut h = unsafe { *h_in.cast::<CSiftAggProjHost>() };
    let mut snr = SiftF2AsPgReq::default();
    if unsafe { sift_f2as_snapshot(&mut snr, err) } != SiftStatus::Ok || snr.p[1].is_null() {
        return all;
    }
    h.snap = snr.p[1];
    let cur_cx = unsafe { f2_cur_mcxt() };
    let cx = unsafe { f2_mcxt_create(0, cur_cx, c"sift proj plan", err) };
    if crate::common::err_failed(err) {
        return all;
    }
    let old = unsafe { f2_mcxt_switch(cx) };
    let mut c_buf = [0u8; 152];
    let mut r = all;
    let mut bytes = 0.0f64;
    let mut opened = false;
    let st = unsafe {
        crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(
            c_buf.as_mut_ptr().cast(),
            (&raw const h).cast(),
            false,
            &mut opened,
            err,
        )
    };
    if st == SiftStatus::Ok && opened {
        let nsrc: c_int = unsafe { rd_off(c_buf.as_ptr().cast(), 144) };
        let src_arr: *const u8 = unsafe { rd_off(c_buf.as_ptr().cast(), 136) };
        let want = unsafe { CStr::from_ptr(name).to_bytes() };
        for i in 0..nsrc.max(0) as usize {
            let sp = unsafe { src_arr.add(i * 408) };
            let sname = unsafe { CStr::from_ptr(sp.add(8).cast::<c_char>()).to_bytes() };
            if sname == want {
                let _ = unsafe {
                    crate::proj::ctx_key::sift_r3_rs_proj_rest_size(
                        c_buf.as_ptr().cast(),
                        sp.cast(),
                        &mut r,
                        &mut bytes,
                        err,
                    )
                };
            }
        }
    }
    unsafe {
        let _ = f2_mcxt_switch(old);
        sift_f2as_pg_mcxt_delete(cx.cast(), err);
    }
    if crate::common::err_failed(err) {
        all
    } else {
        r
    }
}

pub unsafe fn sift_r3_pg_proj_part_missing_err(
    name: *const c_char,
    gen_val: u64,
    err: *mut SiftErrBuf,
) {
    let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let msg = std::ffi::CString::new(format!(
        "projection \"{n}\" has no part {gen_val} its link names"
    ))
    .unwrap_or_default();
    let mut er = SiftF2AsPgReq::default().p(0, msg.as_ptr().cast_mut().cast());
    let _ = unsafe { sift_f2as_invariant(&mut er, err) };
}

pub(crate) unsafe fn sift_r3_pg_proj_key_meta(
    store: *const c_void,
    td: *mut c_void,
    sk: *const c_void,
    out: *mut CKeyScanMeta,
    err: *mut SiftErrBuf,
) {
    let flags: c_int = unsafe { rd_off(sk, 0) };
    let attno: i16 = unsafe { rd_off(sk, 4) };
    let strat: u16 = unsafe { rd_off(sk, 6) };
    let sub: u32 = unsafe { rd_off(sk, 8) };
    let coll: u32 = unsafe { rd_off(sk, 12) };
    let mut ar = SiftF2AsPgReq::default().i(1, i32::from(attno) - 1).p(0, td);
    if unsafe { sift_f2as_attr_info(&mut ar, err) } != SiftStatus::Ok {
        return;
    }
    let att = ar.u32s[0];
    let arr = (flags & SK_SEARCHARRAY) != 0;
    let first: *const c_int = unsafe { rd_off(store, 192) };
    let leaf = unsafe { *first.add(attno as usize) };
    let mut arg = if sub != 0 { sub } else { att };
    let mut nitems = 1;
    if arr && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
        let mut arr_r = SiftF2AsPgReq::default()
            .b(0, false)
            .u64v(0, unsafe { rd_off(sk, 64) });
        if unsafe { sift_f2as_array_info(&mut arr_r, err) } != SiftStatus::Ok {
            return;
        }
        arg = arr_r.u32s[0];
        nitems = arr_r.i32s[1];
    }
    let headerless: bool = unsafe { rd_off(store, 275) };
    let kinds: *const u32 = unsafe { rd_off(store, 208) };
    let scales: *const u8 = unsafe { rd_off(store, 224) };
    unsafe {
        *out = CKeyScanMeta {
            att,
            arg,
            leaf,
            flags,
            strategy: strat,
            collation: coll,
            headerless,
            leaf_kind: if leaf >= 0 {
                *kinds.add(leaf as usize)
            } else {
                0
            },
            leaf_scale: if leaf >= 0 {
                i32::from(*scales.add(leaf as usize))
            } else {
                0
            },
            array_nitems: nitems,
        };
    }
}

#[inline]
fn f2as_excl_int_val(t: u32, d: u64) -> i64 {
    match t {
        INT2OID => i64::from(d as i16),
        INT4OID | DATEOID => i64::from(d as i32),
        BOOLOID => i64::from((d as u8) != 0),
        _ => d as i64,
    }
}

unsafe fn f2as_excl_bytes_val(kc: u32, d: u64, err: *mut SiftErrBuf) -> CSiftProjConst {
    let mut out = unsafe { core::mem::zeroed::<CSiftProjConst>() };
    if kc == 6 {
        out.s = d as usize as *const c_char;
        out.len = UUID_LEN;
        return out;
    }
    let mut dr = SiftF2AsPgReq::default().u64v(0, d);
    if unsafe { sift_f2as_detoast(&mut dr, err) } == SiftStatus::Ok {
        out.s = dr.p[0].cast();
        out.len = dr.u32s[0];
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_proj_key_fill_vals(
    sk: *const c_void,
    kc: u32,
    scale: c_int,
    arg: u32,
    st_num: u16,
    is_array: bool,
    out_pred: *mut CSiftProjPred,
    vals: *mut CSiftProjConst,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> bool {
    let old = unsafe { f2_mcxt_switch(cx.cast()) };
    let sk_arg: u64 = unsafe { rd_off(sk, 64) };
    let mut ok = false;
    if is_array {
        let mut el: *mut u64 = ptr::null_mut();
        let mut nl: *mut bool = ptr::null_mut();
        let mut ar = SiftF2AsPgReq::default()
            .b(0, true)
            .u64v(0, sk_arg)
            .u(1, arg)
            .p(0, (&raw mut el).cast())
            .p(1, (&raw mut nl).cast());
        if unsafe { sift_f2as_array_info(&mut ar, err) } == SiftStatus::Ok {
            let cnt = ar.i32s[2].max(0) as usize;
            let mut n = 0usize;
            let mut good = true;
            for j in 0..cnt {
                if !good {
                    break;
                }
                if unsafe { *nl.add(j) } {
                    continue;
                }
                let ej = unsafe { *el.add(j) };
                if kc == 3 {
                    let mut nr = SiftF2AsPgReq::default().i(1, scale).u64v(0, ej);
                    if unsafe { sift_f2as_numeric_bounds(&mut nr, err) } != SiftStatus::Ok
                        || !nr.b[0]
                    {
                        good = false;
                    } else if nr.i64s[0] == nr.i64s[1] {
                        let mut c = unsafe { core::mem::zeroed::<CSiftProjConst>() };
                        c.i = nr.i64s[0];
                        unsafe { *vals.add(n) = c };
                        n += 1;
                    }
                } else if kc == 1 {
                    let mut c = unsafe { core::mem::zeroed::<CSiftProjConst>() };
                    c.i = f2as_excl_int_val(arg, ej);
                    unsafe { *vals.add(n) = c };
                    n += 1;
                } else if kc == 2 {
                    let v = if arg == FLOAT4OID {
                        f64::from(f32::from_bits(ej as u32))
                    } else {
                        f64::from_bits(ej)
                    };
                    if v.is_nan() {
                        good = false;
                    } else {
                        let mut c = unsafe { core::mem::zeroed::<CSiftProjConst>() };
                        c.f = v;
                        unsafe { *vals.add(n) = c };
                        n += 1;
                    }
                } else {
                    let c = unsafe { f2as_excl_bytes_val(kc, ej, err) };
                    if crate::common::err_failed(err) {
                        good = false;
                        break;
                    }
                    unsafe { *vals.add(n) = c };
                    n += 1;
                }
            }
            unsafe { (*out_pred).nvals = n as c_int };
            ok = good && !crate::common::err_failed(err);
        }
    } else if kc == 3 {
        let mut nr = SiftF2AsPgReq::default().i(1, scale).u64v(0, sk_arg);
        if unsafe { sift_f2as_numeric_bounds(&mut nr, err) } == SiftStatus::Ok && nr.b[0] {
            let dn = nr.i64s[0];
            let up = nr.i64s[1];
            if st_num == 3 && dn != up {
                unsafe {
                    (*out_pred).op = SPO_IN as u8;
                    (*out_pred).nvals = 0;
                }
            } else {
                unsafe {
                    (*vals).i = if matches!(st_num, 5 | 2 | 3) { dn } else { up };
                }
            }
            ok = true;
        }
    } else if kc == 2 {
        let v = if arg == FLOAT4OID {
            f64::from(f32::from_bits(sk_arg as u32))
        } else {
            f64::from_bits(sk_arg)
        };
        let mut c = unsafe { core::mem::zeroed::<CSiftProjConst>() };
        c.f = v;
        unsafe { *vals = c };
        ok = true;
    } else if kc == 1 {
        let mut c = unsafe { core::mem::zeroed::<CSiftProjConst>() };
        c.i = f2as_excl_int_val(arg, sk_arg);
        unsafe { *vals = c };
        ok = true;
    } else {
        let c = unsafe { f2as_excl_bytes_val(kc, sk_arg, err) };
        if !crate::common::err_failed(err) {
            unsafe { *vals = c };
            ok = true;
        }
    }
    let _ = unsafe { f2_mcxt_switch(old) };
    ok
}

pub unsafe fn sift_r3_pg_preagg_probe_first_granule(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    probe_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let cur_cx = unsafe { f2_cur_mcxt() };
    let scratch = unsafe { f2_mcxt_create(0, cur_cx, c"sift preagg probe", err) };
    if crate::common::err_failed(err) {
        return;
    }
    let old = unsafe { f2_mcxt_switch(scratch) };
    let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, base).p(2, scratch);
    let _ = unsafe { f2_op_err(4, &mut pgr, err) };
    let mut plan: *const c_void = pgr.p[3];
    let mut store: *mut c_void = ptr::null_mut();
    if heap == base && !plan.is_null() && !crate::common::err_failed(err) {
        let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
        let _ = unsafe { f2_op_err(3, &mut sr, err) };
        store = sr.p[1];
        let mut svr = SiftF2AsPgReq::sub(10)
            .b(0, true)
            .p(0, base)
            .p(1, store)
            .p(2, scratch)
            .p(4, plan.cast_mut());
        let _ = unsafe { f2_op_err(4, &mut svr, err) };
        plan = svr.p[3];
    }
    let mut desc: *const CSiftPartDesc = ptr::null();
    let mut part_id = SIFT_PART_ID_ANY;
    if !plan.is_null() && !crate::common::err_failed(err) {
        let mut host = MaybeUninit::<CSiftAggProjHost>::zeroed();
        unsafe {
            (*host.as_mut_ptr()).heap = if heap != base { heap } else { ptr::null_mut() };
            (*host.as_mut_ptr()).rel = base;
            (*host.as_mut_ptr()).snap = snap;
        }
        let mut parts = MaybeUninit::<crate::proj::ctx_key::CSiftAggBaseParts>::zeroed();
        unsafe {
            crate::proj::host::sift_r3_pg_host_base_build(
                host.as_ptr().cast(),
                &mut plan,
                false,
                parts.as_mut_ptr().cast(),
                err,
            );
        }
        if !crate::common::err_failed(err) {
            let pr = unsafe { parts.assume_init() };
            for p in 0..pr.n.max(0) as usize {
                let d = unsafe { pr.part.add(p).cast::<CSiftPartDesc>() };
                if unsafe { (*d).ngranules } > 0 {
                    if desc.is_null()
                        || (unsafe { (*desc).level } == 0 && unsafe { (*d).level } > 0)
                    {
                        desc = d;
                        part_id = unsafe { *pr.part_id.add(p) };
                    }
                    if unsafe { (*desc).level } > 0 {
                        break;
                    }
                }
            }
        }
    }
    if !desc.is_null() && !crate::common::err_failed(err) {
        if heap == base && store.is_null() {
            let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
            let _ = unsafe { f2_op_err(3, &mut sr, err) };
            store = sr.p[1];
        }
        let schema: *const c_void = if !store.is_null() {
            unsafe { rd_off(store, 136) }
        } else {
            let mut cr = SiftF2AsPgReq::sub(1).p(0, base);
            let _ = unsafe { f2_op_err(3, &mut cr, err) };
            unsafe { rd_off(cr.p[1], 8) }
        };
        let mut por = SiftF2AsPgReq::sub(8)
            .b(0, true)
            .u(0, part_id)
            .p(0, base)
            .p(1, desc.cast_mut().cast())
            .p(2, store);
        let _ = unsafe { f2_op_err(5, &mut por, err) };
        let part = por.p[3];
        let mut gdr = SiftF2AsPgReq::sub(9).p(0, base).p(1, part);
        let _ = unsafe { f2_op_err(5, &mut gdr, err) };
        let dir = gdr.p[2].cast::<CGranuleDesc>();
        let mut offer = [0u8; 168];
        let op = offer.as_mut_ptr().cast::<c_void>();
        unsafe {
            wr_off(op, 0, base);
            wr_off(op, 8, part);
            wr_off(op, 16, desc);
            wr_off(op, 24, schema);
            wr_off(op, 32, 0u32);
            wr_off(op, 40, dir);
            wr_off(op, 56, snap);
            wr_off(op, 144, SIFT_GVIS_SETTLED);
            let _ = f2_mcxt_switch(old);
        }
        if !crate::common::err_failed(err) {
            let mut fr = SiftF2AsPgReq::default()
                .p(0, probe_fn.cast_mut())
                .p(1, arg)
                .p(2, op);
            let _ = unsafe { sift_f2as_consume(&mut fr, err) };
        }
    } else {
        let _ = unsafe { f2_mcxt_switch(old) };
    }
    unsafe { sift_f2as_pg_mcxt_delete(scratch.cast(), err) };
}
