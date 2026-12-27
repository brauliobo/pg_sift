use super::*;
use crate::hooks::pg_fields;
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
            0
        } else {
            s1_ast_q(31, n.0, 0, 0, 0, 25)?[0]
        };
        let (bt_type, child0) = if is_booltest {
            let bt = s1_ast_q(7, n.0, 0, 0, 0, 0)?;
            (bt[0] as u8, bt[1])
        } else {
            (0, not_arg)
        };
        let is_truth_container = tag == TAG_LIST
            || (tag == TAG_BOOLEXPR
                && matches!(native_ast::bool_kind(n.0 as *const _), AND_EXPR | OR_EXPR));
        Ok(JqMutNodeInfo {
            is_booltest,
            bt_type,
            is_not: not_arg != 0,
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
        let mv = s1_ast_6(31, [vs.member_fn, vs.member_arg, n.0, 0, 0, 0], 27, 0)?;
        let va = mv[0] as i64 as i32;
        Ok((va != 0).then_some((va, mv[1] as u32)))
    }
    fn has_unguarded_member(&mut self, id: i32) -> Result<bool, SiftError> {
        let vs = self.vs.as_ref().expect("vs");
        Ok(s1_bms(0, vs.unguarded_members, 0, i64::from(id))? != 0)
    }
    fn mark_unguarded_member(&mut self, id: i32) -> Result<(), SiftError> {
        let vs = self.vs.as_mut().expect("vs");
        vs.unguarded_members = s1_bms(1, vs.unguarded_members, 0, i64::from(id))?;
        Ok(())
    }
    fn make_var(&mut self, vatt: i32, typid: u32, orig: JqNodeId) -> Result<JqNodeId, SiftError> {
        let relid = s1_ast_q(31, self.rel, 0, 0, 0, 1)?[0] & 0xffff_ffff;
        let coll = native_ast::collation(orig.0 as *const _)?;
        Ok(JqNodeId(
            s1_ast_6(
                101,
                [relid, u64::from(typid), coll, 0, 0, 0],
                i64::from(vatt),
                -1,
            )?[0],
        ))
    }
    fn unhandled_map_cast(&mut self, n: JqNodeId) -> Result<bool, SiftError> {
        let arg = s1_ast_q(31, n.0, 0, 0, 0, 31)?[0];
        if arg == 0 {
            return Ok(false);
        }
        let fl = ((s1_ast_q(31, self.rel, 0, 0, 0, 1)?[0] >> 32) & 3) as u8;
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
        Ok(JqNodeId(null_test_folded(self.rel, n.0)?))
    }
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let cp = native_ast::copy(n.0 as *const _)?;
        Ok(JqNodeId(pg_list_op(10, [cp, 2, 0, 0, 0, 0])?))
    }
    fn doc_nullable(&mut self, doc: JqNodeId) -> Result<bool, SiftError> {
        let vatt = ((pg_fields::var_info(doc.0 as *const _) >> 16) & 0xffff) as i16;
        Ok(s1_ast_6(31, [self.rel, 0, 0, 0, 0, 0], 23, i64::from(vatt))?[0] == 0)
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
        let ri = s1_ast_q(31, self.rel, 0, 0, 0, 1)?;
        let relid = ri[0] & 0xffff_ffff;
        let pres = if empty {
            if !use_member
                && ((ri[0] >> 32) & 1) == 0
                && (ri[2] & 1) != 0
                && doc_of(self.rel, doc.0)?.is_some()
            {
                pg_make_const(BOOLOID, u64::from(kind == 2), -1, 1, false, true, 0, false)?
            } else {
                0
            }
        } else {
            let mut tests = Vec::new();
            let mut ok = true;
            for k in keys {
                let kc = pg_make_const(
                    TEXTOID,
                    cstring_text_datum(k)?,
                    -1,
                    -1,
                    false,
                    false,
                    DEFAULT_COLLATION_OID,
                    false,
                )?;
                let f = pg_make_node(
                    7,
                    [
                        u64::from(F_JSONB_EXISTS),
                        u64::from(BOOLOID),
                        pg_list_op(2, [doc.0, kc, 0, 0, 0, 0])?,
                        0,
                        0,
                        0,
                    ],
                    COERCE_EXPLICIT_CALL,
                )?;
                let (va, ty) = if use_member {
                    let mv = s1_ast_6(31, [vs.member_fn, vs.member_arg, f, 0, 0, 0], 27, 0)?;
                    (mv[0] as i64 as i32, mv[1] as u32)
                } else {
                    let va = jq_run(4, 0, self.rel, f)?.map_or(0, |(p, _)| p.vatt);
                    (va, BOOLOID)
                };
                if va == 0 || ty != BOOLOID {
                    ok = false;
                    break;
                }
                tests.push(
                    s1_ast_6(
                        101,
                        [relid, u64::from(BOOLOID), 0, 0, 0, 0],
                        i64::from(va),
                        -1,
                    )?[0],
                );
            }
            if !ok || tests.is_empty() {
                0
            } else if tests.len() == 1 {
                tests[0]
            } else {
                let tl = pg_node_list(&tests, false)?;
                if kind == 1 {
                    pg_list_op(10, [tl, 0, 0, 0, 0, 0])?
                } else {
                    native_ast::explicit(tl as *const _)?
                }
            }
        };
        let is_const = pres != 0 && pg_fields::tag(pres as *const _) == TAG_CONST;
        let const_true = is_const && (s1_ast_q(5, pres, 0, 0, 0, 0)?[0] & 0xff) != 0;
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
            2 | 3 => pg_make_const(BOOLOID, u64::from(act == 3), -1, 1, false, true, 0, false)?,
            4 | 5 => pg_make_node(
                5,
                [
                    native_ast::copy(doc.0 as *const _)?,
                    if act == 4 {
                        IS_NULL_TEST
                    } else {
                        IS_NOT_NULL_TEST
                    },
                    0,
                    0,
                    0,
                    0,
                ],
                0,
            )?,
            6 => {
                let nt = pg_make_node(
                    5,
                    [
                        native_ast::copy(doc.0 as *const _)?,
                        IS_NULL_TEST,
                        0,
                        0,
                        0,
                        0,
                    ],
                    0,
                )?;
                pg_list_op(
                    10,
                    [pg_list_op(2, [pres.0, nt, 0, 0, 0, 0])?, 0, 0, 0, 0, 0],
                )?
            }
            _ => {
                let notp = pg_list_op(10, [pres.0, 1, 0, 0, 0, 0])?;
                let nt = pg_make_node(
                    5,
                    [
                        native_ast::copy(doc.0 as *const _)?,
                        IS_NOT_NULL_TEST,
                        0,
                        0,
                        0,
                        0,
                    ],
                    0,
                )?;
                native_ast::conjunction(notp as *const _, nt as *const _)?
            }
        };
        Ok(JqNodeId(out))
    }
    fn try_contains(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let tests = contains_quals(self.rel, n.0)?;
        if tests != 0 {
            return Ok(JqNodeId(native_ast::explicit(tests as *const _)?));
        }
        Ok(JqNodeId(map_contains(self.vs.as_ref().expect("vs"), n.0)?))
    }
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let carg0 = native_ast::case_arg(n.0 as *const _);
        let cargs = native_ast::case_arms(n.0 as *const _);
        let cdef0 = native_ast::case_default(n.0 as *const _);
        let ctc = native_ast::case_type(n.0 as *const _);
        let carg = if carg0 != 0 {
            vs.truth = false;
            vs.guarded = fl.guarded;
            vars_step(carg0, vs)?
        } else {
            0
        };
        let nw = pg_fields::length(cargs as *const _) as i64;
        let mut out_whens = Vec::with_capacity(nw as usize);
        for i in 0..nw {
            let w = pg_fields::nth(cargs as *const _, i);
            let we = native_ast::when_expr(w as *const _);
            let wr = native_ast::when_result(w as *const _);
            let pg = if carg0 == 0 && i == 0 {
                let phexpr = s1_ast_q(31, we, 0, 0, 0, 33)?[0];
                if phexpr != 0 && pg_fields::tag(phexpr as *const _) == TAG_CONST {
                    let ci = pg_fields::const_info(phexpr as *const _);
                    (ci as u32) == BOOLOID
                        && (ci >> 32) == 0
                        && (s1_ast_q(5, phexpr, 0, 0, 0, 0)?[0] & 0xff) != 0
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
            out_whens.push(pg_make_node(1, [nwe, nwr, 0, 0, 0, 0], -1)?);
        }
        vs.truth = false;
        vs.guarded = true;
        let cdef = if cdef0 != 0 { vars_step(cdef0, vs)? } else { 0 };
        vs.truth = old_t;
        vs.guarded = old_g;
        let wlist = pg_nonempty_slice(&out_whens)?;
        let node = pg_make_node(2, [ctc & 0xffff_ffff, ctc >> 32, wlist, cdef, carg, 0], -1)?;
        Ok(JqNodeId(node))
    }
    fn mutate_coalesce(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let args = native_ast::coalesce_args(n.0 as *const _);
        let cty = native_ast::coalesce_type(n.0 as *const _);
        let ccoll = native_ast::collation(n.0 as *const _)?;
        let na = pg_fields::length(args as *const _) as i64;
        let mut out_args = Vec::with_capacity(na as usize);
        for i in 0..na {
            vs.truth = false;
            vs.guarded = fl.guarded || i > 0;
            out_args.push(vars_step(pg_fields::nth(args as *const _, i), vs)?);
        }
        vs.truth = old_t;
        vs.guarded = old_g;
        let alist = if out_args.is_empty() {
            0
        } else {
            pg_node_list(&out_args, false)?
        };
        Ok(JqNodeId(pg_make_node(3, [cty, alist, ccoll, 0, 0, 0], -1)?))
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
        let res = s1_tree_mut(n.0, 139, (vs as *mut VarsState) as usize as u64, -1)?;
        vs.truth = wt;
        vs.guarded = wg;
        Ok(JqNodeId(res))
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
pub fn collect_vatt_tree(root: u64, out: &mut Vec<i32>) -> Result<(), SiftError> {
    if root == 0 {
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
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(())
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match entry {
            120 => r.out[0] = contains_quals(r.a[0], r.a[1])?,
            121 => {
                let (payload, len, keys, cx) = (r.a[0], r.a[1], r.a[2], r.a[3]);
                let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                let mut jb = s1_exec_q(1, cx, len.max(1), 0, 0, 0)?[0];
                let mut jlen = len;
                core::ptr::copy_nonoverlapping(
                    payload as usize as *const u8,
                    jb as usize as *mut u8,
                    len as usize,
                );
                let nk = pg_fields::length(keys as *const _) as i64;
                for i in 0..nk {
                    let step = s1_ast_q(31, jb, pg_fields::nth(keys as *const _, i), 0, 0, 34)?;
                    jb = step[0];
                    jlen = step[1];
                    if jb == 0 {
                        break;
                    }
                }
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                r.out[0] = u64::from(jb != 0);
                r.out[1] = jb;
                r.out[2] = jlen;
            }
            122 => r.out[0] = rel_leaves_schema(r.a[0])? as usize as u64,
            123 => {
                if let Some(att) = doc_of(r.a[0], r.a[1])? {
                    r.out[0] = 1;
                    r.out[1] = att as u32 as u64;
                }
            }
            124 => r.out[0] = u64::from(expr_has_jsonb(r.a[0])?),
            125 => {
                if let Some((p, _)) = jq_run(u8::from(r.i[0] != 0), 0, 0, r.a[0])? {
                    let snode = make_pg_string(&p.keys[0])?;
                    r.out[0] = 1;
                    r.out[1] = p.doc.0;
                    r.out[2] = s1_ast_q(31, snode, 0, 0, 0, 6)?[0];
                }
            }
            126 => {
                if let Some((p, _)) = jq_run(2, 0, 0, r.a[0])? {
                    r.out[0] = p.doc.0;
                    r.out[1] = keys_to_pg_list(&p.keys)?;
                }
            }
            127 => {
                if let Some((p, _)) = jq_run(3, 0, r.a[0], r.a[1])? {
                    let nodes = [
                        make_pg_int(if p.kind == 1 { JQ_EXISTS } else { JQ_TYPE })?,
                        make_pg_int(i64::from(p.att))?,
                        make_pg_string(&p.keys[0])?,
                        make_pg_int(i64::from(p.mask as i32))?,
                    ];
                    r.out[0] = pg_node_list(&nodes, false)?;
                }
            }
            128 => {
                r.out[0] = jq_run(4, 0, r.a[0], r.a[1])?.map_or(0, |(p, _)| p.vatt as i64 as u64);
            }
            129 => r.out[0] = u64::from(s1_ast_q(31, r.a[0], 0, 0, 0, 1)?[1] != 0),
            130 | 131 => {
                let mode = if entry == 130 { 5 } else { 6 };
                if let Some((_, col)) = jq_run(mode, 0, r.a[0], r.a[1])? {
                    *(r.a[2] as usize as *mut CSiftAggCol) = col;
                    r.out[0] = 1;
                }
            }
            132 => {
                let fl = ((s1_ast_q(31, r.a[0], 0, 0, 0, 1)?[0] >> 32) & 3) as u8;
                if let Some((p, col)) = jq_run(7, fl, r.a[0], r.a[1])? {
                    let mut pl = keys_to_pg_list(&p.keys)?;
                    if p.kind == 4 {
                        let c =
                            pg_make_const(INT8OID, p.num_val as u64, -1, 8, false, true, 0, false)?;
                        pl = pg_list_op(3, [pl, c, 0, 0, 0, 0])?;
                    }
                    *(r.a[2] as usize as *mut CSiftAggCol) = col;
                    r.out[0] = 1;
                    r.out[1] = pl;
                }
            }
            133 => {
                let (rel, e, mfn, marg) = (r.a[0], r.a[1], r.a[2], r.a[3]);
                if e == 0 || !expr_has_jsonb(e)? {
                    r.out[0] = native_ast::copy(e as *const _)?;
                    return Ok(());
                }
                let mut vs = VarsState {
                    rel,
                    values: (r.i[0] & 1) != 0,
                    truth: (r.i[0] & 2) != 0,
                    presence: false,
                    guarded: false,
                    member_fn: mfn,
                    member_arg: marg,
                    unguarded_members: 0,
                };
                let out = vars_step(e, &mut vs)?;
                if vs.unguarded_members != 0 {
                    let _ = s1_bms(2, vs.unguarded_members, 0, 0)?;
                }
                r.out[0] = out;
            }
            134 => {
                let (rel, v, out_ptr) = (r.a[0], r.a[1], r.a[2]);
                let vatt = ((pg_fields::var_info(v as *const _) >> 16) & 0xffff) as i16 as i32;
                let vt = pg_fields::var_type(v as *const _) as u32;
                let sch = rel_leaves_schema(rel)?;
                let leaf = (vatt - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
                if !sch.is_null() && leaf >= 0 && leaf < (*sch).ncols {
                    let att = i32::from((*(*sch).cols.add(leaf as usize)).attno);
                    let is_type = (vatt >= SIFT_AGG_JTYPE_VATT && vatt < SIFT_AGG_JTEXT_VATT)
                        || (vatt >= SIFT_AGG_JPRES_VATT
                            && vatt < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN);
                    let is_int = vatt >= SIFT_AGG_JINT_VATT
                        && vatt < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
                    *(out_ptr as usize as *mut CSiftAggCol) = CSiftAggCol {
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
            135 => {
                let s = &*(r.a[0] as usize as *const CSiftAggSpec);
                let (mut vatts, pgl) = (Vec::new(), s.pgexpr as usize as u64);
                for i in 0..(pg_fields::length(pgl as *const _) as i64) {
                    let ints = pg_fields::nth((pg_fields::nth(pgl as *const _, i)) as *const _, 1);
                    let ilen = pg_fields::length(ints as *const _) as i64;
                    let mut at = 1i64;
                    while at < ilen {
                        let va = s1_ast_q(2, ints, 0, 0, 0, at)?[0] as i32;
                        if va >= SIFT_AGG_JLEAF_VATT {
                            vatts.push(va);
                        }
                        at += SIFT_AGG_PGX_INTS;
                    }
                }
                let vql = s.vqual as usize as u64;
                for i in 0..(pg_fields::length(vql as *const _) as i64) {
                    collect_vatt_tree(pg_fields::nth(vql as *const _, i), &mut vatts)?;
                }
                r.out[0] = u64::from(jsonb_spec_type_clash(s, &vatts));
            }
            136 => {
                let p = r.a[0] as usize as *const c_char;
                r.out[0] = u64::from(if p.is_null() {
                    false
                } else {
                    jsonb_text_unambiguous(CStr::from_ptr(p).to_bytes())
                });
            }
            137 => {
                let (rel, op) = (r.a[0], r.a[1]);
                if let Some((p, _)) = jq_run(8, 0, rel, op)? {
                    let coll = pg_fields::op_collation(op as *const _);
                    let (_, _, index_v) = s1_special_vars()?;
                    let v = s1_ast_6(
                        101,
                        [u64::from(index_v), u64::from(TEXTOID), coll, 0, 0, 0],
                        i64::from(SIFT_AGG_JTEXT_VATT + p.leaf),
                        -1,
                    )?[0];
                    let rhs = native_ast::copy(p.aux.0 as *const _)?;
                    let cp = native_ast::copy(op as *const _)?;
                    r.out[0] = s1_ast_6(
                        31,
                        [cp, pg_list_op(2, [v, rhs, 0, 0, 0, 0])?, 0, 0, 0, 0],
                        36,
                        0,
                    )?[0];
                }
            }
            138 => {
                let (jsonqual, reloid, keys, nkeys_ptr) = (r.a[0], r.a[1], r.a[2], r.a[3]);
                if jsonqual == 0 {
                    return Ok(());
                }
                let is_table = r.i[0] != 0;
                let n = pg_fields::length(jsonqual as *const _) as i64;
                for i in 0..n {
                    let q = pg_fields::nth(jsonqual as *const _, i);
                    let _ = s1_ast_6(
                        31,
                        [q, reloid, u64::from(is_table), keys, nkeys_ptr, 0],
                        37,
                        JQ_LENGTH,
                    )?;
                }
            }
            139 => {
                let vs = &mut *(r.a[1] as usize as *mut VarsState);
                let (old_t, old_g) = (vs.truth, vs.guarded);
                if r.i[0] >= 0 {
                    vs.truth = (r.i[0] & 1) != 0;
                    vs.guarded = (r.i[0] & 2) != 0;
                }
                let res = vars_step(r.a[0], vs);
                if r.i[0] >= 0 {
                    vs.truth = old_t;
                    vs.guarded = old_g;
                }
                r.out[0] = res?;
            }
            _ => {
                return Err(SiftError::invalid(format!(
                    "s1_qual_jsonb: unknown entry {entry}"
                )));
            }
        }
        Ok(())
    }
}
