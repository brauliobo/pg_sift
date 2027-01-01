use super::*;
use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::qual::jsonb;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::with_current;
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
impl JqVarsHost for S1JqHost<'_, '_> {
    fn mut_info(&mut self, n: JqNodeId) -> Result<JqMutNodeInfo, SiftError> {
        let tag = pg_fields::tag(n.0 as *const _);
        let is_booltest = tag == TAG_BOOLTEST;
        let not_arg = if is_booltest {
            ptr::null_mut::<PgNode>()
        } else {
            (jsonb::is_not(unsafe { PgRef::from_raw(crate::pg::node_ptr(n.0)) })?).as_ptr().cast()
        };
        let (bt_type, child0) = if is_booltest {
            let bt = ast::booleantest_arg_fields(unsafe { PgRef::from_raw(crate::pg::node_ptr(n.0)) })?;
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
        let (va, ty) = vs.resolve_member(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(
            &crate::pg::node_ptr(n.0),
        )))?;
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
        let arg = jsonb::jsonb_list_ptr(unsafe { PgRef::from_raw(crate::pg::node_ptr(n.0)) })?;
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
            let store = leaf_columns(sch.ok_or_else(|| SiftError::invariant("missing document schema"))?)
                [(col.jleaf - 1) as usize]
                .store;
            return Ok(store != SIFT_COLS_STR);
        }
        Ok(false)
    }
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let cp = crate::pg::node_ptr(native_ast::copy(n.0 as *const _)?);
        Ok(JqNodeId(ast::negate(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&cp)))?.as_ptr()
            as usize as u64))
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
        let ri = jsonb::features(self.rel)?;
        let relid = ri.0 & 0xffff_ffff;
        let pres = if empty {
            if !use_member
                && ((ri.0 >> 32) & 1) == 0
                && (ri.2 & 1) != 0
                && doc_of(
                    self.rel,
                    crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(doc.0))),
                )?
                .is_some()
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
                let f = ast::make_function(u64::from(F_JSONB_EXISTS), u64::from(BOOLOID), unsafe {
                    PgRef::from_raw(with_current(|memory| {
                        ast::list2(memory, doc.0, PgRef::from_raw(kc)).map(|node| node.as_ptr())
                    })?)
                })?;
                let member = if use_member {
                    self.member_vatt(JqNodeId(f))?
                } else {
                    jq_run(4, 0, self.rel, f)?.map(|(p, _)| (p.vatt, BOOLOID))
                };
                let Some((va, BOOLOID)) = member.filter(|(va, _)| *va != 0) else {
                    ok = false;
                    break;
                };
                tests.push(ast::make_var(relid, u64::from(BOOLOID), 0, i64::from(va), -1)?);
            }
            if !ok || tests.is_empty() {
                0
            } else if tests.len() == 1 {
                tests[0]
            } else {
                let tl = crate::pg::u64_ptr::<PgList>(pg_node_list(&tests, false)?);
                if kind == 1 {
                    ast::make_or(unsafe { PgRef::from_raw(tl.cast()) })?
                } else {
                    native_ast::explicit(tl.cast_const())?
                }
            }
        };
        let is_const = pres != 0 && pg_fields::tag(pres as *const _) == TAG_CONST;
        let const_true =
            is_const && (ast::const_value(unsafe { PgRef::from_raw(crate::pg::node_ptr(pres)) })? & 0xff) != 0;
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
                ast::make_or(unsafe {
                    PgRef::from_raw(with_current(|memory| {
                        ast::list2(memory, pres.0, PgRef::from_raw(nt)).map(|node| node.as_ptr())
                    })?)
                })?
            }
            _ => {
                let raw = crate::pg::node_ptr(pres.0);
                let notp = ast::make_not(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&raw)))?;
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
        let tests =
            contains_quals(self.rel, crate::pg::planner_node(&crate::pg::node_ptr(n.0)))?.as_ptr().cast::<PgList>();
        if !tests.is_null() {
            return Ok(JqNodeId(native_ast::explicit(tests.cast_const())?));
        }
        Ok(JqNodeId(map_contains(
            self.vs.as_ref().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?,
            crate::pg::planner_node(&crate::pg::node_ptr(n.0)),
        )?))
    }
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState<'_> =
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
                let phexpr =
                    jsonb::placeholdervar_phnullingrels_fields(unsafe { PgRef::from_raw(crate::pg::node_ptr(we)) })?
                        .as_ptr()
                        .cast::<PgNode>();
                if !phexpr.is_null() && pg_fields::tag(phexpr.cast_const()) == TAG_CONST {
                    let ci = pg_fields::const_info(phexpr.cast_const());
                    (ci as u32) == BOOLOID
                        && (ci >> 32) == 0
                        && (ast::const_value(unsafe { PgRef::from_raw(phexpr.cast()) })? & 0xff) != 0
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
        let node = with_current(|memory| {
            ast::make_case(memory, ctc & 0xffff_ffff, ctc >> 32, wlist, cdef, carg).map(|node| node.as_ptr())
        })?;
        Ok(JqNodeId((node) as usize as u64))
    }
    fn mutate_coalesce(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState<'_> =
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
        Ok(JqNodeId(u64_p(with_current(|memory| {
            ast::make_coalesce(memory, cty, alist, ccoll).map(|node| node.as_ptr())
        })?)))
    }
    fn mutate_children(&mut self, n: JqNodeId, child_truth: bool, guarded: bool) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState<'_> =
            self.vs.as_deref_mut().ok_or_else(|| SiftError::invariant("missing jsonb vars state"))?;
        let (wt, wg) = (vs.truth, vs.guarded);
        vs.truth = child_truth;
        vs.guarded = guarded;
        let res = with_current(|memory| {
            ast::mutate_vars_state(memory, unsafe { PgRef::from_raw(crate::pg::node_ptr(n.0)) }, unsafe {
                PgRef::from_raw((vs as *mut VarsState<'_>).cast())
            })
            .map(|node| node.as_ptr())
        })?;
        vs.truth = wt;
        vs.guarded = wg;
        Ok(JqNodeId(u64_p(res)))
    }
    fn copy_node(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(native_ast::copy(n.0 as *const _)?))
    }
    fn null_test_folded(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(null_test_folded(self.rel, crate::pg::planner_node(&crate::pg::node_ptr(n.0)))?))
    }
}
pub fn vars_step(n: u64, vs: &mut VarsState<'_>) -> Result<u64, SiftError> {
    let fl = JqVarsFlags { values: vs.values, truth: vs.truth, presence: vs.presence, guarded: vs.guarded };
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
pub fn json_payload_member<'pg>(
    payload: &[u8],
    keys: PgListRef<'_, Node>,
    cx: PgRef<'pg, PgNode>,
) -> Result<Option<&'pg [u8]>, SiftError> {
    let cx_p = cx.as_ptr();
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext` and `jb` has at least `payload.len()` bytes.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast()) };
    let jb = crate::plan::host::pg::context_alloc(cx_p, (payload.len() as u64).max(1))?;

    // SAFETY: `jb` was just allocated with at least `payload.len()` bytes.
    unsafe { sift_pg_base::guard::copy_opt(payload.as_ptr(), jb.cast::<u8>(), payload.len()) };
    let mut value = unsafe { opt_slice(jb.cast(), payload.len()) };
    for key in keys.iter().flatten() {
        let Some(next) = jsonb::string_value(value, key)? else { return Ok(None) };
        value = next;
    }
    Ok(Some(value))
}
pub fn json_member(e: NodeOpt<'_>, as_text: bool) -> Result<Option<(NodeOpt<'_>, &'_ CStr)>, SiftError> {
    let Some((p, _)) = jq_run(u8::from(as_text), 0, None, u64_p(e.as_ptr()))? else {
        return Ok(None);
    };
    let snode = crate::pg::node_ptr(make_pg_string(&p.keys[0])?);
    let key = crate::pg::u64_const::<c_char>(jsonb::jsonb_string_value(unsafe { PgRef::from_raw(snode) })?);
    Ok(Some(unsafe { (PgRef::from_raw(crate::pg::u64_const(p.doc.0)), CStr::from_ptr(key)) }))
}
pub fn doc_chain(e: NodeOpt<'_>) -> Result<(NodeOpt<'_>, PgListRef<'_, Node>), SiftError> {
    let Some((p, _)) = jq_run(2, 0, None, u64_p(e.as_ptr()))? else {
        return Ok((None, PgListRef::NIL));
    };
    Ok(unsafe {
        (
            PgRef::from_raw(crate::pg::u64_const(p.doc.0)),
            PgListRef::from_raw(crate::pg::u64_ptr(keys_to_pg_list(&p.keys)?)),
        )
    })
}
/// The document column that a chain of accessors reads, and the keys of the chain.
pub fn document_keys<'a>(expr: PgRef<'a, Node>) -> Result<Option<(PgRef<'a, Var>, Vec<String>)>, SiftError> {
    let Some((found, _)) = jq_run(2, 0, None, u64_p(expr.as_ptr()))? else { return Ok(None) };
    // SAFETY: the document is a part of the expression.
    let document = unsafe { PgRef::<Node>::from_raw(crate::pg::u64_const(found.doc.0)) };
    let keys = found.keys.iter().map(|key| String::from_utf8_lossy(key).into_owned()).collect();
    Ok(document.and_then(PgRef::cast).map(|column| (column, keys)))
}
pub fn json_qual<'pg>(rel: Option<&CSiftAggRel>, clause: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let Some((p, _)) = jq_run(3, 0, rel, u64_p(clause.as_ptr()))? else {
        return Ok(None);
    };
    let nodes = [
        make_pg_int(if p.kind == 1 { JQ_EXISTS } else { JQ_TYPE })?,
        make_pg_int(i64::from(p.att))?,
        make_pg_string(&p.keys[0])?,
        make_pg_int(i64::from(p.mask as i32))?,
    ];
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(pg_node_list(&nodes, false)?)) })
}
pub fn bind_json_column(mode: u8, rel: Option<&CSiftAggRel>, e: NodeOpt<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    Ok(jq_run(mode, 0, rel, u64_p(e.as_ptr()))?.map(|(_, col)| col))
}
pub fn json_map_member<'pg>(
    rel: Option<&CSiftAggRel>,
    e: NodeOpt<'pg>,
) -> Result<Option<(CSiftAggCol, NodeOpt<'pg>)>, SiftError> {
    let fl = ((jsonb::features(rel)?.0 >> 32) & 3) as u8;
    if let Some((p, col)) = jq_run(7, fl, rel, u64_p(e.as_ptr()))? {
        let mut pl = crate::pg::node_ptr(keys_to_pg_list(&p.keys)?);
        if p.kind == 4 {
            let c = crate::pg::node_ptr(pg_make_const(INT8OID, p.num_val as u64, -1, 8, false, true, 0, false)?);
            pl = ast::append(pl, c)?;
        }
        return Ok(Some((col, unsafe { PgRef::from_raw(pl) })));
    }
    Ok(None)
}
pub fn json_vars<'pg>(
    rel: Option<&CSiftAggRel>,
    e: NodeOpt<'pg>,
    values: bool,
    truth: bool,
    plan: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let e_u = u64_p(e.as_ptr());
    if e.is_none() || !expr_has_jsonb(e_u)? {
        return Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(native_ast::copy(e.as_ptr())?)) });
    }
    let mut vs =
        VarsState { rel, values, truth, presence: false, guarded: false, member_plan: plan, unguarded_members: 0 };
    let out = vars_step(e_u, &mut vs)?;
    if vs.unguarded_members != 0 {
        let _ = ast::bms_free(unsafe { PgRef::from_raw(crate::pg::node_ptr(vs.unguarded_members)) })?;
    }
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(out)) })
}
pub fn json_type_col(rel: NodeOpt<'_>, v: NodeOpt<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    let vatt = ((pg_fields::var_info(v.as_ptr()) >> 16) & 0xffff) as i16 as i32;
    let vt = pg_fields::var_type(v.as_ptr()) as u32;
    let sch = rel_leaves_schema(unsafe { rel.as_ptr().cast::<CSiftAggRel>().as_ref() })?;
    let leaf = (vatt - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
    // SAFETY: `sch` is null or points to the live leaf schema for `rel`.
    if let Some(schema) = sch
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
pub fn json_text_qual<'pg>(rel: Option<&CSiftAggRel>, op: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let Some((p, _)) = jq_run(8, 0, rel, u64_p(op.as_ptr()))? else {
        return Ok(None);
    };
    let coll = pg_fields::op_collation(op.as_ptr());
    let (_, _, index_v) = s1_special_vars()?;
    let v = ast::make_var(u64::from(index_v), u64::from(TEXTOID), coll, i64::from(SIFT_AGG_JTEXT_VATT + p.leaf), -1)?;
    let rhs = crate::pg::node_ptr(native_ast::copy(p.aux.0 as *const _)?);
    let cp = native_ast::copy(op.as_ptr())?;
    Ok(unsafe {
        PgRef::from_raw(crate::pg::node_ptr(jsonb::set_opexpr_args(
            cp,
            PgRef::from_raw(with_current(|memory| {
                ast::list2(memory, v, PgRef::from_raw(rhs)).map(|node| node.as_ptr())
            })?),
        )?))
    })
}
pub fn json_append_scankeys(
    jsonqual: PgListRef<'_, Node>,
    reloid: u32,
    is_table: bool,
    keys: NodeOpt<'_>,
    nkeys: &mut c_int,
) -> Result<(), SiftError> {
    for clause in jsonqual.iter() {
        let q = clause.as_ptr().cast();
        let _ = jsonb::append_json_scan_key(
            unsafe { PgRef::from_raw(q) },
            u64::from(reloid),
            u64::from(is_table),
            keys,
            unsafe { PgRef::from_raw((nkeys as *mut c_int).cast()) },
        )?;
    }
    Ok(())
}
pub fn json_vars_mutate_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let vs = &mut *crate::pg::u64_ptr::<VarsState<'_>>(r.input);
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
pub fn json_presence(rel: Option<&CSiftAggRel>, clause: NodeOpt<'_>) -> Result<c_int, SiftError> {
    Ok(jq_run(4, 0, rel, u64_p(clause.as_ptr()))?.map_or(0, |(p, _)| p.vatt))
}
pub fn values_exact(rel: Option<&CSiftAggRel>) -> Result<bool, SiftError> {
    Ok(jsonb::features(rel)?.1 != 0)
}
