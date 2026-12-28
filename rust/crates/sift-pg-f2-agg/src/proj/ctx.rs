use crate::common::RecoveryInProgress;
use crate::consts::{
    SIFT_GVIS_SETTLED, SIFT_PART_ID_ANY, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL, SPO_IN,
};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, f2_cur_mcxt, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    sift_f2as_array_info, sift_f2as_attr_info, sift_f2as_consume, sift_f2as_detoast,
    sift_f2as_index_cost, sift_f2as_invariant, sift_f2as_numeric_bounds, sift_f2as_proj_columns,
    sift_f2as_snapshot,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::CKeyScanMeta;
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::{BLCKSZ, BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::{CSiftProjConst, CSiftProjPred};
use sift_pg_agg_plan::plan::scope::scan_shell::UUID_LEN;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
/* ---- proj/ctx.c + proj/key.c ---- */
pub unsafe fn sift_r3_pg_proj_ctx_open_parts(
    c: *mut crate::proj::ctx_key::CSiftAggProjCtx,
    h_p: *const c_void,
    flush: bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        ptr::write_bytes(c.cast::<u8>(), 0, 152);
        (*c).h = h_p;
        if h.derived.is_null() {
            return false;
        }
        if flush && !RecoveryInProgress() {
            let mut pr = SiftF2AsPgReq::sub(2).p(0, h.rel);
            if f2_op_err(4, &mut pr, err) != SiftStatus::Ok {
                return false;
            }
            if pr.b[0] {
                let mut fl = SiftF2AsPgReq::sub(0).p(0, h.rel);
                if f2_op_err(4, &mut fl, err) != SiftStatus::Ok {
                    return false;
                }
            }
        }
        let cur_cx = f2_cur_mcxt();
        let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, h.rel).p(2, cur_cx);
        if f2_op_err(4, &mut pgr, err) != SiftStatus::Ok {
            return false;
        }
        let mut plan = pgr.p[3];
        if flush && h.heap.is_null() {
            let mut svr = SiftF2AsPgReq::sub(10)
                .b(0, true)
                .ptrs((h.rel, h.store, cur_cx))
                .p(4, plan);
            if f2_op_err(4, &mut svr, err) != SiftStatus::Ok {
                return false;
            }
            plan = svr.p[3];
        }
        (*c).plan = plan;
        let mut cr = SiftF2AsPgReq::default()
            .p(0, h.rel)
            .p(1, h.store)
            .p(2, &raw mut (*c).cols);
        if sift_f2as_proj_columns(&mut cr, err) != SiftStatus::Ok {
            return false;
        }
        sift_r3_pg_host_base_build(
            h_p,
            &raw mut (*c).plan,
            true,
            (&raw mut (*c).base).cast(),
            err,
        );
        if crate::common::err_failed(err) {
            return false;
        }
        let base_n: c_int = (*c).base.n;
        if base_n <= 0 {
            return false;
        }
        let src = f2_palloc_in(ptr::null_mut(), 408, true, err);
        if crate::common::err_failed(err) {
            return false;
        }
        (*c).src = src.cast();
        crate::proj::qual_store::f2_proj_am_source_err(c.cast(), src, err)
    }
}
pub unsafe fn sift_r3_pg_proj_ctx_choose_env(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    cost_out: &mut sift_pg_agg_exec::f2_proj::CSiftAggProjCost,
    base_order_out: *mut sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    ncols_out: &mut c_int,
) {
    unsafe {
        let h: *const CSiftAggProjHost = (*c).h.cast();
        let store = (*h).store;
        let ce = cbs_ext();
        let mut icr = SiftF2AsPgReq::default();
        let mut eb = SiftErrBuf::default();
        let _ = sift_f2as_index_cost(&mut icr, &mut eb);
        {
            cost_out.seq_page = ce.f64s[0];
            cost_out.random_page = ce.f64s[1];
            cost_out.cpu_tuple = ce.f64s[2];
            cost_out.cpu_operator = ce.f64s[3];
            cost_out.cpu_index_tuple = icr.f64s[0];
            ptr::write_bytes(base_order_out, 0, 1);
            let nkey: c_int = (*store).nkey;
            (*base_order_out).nkeys = nkey;
            for k in 0..nkey.max(0) as usize {
                let sf: u8 = (*store).spec.sort_flags[k];
                let kp = &mut (*base_order_out).key[k];
                kp.leaf = (*store).key_cols[k] as i16;
                kp.desc = (u32::from(sf) & SIFT_KEY_DESC) != 0;
                kp.nulls_first = (u32::from(sf) & SIFT_KEY_NULLS_FIRST) != 0;
            }
            *ncols_out = (*store).ncols;
        }
    }
}
pub unsafe fn sift_r3_pg_proj_rest_stage_and_slabs(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    rows_io: &mut f64,
    bytes_io: &mut f64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let h: *const CSiftAggProjHost = (*c).h.cast();
        let rel = (*h).rel;
        let mut sr = SiftF2AsPgReq::sub(3).p(0, rel);
        if f2_op_err(4, &mut sr, err) != SiftStatus::Ok {
            return;
        }
        (*rows_io += sr.u64s[0] as f64);
        let plan: *const c_void = (*c).plan;
        let npart: c_int = (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).npartitions;
        let parts_arr: *const CSiftPartitionEntry = (*plan
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
        .partitions
        .cast();
        let tails: *const CSiftPartTailView = (*plan
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
        .tails
        .cast();
        let slabs_in_mem: bool =
            (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).slabs_in_memory;
        for i in 0..npart.max(0) as usize {
            let e = parts_arr.add(i);
            let l0_head = if !tails.is_null() {
                (*tails.add(i)).l0_head
            } else {
                let mut lr = SiftF2AsPgReq::sub(14).ptrs((rel, e.cast_mut()));
                if f2_op_err(5, &mut lr, err) != SiftStatus::Ok {
                    return;
                }
                lr.u32s[0]
            };
            if !slabs_in_mem && l0_head != INVALID_BLOCK_NUMBER {
                let mut str_r = SiftF2AsPgReq::sub(17)
                    .p(0, rel)
                    .u64v(0, (*e).part_id)
                    .u(0, l0_head);
                if f2_op_err(5, &mut str_r, err) != SiftStatus::Ok {
                    return;
                }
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
    err: &mut SiftErrBuf,
) -> f64 {
    unsafe {
        let mut h = *h_in.cast::<CSiftAggProjHost>();
        let mut snr = SiftF2AsPgReq::default();
        if sift_f2as_snapshot(&mut snr, err) != SiftStatus::Ok || snr.p[1].is_null() {
            return all;
        }
        h.snap = snr.p[1].cast();
        let cur_cx = f2_cur_mcxt();
        let cx = f2_mcxt_create(0, cur_cx, c"sift proj plan", err);
        if crate::common::err_failed(err) {
            return all;
        }
        let old = f2_mcxt_switch(cx);
        let mut c_buf: crate::proj::ctx_key::CSiftAggProjCtx = FromZeros::new_zeroed();
        let mut r = all;
        let (mut bytes, mut opened) = (0.0f64, false);
        let st = crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(
            &raw mut c_buf,
            (&raw const h).cast(),
            false,
            &mut opened,
            err,
        );
        if st == SiftStatus::Ok && opened {
            let nsrc: c_int = c_buf.nsrc;
            let src_arr = c_buf.src;
            let want = CStr::from_ptr(name).to_bytes();
            for i in 0..nsrc.max(0) as usize {
                let sp = src_arr.add(i);
                let sname = CStr::from_ptr((*sp).name.as_ptr()).to_bytes();
                if sname == want {
                    let _ = crate::proj::ctx_key::sift_r3_rs_proj_rest_size(
                        &raw const c_buf,
                        &*sp,
                        &mut r,
                        &mut bytes,
                        err,
                    );
                }
            }
        }
        {
            let _ = f2_mcxt_switch(old);
            sift_f2as_pg_mcxt_delete(cx, err);
        }
        if crate::common::err_failed(err) {
            all
        } else {
            r
        }
    }
}
pub unsafe fn sift_r3_pg_proj_part_missing_err(
    name: *const c_char,
    gen_val: u64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let n = CStr::from_ptr(name).to_string_lossy();
        let msg = std::ffi::CString::new(format!(
            "projection \"{n}\" has no part {gen_val} its link names"
        ))
        .unwrap_or_default();
        let mut er = SiftF2AsPgReq::default().p(0, msg.as_ptr().cast_mut());
        let _ = sift_f2as_invariant(&mut er, err);
    }
}
pub(crate) unsafe fn sift_r3_pg_proj_key_meta(
    store: *const sift_pg_table::types::CSiftF2Store,
    td: *mut c_void,
    sk: *const c_void,
    out: &mut CKeyScanMeta,
    err: &mut SiftErrBuf,
) {
    let scan_key = sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>();

    unsafe {
        let flags: c_int = (*scan_key).sk_flags;
        let attno: i16 = (*scan_key).sk_attno;
        let strat: u16 = (*scan_key).sk_strategy as u16;
        let sub: u32 = (*scan_key).sk_subtype;
        let coll: u32 = (*scan_key).sk_collation;
        let mut ar = SiftF2AsPgReq::default().i(1, i32::from(attno) - 1).p(0, td);
        if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
            return;
        }
        let att = ar.u32s[0];
        let arr = (flags & SK_SEARCHARRAY) != 0;
        let first: *const c_int = (*store).att_first;
        let leaf = *first.add(attno as usize);
        let mut arg = if sub != 0 { sub } else { att };
        let mut nitems = 1;
        if arr && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
            let mut arr_r = SiftF2AsPgReq::default()
                .b(0, false)
                .u64v(0, (*scan_key).sk_argument as u64);
            if sift_f2as_array_info(&mut arr_r, err) != SiftStatus::Ok {
                return;
            }
            arg = arr_r.u32s[0];
            nitems = arr_r.i32s[1];
        }
        let headerless: bool = (*store).headerless;
        let kinds: *const u32 = (*store).kinds.cast();
        let scales: *const u8 = (*store).scales;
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
unsafe fn f2as_excl_bytes_val(kc: u32, d: u64, err: &mut SiftErrBuf) -> CSiftProjConst {
    unsafe {
        let mut out = <CSiftProjConst as FromZeros>::new_zeroed();
        if kc == 6 {
            out.s = d as usize as *const c_char;
            out.len = UUID_LEN;
            return out;
        }
        let mut dr = SiftF2AsPgReq::default().u64v(0, d);
        if sift_f2as_detoast(&mut dr, err) == SiftStatus::Ok {
            out.s = dr.p[0].cast();
            out.len = dr.u32s[0];
        }
        out
    }
}
#[derive(Debug)]
pub struct SiftR3PgProjKeyFillValsArgs<'a0> {
    pub sk: *const c_void,
    pub kc: u32,
    pub scale: c_int,
    pub arg: u32,
    pub st_num: u16,
    pub is_array: bool,
    pub out_pred: *mut CSiftProjPred,
    pub vals: *mut CSiftProjConst,
    pub cx: *mut HostMemCtx,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_proj_key_fill_vals(
    SiftR3PgProjKeyFillValsArgs {
        sk,
        kc,
        scale,
        arg,
        st_num,
        is_array,
        out_pred,
        vals,
        cx,
        err,
    }: SiftR3PgProjKeyFillValsArgs<'_>,
) -> bool {
    unsafe {
        let old = f2_mcxt_switch(cx);
        let sk_arg: u64 = (*sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>())
            .sk_argument as u64;
        let mut ok = false;
        if is_array {
            let mut el: *mut u64 = ptr::null_mut();
            let mut nl: *mut bool = ptr::null_mut();
            let mut ar = SiftF2AsPgReq::default()
                .b(0, true)
                .u64v(0, sk_arg)
                .u(1, arg)
                .p(0, (&raw mut el))
                .p(1, (&raw mut nl));
            if sift_f2as_array_info(&mut ar, err) == SiftStatus::Ok {
                let cnt = ar.i32s[2].max(0) as usize;
                let (mut n, mut good) = (0usize, true);
                for j in 0..cnt {
                    if !good {
                        break;
                    }
                    if *nl.add(j) {
                        continue;
                    }
                    let ej = *el.add(j);
                    if kc == 3 {
                        let mut nr = SiftF2AsPgReq::default().i(1, scale).u64v(0, ej);
                        if sift_f2as_numeric_bounds(&mut nr, err) != SiftStatus::Ok || !nr.b[0] {
                            good = false;
                        } else if nr.i64s[0] == nr.i64s[1] {
                            let mut c = <CSiftProjConst as FromZeros>::new_zeroed();
                            c.i = nr.i64s[0];
                            *vals.add(n) = c;
                            n += 1;
                        }
                    } else if kc == 1 {
                        let mut c = <CSiftProjConst as FromZeros>::new_zeroed();
                        c.i = f2as_excl_int_val(arg, ej);
                        *vals.add(n) = c;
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
                            let mut c = <CSiftProjConst as FromZeros>::new_zeroed();
                            c.f = v;
                            *vals.add(n) = c;
                            n += 1;
                        }
                    } else {
                        let c = f2as_excl_bytes_val(kc, ej, err);
                        if crate::common::err_failed(err) {
                            good = false;
                            break;
                        }
                        *vals.add(n) = c;
                        n += 1;
                    }
                }
                (*out_pred).nvals = n as i32;
                ok = good && !crate::common::err_failed(err);
            }
        } else if kc == 3 {
            let mut nr = SiftF2AsPgReq::default().i(1, scale).u64v(0, sk_arg);
            if sift_f2as_numeric_bounds(&mut nr, err) == SiftStatus::Ok && nr.b[0] {
                let dn = nr.i64s[0];
                let up = nr.i64s[1];
                if st_num == 3 && dn != up {
                    (*out_pred).op = SPO_IN as u8;
                    (*out_pred).nvals = 0;
                } else {
                    (*vals).i = if matches!(st_num, 5 | 2 | 3) { dn } else { up };
                }
                ok = true;
            }
        } else if kc == 2 {
            let v = if arg == FLOAT4OID {
                f64::from(f32::from_bits(sk_arg as u32))
            } else {
                f64::from_bits(sk_arg)
            };
            let mut c = <CSiftProjConst as FromZeros>::new_zeroed();
            c.f = v;
            *vals = c;
            ok = true;
        } else if kc == 1 {
            let mut c = <CSiftProjConst as FromZeros>::new_zeroed();
            c.i = f2as_excl_int_val(arg, sk_arg);
            *vals = c;
            ok = true;
        } else {
            let c = f2as_excl_bytes_val(kc, sk_arg, err);
            if !crate::common::err_failed(err) {
                *vals = c;
                ok = true;
            }
        }
        let _ = f2_mcxt_switch(old);
        ok
    }
}
pub unsafe fn sift_r3_pg_preagg_probe_first_granule(
    heap: *mut HostRel,
    base: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    probe_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cur_cx = f2_cur_mcxt();
        let scratch = f2_mcxt_create(0, cur_cx, c"sift preagg probe", err);
        if crate::common::err_failed(err) {
            return;
        }
        let old = f2_mcxt_switch(scratch);
        let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, base).p(2, scratch);
        let _ = f2_op_err(4, &mut pgr, err);
        let mut plan: *const c_void = pgr.p[3];
        let mut store: *mut c_void = ptr::null_mut();
        if heap == base.cast() && !plan.is_null() && !crate::common::err_failed(err) {
            let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
            let _ = f2_op_err(3, &mut sr, err);
            store = sr.p[1];
            let mut svr = SiftF2AsPgReq::sub(10)
                .b(0, true)
                .ptrs((base, store, scratch))
                .p(4, plan.cast_mut());
            let _ = f2_op_err(4, &mut svr, err);
            plan = svr.p[3];
        }
        let mut desc: *const CSiftPartDesc = ptr::null();
        let mut part_id = SIFT_PART_ID_ANY;
        if !plan.is_null() && !crate::common::err_failed(err) {
            let mut host: CSiftAggProjHost = FromZeros::new_zeroed();
            (*&raw mut host).heap = if heap != base.cast() {
                heap
            } else {
                ptr::null_mut()
            };
            (*&raw mut host).rel = base.cast();
            (*&raw mut host).snap = snap;
            let mut parts: crate::proj::ctx_key::CSiftAggBaseParts = FromZeros::new_zeroed();
            crate::proj::host::sift_r3_pg_host_base_build(
                (&raw const host).cast(),
                &mut plan,
                false,
                (&raw mut parts).cast(),
                err,
            );
            if !crate::common::err_failed(err) {
                let pr = parts;
                for p in 0..pr.n.max(0) as usize {
                    let d = pr.part.add(p);
                    if (*d).ngranules > 0 {
                        if desc.is_null() || ((*desc).level == 0 && (*d).level > 0) {
                            desc = d;
                            part_id = *pr.part_id.add(p);
                        }
                        if (*desc).level > 0 {
                            break;
                        }
                    }
                }
            }
        }
        if !desc.is_null() && !crate::common::err_failed(err) {
            if heap == base.cast() && store.is_null() {
                let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
                let _ = f2_op_err(3, &mut sr, err);
                store = sr.p[1];
            }
            let schema: *const c_void = if !store.is_null() {
                (*store.cast::<sift_pg_table::types::CSiftF2Store>())
                    .schema
                    .cast()
            } else {
                let mut cr = SiftF2AsPgReq::sub(1).p(0, base);
                let _ = f2_op_err(3, &mut cr, err);
                (*cr.p[1].cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                    .schema
                    .cast()
            };
            let mut por =
                SiftF2AsPgReq::sub(8)
                    .b(0, true)
                    .u(0, part_id)
                    .ptrs((base, desc.cast_mut(), store));
            let _ = f2_op_err(5, &mut por, err);
            let part = por.p[3];
            let mut gdr = SiftF2AsPgReq::sub(9).ptrs((base, part));
            let _ = f2_op_err(5, &mut gdr, err);
            let dir = gdr.p[2].cast::<CGranuleDesc>();
            let mut offer: crate::preagg::elem_month::CSiftF2GranOffer = FromZeros::new_zeroed();
            {
                offer.rel = base.cast();
                offer.part = part.cast();
                offer.desc = desc.cast();
                offer.schema = schema.cast();
                offer.g = 0u32;
                offer.gd = dir;
                offer.snap = snap;
                offer.vis = SIFT_GVIS_SETTLED;
                let _ = f2_mcxt_switch(old);
            }
            if !crate::common::err_failed(err) {
                let mut fr = SiftF2AsPgReq::default()
                    .p(0, probe_fn.cast_mut())
                    .p(1, arg)
                    .p(2, &raw mut offer);
                let _ = sift_f2as_consume(&mut fr, err);
            }
        } else {
            let _ = f2_mcxt_switch(old);
        }
        sift_f2as_pg_mcxt_delete(scratch, err);
    }
}
