use crate::common::call_eb;
use crate::common::{sift_agg_json_text_unambiguous, sift_f2_agg_strip_relabel_node};
use crate::consts::{
    RELKIND_INDEX, RELKIND_RELATION, SIFT_AGG_JMEMBER_VATT, SIFT_DYNP_I64_EQ, SIFT_DYNP_I64_RANGE, SIFT_DYNP_STR_EQ,
    TEXT_EQ_OP,
};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    expr, f2_op_strat, f2_palloc_in, f2_pstrdup, f2_type_oid, sift_f2as_attr_info, sift_f2as_comparable,
    sift_f2as_detoast, sift_f2as_eval_const, sift_f2as_json_member, sift_f2as_member_col, sift_f2as_node_info,
    sift_f2as_string_value, sift_f2as_type_oid,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_f2_agg::scan::dyn_int_range;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::consts::{F_JSONB_TYPEOF, SIFT_AGG_BQ_RELID};
use sift_pg_base::pg::error::pg_try;
use sift_pg_table::types::CSiftDynPred;

unsafe fn init_dyn_pred(dst: &mut CSiftDynPred, attno: i16, key: *const c_char) {
    dst.attno = attno;
    dst.key = key;
    dst.klen = unsafe { sift_pg_base::cstr::cstr_bytes(key) }.len() as u32;
}
pub(crate) unsafe fn attribute(
    descriptor: *mut sift_abi::PgTupleDesc,
    index: c_int,
) -> Result<expr::F2AsAttrInfo, SiftError> {
    let mut info = expr::F2AsAttrInfo { descriptor: descriptor.cast(), index, ..Default::default() };
    pg_try(|eb| unsafe { sift_f2as_attr_info(&mut info, eb) })?;
    Ok(info)
}
unsafe fn read_member(
    expression: *mut sift_abi::PgNode,
    text_output: bool,
) -> Result<Option<expr::F2AsJsonMember>, SiftError> {
    let mut member = expr::F2AsJsonMember { text_output, expression, ..Default::default() };
    pg_try(|eb| unsafe { sift_f2as_json_member(&mut member, eb) })?;
    Ok(member.valid.then_some(member))
}
pub(crate) unsafe fn read_node(node: *const sift_abi::PgNode) -> Result<expr::F2AsNodeInfo, SiftError> {
    let mut info = expr::F2AsNodeInfo { node: node.cast_mut(), ..Default::default() };
    pg_try(|eb| unsafe { sift_f2as_node_info(&mut info, eb) })?;
    Ok(info)
}
unsafe fn f2as_dyn_typeof_num(
    clause: *const sift_abi::PgNode,
    jatt: i16,
    kout: &mut *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        if clause.is_null() {
            return Ok(false);
        }
        let cr = read_node(clause.cast())?;
        if cr.kind != 1
            || cr.identifier != TEXT_EQ_OP
            || sift_r3_pg_list_len(cr.arguments.cast::<sift_abi::PgList>().as_ref()) != 2
        {
            return Ok(false);
        }
        let a0 = sift_r3_pg_list_nth(cr.arguments.cast::<sift_abi::PgList>().as_ref(), 0);
        let a1 = sift_r3_pg_list_nth(cr.arguments.cast::<sift_abi::PgList>().as_ref(), 1);
        let mut fn_n = sift_f2_agg_strip_relabel_node(a0.cast()).cast::<u8>();
        let mut other = a1;
        let mut fr = read_node(fn_n.cast())?;
        if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
            fn_n = sift_f2_agg_strip_relabel_node(other.cast()).cast();
            other = a0;
            fr.node = crate::common::host_arg(fn_n);
            pg_try(|eb| sift_f2as_node_info(&mut fr, eb))?;
            if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
                return Ok(false);
            }
        }
        let c_n = sift_f2_agg_strip_relabel_node(other.cast()).cast::<u8>();
        if sift_r3_pg_list_len(fr.arguments.cast::<sift_abi::PgList>().as_ref()) != 1 || c_n.is_null() {
            return Ok(false);
        }
        let ccr = read_node(c_n.cast())?;
        if ccr.kind != 4 || ccr.is_null || ccr.identifier != TEXTOID {
            return Ok(false);
        }
        let mut dr = expr::F2AsDetoast { datum: ccr.datum, ..Default::default() };
        pg_try(|eb| sift_f2as_detoast(&mut dr, eb))?;
        if dr.length != 6 {
            return Ok(false);
        }
        if sift_pg_base::guard::opt_slice(dr.bytes.cast::<u8>(), 6) != b"number" {
            return Ok(false);
        }
        let Some(jr) =
            read_member(sift_r3_pg_list_nth(fr.arguments.cast::<sift_abi::PgList>().as_ref(), 0).cast(), false)?
        else {
            return Ok(false);
        };
        let vr = read_node(jr.document.cast())?;
        if vr.identifier != SIFT_AGG_BQ_RELID || vr.metadata != 0 {
            return Ok(false);
        }
        if jatt > 0 && vr.attribute != i32::from(jatt) {
            return Ok(false);
        }
        *kout = jr.key.cast();
        Ok(true)
    }
}
unsafe fn f2as_dyn_host_att(
    host_rf: &crate::leaf::pg_req::ScanRelationFields,
    doc: *const sift_abi::PgNode,
) -> Result<i16, SiftError> {
    unsafe {
        let vr = read_node(doc.cast())?;
        if vr.identifier != SIFT_AGG_BQ_RELID || vr.metadata != 0 || vr.attribute <= 0 {
            return Ok(0);
        }
        let td = host_rf.descriptor;
        let ar0 = attribute(td.cast(), 0)?;
        let natts = ar0.columns;
        if host_rf.kind as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
            let keys = host_rf.keys.cast::<i16>();
            let indkeys = crate::guard::opt_slice(keys, natts.max(0) as usize);
            for (i, &key) in indkeys.iter().enumerate() {
                if i32::from(key) == vr.attribute {
                    let ar = attribute(td.cast(), i as c_int)?;
                    return Ok(if !ar.dropped && ar.type_id == JSONBOID { (i + 1) as i16 } else { 0 });
                }
            }
            return Ok(0);
        }
        if vr.attribute > natts {
            return Ok(0);
        }
        let ar = attribute(td.cast(), vr.attribute - 1)?;
        Ok(if !ar.dropped && ar.type_id == JSONBOID { vr.attribute as i16 } else { 0 })
    }
}
unsafe fn f2as_dyn_member_var(
    spec: &sift_abi::handles::SiftAggSpec,
    td: *mut sift_abi::PgTupleDesc,
    n: *const c_void,
    want_str: bool,
    aout: &mut i16,
    kout: &mut *const c_char,
    lout: *mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let e = sift_f2_agg_strip_relabel_node(n.cast()).cast::<u8>();
        if e.is_null() {
            return Ok(false);
        }
        let vr = read_node(e.cast())?;
        if vr.kind != 3
            || vr.identifier != SIFT_AGG_BQ_RELID
            || vr.metadata != 0
            || vr.attribute < SIFT_AGG_JMEMBER_VATT
        {
            return Ok(false);
        }
        let mut mr =
            expr::F2AsMemberCol { column: vr.attribute, spec: crate::common::host_arg(spec), ..Default::default() };
        pg_try(|eb| sift_f2as_member_col(&mut mr, eb))?;
        if sift_r3_pg_list_len(mr.path.cast::<sift_abi::PgList>().as_ref()) != 1 || mr.attribute <= 0 {
            return Ok(false);
        }
        let ar0 = attribute(td, 0)?;
        if mr.attribute > ar0.columns {
            return Ok(false);
        }
        let ar = attribute(td, mr.attribute - 1)?;
        if ar.dropped || ar.type_id != JSONBOID {
            return Ok(false);
        }
        let typid = mr.type_id;
        if want_str {
            if typid != TEXTOID || mr.jsonb_cast {
                return Ok(false);
            }
        } else if !matches!(typid, INT8OID | INT4OID | INT2OID) {
            return Ok(false);
        }
        let mut sv = expr::F2AsStringValue {
            node: (sift_r3_pg_list_nth(mr.path.cast::<sift_abi::PgList>().as_ref(), 0)).cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_string_value(&mut sv, eb))?;

        *aout = mr.attribute as i16;
        *kout = sv.value.cast();
        if !lout.is_null() {
            *lout = typid;
        }

        Ok(true)
    }
}
unsafe fn f2as_dyn_extract_int(
    spec: &sift_abi::handles::SiftAggSpec,
    host_rf: &crate::leaf::pg_req::ScanRelationFields,
    n: *const c_void,
    aout: &mut i16,
    kout: &mut *const c_char,
    lout: &mut u32,
    cg: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut e = sift_f2_agg_strip_relabel_node(n.cast()).cast::<u8>();
        let mut gk = ptr::null();
        let mut cw_expr: *mut c_void = ptr::null_mut();
        *cg = false;
        if !e.is_null() {
            let er = read_node(e.cast())?;
            if er.kind == 9 {
                if !er.arguments.is_null() || sift_r3_pg_list_len(er.cases.cast::<sift_abi::PgList>().as_ref()) != 1 {
                    return Ok(false);
                }
                if !er.default_result.is_null() {
                    let dr = read_node(er.default_result.cast())?;
                    if dr.kind != 4 || !dr.is_null {
                        return Ok(false);
                    }
                }
                cw_expr = er.condition;
                if !{ f2as_dyn_typeof_num(cw_expr.cast(), 0, &mut gk)? } {
                    return Ok(false);
                }
                *cg = true;
                e = sift_f2_agg_strip_relabel_node(er.result.cast()).cast();
            }
        }
        if e.is_null() {
            return Ok(false);
        }
        if f2as_dyn_member_var(spec, host_rf.descriptor.cast(), e.cast(), false, aout, kout, lout)? {
            return Ok(gk.is_null() || (CStr::from_ptr(gk).to_bytes() == sift_pg_base::cstr::cstr_bytes(*kout)));
        }
        let er = read_node(e.cast())?;

        let (typid, doc, key): (u32, *mut c_void, *const c_char) = if er.kind == 10 {
            if !matches!(er.identifier, INT8OID | INT4OID | INT2OID) {
                return Ok(false);
            }
            let Some(jr) = read_member(er.arguments.cast(), true)? else {
                return Ok(false);
            };
            (er.identifier, jr.document, jr.key.cast())
        } else if er.kind == 2 {
            if sift_r3_pg_list_len(er.arguments.cast::<sift_abi::PgList>().as_ref()) != 1
                || !matches!(er.metadata, INT8OID | INT4OID | INT2OID)
            {
                return Ok(false);
            }
            let Some(jr) =
                read_member(sift_r3_pg_list_nth(er.arguments.cast::<sift_abi::PgList>().as_ref(), 0).cast(), false)?
            else {
                return Ok(false);
            };
            (er.metadata, jr.document, jr.key.cast())
        } else {
            return Ok(false);
        };
        let hatt = f2as_dyn_host_att(host_rf, doc.cast())?;
        if hatt == 0 {
            return Ok(false);
        }
        if !gk.is_null() {
            let vr = read_node(doc.cast())?;
            let mut gk2 = ptr::null();
            if !{ f2as_dyn_typeof_num(cw_expr.cast(), vr.attribute as i16, &mut gk2)? }
                || (sift_pg_base::cstr::cstr_bytes(gk2) != sift_pg_base::cstr::cstr_bytes(key))
            {
                return Ok(false);
            }
        }
        *aout = hatt;
        *kout = key;
        *lout = typid;
        Ok(true)
    }
}
unsafe fn dyn_member_side(
    spec: &sift_abi::handles::SiftAggSpec,
    td: *mut sift_abi::PgTupleDesc,
    hrf: &crate::leaf::pg_req::ScanRelationFields,
    node: *mut sift_abi::PgNode,
    attno: &mut i16,
    key: &mut *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        if f2as_dyn_member_var(spec, td, node.cast(), true, attno, key, ptr::null_mut())? {
            return Ok(true);
        }
        if let Some(jr) = read_member(node, true)? {
            *attno = f2as_dyn_host_att(hrf, jr.document.cast())?;
            *key = jr.key.cast();
            return Ok(*attno != 0);
        }
        Ok(false)
    }
}
pub unsafe fn sift_f2as_pg_agg_dyn_preds(
    spec: &sift_abi::handles::SiftAggSpec,
    host: *mut c_void,
    n_out: &mut c_int,
) -> Result<*const c_void, SiftError> {
    let agg_spec = core::ptr::from_ref(spec).cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>();

    unsafe {
        *n_out = 0;
        let vqual = (*agg_spec).vqual;
        if vqual.is_null() || host.is_null() {
            return Ok(ptr::null());
        }
        let hrf = crate::common::relation_fields(&*host.cast())?;

        let rk = hrf.kind as core::ffi::c_char;
        if rk != RELKIND_RELATION as core::ffi::c_char && rk != RELKIND_INDEX as core::ffi::c_char {
            return Ok(ptr::null());
        }
        let td = hrf.descriptor;
        let ar0 = attribute(td.cast(), 0)?;
        let natts = ar0.columns;
        let mut has_jb = false;
        for a in 0..natts.max(0) {
            let ar = attribute(td.cast(), a)?;
            if !ar.dropped && ar.type_id == JSONBOID {
                has_jb = true;
                break;
            }
        }
        if !has_jb {
            return Ok(ptr::null());
        }
        let nq = sift_r3_pg_list_len(vqual.cast::<sift_abi::PgList>().as_ref());
        let prune_n: c_int = (*agg_spec).vqual_prune_n;
        let out =
            call_eb(|eb| f2_palloc_in(ptr::null_mut(), nq.max(1) as usize * size_of::<CSiftDynPred>(), true, eb))?
                .cast::<CSiftDynPred>();

        let mut nout = 0;
        for (idx_u, cl) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vqual.cast()).enumerate() {
            let idx = idx_u as c_int;
            if idx > prune_n {
                break;
            }
            let or = read_node(cl.cast())?;
            if or.kind != 1 || sift_r3_pg_list_len(or.arguments.cast::<sift_abi::PgList>().as_ref()) != 2 {
                continue;
            }
            let mut opno = or.identifier;
            let collid = or.metadata;
            let mut args_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(or.arguments.cast());
            let lhs = args_iter.next().unwrap_or(ptr::null_mut());
            let mut rhs = args_iter.next().unwrap_or(ptr::null_mut());
            let mut attno = 0i16;
            let mut key = ptr::null();
            let mut ltype = 0u32;
            let mut cg = false;
            if idx < prune_n && opno == TEXT_EQ_OP {
                let mut tbr = expr::F2AsComparable { text: true, left: collid, ..Default::default() };
                pg_try(|eb| sift_f2as_comparable(&mut tbr, eb))?;
                if tbr.valid {
                    let mut cnode = rhs;
                    let mut m = dyn_member_side(spec, td.cast(), &hrf, lhs.cast(), &mut attno, &mut key)?;
                    if !m {
                        cnode = lhs;
                        m = dyn_member_side(spec, td.cast(), &hrf, rhs.cast(), &mut attno, &mut key)?;
                    }
                    if m {
                        let expr_type = call_eb(|eb| f2_type_oid(1, 0, cnode, eb))?;
                        let mut ev = expr::F2AsEvalConst {
                            spec: crate::common::host_arg(spec),
                            expression: cnode.cast(),
                            ..Default::default()
                        };
                        if expr_type == TEXTOID
                            && {
                                pg_try(|eb| sift_f2as_eval_const(&mut ev, eb))?;
                                ev.valid
                            }
                            && !ev.is_null
                        {
                            let mut dr = expr::F2AsDetoast { datum: ev.datum, ..Default::default() };
                            pg_try(|eb| sift_f2as_detoast(&mut dr, eb))?;
                            let sl = dr.length;
                            let cp =
                                call_eb(|eb| f2_palloc_in(ptr::null_mut(), sl as usize + 1, false, eb))?.cast::<u8>();
                            let kdup_p = call_eb(|eb| f2_pstrdup(ptr::null_mut(), crate::common::host_arg(key), eb))?;

                            {
                                if sl > 0 {
                                    sift_pg_base::guard::copy_opt(dr.bytes.cast::<u8>(), cp, sl as usize);
                                }
                                *cp.add(sl as usize) = 0;
                                let dst = &mut *out.add(nout as usize);
                                init_dyn_pred(dst, attno, kdup_p.cast());
                                dst.kind = SIFT_DYNP_STR_EQ;
                                dst.str = cp.cast();
                                dst.slen = sl;
                                dst.unambig_str = sift_agg_json_text_unambiguous(cp.cast());
                            }
                            nout += 1;
                            continue;
                        }
                    }
                }
            }
            if !{ f2as_dyn_extract_int(spec, &hrf, lhs, &mut attno, &mut key, &mut ltype, &mut cg)? } {
                let cm_oid = call_eb(|eb| f2_type_oid(2, opno, ptr::null_mut(), eb))?;
                opno = cm_oid;
                if opno == 0 || !{ f2as_dyn_extract_int(spec, &hrf, rhs, &mut attno, &mut key, &mut ltype, &mut cg)? } {
                    continue;
                }
                rhs = lhs;
            }
            let expr_type = call_eb(|eb| f2_type_oid(1, 0, rhs, eb))?;
            let rt = expr_type;
            let mut ipr = expr::F2AsComparable { text: false, left: ltype, right: rt, ..Default::default() };
            pg_try(|eb| sift_f2as_comparable(&mut ipr, eb))?;
            let mut ev = expr::F2AsEvalConst {
                spec: crate::common::host_arg(spec),
                expression: rhs.cast(),
                ..Default::default()
            };
            if ipr.valid
                && {
                    pg_try(|eb| sift_f2as_eval_const(&mut ev, eb))?;
                    ev.valid
                }
                && !ev.is_null
            {
                let mut ocr = expr::F2AsTypeOid { kind: 7, oid: ltype, ..Default::default() };
                pg_try(|eb| sift_f2as_type_oid(&mut ocr, eb))?;
                ocr.kind = 5; // get_opclass_family
                ocr.oid = ocr.result;
                pg_try(|eb| sift_f2as_type_oid(&mut ocr, eb))?;
                let sr_st = call_eb(|eb| f2_op_strat(opno, ocr.result, eb))?;
                let v = match rt {
                    INT2OID => i64::from(ev.datum as i16),
                    INT4OID => i64::from(ev.datum as i32),
                    _ => ev.datum as i64,
                };
                let Some((is_eq, lo, hi)) = dyn_int_range(sr_st, v) else {
                    continue;
                };
                let mut guarded = cg;
                if !guarded {
                    for gc in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vqual.cast()) {
                        let mut gk = ptr::null();
                        if f2as_dyn_typeof_num(gc.cast(), attno, &mut gk)?
                            && (sift_pg_base::cstr::cstr_bytes(gk) == sift_pg_base::cstr::cstr_bytes(key))
                        {
                            guarded = true;
                            break;
                        }
                    }
                }
                let kdup_p = call_eb(|eb| f2_pstrdup(ptr::null_mut(), crate::common::host_arg(key), eb))?;

                {
                    let dst = &mut *out.add(nout as usize);
                    init_dyn_pred(dst, attno, kdup_p.cast());
                    dst.guarded_num = guarded;
                    dst.kind = if is_eq { SIFT_DYNP_I64_EQ } else { SIFT_DYNP_I64_RANGE };
                    dst.lo = lo;
                    dst.hi = hi;
                }
                nout += 1;
            }
        }

        *n_out = nout;
        Ok(if nout > 0 { out.cast() } else { ptr::null() })
    }
}
