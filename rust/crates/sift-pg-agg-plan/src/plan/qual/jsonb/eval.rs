use super::*;
use crate::hooks::pg_fields;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::host::PgMakeConstArgs;
use crate::plan::s1::qual::jsonb;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[inline]
fn pg_nonempty_slice(items: &[u64]) -> Result<u64, SiftError> {
    if items.is_empty() {
        Ok(0)
    } else {
        pg_node_list(items, false)
    }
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
        let not_arg = if is_booltest {
            ptr::null_mut::<PgNode>()
        } else {
            (jsonb::is_not(n.0 as usize as *mut PgNode)?).cast()
        };
        let (bt_type, child0) = if is_booltest {
            let bt = ast::booleantest_arg_fields(n.0 as usize as *mut PgNode)?;
            (bt.0 as u8, bt.1)
        } else {
            (0, (not_arg) as usize as u64)
        };
        let is_truth_container = tag == TAG_LIST
            || (tag == TAG_BOOLEXPR
                && matches!(native_ast::bool_kind(n.0 as *const _), AND_EXPR | OR_EXPR));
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
        let vs = self.vs.as_ref().expect("vs");
        let mv = jsonb::jsonb_u2p(vs.member_fn, vs.member_arg, n.0 as usize as *mut PgNode)?;
        let va = mv.0 as i64 as i32;
        Ok((va != 0).then_some((va, mv.1 as u32)))
    }
    fn has_unguarded_member(&mut self, id: i32) -> Result<bool, SiftError> {
        let vs = self.vs.as_ref().expect("vs");
        Ok(ast::member(vs.unguarded_members, i64::from(id))? != 0)
    }
    fn mark_unguarded_member(&mut self, id: i32) -> Result<(), SiftError> {
        let vs = self.vs.as_mut().expect("vs");
        vs.unguarded_members =
            (ast::bms_add_member(vs.unguarded_members as usize as *mut PgNode, i64::from(id))?)
                as usize as u64;
        Ok(())
    }
    fn make_var(&mut self, vatt: i32, typid: u32, orig: JqNodeId) -> Result<JqNodeId, SiftError> {
        let relid = jsonb::features(self.rel)?.0 & 0xffff_ffff;
        let coll = native_ast::collation(orig.0 as *const _)?;
        Ok(JqNodeId(ast::make_var(
            relid,
            u64::from(typid),
            coll,
            i64::from(vatt),
            -1,
        )?))
    }
    fn unhandled_map_cast(&mut self, n: JqNodeId) -> Result<bool, SiftError> {
        let arg = jsonb::jsonb_list_ptr(n.0 as usize as *mut PgNode)?;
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
            let store = unsafe { (*(*sch).cols.add((col.jleaf - 1) as usize)).store };
            return Ok(store != SIFT_COLS_STR);
        }
        Ok(false)
    }
    fn copy_node(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(native_ast::copy(n.0 as *const _)?))
    }
    fn null_test_folded(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(null_test_folded(
            self.rel,
            n.0 as usize as *mut PgNode,
        )?))
    }
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let cp = native_ast::copy(n.0 as *const _)? as usize as *mut PgNode;
        Ok(JqNodeId((ast::negate(cp)?) as usize as u64))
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
        let vs = self.vs.as_ref().expect("vs");
        let ri = jsonb::features(self.rel)?;
        let relid = ri.0 & 0xffff_ffff;
        let pres = if empty {
            if !use_member
                && ((ri.0 >> 32) & 1) == 0
                && (ri.2 & 1) != 0
                && doc_of(self.rel, doc.0)?.is_some()
            {
                pg_make_const(PgMakeConstArgs {
                    ty: BOOLOID,
                    val: u64::from(kind == 2),
                    typmod: -1,
                    len: 1,
                    isnull: false,
                    byval: true,
                    collid: 0,
                    num_from_i64: false,
                })?
            } else {
                0
            }
        } else {
            let mut tests = Vec::new();
            let mut ok = true;
            for k in keys {
                let kc = pg_make_const(PgMakeConstArgs {
                    ty: TEXTOID,
                    val: cstring_text_datum(k)?,
                    typmod: -1,
                    len: -1,
                    isnull: false,
                    byval: false,
                    collid: DEFAULT_COLLATION_OID,
                    num_from_i64: false,
                })? as usize as *mut PgNode;
                let f = ast::make_function(
                    u64::from(F_JSONB_EXISTS),
                    u64::from(BOOLOID),
                    ast::list2(doc.0, kc)?,
                )?[0];
                let (va, ty) = if use_member {
                    let mv =
                        jsonb::jsonb_u2p(vs.member_fn, vs.member_arg, f as usize as *mut PgNode)?;
                    (mv.0 as i64 as i32, mv.1 as u32)
                } else {
                    let va = jq_run(4, 0, self.rel, f)?.map_or(0, |(p, _)| p.vatt);
                    (va, BOOLOID)
                };
                if va == 0 || ty != BOOLOID {
                    ok = false;
                    break;
                }
                tests.push(ast::make_var(
                    relid,
                    u64::from(BOOLOID),
                    0,
                    i64::from(va),
                    -1,
                )?);
            }
            if !ok || tests.is_empty() {
                0
            } else if tests.len() == 1 {
                tests[0]
            } else {
                let tl = pg_node_list(&tests, false)? as usize as *mut PgList;
                if kind == 1 {
                    ast::make_or(tl.cast())?
                } else {
                    native_ast::explicit(tl.cast_const())?
                }
            }
        };
        let is_const = pres != 0 && pg_fields::tag(pres as *const _) == TAG_CONST;
        let const_true = is_const && (ast::const_value(pres as usize as *mut PgNode)? & 0xff) != 0;
        Ok((JqNodeId(pres), is_const, const_true))
    }
    fn build_presence_act(
        &mut self,
        act: u8,
        pres: JqNodeId,
        doc: JqNodeId,
    ) -> Result<JqNodeId, SiftError> {
        let out = match act {
            1 => pres.0,
            2 | 3 => pg_make_const(PgMakeConstArgs {
                ty: BOOLOID,
                val: u64::from(act == 3),
                typmod: -1,
                len: 1,
                isnull: false,
                byval: true,
                collid: 0,
                num_from_i64: false,
            })?,
            4 | 5 => ast::make_boolean_test(
                native_ast::copy(doc.0 as *const _)?,
                if act == 4 {
                    IS_NULL_TEST
                } else {
                    IS_NOT_NULL_TEST
                },
            )?[0],
            6 => {
                let nt = ast::make_boolean_test(native_ast::copy(doc.0 as *const _)?, IS_NULL_TEST)?
                    [0] as usize as *mut PgNode;
                ast::make_or(ast::list2(pres.0, nt)?)?
            }
            _ => {
                let notp = ast::make_not(pres.0 as usize as *mut PgNode)?.cast::<PgNode>();
                let nt =
                    ast::make_boolean_test(native_ast::copy(doc.0 as *const _)?, IS_NOT_NULL_TEST)?
                        [0] as usize as *mut PgNode;
                native_ast::conjunction(notp.cast_const(), nt.cast_const())?
            }
        };
        Ok(JqNodeId(out))
    }
    fn try_contains(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let tests = contains_quals(self.rel, n.0)? as usize as *mut PgList;
        if !tests.is_null() {
            return Ok(JqNodeId(native_ast::explicit(tests.cast_const())?));
        }
        Ok(JqNodeId(map_contains(
            self.vs.as_ref().expect("vs"),
            n.0 as usize as *mut PgNode,
        )?))
    }
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let carg0 = native_ast::case_arg(n.0 as *const _);
        let cargs = native_ast::case_arms(n.0 as *const _) as usize as *mut PgList;
        let cdef0 = native_ast::case_default(n.0 as *const _);
        let ctc = native_ast::case_type(n.0 as *const _);
        let carg = if carg0 != 0 {
            vs.truth = false;
            vs.guarded = fl.guarded;
            vars_step(carg0, vs)?
        } else {
            0
        };
        let nw = pg_fields::length(cargs.cast_const()) as i64;
        let mut out_whens = Vec::with_capacity(nw as usize);
        for i in 0..nw {
            let w = pg_fields::nth(cargs.cast_const(), i).cast::<PgNode>();
            let we = native_ast::when_expr(w.cast_const());
            let wr = native_ast::when_result(w.cast_const());
            let pg = if carg0 == 0 && i == 0 {
                let phexpr =
                    jsonb::placeholdervar_phnullingrels_fields(we as usize as *mut PgNode)?
                        .cast::<PgNode>();
                if !phexpr.is_null() && pg_fields::tag(phexpr.cast_const()) == TAG_CONST {
                    let ci = pg_fields::const_info(phexpr.cast_const());
                    (ci as u32) == BOOLOID
                        && (ci >> 32) == 0
                        && (ast::const_value(phexpr.cast())? & 0xff) != 0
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
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let args = native_ast::coalesce_args(n.0 as *const _) as usize as *mut PgList;
        let cty = native_ast::coalesce_type(n.0 as *const _);
        let ccoll = native_ast::collation(n.0 as *const _)?;
        let na = pg_fields::length(args.cast_const()) as i64;
        let mut out_args = Vec::with_capacity(na as usize);
        for i in 0..na {
            vs.truth = false;
            vs.guarded = fl.guarded || i > 0;
            out_args.push(vars_step(native_ast::nth(args.cast_const(), i), vs)?);
        }
        vs.truth = old_t;
        vs.guarded = old_g;
        let alist = if out_args.is_empty() {
            0
        } else {
            pg_node_list(&out_args, false)?
        };
        Ok(JqNodeId(u64_p(ast::make_coalesce(cty, alist, ccoll)?)))
    }
    fn mutate_children(
        &mut self,
        n: JqNodeId,
        child_truth: bool,
        guarded: bool,
    ) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (wt, wg) = (vs.truth, vs.guarded);
        vs.truth = child_truth;
        vs.guarded = guarded;
        let res =
            ast::mutate_vars_state(n.0 as usize as *mut PgNode, (vs as *mut VarsState).cast())?;
        vs.truth = wt;
        vs.guarded = wg;
        Ok(JqNodeId(u64_p(res)))
    }
}
pub fn vars_step(n: u64, vs: &mut VarsState) -> Result<u64, SiftError> {
    let fl = JqVarsFlags {
        values: vs.values,
        truth: vs.truth,
        presence: vs.presence,
        guarded: vs.guarded,
        has_member: vs.member_fn != 0,
    };
    let rel = vs.rel;
    let mut host = S1JqHost { rel, vs: Some(vs) };
    Ok(jq_vars_step(&mut host, JqNodeId(n), fl)?.0)
}
pub fn collect_vatt_tree(root: *mut PgNode, out: &mut Vec<i32>) -> Result<(), SiftError> {
    if root.is_null() {
        return Ok(());
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_fields::tag(n as *const _) == TAG_VAR {
            let att = ((pg_fields::var_info(n as *const _) >> 16) & 0xffff) as i16 as i32;
            if att >= SIFT_AGG_JLEAF_VATT {
                out.push(att);
            }
        }
        for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
            stack.push(ch as usize as *mut PgNode);
        }
    }
    Ok(())
}
pub fn contains_quals_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = contains_quals(r.subject, r.input)?;
    Ok(())
}
pub fn json_payload_member_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (payload, len, keys, cx) = (
            r.subject as usize as *mut PgNode,
            r.input,
            r.context as usize as *mut PgList,
            r.target as usize as *mut PgNode,
        );
        let old = crate::plan::host::pg::switch(cx);
        let mut jb = crate::plan::host::pg::context_alloc(cx, len.max(1))?;
        let mut jlen = len;
        ptr::copy_nonoverlapping(payload.cast::<u8>(), jb.cast::<u8>(), len as usize);
        let nk = pg_fields::length(keys.cast_const()) as i64;
        for i in 0..nk {
            let step = jsonb::string_value(jb, pg_fields::nth(keys.cast_const(), i))?;
            jb = step.0;
            jlen = u64_p(step.1);
            if jb.is_null() {
                break;
            }
        }
        let _ = crate::plan::host::pg::switch(old);
        r.out[0] = u64::from(!jb.is_null());
        r.out[1] = u64_p(jb);
        r.out[2] = jlen;
    }
    Ok(())
}
pub fn rel_leaves_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64_p(rel_leaves_schema(r.subject)?.cast_mut().cast::<c_void>());
    Ok(())
}
pub fn json_doc_att_entry(r: &mut S1Io) -> Result<(), SiftError> {
    if let Some(att) = doc_of(r.subject, r.input)? {
        r.out[0] = 1;
        r.out[1] = att as u32 as u64;
    }
    Ok(())
}
pub fn expr_has_jsonb_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(expr_has_jsonb(r.subject)?);
    Ok(())
}
pub fn json_member_entry(r: &mut S1Io) -> Result<(), SiftError> {
    if let Some((p, _)) = jq_run(u8::from(r.mode != 0), 0, 0, r.subject)? {
        let snode = make_pg_string(&p.keys[0])? as usize as *mut PgNode;
        r.out[0] = 1;
        r.out[1] = p.doc.0;
        r.out[2] = jsonb::jsonb_string_value(snode)?;
    }
    Ok(())
}
pub fn doc_chain_entry(r: &mut S1Io) -> Result<(), SiftError> {
    if let Some((p, _)) = jq_run(2, 0, 0, r.subject)? {
        r.out[0] = p.doc.0;
        r.out[1] = keys_to_pg_list(&p.keys)?;
    }
    Ok(())
}
pub fn json_qual_entry(r: &mut S1Io) -> Result<(), SiftError> {
    if let Some((p, _)) = jq_run(3, 0, r.subject, r.input)? {
        let nodes = [
            make_pg_int(if p.kind == 1 { JQ_EXISTS } else { JQ_TYPE })?,
            make_pg_int(i64::from(p.att))?,
            make_pg_string(&p.keys[0])?,
            make_pg_int(i64::from(p.mask as i32))?,
        ];
        r.out[0] = pg_node_list(&nodes, false)?;
    }
    Ok(())
}
pub fn json_presence_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = jq_run(4, 0, r.subject, r.input)?.map_or(0, |(p, _)| p.vatt as i64 as u64);
    Ok(())
}
pub fn values_exact_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(jsonb::features(r.subject)?.1 != 0);
    Ok(())
}
fn bind_json_column(mode: u8, r: &mut S1Io) -> Result<(), SiftError> {
    if let Some((_, col)) = jq_run(mode, 0, r.subject, r.input)? {
        unsafe { *(r.context as usize as *mut CSiftAggCol) = col };
        r.out[0] = 1;
    }
    Ok(())
}
pub fn json_group_entry(r: &mut S1Io) -> Result<(), SiftError> {
    bind_json_column(5, r)
}
pub fn json_read_entry(r: &mut S1Io) -> Result<(), SiftError> {
    bind_json_column(6, r)
}
pub fn json_map_member_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let fl = ((jsonb::features(r.subject)?.0 >> 32) & 3) as u8;
        if let Some((p, col)) = jq_run(7, fl, r.subject, r.input)? {
            let mut pl = keys_to_pg_list(&p.keys)? as usize as *mut PgNode;
            if p.kind == 4 {
                let c = pg_make_const(PgMakeConstArgs {
                    ty: INT8OID,
                    val: p.num_val as u64,
                    typmod: -1,
                    len: 8,
                    isnull: false,
                    byval: true,
                    collid: 0,
                    num_from_i64: false,
                })? as usize as *mut PgNode;
                pl = ast::append(pl, c)?;
            }
            *(r.context as usize as *mut CSiftAggCol) = col;
            r.out[0] = 1;
            r.out[1] = u64_p(pl);
        }
    }
    Ok(())
}
pub fn json_vars_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (rel, e, mfn, marg) = (r.subject, r.input, r.context, r.target);
    if e == 0 || !expr_has_jsonb(e)? {
        r.out[0] = native_ast::copy(e as *const _)?;
        return Ok(());
    }
    let mut vs = VarsState {
        rel,
        values: (r.mode & 1) != 0,
        truth: (r.mode & 2) != 0,
        presence: false,
        guarded: false,
        member_fn: mfn,
        member_arg: marg,
        unguarded_members: 0,
    };
    let out = vars_step(e, &mut vs)?;
    if vs.unguarded_members != 0 {
        let _ = ast::bms_free(vs.unguarded_members as usize as *mut PgNode)?;
    }
    r.out[0] = out;
    Ok(())
}
pub fn json_type_col_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (rel, v, out_ptr) = (
            r.subject,
            r.input as usize as *mut PgNode,
            r.context as usize as *mut PgNode,
        );
        let vatt = ((pg_fields::var_info(v.cast_const()) >> 16) & 0xffff) as i16 as i32;
        let vt = pg_fields::var_type(v.cast_const()) as u32;
        let sch = rel_leaves_schema(rel)?;
        let leaf = (vatt - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
        if !sch.is_null() && leaf >= 0 && leaf < (*sch).ncols {
            let att = i32::from((*(*sch).cols.add(leaf as usize)).attno);
            let is_type = (vatt >= SIFT_AGG_JTYPE_VATT && vatt < SIFT_AGG_JTEXT_VATT)
                || (vatt >= SIFT_AGG_JPRES_VATT
                    && vatt < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN);
            let is_int =
                vatt >= SIFT_AGG_JINT_VATT && vatt < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
            *out_ptr.cast::<CSiftAggCol>() = CSiftAggCol {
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
            };
            r.out[0] = 1;
        }
    }
    Ok(())
}
pub fn json_type_clash_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let s = &*(r.subject as usize as *const CSiftAggSpec);
        let (mut vatts, pgl) = (Vec::new(), (s.pgexpr).cast::<PgList>());
        for i in 0..(pg_fields::length(pgl.cast_const()) as i64) {
            let ints =
                pg_fields::nth((pg_fields::nth(pgl.cast_const(), i)).cast(), 1).cast::<PgList>();
            let ilen = pg_fields::length(ints.cast_const()) as i64;
            let mut at = 1i64;
            while at < ilen {
                let va = ast::list_int(ints.cast(), at)? as i32;
                if va >= SIFT_AGG_JLEAF_VATT {
                    vatts.push(va);
                }
                at += SIFT_AGG_PGX_INTS;
            }
        }
        let vql = (s.vqual).cast::<PgList>();
        for i in 0..(pg_fields::length(vql.cast_const()) as i64) {
            collect_vatt_tree(pg_fields::nth(vql.cast_const(), i), &mut vatts)?;
        }
        r.out[0] = u64::from(jsonb_spec_type_clash(s, &vatts));
    }
    Ok(())
}
pub fn json_text_unambiguous_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let p = r.subject as usize as *const c_char;
        r.out[0] = u64::from(if p.is_null() {
            false
        } else {
            jsonb_text_unambiguous(CStr::from_ptr(p).to_bytes())
        });
    }
    Ok(())
}
pub fn json_text_qual_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (rel, op) = (r.subject, r.input as usize as *mut PgNode);
    if let Some((p, _)) = jq_run(8, 0, rel, u64_p(op))? {
        let coll = pg_fields::op_collation(op.cast_const());
        let (_, _, index_v) = s1_special_vars()?;
        let v = ast::make_var(
            u64::from(index_v),
            u64::from(TEXTOID),
            coll,
            i64::from(SIFT_AGG_JTEXT_VATT + p.leaf),
            -1,
        )?;
        let rhs = native_ast::copy(p.aux.0 as *const _)? as usize as *mut PgNode;
        let cp = native_ast::copy(op.cast_const())?;
        r.out[0] = jsonb::set_opexpr_args(cp, ast::list2(v, rhs)?)?;
    }
    Ok(())
}
pub fn json_append_scankeys_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (jsonqual, reloid, keys, nkeys_ptr) = (
        r.subject as usize as *mut PgList,
        r.input,
        r.context as usize as *mut PgNode,
        r.target as usize as *mut PgNode,
    );
    if jsonqual.is_null() {
        return Ok(());
    }
    let is_table = r.mode != 0;
    let n = pg_fields::length(jsonqual.cast_const()) as i64;
    for i in 0..n {
        let q = pg_fields::nth(jsonqual.cast_const(), i);
        let _ = jsonb::append_json_scan_key(q, reloid, u64::from(is_table), keys, nkeys_ptr)?;
    }
    Ok(())
}
pub fn json_vars_mutate_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let vs = &mut *(r.input as usize as *mut VarsState);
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
