use super::jsonb::rel_ptr;
use super::jsonb::{C_COLLATION_OID, SIFT_AGG_JHELD_VATT, SIFT_AGG_JTEXT_VATT};
use crate::guard::opt_slice;
use crate::hooks::{pg_fields, pg_node_list};
use crate::plan::abi::rewrite::CSiftAggRel;
use crate::plan::consts::{
    BOOL_IS_TRUE, DEFAULT_COLLATION_OID, F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EQ, F_JSONB_OBJECT_FIELD,
    F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR, IS_NULL_TEST, TAG_BOOLTEST, TAG_CONST, TAG_NULLTEST, TAG_VAR,
};
use crate::plan::qual::jsonb::eval::keys_to_pg_list;
use crate::plan::qual::jsonb::{
    BOOL_IS_FALSE, BOOL_IS_NOT_TRUE, IS_NOT_NULL_TEST, SIFT_AGG_IXPR_VATT, SIFT_AGG_JTYPE_VATT, VarsState,
    col_def_has_kinds, cstr_opt_ref, cstring_text_datum, doc_of, jq_run, leaf_columns, rel_leaves_schema,
};
use crate::plan::s1::ast;
use crate::plan::s1::host::{PgMakeOpArgs, pg_make_const, pg_make_op};
use core::ffi::c_int;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRefOpt},
    exprs::unrelabeled,
};
use sift_pg_sys::pg as sys;
type Expr<'pg> = Option<PgRef<'pg, sys::Node>>;

