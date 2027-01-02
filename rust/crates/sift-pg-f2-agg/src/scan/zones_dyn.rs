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
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{PgNode, PgTupleDesc};
use sift_f2_agg::scan::dyn_int_range;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::consts::{F_JSONB_TYPEOF, SIFT_AGG_BQ_RELID};
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_table::types::CSiftDynPred;

struct Member<'a> {
    attno: i16,
    key: &'a CStr,
    typid: u32,
    guarded: bool,
}
impl Member<'_> {
    fn assign(&self, dst: &mut CSiftDynPred) -> Result<(), SiftError> {
        dst.attno = self.attno;
        dst.key = unsafe { call_eb(|eb| f2_pstrdup(ptr::null_mut(), self.key.as_ptr().cast_mut().cast(), eb))? }.cast();
        dst.klen = self.key.to_bytes().len() as u32;
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) attribute(descriptor: Option<&PgTupleDesc>, index: c_int) -> Result<expr::F2AsAttrInfo, SiftError> => {
    let mut info = expr::F2AsAttrInfo {
        descriptor: descriptor.map_or(ptr::null_mut(), |d| d.as_ptr().cast()),
        index,
        ..Default::default()
    };
    pg_try(|eb| { sift_f2as_attr_info(&mut info, eb) })?;
    Ok(info)
    };
}
crate::scan::pg_safe_fns! {
    read_member(expression: Option<&PgNode>, text_output: bool) -> Result<Option<expr::F2AsJsonMember>, SiftError> => {
    let mut member = expr::F2AsJsonMember {
        text_output,
        expression: expression.map_or(ptr::null_mut(), PgNode::as_ptr),
        ..Default::default()
    };
    pg_try(|eb| { sift_f2as_json_member(&mut member, eb) })?;
    Ok(member.valid.then_some(member))
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) read_node(node: Option<&PgNode>) -> Result<expr::F2AsNodeInfo, SiftError> => {
    let mut info = expr::F2AsNodeInfo { node: node.map_or(ptr::null_mut(), PgNode::as_ptr), ..Default::default() };
    pg_try(|eb| { sift_f2as_node_info(&mut info, eb) })?;
    Ok(info)
    };
}
fn number_guard(clause: Option<&PgNode>) -> Result<Option<(i16, &CStr)>, SiftError> {
    unsafe {
        let Some(clause) = clause else { return Ok(None) };
        let cr = read_node(Some(clause))?;
        if cr.kind != 1
            || cr.identifier != TEXT_EQ_OP
            || sift_r3_pg_list_len(cr.arguments.cast::<sift_abi::PgList>().as_ref()) != 2
        {
            return Ok(None);
        }
        let a0 = sift_r3_pg_list_nth(cr.arguments.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
        let a1 = sift_r3_pg_list_nth(cr.arguments.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr();
        let mut fn_n = sift_f2_agg_strip_relabel_node(a0.cast()).cast::<u8>();
        let mut other = a1;
        let mut fr = read_node(fn_n.cast::<PgNode>().as_ref())?;
        if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
            fn_n = sift_f2_agg_strip_relabel_node(other.cast()).cast();
            other = a0;
            fr.node = crate::common::host_arg(fn_n);
            pg_try(|eb| sift_f2as_node_info(&mut fr, eb))?;
            if fn_n.is_null() || fr.kind != 2 || fr.identifier != F_JSONB_TYPEOF {
                return Ok(None);
            }
        }
        let c_n = sift_f2_agg_strip_relabel_node(other.cast()).cast::<u8>();
        if sift_r3_pg_list_len(fr.arguments.cast::<sift_abi::PgList>().as_ref()) != 1 || c_n.is_null() {
            return Ok(None);
        }
        let ccr = read_node(c_n.cast::<PgNode>().as_ref())?;
        if ccr.kind != 4 || ccr.is_null || ccr.identifier != TEXTOID {
            return Ok(None);
        }
        let mut dr = expr::F2AsDetoast { datum: ccr.datum, ..Default::default() };
        pg_try(|eb| sift_f2as_detoast(&mut dr, eb))?;
        if dr.length != 6 {
            return Ok(None);
        }
        if sift_pg_base::guard::opt_slice(dr.bytes.cast::<u8>(), 6) != b"number" {
            return Ok(None);
        }
        let Some(jr) = read_member(
            sift_r3_pg_list_nth(fr.arguments.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr().cast::<PgNode>().as_ref(),
            false,
        )?
        else {
            return Ok(None);
        };
        let vr = read_node(jr.document.cast::<PgNode>().as_ref())?;
        if vr.identifier != SIFT_AGG_BQ_RELID || vr.metadata != 0 {
            return Ok(None);
        }
        Ok(Some((
            vr.attribute as i16,
            sift_pg_base::cstr::opt_c_str(jr.key.cast())
                .ok_or_else(|| SiftError::invariant("missing JSON member name"))?,
        )))
    }
}
crate::scan::pg_safe_fns! {
    f2as_dyn_host_att(host_rf: &crate::leaf::pg_req::ScanRelationFields, doc: Option<&PgNode>,) -> Result<i16, SiftError> => {
    {
        let vr = read_node(doc)?;
        if vr.identifier != SIFT_AGG_BQ_RELID || vr.metadata != 0 || vr.attribute <= 0 {
            return Ok(0);
        }
        let td = host_rf.descriptor;
        let ar0 = attribute(td.cast::<PgTupleDesc>().as_ref(), 0)?;
        let natts = ar0.columns;
        if host_rf.kind as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
            let keys = host_rf.keys.cast::<i16>();
            let indkeys = crate::guard::opt_slice(keys, natts.max(0) as usize);
            for (i, &key) in indkeys.iter().enumerate() {
                if i32::from(key) == vr.attribute {
                    let ar = attribute(td.cast::<PgTupleDesc>().as_ref(), i as c_int)?;
                    return Ok(if !ar.dropped && ar.type_id == JSONBOID { (i + 1) as i16 } else { 0 });
                }
            }
            return Ok(0);
        }
        if vr.attribute > natts {
            return Ok(0);
        }
        let ar = attribute(td.cast::<PgTupleDesc>().as_ref(), vr.attribute - 1)?;
        Ok(if !ar.dropped && ar.type_id == JSONBOID { vr.attribute as i16 } else { 0 })
    }
    };
}
fn member_var<'a>(
    spec: &'a sift_abi::handles::SiftAggSpec,
    td: Option<&PgTupleDesc>,
    node: &'a PgNode,
    want_str: bool,
) -> Result<Option<Member<'a>>, SiftError> {
    unsafe {
        let Some(e) = sift_f2_agg_strip_relabel_node(node).as_ref() else { return Ok(None) };
        let vr = read_node(Some(e))?;
        if vr.kind != 3
            || vr.identifier != SIFT_AGG_BQ_RELID
            || vr.metadata != 0
            || vr.attribute < SIFT_AGG_JMEMBER_VATT
        {
            return Ok(None);
        }
        let mut mr =
            expr::F2AsMemberCol { column: vr.attribute, spec: crate::common::host_arg(spec), ..Default::default() };
        pg_try(|eb| sift_f2as_member_col(&mut mr, eb))?;
        if sift_r3_pg_list_len(mr.path.cast::<sift_abi::PgList>().as_ref()) != 1 || mr.attribute <= 0 {
            return Ok(None);
        }
        let ar0 = attribute(td, 0)?;
        if mr.attribute > ar0.columns {
            return Ok(None);
        }
        let ar = attribute(td, mr.attribute - 1)?;
        if ar.dropped || ar.type_id != JSONBOID {
            return Ok(None);
        }
        let typid = mr.type_id;
        if want_str {
            if typid != TEXTOID || mr.jsonb_cast {
                return Ok(None);
            }
        } else if !matches!(typid, INT8OID | INT4OID | INT2OID) {
            return Ok(None);
        }
        let mut sv = expr::F2AsStringValue {
            node: (sift_r3_pg_list_nth(mr.path.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr()).cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_string_value(&mut sv, eb))?;

        Ok(Some(Member {
            attno: mr.attribute as i16,
            key: sift_pg_base::cstr::opt_c_str(sv.value.cast())
                .ok_or_else(|| SiftError::invariant("missing JSON member name"))?,
            typid,
            guarded: false,
        }))
    }
}
fn extract_int<'a>(
    spec: &'a sift_abi::handles::SiftAggSpec,
    host_rf: &crate::leaf::pg_req::ScanRelationFields,
    node: &'a PgNode,
) -> Result<Option<Member<'a>>, SiftError> {
    unsafe {
        let Some(mut e) = sift_f2_agg_strip_relabel_node(node).as_ref() else { return Ok(None) };
        let er = read_node(Some(e))?;
        let mut guard = None;
        if er.kind == 9 {
            if !er.arguments.is_null() || sift_r3_pg_list_len(er.cases.cast::<sift_abi::PgList>().as_ref()) != 1 {
                return Ok(None);
            }
            if let Some(default) = er.default_result.cast::<PgNode>().as_ref() {
                let dr = read_node(Some(default))?;
                if dr.kind != 4 || !dr.is_null {
                    return Ok(None);
                }
            }
            guard = number_guard(er.condition.cast::<PgNode>().as_ref())?;
            let (Some(_), Some(result)) = (guard, sift_f2_agg_strip_relabel_node(er.result.cast()).as_ref()) else {
                return Ok(None);
            };
            e = result;
        }
        if let Some(mut member) = member_var(spec, host_rf.descriptor.cast::<PgTupleDesc>().as_ref(), e, false)? {
            member.guarded = guard.is_some();
            return Ok(guard.is_none_or(|(_, key)| key == member.key).then_some(member));
        }
        let er = read_node(Some(e))?;

        let (typid, doc, key) = if er.kind == 10 {
            if !matches!(er.identifier, INT8OID | INT4OID | INT2OID) {
                return Ok(None);
            }
            let Some(jr) = read_member(er.arguments.cast::<PgNode>().as_ref(), true)? else {
                return Ok(None);
            };
            (
                er.identifier,
                jr.document,
                sift_pg_base::cstr::opt_c_str(jr.key.cast())
                    .ok_or_else(|| SiftError::invariant("missing JSON member name"))?,
            )
        } else if er.kind == 2 {
            if sift_r3_pg_list_len(er.arguments.cast::<sift_abi::PgList>().as_ref()) != 1
                || !matches!(er.metadata, INT8OID | INT4OID | INT2OID)
            {
                return Ok(None);
            }
            let Some(jr) = read_member(
                sift_r3_pg_list_nth(er.arguments.cast::<sift_abi::PgList>().as_ref(), 0)
                    .as_ptr()
                    .cast::<PgNode>()
                    .as_ref(),
                false,
            )?
            else {
                return Ok(None);
            };
            (
                er.metadata,
                jr.document,
                sift_pg_base::cstr::opt_c_str(jr.key.cast())
                    .ok_or_else(|| SiftError::invariant("missing JSON member name"))?,
            )
        } else {
            return Ok(None);
        };
        let doc = doc.cast::<PgNode>().as_ref();
        let attno = f2as_dyn_host_att(host_rf, doc)?;
        if attno == 0 {
            return Ok(None);
        }
        if let Some((guard_att, guard_key)) = guard
            && (read_node(doc)?.attribute != i32::from(guard_att) || guard_key != key)
        {
            return Ok(None);
        }
        Ok(Some(Member { attno, key, typid, guarded: guard.is_some() }))
    }
}
crate::scan::pg_safe_fns! {
    dyn_member_side<'a>(spec: &'a sift_abi::handles::SiftAggSpec, hrf: &crate::leaf::pg_req::ScanRelationFields, node: &'a PgNode,) -> Result<Option<Member<'a>>, SiftError> => {
    {
        if let Some(member) = member_var(spec, hrf.descriptor.cast::<PgTupleDesc>().as_ref(), node, true)? {
            return Ok(Some(member));
        }
        let Some(jr) = read_member(Some(node), true)? else { return Ok(None) };
        let attno = f2as_dyn_host_att(hrf, jr.document.cast::<PgNode>().as_ref())?;
        if attno == 0 {
            return Ok(None);
        }
        Ok(Some(Member {
            attno,
            key: sift_pg_base::cstr::opt_c_str(jr.key.cast())
                .ok_or_else(|| SiftError::invariant("missing JSON member name"))?,
            typid: TEXTOID,
            guarded: false,
        }))
    }
    };
}
pub fn sift_f2as_pg_agg_dyn_preds<'a>(
    spec: &'a sift_abi::handles::SiftAggSpec,
    host: &sift_abi::HostRel,
) -> Result<&'a [CSiftDynPred], SiftError> {
    let agg_spec = core::ptr::from_ref(spec).cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>();

    unsafe {
        let vqual = (*agg_spec).vqual;
        if vqual.is_null() {
            return Ok(&[]);
        }
        let hrf = crate::common::relation_fields(host)?;

        let rk = hrf.kind as core::ffi::c_char;
        if rk != RELKIND_RELATION as core::ffi::c_char && rk != RELKIND_INDEX as core::ffi::c_char {
            return Ok(&[]);
        }
        let td = hrf.descriptor;
        let ar0 = attribute(td.cast::<PgTupleDesc>().as_ref(), 0)?;
        let natts = ar0.columns;
        let mut has_jb = false;
        for a in 0..natts.max(0) {
            let ar = attribute(td.cast::<PgTupleDesc>().as_ref(), a)?;
            if !ar.dropped && ar.type_id == JSONBOID {
                has_jb = true;
                break;
            }
        }
        if !has_jb {
            return Ok(&[]);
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
            let or = read_node(cl.cast::<PgNode>().as_ref())?;
            if or.kind != 1 || sift_r3_pg_list_len(or.arguments.cast::<sift_abi::PgList>().as_ref()) != 2 {
                continue;
            }
            let mut opno = or.identifier;
            let collid = or.metadata;
            let mut args_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(or.arguments.cast());
            let lhs = args_iter.next().unwrap_or(ptr::null_mut());
            let mut rhs = args_iter.next().unwrap_or(ptr::null_mut());
            let (Some(left), Some(right)) = (lhs.cast::<PgNode>().as_ref(), rhs.cast::<PgNode>().as_ref()) else {
                continue;
            };
            if idx < prune_n && opno == TEXT_EQ_OP {
                let mut tbr = expr::F2AsComparable { text: true, left: collid, ..Default::default() };
                pg_try(|eb| sift_f2as_comparable(&mut tbr, eb))?;
                if tbr.valid {
                    let pair = match dyn_member_side(spec, &hrf, left)? {
                        Some(member) => Some((member, rhs)),
                        None => dyn_member_side(spec, &hrf, right)?.map(|member| (member, lhs)),
                    };
                    if let Some((member, cnode)) = pair {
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

                            {
                                if sl > 0 {
                                    sift_pg_base::guard::copy_opt(dr.bytes.cast::<u8>(), cp, sl as usize);
                                }
                                sift_pg_base::guard::opt_slice_mut(cp, sl as usize + 1)[sl as usize] = 0;
                                let dst =
                                    &mut sift_pg_base::guard::opt_slice_mut(out, nout as usize + 1)[nout as usize];
                                member.assign(dst)?;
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
            let member = if let Some(member) = extract_int(spec, &hrf, left)? {
                member
            } else {
                opno = call_eb(|eb| f2_type_oid(2, opno, ptr::null_mut(), eb))?;
                if opno == 0 {
                    continue;
                }
                let Some(member) = extract_int(spec, &hrf, right)? else { continue };
                rhs = lhs;
                member
            };
            let ltype = member.typid;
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
                let mut guarded = member.guarded;
                if !guarded {
                    for gc in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vqual.cast()) {
                        if number_guard(gc.cast::<PgNode>().as_ref())? == Some((member.attno, member.key)) {
                            guarded = true;
                            break;
                        }
                    }
                }

                {
                    let dst = &mut sift_pg_base::guard::opt_slice_mut(out, nout as usize + 1)[nout as usize];
                    member.assign(dst)?;
                    dst.guarded_num = guarded;
                    dst.kind = if is_eq { SIFT_DYNP_I64_EQ } else { SIFT_DYNP_I64_RANGE };
                    dst.lo = lo;
                    dst.hi = hi;
                }
                nout += 1;
            }
        }

        Ok(sift_pg_base::guard::opt_slice(out, nout as usize))
    }
}
