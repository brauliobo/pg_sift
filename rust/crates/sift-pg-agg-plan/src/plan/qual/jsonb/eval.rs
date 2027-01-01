use super::*;
use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::qual::jsonb;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{Node, Var};
#[inline]
fn pg_nonempty_slice(items: &[u64]) -> Result<u64, SiftError> {
    if items.is_empty() { Ok(0) } else { pg_node_list(items, false) }
}
pub fn keys_to_pg_list(keys: &[Vec<u8>]) -> Result<u64, SiftError> {
    let mut nodes = Vec::with_capacity(keys.len());
    for k in keys {
        nodes.push(make_pg_string(k)?);
    }
    pg_nonempty_slice(&nodes)
}
impl JqVarsHost for S1JqHost<'_> {
    fn mut_info(&mut self, n: JqNodeId) -> Result<JqMutNodeInfo, SiftError> {
        let tag = pg_fields::tag(n.0 as *const _);
        let is_booltest = tag == TAG_BOOLTEST;
        let not_arg =
            if is_booltest { ptr::null_mut::<PgNode>() } else { (jsonb::is_not(crate::pg::node_ptr(n.0))?).cast() };
        let (bt_type, child0) = if is_booltest {
            let bt = ast::booleantest_arg_fields(crate::pg::node_ptr(n.0))?;
            (bt.0 as u8, bt.1)
        } else {
            (0, (not_arg) as usize as u64)
        };
        let is_truth_container = tag == TAG_LIST
            || (tag == TAG_BOOLEXPR && matches!(native_ast::bool_kind(n.0 as *const _), AND_EXPR | OR_EXPR));
        Ok(JqMutNodeInfo {
            is_booltest,
            bt_type,
            is_not: !not_arg.is_null(),
            is_case: tag == TAG_CASEEXPR,
            is_coalesce: tag == TAG_COALESCE,
            is_truth_container,
            child0: JqNodeId(child0),
        })
    }
    fn read_vatt_col(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError> {
        let Some((_, col)) = jq_run(6, 0, self.rel, n.0)? else {
            return Ok(None);
        };
        Ok(Some((col_input_attno(&col), col.typid)))
    }
    fn member_vatt(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError> {
        let vs = self.vs.as_ref().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        // SAFETY: `n` is a live PG expression node for this rewrite pass.
        let (va, ty) = vs.resolve_member(unsafe { PgRef::from_raw(crate::pg::node_ptr(n.0)) })?;
        Ok((va != 0).then_some((va, ty)))
    }
    fn has_unguarded_member(&mut self, id: i32) -> Result<bool, SiftError> {
        let vs = self.vs.as_ref().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        Ok(ast::member(vs.unguarded_members, i64::from(id))? != 0)
    }
    fn mark_unguarded_member(&mut self, id: i32) -> Result<(), SiftError> {
        let vs = self.vs.as_mut().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        vs.unguarded_members =
            (ast::bms_add_member(crate::pg::node_ptr(vs.unguarded_members), i64::from(id))?) as usize as u64;
        Ok(())
    }
    fn make_var(&mut self, vatt: i32, typid: u32, orig: JqNodeId) -> Result<JqNodeId, SiftError> {
        let relid = jsonb::features(self.rel)?.0 & 0xffff_ffff;
        let coll = native_ast::collation(orig.0 as *const _)?;
        Ok(JqNodeId(ast::make_var(relid, u64::from(typid), coll, i64::from(vatt), -1)?))
    }
    fn unhandled_map_cast(&mut self, n: JqNodeId) -> Result<bool, SiftError> {
        let arg = jsonb::jsonb_list_ptr(crate::pg::node_ptr(n.0))?;
        if arg == 0 {
            return Ok(false);
        }
        let fl = ((jsonb::features(self.rel)?.0 >> 32) & 3) as u8;
        let Some((p, col)) = jq_run(7, fl, self.rel, arg)? else {
            return Ok(false);
        };
        if col.typid == JSONBOID {
            return Ok(true);
        }
        if col.typid == TEXTOID && !p.keys.is_empty() {
            let sch = rel_leaves_schema(self.rel)?;
            let store = unsafe { leaf_columns(&*sch)[(col.jleaf - 1) as usize].store };
            return Ok(store != SIFT_COLS_STR);
        }
        Ok(false)
    }
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let cp = crate::pg::node_ptr(native_ast::copy(n.0 as *const _)?);
        Ok(JqNodeId(ast::negate(unsafe { PgRef::from_raw(cp) })?.as_ptr() as usize as u64))
    }
    fn doc_nullable(&mut self, doc: JqNodeId) -> Result<bool, SiftError> {
        let vatt = ((pg_fields::var_info(doc.0 as *const _) >> 16) & 0xffff) as i16;
        Ok(jsonb::member(self.rel, i64::from(vatt))? == 0)
    }
    fn build_presence_keys(
        &mut self,
        doc: JqNodeId,
        keys: &[Vec<u8>],
        kind: u8,
        use_member: bool,
        empty: bool,
    ) -> Result<(JqNodeId, bool, bool), SiftError> {
        let vs = self.vs.as_ref().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        let ri = jsonb::features(self.rel)?;
        let relid = ri.0 & 0xffff_ffff;
        let pres = if empty {
            if !use_member
                && ((ri.0 >> 32) & 1) == 0
                && (ri.2 & 1) != 0
                && doc_of(self.rel, crate::pg::node_ptr(doc.0))?.is_some()
            {
                pg_make_const(BOOLOID, u64::from(kind == 2), -1, 1, false, true, 0, false)?
            } else {
                0
            }
        } else {
            let mut tests = Vec::new();
            let mut ok = true;
            for k in keys {
                let kc = crate::pg::node_ptr(pg_make_const(
                    TEXTOID,
                    cstring_text_datum(k)?,
                    -1,
                    -1,
                    false,
                    false,
                    DEFAULT_COLLATION_OID,
                    false,
                )?);
                let f = ast::make_function(u64::from(F_JSONB_EXISTS), u64::from(BOOLOID), ast::list2(doc.0, kc)?)?;
                let (va, ty) = if use_member {
                    let mv = jsonb::jsonb_u2p(vs.member_fn, vs.member_arg, crate::pg::node_ptr(f))?;
                    (mv.0 as i64 as i32, mv.1 as u32)
                } else {
                    let va = jq_run(4, 0, self.rel, f)?.map_or(0, |(p, _)| p.vatt);
                    (va, BOOLOID)
                };
                if va == 0 || ty != BOOLOID {
                    ok = false;
                    break;
                }
                tests.push(ast::make_var(relid, u64::from(BOOLOID), 0, i64::from(va), -1)?);
            }
            if !ok || tests.is_empty() {
                0
            } else if tests.len() == 1 {
                tests[0]
            } else {
                let tl = crate::pg::u64_ptr::<PgList>(pg_node_list(&tests, false)?);
                if kind == 1 { ast::make_or(tl.cast())? } else { native_ast::explicit(tl.cast_const())? }
            }
        };
        let is_const = pres != 0 && pg_fields::tag(pres as *const _) == TAG_CONST;
        let const_true = is_const && (ast::const_value(crate::pg::node_ptr(pres))? & 0xff) != 0;
        Ok((JqNodeId(pres), is_const, const_true))
    }
    fn build_presence_act(&mut self, act: u8, pres: JqNodeId, doc: JqNodeId) -> Result<JqNodeId, SiftError> {
        let out = match act {
            1 => pres.0,
            2 | 3 => pg_make_const(BOOLOID, u64::from(act == 3), -1, 1, false, true, 0, false)?,
            4 | 5 => ast::make_boolean_test(
                native_ast::copy(doc.0 as *const _)?,
                if act == 4 { IS_NULL_TEST } else { IS_NOT_NULL_TEST },
            )?,
            6 => {
                let nt =
                    crate::pg::node_ptr(ast::make_boolean_test(native_ast::copy(doc.0 as *const _)?, IS_NULL_TEST)?);
                ast::make_or(ast::list2(pres.0, nt)?)?
            }
            _ => {
                let notp = ast::make_not(unsafe { PgRef::from_raw(crate::pg::node_ptr(pres.0)) })?;
                let nt = crate::pg::node_ptr(ast::make_boolean_test(
                    native_ast::copy(doc.0 as *const _)?,
                    IS_NOT_NULL_TEST,
                )?);
                native_ast::conjunction(notp.as_ptr().cast_const(), nt.cast_const())?
            }
        };
        Ok(JqNodeId(out))
    }
    fn try_contains(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let tests = contains_quals(self.rel, crate::pg::node_ptr(n.0))?.cast::<PgList>();
        if !tests.is_null() {
            return Ok(JqNodeId(native_ast::explicit(tests.cast_const())?));
        }
        Ok(JqNodeId(map_contains(
            self.vs.as_ref().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?,
            crate::pg::node_ptr(n.0),
        )?))
    }
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState =
            self.vs.as_deref_mut().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let carg0 = native_ast::case_arg(n.0 as *const _);
        let cargs = crate::pg::u64_ptr::<PgList>(native_ast::case_arms(n.0 as *const _));
        let cdef0 = native_ast::case_default(n.0 as *const _);
        let ctc = native_ast::case_type(n.0 as *const _);
        let carg = if carg0 != 0 {
            vs.truth = false;
            vs.guarded = fl.guarded;
            vars_step(carg0, vs)?
        } else {
            0
        };
        let iter = crate::plan::host::client::list_ptrs(cargs.cast());
        let mut out_whens = Vec::with_capacity(iter.len());
        for (i, w) in iter.enumerate() {
            let we = native_ast::when_expr(w.cast_const());
            let wr = native_ast::when_result(w.cast_const());
            let pg = if carg0 == 0 && i == 0 {
                let phexpr = jsonb::placeholdervar_phnullingrels_fields(crate::pg::node_ptr(we))?.cast::<PgNode>();
                if !phexpr.is_null() && pg_fields::tag(phexpr.cast_const()) == TAG_CONST {
                    let ci = pg_fields::const_info(phexpr.cast_const());
                    (ci as u32) == BOOLOID && (ci >> 32) == 0 && (ast::const_value(phexpr.cast())? & 0xff) != 0
                } else {
                    false
                }
            } else {
                false
            };
            vs.truth = carg0 == 0;
            vs.guarded = fl.guarded || carg0 != 0 || i > 0;
            let nwe = vars_step(we, vs)?;
            vs.truth = false;
            vs.guarded = if pg { fl.guarded } else { true };
            let nwr = vars_step(wr, vs)?;
            out_whens.push(ast::make_case_when(nwe, nwr)?);
        }
        vs.truth = false;
        vs.guarded = true;
        let cdef = if cdef0 != 0 { vars_step(cdef0, vs)? } else { 0 };
        vs.truth = old_t;
        vs.guarded = old_g;
        let wlist = pg_nonempty_slice(&out_whens)?;
        let node = ast::make_case(ctc & 0xffff_ffff, ctc >> 32, wlist, cdef, carg)?;
        Ok(JqNodeId((node) as usize as u64))
    }
    fn mutate_coalesce(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState =
            self.vs.as_deref_mut().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let args = crate::pg::u64_ptr::<PgList>(native_ast::coalesce_args(n.0 as *const _));
        let cty = native_ast::coalesce_type(n.0 as *const _);
        let ccoll = native_ast::collation(n.0 as *const _)?;
        let iter = crate::plan::host::client::list_ptrs(args.cast());
        let mut out_args = Vec::with_capacity(iter.len());
        for (i, a) in iter.enumerate() {
            vs.truth = false;
            vs.guarded = fl.guarded || i > 0;
            out_args.push(vars_step(u64_p(a), vs)?);
        }
        vs.truth = old_t;
        vs.guarded = old_g;
        let alist = if out_args.is_empty() { 0 } else { pg_node_list(&out_args, false)? };
        Ok(JqNodeId(u64_p(ast::make_coalesce(cty, alist, ccoll)?)))
    }
    fn mutate_children(&mut self, n: JqNodeId, child_truth: bool, guarded: bool) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState =
            self.vs.as_deref_mut().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        let (wt, wg) = (vs.truth, vs.guarded);
        vs.truth = child_truth;
        vs.guarded = guarded;
        let res = ast::mutate_vars_state(crate::pg::node_ptr(n.0), (vs as *mut VarsState).cast())?;
        vs.truth = wt;
        vs.guarded = wg;
        Ok(JqNodeId(u64_p(res)))
    }
    fn copy_node(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(native_ast::copy(n.0 as *const _)?))
    }
    fn null_test_folded(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(null_test_folded(self.rel, crate::pg::node_ptr(n.0))?))
    }
}
pub fn vars_step(n: u64, vs: &mut VarsState) -> Result<u64, SiftError> {
    let fl = JqVarsFlags {
        values: vs.values,
        truth: vs.truth,
        presence: vs.presence,
        guarded: vs.guarded,
        has_member: vs.has_member(),
    };
    let rel = vs.rel;
    let mut host = S1JqHost { rel, vs: Some(vs) };
    Ok(jq_vars_step(&mut host, JqNodeId(n), fl)?.0)
}
pub fn collect_vatt_tree(root: NodeOpt<'_>, out: &mut Vec<i32>) -> Result<(), SiftError> {
    if root.is_none() {
        return Ok(());
    }
    let mut stack = vec![root.as_ptr()];
    while let Some(n) = stack.pop() {
        if pg_fields::tag(n as *const _) == TAG_VAR {
            let att = ((pg_fields::var_info(n as *const _) >> 16) & 0xffff) as i16 as i32;
            if att >= SIFT_AGG_JLEAF_VATT {
                out.push(att);
            }
        }
        for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
            stack.push(crate::pg::node_ptr(ch));
        }
    }
    Ok(())
}
pub fn json_payload_member(
    payload: &[u8],
    keys: PgListRef<'_, Node>,
    cx: PgRef<'_, PgNode>,
) -> Result<Option<(*const c_char, u32)>, SiftError> {
    let cx_p = cx.as_ptr();
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext` and `jb` has at least `payload.len()` bytes.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast()) };
    let mut jb = crate::plan::host::pg::context_alloc(cx_p, (payload.len() as u64).max(1))?;
    let mut jlen = payload.len() as u64;
    // SAFETY: `jb` was just allocated with at least `payload.len()` bytes.
    unsafe { sift_pg_base::guard::copy_opt(payload.as_ptr(), jb.cast::<u8>(), payload.len()) };
    for key in keys.iter().flatten() {
        let step = jsonb::string_value(jb, key.as_ptr().cast())?;
        jb = step.0;
        jlen = u64_p(step.1);
        if jb.is_null() {
            return Ok(None);
        }
    }
    Ok(Some((jb.cast_const().cast(), jlen as u32)))
}
pub fn json_member(e: NodeOpt<'_>, as_text: bool) -> Result<Option<(*const PgNode, *const c_char)>, SiftError> {
    let Some((p, _)) = jq_run(u8::from(as_text), 0, ptr::null(), u64_p(e.as_ptr()))? else {
        return Ok(None);
    };
    let snode = crate::pg::node_ptr(make_pg_string(&p.keys[0])?);
    let key = crate::pg::u64_const::<c_char>(jsonb::jsonb_string_value(snode)?);
    Ok(Some((crate::pg::u64_const::<PgNode>(p.doc.0), key)))
}
pub fn doc_chain(e: *const PgNode) -> Result<(*const PgNode, *mut PgNode), SiftError> {
    let Some((p, _)) = jq_run(2, 0, ptr::null(), u64_p(e))? else {
        return Ok((ptr::null(), ptr::null_mut()));
    };
    Ok((crate::pg::u64_const::<PgNode>(p.doc.0), crate::pg::node_ptr(keys_to_pg_list(&p.keys)?)))
}
/// The document column that a chain of accessors reads, and the keys of the chain.
pub fn document_keys<'a>(expr: PgRef<'a, Node>) -> Result<Option<(PgRef<'a, Var>, Vec<String>)>, SiftError> {
    let Some((found, _)) = jq_run(2, 0, ptr::null(), u64_p(expr.as_ptr()))? else { return Ok(None) };
    // SAFETY: the document is a part of the expression.
    let document = unsafe { PgRef::<Node>::from_raw(crate::pg::u64_const(found.doc.0)) };
    let keys = found.keys.iter().map(|key| String::from_utf8_lossy(key).into_owned()).collect();
    Ok(document.and_then(PgRef::cast).map(|column| (column, keys)))
}
pub fn json_qual(rel: *const PgNode, clause: *const PgNode) -> Result<*mut PgNode, SiftError> {
    let Some((p, _)) = jq_run(3, 0, rel, u64_p(clause))? else {
        return Ok(ptr::null_mut());
    };
    let nodes = [
        make_pg_int(if p.kind == 1 { JQ_EXISTS } else { JQ_TYPE })?,
        make_pg_int(i64::from(p.att))?,
        make_pg_string(&p.keys[0])?,
        make_pg_int(i64::from(p.mask as i32))?,
    ];
    Ok(crate::pg::node_ptr(pg_node_list(&nodes, false)?))
}
pub fn bind_json_column(mode: u8, rel: *const PgNode, e: *const PgNode) -> Result<Option<CSiftAggCol>, SiftError> {
    Ok(jq_run(mode, 0, rel, u64_p(e))?.map(|(_, col)| col))
}
pub fn json_map_member(rel: *const PgNode, e: *const PgNode) -> Result<Option<(CSiftAggCol, *mut PgNode)>, SiftError> {
    let fl = ((jsonb::features(rel)?.0 >> 32) & 3) as u8;
    if let Some((p, col)) = jq_run(7, fl, rel, u64_p(e))? {
        let mut pl = crate::pg::node_ptr(keys_to_pg_list(&p.keys)?);
        if p.kind == 4 {
            let c = crate::pg::node_ptr(pg_make_const(INT8OID, p.num_val as u64, -1, 8, false, true, 0, false)?);
            pl = ast::append(pl, c)?;
        }
        return Ok(Some((col, pl)));
    }
    Ok(None)
}
fn json_vars_with(
    rel: *const PgNode,
    e: NodeOpt<'_>,
    values: bool,
    truth: bool,
    member_fn: u64,
    member_rs: Option<fn(NodeOpt<'_>, NodeOpt<'_>) -> Result<(i32, u32), SiftError>>,
    member_arg: u64,
    member_plan: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let e_u = u64_p(e.as_ptr());
    if e.is_none() || !expr_has_jsonb(e_u)? {
        return Ok(crate::pg::node_ptr(native_ast::copy(e.as_ptr())?));
    }
    let mut vs = VarsState {
        rel,
        values,
        truth,
        presence: false,
        guarded: false,
        member_fn,
        member_rs,
        member_arg,
        member_plan,
        unguarded_members: 0,
    };
    let out = vars_step(e_u, &mut vs)?;
    if vs.unguarded_members != 0 {
        let _ = ast::bms_free(crate::pg::node_ptr(vs.unguarded_members))?;
    }
    Ok(crate::pg::node_ptr(out))
}
pub fn json_vars(
    rel: NodeOpt<'_>,
    e: NodeOpt<'_>,
    values: bool,
    truth: bool,
    member: NodeOpt<'_>,
    arg: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    json_vars_with(rel.as_ptr(), e, values, truth, u64_p(member.as_ptr()), None, u64_p(arg.as_ptr()), ptr::null_mut())
}
pub fn json_vars_rs(
    rel: *const PgNode,
    e: NodeOpt<'_>,
    values: bool,
    truth: bool,
    member: fn(NodeOpt<'_>, NodeOpt<'_>) -> Result<(i32, u32), SiftError>,
    plan: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    json_vars_with(rel, e, values, truth, 0, Some(member), 0, plan.as_ptr())
}
pub fn json_type_col(rel: NodeOpt<'_>, v: NodeOpt<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    let vatt = ((pg_fields::var_info(v.as_ptr()) >> 16) & 0xffff) as i16 as i32;
    let vt = pg_fields::var_type(v.as_ptr()) as u32;
    let sch = rel_leaves_schema(rel.as_ptr())?;
    let leaf = (vatt - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
    // SAFETY: `sch` is null or points to the live leaf schema for `rel`.
    if let Some(schema) = unsafe { sch.as_ref() }
        && let Some(col) = leaf_columns(schema).get(leaf as usize)
    {
        let att = i32::from(col.attno);
        let is_type = (vatt >= SIFT_AGG_JTYPE_VATT && vatt < SIFT_AGG_JTEXT_VATT)
            || (vatt >= SIFT_AGG_JPRES_VATT && vatt < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN);
        let is_int = vatt >= SIFT_AGG_JINT_VATT && vatt < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
        return Ok(Some(CSiftAggCol {
            attno: att,
            typid: vt,
            scale: 0,
            jleaf: leaf + 1,
            jmember: 0,
            jtype: is_type,
            jsonb_cast: false,
            jint: is_int,
            src: 0,
            dim: 0,
            slot: 0,
            derive: 0,
            collid: 0,
        }));
    }
    Ok(None)
}
pub fn json_type_clash(s: &CSiftAggSpec) -> Result<bool, SiftError> {
    // SAFETY: `s.pgexpr` and `s.vqual` are NIL or live PG lists on the live `CSiftAggSpec`.
    unsafe {
        let (mut vatts, pgl) = (Vec::new(), (s.pgexpr).cast::<PgList>());
        for item in sift_pg_base::pg::ast::list_iter_ptr::<PgList>(pgl.cast()) {
            let ints = pg_fields::nth(item.cast_const(), 1).cast::<PgList>();
            for va in sift_pg_base::pg::ast::list_iter_int(ints.cast()).skip(1).step_by(SIFT_AGG_PGX_INTS as usize) {
                if va >= SIFT_AGG_JLEAF_VATT {
                    vatts.push(va);
                }
            }
        }
        let vql = (s.vqual).cast::<PgList>();
        for q in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vql.cast()) {
            collect_vatt_tree(PgRef::from_raw(q), &mut vatts)?;
        }
        Ok(jsonb_spec_type_clash(s, &vatts))
    }
}
pub fn json_text_unambiguous(s: &CStr) -> bool {
    jsonb_text_unambiguous(s.to_bytes())
}
pub fn json_text_qual(rel: *const PgNode, op: *const PgNode) -> Result<*mut PgNode, SiftError> {
    let Some((p, _)) = jq_run(8, 0, rel, u64_p(op))? else {
        return Ok(ptr::null_mut());
    };
    let coll = pg_fields::op_collation(op);
    let (_, _, index_v) = s1_special_vars()?;
    let v = ast::make_var(u64::from(index_v), u64::from(TEXTOID), coll, i64::from(SIFT_AGG_JTEXT_VATT + p.leaf), -1)?;
    let rhs = crate::pg::node_ptr(native_ast::copy(p.aux.0 as *const _)?);
    let cp = native_ast::copy(op)?;
    Ok(crate::pg::node_ptr(jsonb::set_opexpr_args(cp, ast::list2(v, rhs)?)?))
}
pub fn json_append_scankeys(
    jsonqual: *mut PgList,
    reloid: u32,
    is_table: bool,
    keys: NodeOpt<'_>,
    nkeys: &mut c_int,
) -> Result<(), SiftError> {
    if jsonqual.is_null() {
        return Ok(());
    }
    for i in 0..(pg_fields::length(jsonqual.cast_const()) as i64) {
        let q = pg_fields::nth(jsonqual.cast_const(), i);
        let _ =
            jsonb::append_json_scan_key(q, u64::from(reloid), u64::from(is_table), keys, (nkeys as *mut c_int).cast())?;
    }
    Ok(())
}
pub fn json_vars_mutate_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let vs = &mut *crate::pg::u64_ptr::<VarsState>(r.input);
        let (old_t, old_g) = (vs.truth, vs.guarded);
        if r.mode >= 0 {
            vs.truth = (r.mode & 1) != 0;
            vs.guarded = (r.mode & 2) != 0;
        }
        let res = vars_step(r.subject, vs);
        if r.mode >= 0 {
            vs.truth = old_t;
            vs.guarded = old_g;
        }
        r.out[0] = res?;
    }
    Ok(())
}
pub fn json_presence(rel: *const PgNode, clause: *const PgNode) -> Result<c_int, SiftError> {
    Ok(jq_run(4, 0, rel, u64_p(clause))?.map_or(0, |(p, _)| p.vatt))
}
pub fn values_exact(rel: *const PgNode) -> Result<bool, SiftError> {
    Ok(jsonb::features(rel)?.1 != 0)
}