use core::ptr;
use sift_abi::PgNode;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_col_am::qual_contains::{
    classify_null_test_fold, classify_scalar_lower, format_leaf_path, plan_path_exists_arms,
};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_core::sys::crt::host_cb as native_ast;
fn jsonb_const_node(e: Expr<'_>) -> Expr<'_> {
    e.and_then(unrelabeled)?
        .cast::<sys::Const>()
        .filter(|c| c.consttype() == JSONBOID && c.value().is_some())
        .map(|c| c.node())
}
use crate::abi::consts::TEXT_EQUAL_OPERATOR;
fn op_or_func_info(e: Expr<'_>) -> Result<Option<(u32, PgListRef<'_, sys::Node>)>, SiftError> {
    let Some(e) = e else { return Ok(None) };
    if let Some(op) = e.cast::<sys::OpExpr>() {
        Ok(Some((native_ast::opcode(e.as_ptr().cast())? as u32, op.args())))
    } else {
        Ok(e.cast::<sys::FuncExpr>().map(|f| (f.funcid(), f.args())))
    }
}
fn op2_info(clause: Expr<'_>) -> Result<Option<(u32, Expr<'_>, Expr<'_>)>, SiftError> {
    let Some(op) = clause.and_then(unrelabeled).and_then(PgRef::cast::<sys::OpExpr>) else { return Ok(None) };
    let args = op.args();
    if args.len() != 2 {
        return Ok(None);
    }
    Ok(Some((native_ast::opcode(op.as_ptr().cast())? as u32, args.get(0), args.get(1))))
}
struct Lower<'pg> {
    rel: Option<&'pg CSiftAggRel>,
    relid: u64,
    doc: *mut PgNode,
    att: c_int,
    tests: Vec<u64>,
}
impl Lower<'_> {
    fn vatt(&self, base: i32, leaf: i32, typid: u32) -> Result<ptr::NonNull<PgNode>, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        ptr::NonNull::new(crate::pg::node_ptr(ast::make_var(
            self.relid,
            u64::from(typid),
            u64::from(coll),
            i64::from(base + leaf),
            -1,
        )?))
        .ok_or_else(|| SiftError::invariant("missing document variable"))
    }
    fn equals_expr(&self, var: ptr::NonNull<PgNode>, typid: u32, value: u64) -> Result<u64, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        let opno =
            if typid == TEXTOID { TEXT_EQUAL_OPERATOR } else { crate::plan::s1::qual::jsonb::family_member()? as u32 };
        let c = pg_make_const(
            typid,
            value,
            -1,
            if typid == TEXTOID { -1 } else { 8 },
            false,
            typid != TEXTOID,
            coll,
            false,
        )?;
        pg_make_op(PgMakeOpArgs {
            opno,
            restype: BOOLOID,
            l: var.as_ptr(),
            r: c,
            collid: coll,
            name: None,
            lt: 0,
            rt: 0,
        })
    }
    fn compare_expr(&self, var: ptr::NonNull<PgNode>, typid: u32, ne: bool, value: u64) -> Result<u64, SiftError> {
        let equals = self.equals_expr(var, typid, value)?;
        if ne {
            let e: *mut PgNode = crate::pg::node_ptr(equals);
            let opno = pg_fields::operator(e.cast_const()) as u32;
            let neg = native_ast::negator(u32::from(opno))? as u32;
            let _ = crate::plan::s1::qual::jsonb::set_op(e.cast(), u64::from(neg))?;
        }
        Ok(equals)
    }
    fn type_test(&mut self, leaf: i32, ty: &str) -> Result<(), SiftError> {
        let v = self.vatt(SIFT_AGG_JTYPE_VATT, leaf, TEXTOID)?;
        let d = cstring_text_datum(ty.as_bytes())?;
        self.tests.push(self.equals_expr(v, TEXTOID, d)?);
        Ok(())
    }
    fn path_leaf(&self, path: &[Vec<u8>]) -> Result<i32, SiftError> {
        let Some(sch) = rel_leaves_schema(self.rel)? else { return Ok(-1) };
        let cols = leaf_columns(sch);
        let kstrs: Vec<&str> = path.iter().map(|b| core::str::from_utf8(b).unwrap_or("")).collect();
        for (c, d) in cols.iter().enumerate() {
            if i32::from(d.attno) == self.att
                && !d.name.is_null()
                && d.kind == SIFT_COLK_SCALAR
                && d.parent < 0
                && col_def_has_kinds(d)
                && let Some(fmt) = format_leaf_path(cstr_opt_ref(unsafe { PgRef::from_raw(d.name) }), &kstrs)
                && fmt == cstr_opt_ref(unsafe { PgRef::from_raw(d.path) })
            {
                return Ok(c as i32);
            }
        }
        Ok(-1)
    }
    fn leaf_kind(&self, leaf: i32) -> Result<(i32, i32), SiftError> {
        let d = rel_leaves_schema(self.rel)?
            .and_then(|s| leaf_columns(s).get(leaf as usize))
            .ok_or_else(|| SiftError::invariant("missing document leaf"))?;
        Ok((i32::from(d.store), i32::from(d.col_type)))
    }
    fn numeric_member_test(&self, path: &[Vec<u8>], value: &mut [u64; 8]) -> Result<u64, SiftError> {
        let mut member = native_ast::copy(self.doc.cast_const())?;
        for k in path {
            let name = make_varlena_const(TEXTOID, cstring_text_datum(k)?, DEFAULT_COLLATION_OID)?;
            let args = ast::list2(member, name.as_ptr())?;
            member = ast::make_function(u64::from(F_JSONB_OBJECT_FIELD), u64::from(JSONBOID), args)?;
        }
        let jb_datum = crate::plan::s1::qual::jsonb::json_datum(value.as_mut_ptr().cast())?;
        let rhs = make_varlena_const(JSONBOID, jb_datum, 0)?;
        let args = ast::list2(member, rhs.as_ptr())?;
        ast::make_function(u64::from(F_JSONB_EQ), u64::from(BOOLOID), args)
    }
    fn lower_scalar(&mut self, path: &[Vec<u8>], value: &mut [u64; 8], containment: bool) -> Result<bool, SiftError> {
        let leaf = self.path_leaf(path)?;
        let ri = crate::plan::s1::qual::jsonb::features(rel_ptr(self.rel).as_ptr())?;
        let is_table = ((ri.0 >> 32) & 1) != 0;
        let doc_attno = ((pg_fields::var_info(self.doc.cast_const()) >> 16) & 0xffff) as i16 as i32;
        let vi = crate::plan::s1::qual::jsonb::json_literal(value.as_mut_ptr().cast())?;
        let kind = vi.0 as i64 as i32;
        let num_ok = (vi.1 & 1) != 0;
        let iv = vi.2 as i64;
        if leaf < 0 {
            if kind != 3 {
                return Ok(false);
            }
            let pl = keys_to_pg_list(path)?;
            let mo =
                crate::plan::s1::qual::jsonb::json_path_leaf(rel_ptr(self.rel).as_ptr(), pl, 1, i64::from(self.att))?;
            let map = (mo.0 & 0xffff_ffff) as i32;
            let parent = (mo.0 >> 32) as i16;
            if map < 0 || parent < 0 {
                return Ok(false);
            }
            let store = ((mo.2 >> 8) & 0xff) as i32;
            let ctype = ((mo.2 >> 16) & 0xff) as i32;
            if classify_scalar_lower(sift_col_am::qual_contains::ClassifyScalarLowerArgs {
                jbv_kind: 3,
                store,
                col_type: ctype,
                containment,
                is_table,
                doc_attno,
                ixpr_vatt: SIFT_AGG_IXPR_VATT,
                num_int_ok: num_ok,
                num_iv: iv,
            }) as i32
                != 4
            {
                return Ok(false);
            }
            let mt = self.numeric_member_test(path, value)?;
            self.tests.push(mt);
            return Ok(true);
        }
        let (store, ctype) = self.leaf_kind(leaf)?;
        match classify_scalar_lower(sift_col_am::qual_contains::ClassifyScalarLowerArgs {
            jbv_kind: kind,
            store,
            col_type: ctype,
            containment,
            is_table,
            doc_attno,
            ixpr_vatt: SIFT_AGG_IXPR_VATT,
            num_int_ok: num_ok,
            num_iv: iv,
        }) as i32
        {
            1 => {
                self.type_test(leaf, "null")?;
                Ok(true)
            }
            2 => {
                self.type_test(leaf, "string")?;
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let s = unsafe { opt_slice(crate::pg::u64_const::<u8>(vi.2), vi.3 as usize) };
                self.tests.push(self.equals_expr(v, TEXTOID, cstring_text_datum(s)?)?);
                Ok(true)
            }
            3 => {
                self.type_test(leaf, "boolean")?;
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let bs: &[u8] = if vi.2 != 0 { b"true" } else { b"false" };
                self.tests.push(self.equals_expr(v, TEXTOID, cstring_text_datum(bs)?)?);
                Ok(true)
            }
            4 => {
                let mt = self.numeric_member_test(path, value)?;
                self.tests.push(mt);
                Ok(true)
            }
            5 => {
                let v = self.vatt(SIFT_AGG_JHELD_VATT, leaf, INT8OID)?;
                self.tests.push(self.equals_expr(v, INT8OID, iv as u64)?);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
    fn lower_object(&mut self, path: &[Vec<u8>], obj_ptr: u64) -> Result<bool, SiftError> {
        let mut it_state = [0u64; 4];
        if crate::plan::s1::qual::jsonb::json_iter(crate::pg::node_ptr(obj_ptr), it_state.as_mut_ptr().cast())? == 0 {
            return Ok(false);
        }
        let mut val_buf = [0u64; 8];
        loop {
            let step =
                crate::plan::s1::qual::jsonb::json_next(it_state.as_mut_ptr().cast(), val_buf.as_mut_ptr().cast())?;
            if step.0 == 0 {
                return Ok(true);
            }
            let kbytes = unsafe { opt_slice(crate::pg::u64_const::<u8>(step.1), step.2 as usize) }.to_vec();
            let mut at = path.to_vec();
            at.push(kbytes);
            if step.3 != 0 {
                if step.3 == 1 || !self.lower_object(&at, step.3)? {
                    return Ok(false);
                }
            } else if !self.lower_scalar(&at, &mut val_buf, true)? {
                return Ok(false);
            }
        }
    }
    fn doc_path(&mut self, e: Expr<'_>) -> Result<Option<Vec<Vec<u8>>>, SiftError> {
        let Some((p, _)) = jq_run(2, 0, None, crate::pg::p2u(e.as_ptr()))? else {
            return Ok(None);
        };
        let Some(att) = doc_of(
            self.rel,
            crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(p.doc.0))),
        )?
        else {
            return Ok(None);
        };
        self.doc = crate::pg::node_ptr(p.doc.0);
        self.att = att;
        Ok(Some(p.keys))
    }
    fn lower_contains(&mut self, lhs: Expr<'_>, rhs: Expr<'_>) -> Result<bool, SiftError> {
        let rc = jsonb_const_node(rhs);
        if rc.is_none() {
            return Ok(false);
        }
        let jb = crate::plan::s1::qual::jsonb::json_root(rc.as_ptr().cast())?;
        if jb.0 == 0 || jb.1 == 0 {
            return Ok(false);
        }
        let Some(path) = self.doc_path(lhs)? else {
            return Ok(false);
        };
        self.lower_object(&path, jb.0)
    }
    fn lower_positive(&mut self, clause: Expr<'_>) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause)? else {
            return Ok(false);
        };
        if fid == F_JSONB_CONTAINS {
            self.lower_contains(a0, a1)
        } else if fid == F_JSONB_CONTAINED {
            self.lower_contains(a1, a0)
        } else if fid == F_JSONB_EQ {
            let (lhs, rc) = match jsonb_const_node(a0) {
                Some(c) => (a1, Some(c)),
                None => (a0, jsonb_const_node(a1)),
            };
            if rc.is_none() {
                return Ok(false);
            }
            let mut val_buf = [0u64; 8];
            if crate::plan::s1::qual::jsonb::jsonb_json_root(crate::pg::opt_abi(rc), unsafe {
                PgRef::from_raw(val_buf.as_mut_ptr().cast())
            })? == 0
            {
                return Ok(false);
            }
            let Some(path) = self.doc_path(lhs)? else {
                return Ok(false);
            };
            if path.is_empty() {
                return Ok(false);
            }
            self.lower_scalar(&path, &mut val_buf, false)
        } else {
            Ok(false)
        }
    }
    fn lower_none(&mut self, clause: Expr<'_>) -> Result<bool, SiftError> {
        if !self.lower_positive(clause)? {
            return Ok(false);
        }
        let expl = pg_node_list(&self.tests, true)?;
        let bt = ast::make_null_test(expl, BOOL_IS_NOT_TRUE, -1)?;
        self.tests = vec![bt];
        Ok(true)
    }
    fn lower_negated(&mut self, clause: Expr<'_>) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause)? else {
            return Ok(false);
        };
        let lhs = if fid == F_JSONB_CONTAINED {
            pg_fields::strip(a1.as_ptr().cast()).cast::<PgNode>()
        } else if fid == F_JSONB_CONTAINS {
            pg_fields::strip(a0.as_ptr().cast()).cast::<PgNode>()
        } else {
            ptr::null_mut::<PgNode>()
        };
        if lhs.is_null() || pg_fields::tag(lhs.cast_const()) != TAG_VAR || !self.lower_none(clause)? {
            return Ok(false);
        }
        let vatt = ((pg_fields::var_info(lhs.cast_const()) >> 16) & 0xffff) as i16;
        if crate::plan::s1::qual::jsonb::member(rel_ptr(self.rel).as_ptr(), i64::from(vatt))? != 0 {
            return Ok(true);
        }
        let sch = rel_leaves_schema(self.rel)?;
        let mut pres = ptr::null_mut::<PgNode>();
        if let Some(sch) = sch {
            let cols = leaf_columns(sch);
            for (c, d) in cols.iter().enumerate() {
                if i32::from(d.attno) == self.att && unsafe { (*ptr::from_ref(d).cast::<SiftColDef>()).is_present() } {
                    pres = self.vatt(SIFT_AGG_JHELD_VATT, c as i32, INT8OID)?.as_ptr();
                    break;
                }
            }
        }
        let arg = if !pres.is_null() { pres as usize as u64 } else { native_ast::copy(lhs.cast_const())? };
        self.tests.push(ast::make_boolean_test(arg, IS_NOT_NULL_TEST)?);
        Ok(true)
    }
    fn lower_path_exists(&mut self, e: Expr<'_>) -> Result<bool, SiftError> {
        let Some((fid, args)) = op_or_func_info(e)? else {
            return Ok(false);
        };
        let nargs = args.len();
        if !((fid == F_JSONB_PATH_EXISTS_OPR && nargs == 2) || (fid == F_JSONB_PATH_EXISTS && nargs == 4)) {
            return Ok(false);
        }
        let vars_arg = if nargs == 4 {
            let s4 = pg_fields::strip(args.get(3).as_ptr().cast::<PgNode>().cast()).cast::<PgNode>();
            if s4.is_null() || pg_fields::tag(s4.cast_const()) != TAG_CONST {
                return Ok(false);
            }
            let ci = pg_fields::const_info(s4.cast_const());
            if (ci >> 32) != 0 || (ast::const_value(s4.cast())? & 0xff) == 0 {
                return Ok(false);
            }
            args.get(2).as_ptr().cast::<PgNode>()
        } else {
            ptr::null_mut()
        };
        let pc = pg_fields::strip(args.get(1).as_ptr().cast::<PgNode>().cast()).cast::<PgNode>();
        if pc.is_null()
            || pg_fields::tag(pc.cast_const()) != TAG_CONST
            || (pg_fields::const_info(pc.cast_const()) >> 32) != 0
        {
            return Ok(false);
        }
        let mut jp_v = [0u64; 12];
        let mut jp_nx = [0u64; 12];
        let init = crate::plan::s1::qual::jsonb::path_vars(pc.cast(), jp_v.as_mut_ptr().cast(), vars_arg)?;
        if init.0 == 0 {
            return Ok(false);
        }
        let jp_vars = crate::pg::node_ptr(init.1);
        let Some(mut path) = self.doc_path(args.get(0))? else {
            return Ok(false);
        };
        loop {
            let st = crate::plan::s1::qual::jsonb::path_next(jp_v.as_mut_ptr().cast(), jp_nx.as_mut_ptr().cast())?;
            if st.0 == 1 {
                // SAFETY: `path_next` returns `st.2` valid UTF-8 bytes at `st.1`.
                path.push(unsafe { opt_slice(crate::pg::u64_const::<u8>(st.1), st.2 as usize) }.to_vec());
            } else if st.0 == 2 {
                break;
            } else {
                return Ok(false);
            }
        }
        let mut out_jp = [0u64; 8];
        if crate::plan::s1::qual::jsonb::path_arg(jp_nx.as_mut_ptr().cast(), jp_vars, out_jp.as_mut_ptr().cast())? == 0
        {
            return Ok(false);
        }
        let ne = out_jp[1] != 0;
        let lit_kind = out_jp[2] as u8;
        let num_ok = out_jp[3] != 0;
        let iv = out_jp[4] as i64;
        let lit_s = crate::pg::node_ptr(out_jp[5]);
        let lit_len = out_jp[6] as usize;
        let lit_b = out_jp[7] != 0;
        let leaf = self.path_leaf(&path)?;
        if leaf < 0 {
            return Ok(false);
        }
        let (store, ctype) = self.leaf_kind(leaf)?;
        let Some(arms) = plan_path_exists_arms(lit_kind, ne, store, ctype, num_ok, iv) else {
            return Ok(false);
        };
        let mut cw_nodes = Vec::with_capacity(arms.len());
        for arm in arms {
            let tv = self.vatt(SIFT_AGG_JTYPE_VATT, leaf, TEXTOID)?;
            let is_t = self.equals_expr(tv, TEXTOID, cstring_text_datum(arm.json_type.as_bytes())?)?;
            let (cond, res) = if arm.kind == 0 {
                (
                    ptr::null_mut::<PgNode>(),
                    pg_make_const(BOOLOID, u64::from(arm.const_val), -1, 1, false, true, 0, false)?,
                )
            } else if arm.kind == 1 {
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let dv = if lit_kind == b's' {
                    // SAFETY: `lit_s` points to `lit_len` bytes from `path_arg`.
                    cstring_text_datum(unsafe { opt_slice(lit_s.cast::<u8>(), lit_len) })?
                } else {
                    cstring_text_datum(if lit_b { b"true" } else { b"false" })?
                };
                (ptr::null_mut::<PgNode>(), self.compare_expr(v, TEXTOID, ne, dv)?)
            } else {
                let held = self.vatt(SIFT_AGG_JHELD_VATT, leaf, INT8OID)?;
                let nt =
                    crate::pg::node_ptr(ast::make_boolean_test(native_ast::copy(held.as_ptr())?, IS_NOT_NULL_TEST)?);
                (nt, self.compare_expr(held, INT8OID, ne, iv as u64)?)
            };
            let w_expr =
                if cond.is_null() { is_t } else { native_ast::conjunction(is_t as *const _, cond.cast_const())? };
            cw_nodes.push(ast::make_case_when(w_expr, res)?);
        }
        let def = pg_make_const(BOOLOID, 0, -1, 1, true, true, 0, false)?;
        let ce = ast::make_case(u64::from(BOOLOID), 0, pg_node_list(&cw_nodes, false)?, def, 0)?;
        self.tests = vec![(ce) as usize as u64];
        Ok(true)
    }
}
pub(crate) fn contains_quals<'pg>(
    rel: Option<&CSiftAggRel>,
    clause: Expr<'pg>,
) -> Result<PgListRef<'pg, sys::Node>, SiftError> {
    let ri = crate::plan::s1::qual::jsonb::features(rel_ptr(rel).as_ptr())?;
    if ri.3 == 0 || ri.1 == 0 {
        return Ok(PgListRef::NIL);
    }
    let e = clause.and_then(unrelabeled);
    let mut l = Lower { rel, relid: ri.0 & 0xffff_ffff, doc: ptr::null_mut(), att: 0, tests: Vec::new() };
    let not_arg = crate::plan::s1::qual::jsonb::is_not(e.as_ptr().cast())?;
    let ok = if !not_arg.is_null() {
        l.lower_negated(crate::pg::planner_node(&not_arg.cast()))?
    } else if pg_fields::tag(e.as_ptr().cast()) == TAG_BOOLTEST {
        let bt = ast::booleantest_arg_fields(e.as_ptr().cast())?;
        let raw = crate::pg::node_ptr(bt.1);
        let arg = crate::pg::planner_node(&raw);
        match bt.0 {
            BOOL_IS_TRUE => l.lower_path_exists(arg.and_then(unrelabeled))? || l.lower_positive(arg)?,
            BOOL_IS_FALSE => l.lower_negated(arg)?,
            BOOL_IS_NOT_TRUE => l.lower_none(arg)?,
            _ => false,
        }
    } else {
        l.lower_path_exists(e)? || l.lower_positive(e)?
    };
    if !ok {
        return Ok(PgListRef::NIL);
    }
    Ok(unsafe { PgListRef::from_raw(crate::pg::u64_ptr(pg_node_list(&l.tests, false)?)) })
}
pub fn null_test_folded(rel: Option<&CSiftAggRel>, node: Expr<'_>) -> Result<u64, SiftError> {
    let n = node.as_ptr().cast::<PgNode>();
    let tag = pg_fields::tag(n.cast_const());
    let is_nt = tag == TAG_NULLTEST;
    let is_bt = tag == TAG_BOOLTEST;
    let (mut direct_nn, mut direct_is_not_null) = (false, false);
    if is_nt {
        let nf = native_ast::null_test(n.cast_const());
        direct_is_not_null = (nf & 0xff) == IS_NOT_NULL_TEST;
        let arg = crate::pg::node_ptr(native_ast::null_arg(n.cast_const()));
        if ((nf >> 8) & 1) == 0 && pg_fields::tag(arg.cast_const()) == TAG_VAR {
            let vp = pg_fields::var_info(arg.cast_const());
            let relid = crate::plan::s1::qual::jsonb::features(rel_ptr(rel).as_ptr())?.0 & 0xffff_ffff;
            let vno = vp & 0xffff;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = (vp >> 32) & 0xffff;
            let no_nulling = ((vp >> 48) & 1) != 0;
            direct_nn = vno == relid
                && vls == 0
                && no_nulling
                && crate::plan::s1::qual::jsonb::member(rel_ptr(rel).as_ptr(), i64::from(vatt))? != 0;
        }
    }
    let (arg, bt_t) = if is_bt {
        let bt = ast::booleantest_arg_fields(n.cast())?;
        (crate::pg::node_ptr(bt.1), bt.0 as i32)
    } else {
        (crate::plan::s1::qual::jsonb::is_not(n.cast())?.cast::<PgNode>(), -1)
    };
    let arg_nt = !arg.is_null()
        && pg_fields::tag(arg.cast_const()) == TAG_NULLTEST
        && ((native_ast::null_test(arg.cast_const()) >> 8) & 1) == 0;
    let disc = if arg_nt {
        let inner = crate::pg::node_ptr(native_ast::null_arg(arg.cast_const()));
        !(native_ast::raises(inner.cast_const())? != 0)
            && !(native_ast::volatile(inner.cast_const())? != 0)
            && !(native_ast::subplans(inner.cast_const())? != 0)
    } else {
        false
    };
    let act = classify_null_test_fold(direct_nn, direct_is_not_null, arg_nt, bt_t, disc) as i32;
    match act {
        1 | 2 => pg_make_const(BOOLOID, u64::from(act == 2), -1, 1, false, true, 0, false),
        3 => native_ast::copy(arg.cast_const()),
        4 => {
            let cur = native_ast::null_test(arg.cast_const()) & 0xff;
            let negated = if cur == IS_NULL_TEST { IS_NOT_NULL_TEST } else { IS_NULL_TEST };
            let inner = native_ast::copy((native_ast::null_arg(arg.cast_const())) as *const _)?;
            ast::make_boolean_test(inner, negated)
        }
        _ => Ok(0),
    }
}
pub fn map_contains(vs: &VarsState<'_>, e: Expr<'_>) -> Result<u64, SiftError> {
    if e.is_none() {
        return Ok(0);
    }
    let Some((fid, args)) = op_or_func_info(e)? else {
        return Ok(0);
    };
    if fid != F_JSONB_CONTAINS || args.len() != 2 {
        return Ok(0);
    }
    let doc = pg_fields::strip((args.get(0).as_ptr().cast::<PgNode>()).cast()).cast::<PgNode>();
    let pat = args.get(1);
    if doc.is_null() || pg_fields::tag(doc.cast_const()) != TAG_VAR {
        return Ok(0);
    }
    let pc = jsonb_const_node(pat);
    if pc.is_none() {
        return Ok(0);
    }
    let jb = crate::plan::s1::qual::jsonb::json_root(pc.as_ptr().cast())?;
    if jb.0 == 0 || jb.1 == 0 || jb.2 == 0 {
        return Ok(0);
    }
    let relid = crate::plan::s1::qual::jsonb::features(rel_ptr(vs.rel).as_ptr())?.0 & 0xffff_ffff;
    let mut it_state = [0u64; 4];
    if crate::plan::s1::qual::jsonb::json_iter(crate::pg::node_ptr(jb.0), it_state.as_mut_ptr().cast())? == 0 {
        return Ok(0);
    }
    let mut val_buf = [0u64; 8];
    let mut tests = Vec::new();
    loop {
        let step = crate::plan::s1::qual::jsonb::json_next(it_state.as_mut_ptr().cast(), val_buf.as_mut_ptr().cast())?;
        if step.0 == 0 {
            break;
        }
        if step.3 != 0 {
            return Ok(0);
        }
        let kbytes = unsafe { opt_slice(crate::pg::u64_const::<u8>(step.1), step.2 as usize) };
        let kconst = make_varlena_const(TEXTOID, cstring_text_datum(kbytes)?, DEFAULT_COLLATION_OID)?;
        let arrow = crate::plan::s1::qual::jsonb::lookup_operator(doc.cast(), kconst.as_ptr())?;
        // SAFETY: `arrow` was just built in the active planner context.
        let (att, ty) = vs.resolve_member(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(arrow) })?;
        if att == 0 || ty != JSONBOID {
            return Ok(0);
        }
        let v = ast::make_var(relid, u64::from(JSONBOID), 0, i64::from(att), -1)?;
        let jbd = crate::plan::s1::qual::jsonb::json_datum(val_buf.as_ptr() as *mut PgNode)?;
        let vc = make_varlena_const(JSONBOID, jbd, 0)?;
        let fargs = ast::list2(v, vc.as_ptr())?;
        tests.push(ast::make_function(u64::from(F_JSONB_EQ), u64::from(BOOLOID), fargs)?);
    }
    pg_node_list(&tests, true)
}
fn make_varlena_const(ty: u32, val: u64, collid: u32) -> Result<ptr::NonNull<PgNode>, SiftError> {
    ptr::NonNull::new(crate::pg::node_ptr(pg_make_const(ty, val, -1, -1, false, false, collid, false)?))
        .ok_or_else(|| SiftError::invariant("missing document constant"))
}
