use crate::common::{sift_agg_json_text_unambiguous, sift_f2_agg_strip_relabel_node};
use crate::consts::{
    RELKIND_INDEX, RELKIND_RELATION, SIFT_AGG_JMEMBER_VATT, SIFT_DYNP_I64_EQ, SIFT_DYNP_I64_RANGE,
    SIFT_DYNP_STR_EQ, TEXT_EQ_OP,
};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    expr, f2_attr_info, f2_op_strat, f2_palloc_in, f2_pstrdup, f2_type_oid, sift_f2as_comparable,
    sift_f2as_detoast, sift_f2as_eval_const, sift_f2as_json_member, sift_f2as_member_col,
    sift_f2as_node_info, sift_f2as_string_value, sift_f2as_type_oid,
};
use crate::source::qual_dim::sift_r3_rs_dyn_int_range;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::consts::{F_JSONB_TYPEOF, SIFT_AGG_BQ_RELID};
/* ---- 2. agg/zones_dyn.c ---- */
unsafe fn f2as_dyn_typeof_num(
    clause: *const sift_abi::PgNode,
    jatt: i16,
    kout: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if clause.is_null() {
            return false;
        }
        let (status, cr) = { expr::read_node_info(clause.cast_mut().cast(), err) };
        if status != SiftStatus::Ok || cr.kind != 1 || cr.identifier != TEXT_EQ_OP || {
            sift_r3_pg_list_len(cr.arguments.cast())
        } != 2
        {
            return false;
        }
        let a0 = { sift_r3_pg_list_nth(cr.arguments.cast(), 0) };
        let a1 = { sift_r3_pg_list_nth(cr.arguments.cast(), 1) };
        let mut fn_n = { sift_f2_agg_strip_relabel_node(a0.cast::<u8>().cast()).cast::<u8>() };
        let mut other = a1;
        let (_, mut fr) = { expr::read_node_info(fn_n.cast_mut().cast(), err) };
        if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
            fn_n = sift_f2_agg_strip_relabel_node(other.cast()).cast();
            other = a0;
            fr.node = fn_n.cast_mut().cast();
            let _ = { sift_f2as_node_info(&mut fr, err) };
            if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
                return false;
            }
        }
        let c_n = { sift_f2_agg_strip_relabel_node(other.cast::<u8>().cast()).cast::<u8>() };
        if { sift_r3_pg_list_len(fr.arguments.cast()) } != 1 || c_n.is_null() {
            return false;
        }
        let (status, ccr) = { expr::read_node_info(c_n.cast_mut().cast(), err) };
        if status != SiftStatus::Ok || ccr.kind != 4 || ccr.is_null || ccr.identifier != TEXTOID {
            return false;
        }
        let mut dr = sift_pg_base::req!(expr::F2AsDetoast; datum: ccr.datum);
        if { sift_f2as_detoast(&mut dr, err) } != SiftStatus::Ok || dr.length != 6 {
            return false;
        }
        if { core::slice::from_raw_parts(dr.bytes.cast::<u8>(), 6) } != b"number" {
            return false;
        }
        let mut jr = expr::F2AsJsonMember {
            text_output: false,
            expression: ({ sift_r3_pg_list_nth(fr.arguments.cast(), 0) }).cast(),
            ..Default::default()
        };
        if { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.valid {
            return false;
        }
        let (_, vr) = { expr::read_node_info(jr.document.cast(), err) };
        if vr.identifier != SIFT_AGG_BQ_RELID || vr.metadata != 0 {
            return false;
        }
        if jatt > 0 && vr.attribute != i32::from(jatt) {
            return false;
        }
        *kout = jr.key.cast();
        true
    }
}
unsafe fn f2as_dyn_host_att(
    host_rf: &crate::leaf::pg_req::ScanRelationFields,
    doc: *const c_void,
    err: &mut SiftErrBuf,
) -> i16 {
    unsafe {
        let (status, vr) = { expr::read_node_info(doc.cast_mut().cast(), err) };
        if status != SiftStatus::Ok
            || vr.identifier != SIFT_AGG_BQ_RELID
            || vr.metadata != 0
            || vr.attribute <= 0
        {
            return 0;
        }
        let td = host_rf.descriptor;
        let (_, ar0) = { f2_attr_info(td.cast(), 0, err) };
        let natts = ar0.columns;
        if host_rf.kind as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
            let indkeys = host_rf.keys.cast::<i16>();
            for i in 0..natts.max(0) as usize {
                if i32::from({ *indkeys.add(i) }) == vr.attribute {
                    let (_, ar) = { f2_attr_info(td.cast(), i as c_int, err) };
                    return if !ar.dropped && ar.type_id == JSONBOID {
                        (i + 1) as i16
                    } else {
                        0
                    };
                }
            }
            return 0;
        }
        if vr.attribute > natts {
            return 0;
        }
        let (_, ar) = { f2_attr_info(td.cast(), vr.attribute - 1, err) };
        if !ar.dropped && ar.type_id == JSONBOID {
            vr.attribute as i16
        } else {
            0
        }
    }
}
struct F2asDynMemberVarArgs<'a0, 'a1, 'a2> {
    spec: *const sift_abi::handles::SiftAggSpec,
    td: *mut sift_abi::PgTupleDesc,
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
    unsafe {
        let e = { sift_f2_agg_strip_relabel_node(n.cast::<u8>().cast()).cast::<u8>() };
        if e.is_null() {
            return false;
        }
        let (status, vr) = { expr::read_node_info(e.cast_mut().cast(), err) };
        if status != SiftStatus::Ok
            || vr.kind != 3
            || vr.identifier != SIFT_AGG_BQ_RELID
            || vr.metadata != 0
            || vr.attribute < SIFT_AGG_JMEMBER_VATT
        {
            return false;
        }
        let mut mr = sift_pg_base::req!(expr::F2AsMemberCol; column: vr.attribute, spec: (spec.cast_mut()).cast());
        if { sift_f2as_member_col(&mut mr, err) } != SiftStatus::Ok
            || { sift_r3_pg_list_len(mr.path.cast()) } != 1
            || mr.attribute <= 0
        {
            return false;
        }
        let (_, ar0) = { f2_attr_info(td, 0, err) };
        if mr.attribute > ar0.columns {
            return false;
        }
        let (_, ar) = { f2_attr_info(td, mr.attribute - 1, err) };
        if ar.dropped || ar.type_id != JSONBOID {
            return false;
        }
        let typid = mr.type_id;
        if want_str {
            if typid != TEXTOID || mr.jsonb_cast {
                return false;
            }
        } else if !matches!(typid, INT8OID | INT4OID | INT2OID) {
            return false;
        }
        let mut sv = expr::F2AsStringValue {
            node: ({ sift_r3_pg_list_nth(mr.path.cast(), 0) }).cast(),
            ..Default::default()
        };
        let _ = { sift_f2as_string_value(&mut sv, err) };
        {
            *aout = mr.attribute as i16;
            *kout = sv.value.cast();
            if !lout.is_null() {
                *lout = typid;
            }
        }
        true
    }
}
struct F2asDynExtractIntArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    spec: *const sift_abi::handles::SiftAggSpec,
    host_rf: &'a0 crate::leaf::pg_req::ScanRelationFields,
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
    unsafe {
        let mut e = { sift_f2_agg_strip_relabel_node(n.cast::<u8>().cast()).cast::<u8>() };
        let mut gk = ptr::null();
        let mut cw_expr: *mut c_void = ptr::null_mut();
        *cg = false;
        if !e.is_null() {
            let (status, er) = { expr::read_node_info(e.cast_mut().cast(), err) };
            if status == SiftStatus::Ok && er.kind == 9 {
                if !er.arguments.is_null() || { sift_r3_pg_list_len(er.cases.cast()) } != 1 {
                    return false;
                }
                if !er.default_result.is_null() {
                    let (_, dr) = { expr::read_node_info(er.default_result.cast(), err) };
                    if dr.kind != 4 || !dr.is_null {
                        return false;
                    }
                }
                cw_expr = er.condition;
                if !{ f2as_dyn_typeof_num(cw_expr.cast(), 0, &mut gk, err) } {
                    return false;
                }
                *cg = true;
                e = sift_f2_agg_strip_relabel_node(er.result.cast()).cast();
            }
        }
        if e.is_null() {
            return false;
        }
        if {
            f2as_dyn_member_var(F2asDynMemberVarArgs {
                spec,
                td: host_rf.descriptor.cast(),
                n: e.cast(),
                want_str: false,
                aout,
                kout,
                lout,
                err,
            })
        } {
            return gk.is_null() || {
                CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(*kout).to_bytes()
            };
        }
        let (status, er) = { expr::read_node_info(e.cast_mut().cast(), err) };
        if status != SiftStatus::Ok {
            return false;
        }
        let (typid, doc, key): (u32, *mut c_void, *const c_char) = if er.kind == 10 {
            if !matches!(er.identifier, INT8OID | INT4OID | INT2OID) {
                return false;
            }
            let mut jr = sift_pg_base::req!(expr::F2AsJsonMember; text_output: true, expression: (er.arguments).cast());
            if { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.valid {
                return false;
            }
            (er.identifier, jr.document, jr.key.cast())
        } else if er.kind == 2 {
            if { sift_r3_pg_list_len(er.arguments.cast()) } != 1
                || !matches!(er.metadata, INT8OID | INT4OID | INT2OID)
            {
                return false;
            }
            let mut jr = expr::F2AsJsonMember {
                text_output: false,
                expression: ({ sift_r3_pg_list_nth(er.arguments.cast(), 0) }).cast(),
                ..Default::default()
            };
            if { sift_f2as_json_member(&mut jr, err) } != SiftStatus::Ok || !jr.valid {
                return false;
            }
            (er.metadata, jr.document, jr.key.cast())
        } else {
            return false;
        };
        let hatt = { f2as_dyn_host_att(host_rf, doc, err) };
        if hatt == 0 {
            return false;
        }
        if !gk.is_null() {
            let (_, vr) = { expr::read_node_info(doc.cast(), err) };
            let mut gk2 = ptr::null();
            if !{ f2as_dyn_typeof_num(cw_expr.cast(), vr.attribute as i16, &mut gk2, err) } || {
                CStr::from_ptr(gk2).to_bytes() != CStr::from_ptr(key).to_bytes()
            } {
                return false;
            }
        }
        *aout = hatt;
        *kout = key;
        *lout = typid;
        true
    }
}
unsafe fn dyn_member_side(
    spec: *const sift_abi::handles::SiftAggSpec,
    td: *mut sift_abi::PgTupleDesc,
    hrf: &crate::leaf::pg_req::ScanRelationFields,
    node: *mut sift_abi::PgNode,
    attno: &mut i16,
    key: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if {
            f2as_dyn_member_var(F2asDynMemberVarArgs {
                spec,
                td,
                n: node.cast(),
                want_str: true,
                aout: attno,
                kout: key,
                lout: ptr::null_mut(),
                err,
            })
        } {
            return true;
        }
        let mut jr =
            sift_pg_base::req!(expr::F2AsJsonMember; text_output: true, expression: (node).cast());
        if { sift_f2as_json_member(&mut jr, err) } == SiftStatus::Ok && jr.valid {
            *attno = f2as_dyn_host_att(hrf, jr.document, err);
            *key = jr.key.cast();
            return *attno != 0;
        }
        false
    }
}
pub unsafe fn sift_f2as_pg_agg_dyn_preds(
    spec: *const sift_abi::handles::SiftAggSpec,
    host: *mut c_void,
    n_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let agg_spec = spec.cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>();

    unsafe {
        *n_out = 0;
        let vqual = (*agg_spec).vqual;
        if vqual.is_null() || host.is_null() {
            return ptr::null();
        }
        let (status, hrf) = { crate::leaf::pg_req::f2_rel_fields(host.cast(), false, err) };
        if status != SiftStatus::Ok {
            return ptr::null();
        }
        let rk = hrf.kind as core::ffi::c_char;
        if rk != RELKIND_RELATION as core::ffi::c_char && rk != RELKIND_INDEX as core::ffi::c_char {
            return ptr::null();
        }
        let td = hrf.descriptor;
        let (_, ar0) = { f2_attr_info(td.cast(), 0, err) };
        let natts = ar0.columns;
        let mut has_jb = false;
        for a in 0..natts.max(0) {
            let (_, ar) = { f2_attr_info(td.cast(), a, err) };
            if !ar.dropped && ar.type_id == JSONBOID {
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
            let cl = { sift_r3_pg_list_nth(vqual.cast(), idx) };
            let (status, or) = { expr::read_node_info(cl.cast(), err) };
            if status != SiftStatus::Ok || or.kind != 1 || {
                sift_r3_pg_list_len(or.arguments.cast())
            } != 2
            {
                continue;
            }
            let mut opno = or.identifier;
            let collid = or.metadata;
            let lhs = { sift_r3_pg_list_nth(or.arguments.cast(), 0) };
            let mut rhs = { sift_r3_pg_list_nth(or.arguments.cast(), 1) };
            let mut attno = 0i16;
            let mut key = ptr::null();
            let mut ltype = 0u32;
            let mut cg = false;
            if idx < prune_n && opno == TEXT_EQ_OP {
                let mut tbr = sift_pg_base::req!(expr::F2AsComparable; text: true, left: collid);
                let _ = { sift_f2as_comparable(&mut tbr, err) };
                if tbr.valid {
                    let mut cnode = rhs;
                    let mut m = {
                        dyn_member_side(
                            spec,
                            td.cast(),
                            &hrf,
                            lhs.cast(),
                            &mut attno,
                            &mut key,
                            err,
                        )
                    };
                    if !m {
                        cnode = lhs;
                        m = {
                            dyn_member_side(
                                spec,
                                td.cast(),
                                &hrf,
                                rhs.cast(),
                                &mut attno,
                                &mut key,
                                err,
                            )
                        };
                    }
                    if m {
                        let expr_type = { f2_type_oid(1, 0, cnode, err) };
                        let mut ev = sift_pg_base::req!(expr::F2AsEvalConst; spec: (spec.cast_mut()).cast(), expression: (cnode).cast());
                        if expr_type == TEXTOID
                            && { sift_f2as_eval_const(&mut ev, err) } == SiftStatus::Ok
                            && ev.valid
                            && !ev.is_null
                        {
                            let mut dr = sift_pg_base::req!(expr::F2AsDetoast; datum: ev.datum);
                            if { sift_f2as_detoast(&mut dr, err) } != SiftStatus::Ok {
                                return ptr::null();
                            }
                            let sl = dr.length;
                            let cp = { f2_palloc_in(ptr::null_mut(), sl as usize + 1, false, err) }
                                .cast::<u8>();
                            let kdup_p =
                                { f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err) };
                            if crate::common::err_failed(err) {
                                return ptr::null();
                            }
                            {
                                if sl > 0 {
                                    ptr::copy_nonoverlapping(
                                        dr.bytes.cast::<u8>(),
                                        cp,
                                        sl as usize,
                                    );
                                }
                                *cp.add(sl as usize) = 0;
                                let dst = out
                                    .cast::<sift_pg_table::types::CSiftDynPred>()
                                    .add(nout as usize);
                                ptr::write_bytes(dst, 0, 1);
                                (*dst).attno = attno;
                                (*dst).key = kdup_p.cast();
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
            if !{
                f2as_dyn_extract_int(F2asDynExtractIntArgs {
                    spec,
                    host_rf: &hrf,
                    n: lhs,
                    aout: &mut attno,
                    kout: &mut key,
                    lout: &mut ltype,
                    cg: &mut cg,
                    err,
                })
            } {
                let cm_oid = { f2_type_oid(2, opno, ptr::null_mut(), err) };
                opno = cm_oid;
                if opno == 0
                    || !{
                        f2as_dyn_extract_int(F2asDynExtractIntArgs {
                            spec,
                            host_rf: &hrf,
                            n: rhs,
                            aout: &mut attno,
                            kout: &mut key,
                            lout: &mut ltype,
                            cg: &mut cg,
                            err,
                        })
                    }
                {
                    continue;
                }
                rhs = lhs;
            }
            let expr_type = { f2_type_oid(1, 0, rhs, err) };
            let rt = expr_type;
            let mut ipr =
                sift_pg_base::req!(expr::F2AsComparable; text: false, left: ltype, right: rt);
            let _ = { sift_f2as_comparable(&mut ipr, err) };
            let mut ev = sift_pg_base::req!(expr::F2AsEvalConst; spec: (spec.cast_mut()).cast(), expression: (rhs).cast());
            if ipr.valid
                && { sift_f2as_eval_const(&mut ev, err) } == SiftStatus::Ok
                && ev.valid
                && !ev.is_null
            {
                let mut ocr = sift_pg_base::req!(expr::F2AsTypeOid; kind: 7, oid: ltype);
                let _ = { sift_f2as_type_oid(&mut ocr, err) };
                ocr.kind = 5; // get_opclass_family
                ocr.oid = ocr.result;
                let _ = { sift_f2as_type_oid(&mut ocr, err) };
                let sr_st = { f2_op_strat(opno, ocr.result, err) };
                let v = match rt {
                    INT2OID => i64::from(ev.datum as i16),
                    INT4OID => i64::from(ev.datum as i32),
                    _ => ev.datum as i64,
                };
                let (mut is_eq, mut lo, mut hi) = (false, 0i64, 0i64);
                if !sift_r3_rs_dyn_int_range(sr_st, v, &mut is_eq, &mut lo, &mut hi) {
                    continue;
                }
                let mut guarded = cg;
                if !guarded {
                    for j in 0..nq {
                        let gc = { sift_r3_pg_list_nth(vqual.cast(), j) };
                        let mut gk = ptr::null();
                        if { f2as_dyn_typeof_num(gc.cast(), attno, &mut gk, err) } && {
                            CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(key).to_bytes()
                        } {
                            guarded = true;
                            break;
                        }
                    }
                }
                let kdup_p = { f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err) };
                if crate::common::err_failed(err) {
                    return ptr::null();
                }
                {
                    let dst = out
                        .cast::<sift_pg_table::types::CSiftDynPred>()
                        .add(nout as usize);
                    ptr::write_bytes(dst, 0, 1);
                    (*dst).attno = attno;
                    (*dst).key = kdup_p.cast();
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
        {
            *n_out = nout
        };
        if nout > 0 { out.cast() } else { ptr::null() }
    }
}
