use crate::common::{sift_agg_json_text_unambiguous, sift_f2_agg_strip_relabel_node};
use crate::consts::{
    RELKIND_INDEX, RELKIND_RELATION, SIFT_AGG_JMEMBER_VATT, SIFT_DYNP_I64_EQ, SIFT_DYNP_I64_RANGE,
    SIFT_DYNP_STR_EQ, TEXT_EQ_OP,
};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_attr_info, f2_ext1, f2_op_err, f2_op_strat, f2_palloc_in, f2_pstrdup,
    f2_type_oid, sift_f2as_comparable, sift_f2as_detoast, sift_f2as_eval_const,
    sift_f2as_json_member, sift_f2as_member_col, sift_f2as_node_info, sift_f2as_string_value,
    sift_f2as_type_oid,
};
use crate::source::qual_dim::sift_r3_rs_dyn_int_range;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::consts::{F_JSONB_TYPEOF, SIFT_AGG_BQ_RELID};
/* ---- 2. agg/zones_dyn.c ---- */
unsafe fn f2as_dyn_typeof_num(
    clause: *const c_void,
    jatt: i16,
    kout: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> bool {
    if clause.is_null() {
        return false;
    }
    let mut cr = SiftF2AsPgReq::default().p(0, clause.cast_mut());
    if unsafe { sift_f2as_node_info(&mut cr, err) } != SiftStatus::Ok
        || cr.i32s[1] != 1
        || cr.u32s[0] != TEXT_EQ_OP
        || unsafe { sift_r3_pg_list_len(cr.p[1].cast()) } != 2
    {
        return false;
    }
    let a0 = unsafe { sift_r3_pg_list_nth(cr.p[1].cast(), 0) };
    let a1 = unsafe { sift_r3_pg_list_nth(cr.p[1].cast(), 1) };
    let mut fn_n = unsafe { sift_f2_agg_strip_relabel_node(a0) };
    let mut other = a1;
    let (_, mut fr) = unsafe { f2_ext1(sift_f2as_node_info, fn_n.cast_mut(), err) };
    if fn_n.is_null() || fr.i32s[1] != 2 || fr.u32s[0] != F_JSONB_TYPEOF {
        fn_n = unsafe { sift_f2_agg_strip_relabel_node(other) };
        other = a0;
        fr.p[0] = fn_n.cast_mut();
        let _ = unsafe { sift_f2as_node_info(&mut fr, err) };
        if fn_n.is_null() || fr.i32s[1] != 2 || fr.u32s[0] != F_JSONB_TYPEOF {
            return false;
        }
    }
    let c_n = unsafe { sift_f2_agg_strip_relabel_node(other) };
    if unsafe { sift_r3_pg_list_len(fr.p[1].cast()) } != 1 || c_n.is_null() {
        return false;
    }
    let mut ccr = SiftF2AsPgReq::default().p(0, c_n.cast_mut());
    if unsafe { sift_f2as_node_info(&mut ccr, err) } != SiftStatus::Ok
        || ccr.i32s[1] != 4
        || ccr.b[0]
        || ccr.u32s[0] != TEXTOID
    {
        return false;
    }
    let mut dr = SiftF2AsPgReq::default().u64v(0, ccr.u64s[0]);
    if unsafe { sift_f2as_detoast(&mut dr, err) } != SiftStatus::Ok || dr.u32s[0] != 6 {
        return false;
    }
    if unsafe { core::slice::from_raw_parts(dr.p[0].cast::<u8>(), 6) } != b"number" {
        return false;
    }
    let mut jr = SiftF2AsPgReq::default()
        .b(1, false)
        .p(0, unsafe { sift_r3_pg_list_nth(fr.p[1].cast(), 0) });
    if unsafe { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
        return false;
    }
    let (_, vr) = unsafe { f2_ext1(sift_f2as_node_info, jr.p[1], err) };
    if vr.u32s[0] != SIFT_AGG_BQ_RELID || vr.u32s[1] != 0 {
        return false;
    }
    if jatt > 0 && vr.i32s[2] != i32::from(jatt) {
        return false;
    }
    *kout = jr.p[2].cast();
    true
}
unsafe fn f2as_dyn_host_att(
    host_rf: &SiftF2AsPgReq,
    doc: *const c_void,
    err: &mut SiftErrBuf,
) -> i16 {
    let mut vr = SiftF2AsPgReq::default().p(0, doc.cast_mut());
    if unsafe { sift_f2as_node_info(&mut vr, err) } != SiftStatus::Ok
        || vr.u32s[0] != SIFT_AGG_BQ_RELID
        || vr.u32s[1] != 0
        || vr.i32s[2] <= 0
    {
        return 0;
    }
    let td = host_rf.p[1];
    let (_, ar0) = unsafe { f2_attr_info(td, 0, err) };
    let natts = ar0.i32s[5];
    if host_rf.i32s[1] as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
        let indkeys = host_rf.p[5].cast::<i16>();
        for i in 0..natts.max(0) as usize {
            if i32::from(unsafe { *indkeys.add(i) }) == vr.i32s[2] {
                let (_, ar) = unsafe { f2_attr_info(td, i as i32, err) };
                return if !ar.b[1] && ar.u32s[0] == JSONBOID {
                    (i + 1) as i16
                } else {
                    0
                };
            }
        }
        return 0;
    }
    if vr.i32s[2] > natts {
        return 0;
    }
    let (_, ar) = unsafe { f2_attr_info(td, vr.i32s[2] - 1, err) };
    if !ar.b[1] && ar.u32s[0] == JSONBOID {
        vr.i32s[2] as i16
    } else {
        0
    }
}
struct F2asDynMemberVarArgs<'a0, 'a1, 'a2> {
    spec: *const c_void,
    td: *mut c_void,
    n: *const c_void,
    want_str: bool,
    aout: &'a0 mut i16,
    kout: &'a1 mut *const c_char,
    lout: *mut u32,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn f2as_dyn_member_var(
    F2asDynMemberVarArgs {
        spec,
        td,
        n,
        want_str,
        aout,
        kout,
        lout,
        err,
    }: F2asDynMemberVarArgs<'_, '_, '_>,
) -> bool {
    let e = unsafe { sift_f2_agg_strip_relabel_node(n) };
    if e.is_null() {
        return false;
    }
    let mut vr = SiftF2AsPgReq::default().p(0, e.cast_mut());
    if unsafe { sift_f2as_node_info(&mut vr, err) } != SiftStatus::Ok
        || vr.i32s[1] != 3
        || vr.u32s[0] != SIFT_AGG_BQ_RELID
        || vr.u32s[1] != 0
        || vr.i32s[2] < SIFT_AGG_JMEMBER_VATT
    {
        return false;
    }
    let mut mr = SiftF2AsPgReq::default()
        .i(1, vr.i32s[2])
        .p(0, spec.cast_mut());
    if unsafe { sift_f2as_member_col(&mut mr, err) } != SiftStatus::Ok
        || unsafe { sift_r3_pg_list_len(mr.p[1].cast()) } != 1
        || mr.i32s[2] <= 0
    {
        return false;
    }
    let (_, ar0) = unsafe { f2_attr_info(td, 0, err) };
    if mr.i32s[2] > ar0.i32s[5] {
        return false;
    }
    let (_, ar) = unsafe { f2_attr_info(td, mr.i32s[2] - 1, err) };
    if ar.b[1] || ar.u32s[0] != JSONBOID {
        return false;
    }
    let typid = mr.u32s[0];
    if want_str {
        if typid != TEXTOID || mr.b[0] {
            return false;
        }
    } else if !matches!(typid, INT8OID | INT4OID | INT2OID) {
        return false;
    }
    let mut sv = SiftF2AsPgReq::default().p(0, unsafe { sift_r3_pg_list_nth(mr.p[1].cast(), 0) });
    let _ = unsafe { sift_f2as_string_value(&mut sv, err) };
    unsafe {
        *aout = mr.i32s[2] as i16;
        *kout = sv.p[1].cast();
        sift_pg_base::guard::write_opt(lout, typid);
    }
    true
}
struct F2asDynExtractIntArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    spec: *const c_void,
    host_rf: &'a0 SiftF2AsPgReq,
    n: *const c_void,
    aout: &'a1 mut i16,
    kout: &'a2 mut *const c_char,
    lout: &'a3 mut u32,
    cg: &'a4 mut bool,
    err: &'a5 mut SiftErrBuf,
}
unsafe fn f2as_dyn_extract_int(
    F2asDynExtractIntArgs {
        spec,
        host_rf,
        n,
        aout,
        kout,
        lout,
        cg,
        err,
    }: F2asDynExtractIntArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    let mut e = unsafe { sift_f2_agg_strip_relabel_node(n) };
    let mut gk = ptr::null();
    let mut cw_expr: *mut c_void = ptr::null_mut();
    *cg = false;
    if !e.is_null() {
        let mut er = SiftF2AsPgReq::default().p(0, e.cast_mut());
        if unsafe { sift_f2as_node_info(&mut er, err) } == SiftStatus::Ok && er.i32s[1] == 9 {
            if !er.p[1].is_null() || unsafe { sift_r3_pg_list_len(er.p[2].cast()) } != 1 {
                return false;
            }
            if !er.p[3].is_null() {
                let (_, dr) = unsafe { f2_ext1(sift_f2as_node_info, er.p[3], err) };
                if dr.i32s[1] != 4 || !dr.b[0] {
                    return false;
                }
            }
            cw_expr = er.p[4];
            if !unsafe { f2as_dyn_typeof_num(cw_expr, 0, &mut gk, err) } {
                return false;
            }
            *cg = true;
            e = unsafe { sift_f2_agg_strip_relabel_node(er.p[5]) };
        }
    }
    if e.is_null() {
        return false;
    }
    if unsafe {
        f2as_dyn_member_var(F2asDynMemberVarArgs {
            spec,
            td: host_rf.p[1],
            n: e,
            want_str: false,
            aout: &mut *(aout),
            kout,
            lout,
            err,
        })
    } {
        return gk.is_null()
            || unsafe { CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(*kout).to_bytes() };
    }
    let mut er = SiftF2AsPgReq::default().p(0, e.cast_mut());
    if unsafe { sift_f2as_node_info(&mut er, err) } != SiftStatus::Ok {
        return false;
    }
    let (typid, doc, key): (u32, *mut c_void, *const c_char) = if er.i32s[1] == 10 {
        if !matches!(er.u32s[0], INT8OID | INT4OID | INT2OID) {
            return false;
        }
        let mut jr = SiftF2AsPgReq::default().b(1, true).p(0, er.p[1]);
        if unsafe { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
            return false;
        }
        (er.u32s[0], jr.p[1], jr.p[2].cast())
    } else if er.i32s[1] == 2 {
        if unsafe { sift_r3_pg_list_len(er.p[1].cast()) } != 1
            || !matches!(er.u32s[1], INT8OID | INT4OID | INT2OID)
        {
            return false;
        }
        let mut jr = SiftF2AsPgReq::default()
            .b(1, false)
            .p(0, unsafe { sift_r3_pg_list_nth(er.p[1].cast(), 0) });
        if unsafe { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
            return false;
        }
        (er.u32s[1], jr.p[1], jr.p[2].cast())
    } else {
        return false;
    };
    let hatt = unsafe { f2as_dyn_host_att(host_rf, doc, err) };
    if hatt == 0 {
        return false;
    }
    if !gk.is_null() {
        let (_, vr) = unsafe { f2_ext1(sift_f2as_node_info, doc, err) };
        let mut gk2 = ptr::null();
        if !unsafe { f2as_dyn_typeof_num(cw_expr, vr.i32s[2] as i16, &mut gk2, err) }
            || unsafe { CStr::from_ptr(gk2).to_bytes() != CStr::from_ptr(key).to_bytes() }
        {
            return false;
        }
    }
    *aout = hatt;
    *kout = key;
    *lout = typid;
    true
}
unsafe fn dyn_member_side(
    spec: *const c_void,
    td: *mut c_void,
    hrf: &SiftF2AsPgReq,
    node: *mut c_void,
    attno: &mut i16,
    key: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> bool {
    if unsafe {
        f2as_dyn_member_var(F2asDynMemberVarArgs {
            spec,
            td,
            n: node,
            want_str: true,
            aout: &mut *(attno),
            kout: key,
            lout: ptr::null_mut(),
            err,
        })
    } {
        return true;
    }
    let mut jr = SiftF2AsPgReq::default().b(1, true).p(0, node);
    if unsafe { sift_f2as_json_member(&mut jr, err) } == SiftStatus::Ok && jr.b[0] {
        *attno = unsafe { f2as_dyn_host_att(hrf, jr.p[1], err) };
        *key = jr.p[2].cast();
        return *attno != 0;
    }
    false
}
pub unsafe fn sift_f2as_pg_agg_dyn_preds(
    spec: *const c_void,
    host: *mut c_void,
    n_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let agg_spec = spec.cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>();

    unsafe {
        *n_out = 0;
        let vqual: *const c_void = (*agg_spec).vqual;
        if vqual.is_null() || host.is_null() {
            return ptr::null();
        }
        let mut hrf = SiftF2AsPgReq::sub(3).p(0, host);
        if f2_op_err(2, &mut hrf, err) != SiftStatus::Ok {
            return ptr::null();
        }
        let rk = hrf.i32s[1] as core::ffi::c_char;
        if rk != RELKIND_RELATION as core::ffi::c_char && rk != RELKIND_INDEX as core::ffi::c_char {
            return ptr::null();
        }
        let td = hrf.p[1];
        let (_, ar0) = f2_attr_info(td, 0, err);
        let natts = ar0.i32s[5];
        let mut has_jb = false;
        for a in 0..natts.max(0) {
            let (_, ar) = f2_attr_info(td, a, err);
            if !ar.b[1] && ar.u32s[0] == JSONBOID {
                has_jb = true;
                break;
            }
        }
        if !has_jb {
            return ptr::null();
        }
        let nq = sift_r3_pg_list_len(vqual.cast());
        let prune_n: c_int = (*agg_spec).vqual_prune_n;
        let out = f2_palloc_in(ptr::null_mut(), nq.max(1) as usize * 56, false, err).cast::<u8>();
        if crate::common::err_failed(err) {
            return ptr::null();
        }
        let mut nout = 0;
        for idx in 0..nq {
            if idx > prune_n {
                break;
            }
            let cl = sift_r3_pg_list_nth(vqual.cast(), idx);
            let mut or = SiftF2AsPgReq::default().p(0, cl);
            if sift_f2as_node_info(&mut or, err) != SiftStatus::Ok
                || or.i32s[1] != 1
                || sift_r3_pg_list_len(or.p[1].cast()) != 2
            {
                continue;
            }
            let mut opno = or.u32s[0];
            let collid = or.u32s[1];
            let lhs = sift_r3_pg_list_nth(or.p[1].cast(), 0);
            let mut rhs = sift_r3_pg_list_nth(or.p[1].cast(), 1);
            let mut attno = 0i16;
            let mut key = ptr::null();
            let mut ltype = 0u32;
            let mut cg = false;
            if idx < prune_n && opno == TEXT_EQ_OP {
                let mut tbr = SiftF2AsPgReq::default().b(1, true).u(0, collid);
                let _ = sift_f2as_comparable(&mut tbr, err);
                if tbr.b[0] {
                    let mut cnode = rhs;
                    let mut m = dyn_member_side(spec, td, &hrf, lhs, &mut attno, &mut key, err);
                    if !m {
                        cnode = lhs;
                        m = dyn_member_side(spec, td, &hrf, rhs, &mut attno, &mut key, err);
                    }
                    if m {
                        let mut etr = SiftF2AsPgReq::default().i(1, 1).p(0, cnode);
                        let _ = sift_f2as_type_oid(&mut etr, err);
                        let mut ev = SiftF2AsPgReq::default().p(0, spec.cast_mut()).p(1, cnode);
                        if etr.u32s[1] == TEXTOID
                            && sift_f2as_eval_const(&mut ev, err) == SiftStatus::Ok
                            && ev.b[0]
                            && !ev.b[1]
                        {
                            let mut dr = SiftF2AsPgReq::default().u64v(0, ev.u64s[0]);
                            if sift_f2as_detoast(&mut dr, err) != SiftStatus::Ok {
                                return ptr::null();
                            }
                            let sl = dr.u32s[0];
                            let cp = f2_palloc_in(ptr::null_mut(), sl as usize + 1, false, err)
                                .cast::<u8>();
                            let kdup_p = f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err);
                            let mut kdup = SiftF2AsPgReq::default();
                            kdup.p[1] = kdup_p;
                            if crate::common::err_failed(err) {
                                return ptr::null();
                            }
                            {
                                if sl > 0 {
                                    ptr::copy_nonoverlapping(dr.p[0].cast::<u8>(), cp, sl as usize);
                                }
                                *cp.add(sl as usize) = 0;
                                let dst = out
                                    .cast::<sift_pg_table::types::CSiftDynPred>()
                                    .add(nout as usize);
                                ptr::write_bytes(dst, 0, 1);
                                (*dst).attno = attno;
                                (*dst).key = kdup.p[1].cast();
                                (*dst).klen = CStr::from_ptr(key).to_bytes().len() as u32;
                                (*dst).kind = SIFT_DYNP_STR_EQ;
                                (*dst).str = cp.cast();
                                (*dst).slen = sl;
                                (*dst).unambig_str = sift_agg_json_text_unambiguous(cp.cast());
                            }
                            nout += 1;
                            continue;
                        }
                    }
                }
            }
            if !f2as_dyn_extract_int(F2asDynExtractIntArgs {
                spec,
                host_rf: &hrf,
                n: lhs,
                aout: &mut attno,
                kout: &mut key,
                lout: &mut ltype,
                cg: &mut cg,
                err,
            }) {
                let cm_oid = f2_type_oid(2, opno, ptr::null_mut(), err);
                let mut cm = SiftF2AsPgReq::default();
                cm.u32s[1] = cm_oid;
                opno = cm.u32s[1];
                if opno == 0
                    || !f2as_dyn_extract_int(F2asDynExtractIntArgs {
                        spec,
                        host_rf: &hrf,
                        n: rhs,
                        aout: &mut attno,
                        kout: &mut key,
                        lout: &mut ltype,
                        cg: &mut cg,
                        err,
                    })
                {
                    continue;
                }
                rhs = lhs;
            }
            let mut etr = SiftF2AsPgReq::default().i(1, 1).p(0, rhs);
            let _ = sift_f2as_type_oid(&mut etr, err);
            let rt = etr.u32s[1];
            let mut ipr = SiftF2AsPgReq::default().b(1, false).u(0, ltype).u(1, rt);
            let _ = sift_f2as_comparable(&mut ipr, err);
            let mut ev = SiftF2AsPgReq::default().p(0, spec.cast_mut()).p(1, rhs);
            if ipr.b[0]
                && sift_f2as_eval_const(&mut ev, err) == SiftStatus::Ok
                && ev.b[0]
                && !ev.b[1]
            {
                let mut ocr = SiftF2AsPgReq::default().i(1, 7).u(0, ltype);
                let _ = sift_f2as_type_oid(&mut ocr, err);
                ocr.i32s[1] = 5; // get_opclass_family
                ocr.u32s[0] = ocr.u32s[1];
                let _ = sift_f2as_type_oid(&mut ocr, err);
                let sr_st = f2_op_strat(opno, ocr.u32s[1], err);
                let mut sr = SiftF2AsPgReq::default();
                sr.i32s[1] = sr_st;
                let v = match rt {
                    INT2OID => i64::from(ev.u64s[0] as i16),
                    INT4OID => i64::from(ev.u64s[0] as i32),
                    _ => ev.u64s[0] as i64,
                };
                let (mut is_eq, mut lo, mut hi) = (false, 0i64, 0i64);
                if !sift_r3_rs_dyn_int_range(sr.i32s[1], v, &mut is_eq, &mut lo, &mut hi) {
                    continue;
                }
                let mut guarded = cg;
                if !guarded {
                    for j in 0..nq {
                        let gc = sift_r3_pg_list_nth(vqual.cast(), j);
                        let mut gk = ptr::null();
                        if f2as_dyn_typeof_num(gc, attno, &mut gk, err)
                            && CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(key).to_bytes()
                        {
                            guarded = true;
                            break;
                        }
                    }
                }
                let kdup_p = f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err);
                let mut kdup = SiftF2AsPgReq::default();
                kdup.p[1] = kdup_p;
                if crate::common::err_failed(err) {
                    return ptr::null();
                }
                {
                    let dst = out
                        .cast::<sift_pg_table::types::CSiftDynPred>()
                        .add(nout as usize);
                    ptr::write_bytes(dst, 0, 1);
                    (*dst).attno = attno;
                    (*dst).key = kdup.p[1].cast();
                    (*dst).klen = CStr::from_ptr(key).to_bytes().len() as u32;
                    (*dst).guarded_num = guarded;
                    (*dst).kind = if is_eq {
                        SIFT_DYNP_I64_EQ
                    } else {
                        SIFT_DYNP_I64_RANGE
                    };
                    (*dst).lo = lo;
                    (*dst).hi = hi;
                }
                nout += 1;
            }
        }
        *n_out = nout;
        if nout > 0 { out.cast() } else { ptr::null() }
    }
}
