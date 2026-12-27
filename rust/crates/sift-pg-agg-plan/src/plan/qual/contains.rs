use super::jsonb::{C_COLLATION_OID, SIFT_AGG_JHELD_VATT, SIFT_AGG_JTEXT_VATT};
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::hooks::pg_node_list;
use crate::plan::consts::{
    BOOL_IS_TRUE, F_JSONB_OBJECT_FIELD, IS_NULL_TEST, TAG_BOOLTEST, TAG_CONST, TAG_FUNCEXPR,
    TAG_NULLTEST, TAG_OPEXPR, TAG_VAR,
};
use crate::plan::consts::{
    DEFAULT_COLLATION_OID, F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EQ, F_JSONB_PATH_EXISTS,
    F_JSONB_PATH_EXISTS_OPR,
};
use crate::plan::qual::jsonb::eval::keys_to_pg_list;
use crate::plan::qual::jsonb::{
    BOOL_IS_FALSE, BOOL_IS_NOT_TRUE, COERCE_EXPLICIT_CALL, IS_NOT_NULL_TEST, SIFT_AGG_IXPR_VATT,
    SIFT_AGG_JTYPE_VATT, VarsState, col_def_has_kinds, col_def_is_present, cstr_from_u64,
    cstring_text_datum, doc_of, jq_run, rel_leaves_schema,
};
use crate::plan::s1::host::{
    pg_list_op, pg_make_const, pg_make_node, pg_make_op, s1_ast_6, s1_ast_q,
};
use core::ffi::c_int;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_col_am::qual_contains::{
    classify_null_test_fold, classify_scalar_lower, format_leaf_path, plan_path_exists_arms,
};
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
fn jsonb_const_node(e: u64) -> Result<u64, SiftError> {
    let p = pg_fields::strip(e as *const _);
    if p == 0 || pg_fields::tag(p as *const _) != TAG_CONST {
        return Ok(0);
    }
    let ci = pg_fields::const_info(p as *const _);
    Ok(if (ci >> 32) == 0 && (ci as u32) == JSONBOID {
        p
    } else {
        0
    })
}
use crate::abi::consts::BT_EQUAL_STRATEGY;
use crate::abi::consts::TEXT_EQUAL_OPERATOR;
use crate::plan::consts::INTEGER_BTREE_FAM_OID;
fn op_or_func_info(e: u64) -> Result<Option<(u32, u64)>, SiftError> {
    let tag = pg_fields::tag(e as *const _);
    if tag == TAG_OPEXPR {
        Ok(Some((
            native_ast::opcode(e as *const _)? as u32,
            pg_fields::op_args(e as *const _),
        )))
    } else if tag == TAG_FUNCEXPR {
        Ok(Some((
            pg_fields::function(e as *const _) as u32,
            pg_fields::func_args(e as *const _),
        )))
    } else {
        Ok(None)
    }
}
fn op2_info(clause: u64) -> Result<Option<(u32, u64, u64)>, SiftError> {
    let op = pg_fields::strip(clause as *const _);
    if op == 0 || pg_fields::tag(op as *const _) != TAG_OPEXPR {
        return Ok(None);
    }
    let args = pg_fields::op_args(op as *const _);
    if pg_fields::length(args as *const _) != 2 {
        return Ok(None);
    }
    Ok(Some((
        native_ast::opcode(op as *const _)? as u32,
        pg_fields::nth(args as *const _, 0),
        pg_fields::nth(args as *const _, 1),
    )))
}
struct Lower {
    rel: u64,
    relid: u64,
    doc: u64,
    att: c_int,
    tests: Vec<u64>,
}
impl Lower {
    fn vatt(&self, base: i32, leaf: i32, typid: u32) -> Result<u64, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        Ok(s1_ast_6(
            101,
            [self.relid, u64::from(typid), u64::from(coll), 0, 0, 0],
            i64::from(base + leaf),
            -1,
        )?[0])
    }
    fn equals_expr(&self, var: u64, typid: u32, value: u64) -> Result<u64, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        let opno = if typid == TEXTOID {
            TEXT_EQUAL_OPERATOR
        } else {
            s1_ast_6(
                31,
                [
                    u64::from(INTEGER_BTREE_FAM_OID),
                    u64::from(INT8OID),
                    u64::from(INT8OID),
                    BT_EQUAL_STRATEGY,
                    0,
                    0,
                ],
                13,
                0,
            )?[0] as u32
        };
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
        pg_make_op(opno, BOOLOID, var, c, coll, None, 0, 0)
    }
    fn compare_expr(&self, var: u64, typid: u32, ne: bool, value: u64) -> Result<u64, SiftError> {
        let e = self.equals_expr(var, typid, value)?;
        if ne {
            let opno = pg_fields::operator(e as *const _) as u32;
            let neg = native_ast::negator(u32::from(opno))? as u32;
            let _ = s1_ast_q(31, e, u64::from(neg), 0, 0, 14)?;
        }
        Ok(e)
    }
    fn type_test(&mut self, leaf: i32, ty: &str) -> Result<(), SiftError> {
        let v = self.vatt(SIFT_AGG_JTYPE_VATT, leaf, TEXTOID)?;
        let d = cstring_text_datum(ty.as_bytes())?;
        self.tests.push(self.equals_expr(v, TEXTOID, d)?);
        Ok(())
    }
    fn path_leaf(&self, path: &[Vec<u8>]) -> Result<i32, SiftError> {
        let sch = rel_leaves_schema(self.rel)?;
        if sch.is_null() {
            return Ok(-1);
        }
        let (ncols, cols) = unsafe { ((*sch).ncols, (*sch).cols) };
        let kstrs: Vec<&str> = path
            .iter()
            .map(|b| core::str::from_utf8(b).unwrap_or(""))
            .collect();
        for c in 0..ncols {
            let d = unsafe { &*cols.add(c as usize) };
            if i32::from(d.attno) == self.att
                && !d.name.is_null()
                && d.kind == SIFT_COLK_SCALAR
                && d.parent < 0
                && col_def_has_kinds(d)
                && let Some(fmt) = format_leaf_path(cstr_from_u64(d.name as usize as u64), &kstrs)
                && fmt == cstr_from_u64(d.path as usize as u64)
            {
                return Ok(c);
            }
        }
        Ok(-1)
    }
    fn numeric_member_test(&self, path: &[Vec<u8>], jbv_ptr: u64) -> Result<u64, SiftError> {
        let mut member = native_ast::copy(self.doc as *const _)?;
        for k in path {
            let name = pg_make_const(
                TEXTOID,
                cstring_text_datum(k)?,
                -1,
                -1,
                false,
                false,
                DEFAULT_COLLATION_OID,
                false,
            )?;
            let args = pg_list_op(2, [member, name, 0, 0, 0, 0])?;
            member = pg_make_node(
                7,
                [
                    u64::from(F_JSONB_OBJECT_FIELD),
                    u64::from(JSONBOID),
                    args,
                    0,
                    0,
                    0,
                ],
                COERCE_EXPLICIT_CALL,
            )?;
        }
        let jb_datum = s1_ast_q(31, jbv_ptr, 0, 0, 0, 17)?[0];
        let rhs = pg_make_const(JSONBOID, jb_datum, -1, -1, false, false, 0, false)?;
        let args = pg_list_op(2, [member, rhs, 0, 0, 0, 0])?;
        pg_make_node(
            7,
            [u64::from(F_JSONB_EQ), u64::from(BOOLOID), args, 0, 0, 0],
            COERCE_EXPLICIT_CALL,
        )
    }
    fn lower_scalar(
        &mut self,
        path: &[Vec<u8>],
        jbv_ptr: u64,
        containment: bool,
    ) -> Result<bool, SiftError> {
        let leaf = self.path_leaf(path)?;
        let ri = s1_ast_q(31, self.rel, 0, 0, 0, 1)?;
        let is_table = ((ri[0] >> 32) & 1) != 0;
        let doc_attno = ((pg_fields::var_info(self.doc as *const _) >> 16) & 0xffff) as i16 as i32;
        let vi = s1_ast_q(31, jbv_ptr, 0, 0, 0, 18)?;
        let kind = vi[0] as i64 as i32;
        let num_ok = (vi[1] & 1) != 0;
        let iv = vi[2] as i64;
        if leaf < 0 {
            if kind != 3 {
                return Ok(false);
            }
            let pl = keys_to_pg_list(path)?;
            let mo = s1_ast_6(31, [self.rel, pl, 1, 0, 0, 0], 12, i64::from(self.att))?;
            let map = (mo[0] & 0xffff_ffff) as i32;
            let parent = (mo[0] >> 32) as i16;
            if map < 0 || parent < 0 {
                return Ok(false);
            }
            let store = ((mo[2] >> 8) & 0xff) as i32;
            let ctype = ((mo[2] >> 16) & 0xff) as i32;
            if classify_scalar_lower(
                3,
                store,
                ctype,
                containment,
                is_table,
                doc_attno,
                SIFT_AGG_IXPR_VATT,
                num_ok,
                iv,
            ) as i32
                != 4
            {
                return Ok(false);
            }
            let mt = self.numeric_member_test(path, jbv_ptr)?;
            self.tests.push(mt);
            return Ok(true);
        }
        let sch = rel_leaves_schema(self.rel)?;
        let (store, ctype) = unsafe {
            let d = &*(*sch).cols.add(leaf as usize);
            (i32::from(d.store), i32::from(d.col_type))
        };
        match classify_scalar_lower(
            kind,
            store,
            ctype,
            containment,
            is_table,
            doc_attno,
            SIFT_AGG_IXPR_VATT,
            num_ok,
            iv,
        ) as i32
        {
            1 => {
                self.type_test(leaf, "null")?;
                Ok(true)
            }
            2 => {
                self.type_test(leaf, "string")?;
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let s = unsafe { opt_slice(vi[2] as usize as *const u8, vi[3] as usize) };
                self.tests
                    .push(self.equals_expr(v, TEXTOID, cstring_text_datum(s)?)?);
                Ok(true)
            }
            3 => {
                self.type_test(leaf, "boolean")?;
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let bs: &[u8] = if vi[2] != 0 { b"true" } else { b"false" };
                self.tests
                    .push(self.equals_expr(v, TEXTOID, cstring_text_datum(bs)?)?);
                Ok(true)
            }
            4 => {
                let mt = self.numeric_member_test(path, jbv_ptr)?;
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
        if s1_ast_q(31, obj_ptr, it_state.as_mut_ptr() as usize as u64, 0, 0, 19)?[0] == 0 {
            return Ok(false);
        }
        let mut val_buf = [0u64; 8];
        loop {
            let step = s1_ast_q(
                31,
                it_state.as_mut_ptr() as usize as u64,
                val_buf.as_mut_ptr() as usize as u64,
                0,
                0,
                20,
            )?;
            if step[0] == 0 {
                return Ok(true);
            }
            let kbytes =
                unsafe { opt_slice(step[1] as usize as *const u8, step[2] as usize) }.to_vec();
            let mut at = path.to_vec();
            at.push(kbytes);
            if step[3] != 0 {
                if step[3] == 1 || !self.lower_object(&at, step[3])? {
                    return Ok(false);
                }
            } else if !self.lower_scalar(&at, val_buf.as_ptr() as usize as u64, true)? {
                return Ok(false);
            }
        }
    }
    fn doc_path(&mut self, e: u64) -> Result<Option<Vec<Vec<u8>>>, SiftError> {
        let Some((p, _)) = jq_run(2, 0, 0, e)? else {
            return Ok(None);
        };
        let Some(att) = doc_of(self.rel, p.doc.0)? else {
            return Ok(None);
        };
        self.doc = p.doc.0;
        self.att = att;
        Ok(Some(p.keys))
    }
    fn lower_contains(&mut self, lhs: u64, rhs: u64) -> Result<bool, SiftError> {
        let rc = jsonb_const_node(rhs)?;
        if rc == 0 {
            return Ok(false);
        }
        let jb = s1_ast_q(31, rc, 0, 0, 0, 21)?;
        if jb[0] == 0 || jb[1] == 0 {
            return Ok(false);
        }
        let Some(path) = self.doc_path(lhs)? else {
            return Ok(false);
        };
        self.lower_object(&path, jb[0])
    }
    fn lower_positive(&mut self, clause: u64) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause)? else {
            return Ok(false);
        };
        if fid == F_JSONB_CONTAINS {
            self.lower_contains(a0, a1)
        } else if fid == F_JSONB_CONTAINED {
            self.lower_contains(a1, a0)
        } else if fid == F_JSONB_EQ {
            let c0 = jsonb_const_node(a0)?;
            let (lhs, rc) = if c0 != 0 {
                (a1, c0)
            } else {
                (a0, jsonb_const_node(a1)?)
            };
            if rc == 0 {
                return Ok(false);
            }
            let mut val_buf = [0u64; 8];
            if s1_ast_q(31, rc, val_buf.as_mut_ptr() as usize as u64, 0, 0, 22)?[0] == 0 {
                return Ok(false);
            }
            let Some(path) = self.doc_path(lhs)? else {
                return Ok(false);
            };
            if path.is_empty() {
                return Ok(false);
            }
            self.lower_scalar(&path, val_buf.as_ptr() as usize as u64, false)
        } else {
            Ok(false)
        }
    }
    fn lower_none(&mut self, clause: u64) -> Result<bool, SiftError> {
        if !self.lower_positive(clause)? {
            return Ok(false);
        }
        let expl = pg_node_list(&self.tests, true)?;
        let bt = pg_make_node(4, [expl, BOOL_IS_NOT_TRUE, 0, 0, 0, 0], -1)?;
        self.tests = vec![bt];
        Ok(true)
    }
    fn lower_negated(&mut self, clause: u64) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause)? else {
            return Ok(false);
        };
        let lhs = if fid == F_JSONB_CONTAINED {
            pg_fields::strip(a1 as *const _)
        } else if fid == F_JSONB_CONTAINS {
            pg_fields::strip(a0 as *const _)
        } else {
            0
        };
        if lhs == 0 || pg_fields::tag(lhs as *const _) != TAG_VAR || !self.lower_none(clause)? {
            return Ok(false);
        }
        let vatt = ((pg_fields::var_info(lhs as *const _) >> 16) & 0xffff) as i16;
        if s1_ast_6(31, [self.rel, 0, 0, 0, 0, 0], 23, i64::from(vatt))?[0] != 0 {
            return Ok(true);
        }
        let sch = rel_leaves_schema(self.rel)?;
        let mut pres = 0u64;
        if !sch.is_null() {
            let (ncols, cols) = unsafe { ((*sch).ncols, (*sch).cols) };
            for c in 0..ncols {
                let d = unsafe { &*cols.add(c as usize) };
                if i32::from(d.attno) == self.att && col_def_is_present(d) {
                    pres = self.vatt(SIFT_AGG_JHELD_VATT, c, INT8OID)?;
                    break;
                }
            }
        }
        let arg = if pres != 0 {
            pres
        } else {
            native_ast::copy(lhs as *const _)?
        };
        self.tests
            .push(pg_make_node(5, [arg, IS_NOT_NULL_TEST, 0, 0, 0, 0], 0)?);
        Ok(true)
    }
    fn lower_path_exists(&mut self, e: u64) -> Result<bool, SiftError> {
        unsafe {
            let Some((fid, args)) = op_or_func_info(e)? else {
                return Ok(false);
            };
            let nargs = pg_fields::length(args as *const _);
            if !((fid == F_JSONB_PATH_EXISTS_OPR && nargs == 2)
                || (fid == F_JSONB_PATH_EXISTS && nargs == 4))
            {
                return Ok(false);
            }
            let vars_arg = if nargs == 4 {
                let s4 = pg_fields::strip((pg_fields::nth(args as *const _, 3)) as *const _);
                if s4 == 0 || pg_fields::tag(s4 as *const _) != TAG_CONST {
                    return Ok(false);
                }
                let ci = pg_fields::const_info(s4 as *const _);
                if (ci >> 32) != 0 || (s1_ast_q(5, s4, 0, 0, 0, 0)?[0] & 0xff) == 0 {
                    return Ok(false);
                }
                pg_fields::nth(args as *const _, 2)
            } else {
                0
            };
            let pc = pg_fields::strip((pg_fields::nth(args as *const _, 1)) as *const _);
            if pc == 0
                || pg_fields::tag(pc as *const _) != TAG_CONST
                || (pg_fields::const_info(pc as *const _) >> 32) != 0
            {
                return Ok(false);
            }
            let mut jp_v = [0u64; 12];
            let mut jp_nx = [0u64; 12];
            let init = s1_ast_6(
                31,
                [pc, jp_v.as_mut_ptr() as usize as u64, vars_arg, 0, 0, 0],
                24,
                0,
            )?;
            if init[0] == 0 {
                return Ok(false);
            }
            let jp_vars = init[1];
            let Some(mut path) = self.doc_path(pg_fields::nth(args as *const _, 0))? else {
                return Ok(false);
            };
            loop {
                let st = s1_ast_6(
                    31,
                    [
                        jp_v.as_mut_ptr() as usize as u64,
                        jp_nx.as_mut_ptr() as usize as u64,
                        0,
                        0,
                        0,
                        0,
                    ],
                    24,
                    1,
                )?;
                if st[0] == 1 {
                    path.push(opt_slice(st[1] as usize as *const u8, st[2] as usize).to_vec());
                } else if st[0] == 2 {
                    break;
                } else {
                    return Ok(false);
                }
            }
            let mut out_jp = [0u64; 8];
            if s1_ast_6(
                31,
                [
                    jp_nx.as_mut_ptr() as usize as u64,
                    jp_vars,
                    out_jp.as_mut_ptr() as usize as u64,
                    0,
                    0,
                    0,
                ],
                24,
                2,
            )?[0]
                == 0
            {
                return Ok(false);
            }
            let ne = out_jp[1] != 0;
            let lit_kind = out_jp[2] as u8;
            let num_ok = out_jp[3] != 0;
            let iv = out_jp[4] as i64;
            let lit_s = out_jp[5];
            let lit_len = out_jp[6] as usize;
            let lit_b = out_jp[7] != 0;
            let leaf = self.path_leaf(&path)?;
            if leaf < 0 {
                return Ok(false);
            }
            let sch = rel_leaves_schema(self.rel)?;
            let (store, ctype) = {
                let d = &*(*sch).cols.add(leaf as usize);
                (i32::from(d.store), i32::from(d.col_type))
            };
            let Some(arms) = plan_path_exists_arms(lit_kind, ne, store, ctype, num_ok, iv) else {
                return Ok(false);
            };
            let mut cw_nodes = Vec::with_capacity(arms.len());
            for arm in arms {
                let tv = self.vatt(SIFT_AGG_JTYPE_VATT, leaf, TEXTOID)?;
                let is_t =
                    self.equals_expr(tv, TEXTOID, cstring_text_datum(arm.json_type.as_bytes())?)?;
                let (cond, res) = if arm.kind == 0 {
                    (
                        0u64,
                        pg_make_const(
                            BOOLOID,
                            u64::from(arm.const_val),
                            -1,
                            1,
                            false,
                            true,
                            0,
                            false,
                        )?,
                    )
                } else if arm.kind == 1 {
                    let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                    let dv = if lit_kind == b's' {
                        cstring_text_datum(opt_slice(lit_s as usize as *const u8, lit_len))?
                    } else {
                        cstring_text_datum(if lit_b { b"true" } else { b"false" })?
                    };
                    (0u64, self.compare_expr(v, TEXTOID, ne, dv)?)
                } else {
                    let held = self.vatt(SIFT_AGG_JHELD_VATT, leaf, INT8OID)?;
                    let nt = pg_make_node(
                        5,
                        [
                            native_ast::copy(held as *const _)?,
                            IS_NOT_NULL_TEST,
                            0,
                            0,
                            0,
                            0,
                        ],
                        0,
                    )?;
                    (nt, self.compare_expr(held, INT8OID, ne, iv as u64)?)
                };
                let w_expr = if cond == 0 {
                    is_t
                } else {
                    native_ast::conjunction(is_t as *const _, cond as *const _)?
                };
                cw_nodes.push(pg_make_node(1, [w_expr, res, 0, 0, 0, 0], -1)?);
            }
            let def = pg_make_const(BOOLOID, 0, -1, 1, true, true, 0, false)?;
            let ce = pg_make_node(
                2,
                [
                    u64::from(BOOLOID),
                    0,
                    pg_node_list(&cw_nodes, false)?,
                    def,
                    0,
                    0,
                ],
                -1,
            )?;
            self.tests = vec![ce];
            Ok(true)
        }
    }
}
pub fn contains_quals(rel: u64, clause: u64) -> Result<u64, SiftError> {
    let ri = s1_ast_q(31, rel, 0, 0, 0, 1)?;
    if ri[3] == 0 || ri[1] == 0 {
        return Ok(0);
    }
    let e = pg_fields::strip(clause as *const _);
    let mut l = Lower {
        rel,
        relid: ri[0] & 0xffff_ffff,
        doc: 0,
        att: 0,
        tests: Vec::new(),
    };
    let not_arg = s1_ast_q(31, e, 0, 0, 0, 25)?[0];
    let ok = if not_arg != 0 {
        l.lower_negated(not_arg)?
    } else if pg_fields::tag(e as *const _) == TAG_BOOLTEST {
        let bt = s1_ast_q(7, e, 0, 0, 0, 0)?;
        if bt[0] == BOOL_IS_TRUE {
            l.lower_path_exists(pg_fields::strip((bt[1]) as *const _))?
                || l.lower_positive(bt[1])?
        } else if bt[0] == BOOL_IS_FALSE {
            l.lower_negated(bt[1])?
        } else if bt[0] == BOOL_IS_NOT_TRUE {
            l.lower_none(bt[1])?
        } else {
            false
        }
    } else {
        l.lower_path_exists(e)? || l.lower_positive(e)?
    };
    if ok {
        pg_node_list(&l.tests, false)
    } else {
        Ok(0)
    }
}
pub fn null_test_folded(rel: u64, n: u64) -> Result<u64, SiftError> {
    let tag = pg_fields::tag(n as *const _);
    let is_nt = tag == TAG_NULLTEST;
    let is_bt = tag == TAG_BOOLTEST;
    let (mut direct_nn, mut direct_is_not_null) = (false, false);
    if is_nt {
        let nf = native_ast::null_test(n as *const _);
        direct_is_not_null = (nf & 0xff) == IS_NOT_NULL_TEST;
        let arg = native_ast::null_arg(n as *const _);
        if ((nf >> 8) & 1) == 0 && pg_fields::tag(arg as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(arg as *const _);
            let relid = s1_ast_q(31, rel, 0, 0, 0, 1)?[0] & 0xffff_ffff;
            let vno = vp & 0xffff;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = (vp >> 32) & 0xffff;
            let no_nulling = ((vp >> 48) & 1) != 0;
            direct_nn = vno == relid
                && vls == 0
                && no_nulling
                && s1_ast_6(31, [rel, 0, 0, 0, 0, 0], 23, i64::from(vatt))?[0] != 0;
        }
    }
    let (arg, bt_t) = if is_bt {
        let bt = s1_ast_q(7, n, 0, 0, 0, 0)?;
        (bt[1], bt[0] as i32)
    } else {
        (s1_ast_q(31, n, 0, 0, 0, 25)?[0], -1)
    };
    let arg_nt = arg != 0
        && pg_fields::tag(arg as *const _) == TAG_NULLTEST
        && ((native_ast::null_test(arg as *const _) >> 8) & 1) == 0;
    let disc = if arg_nt {
        let inner = native_ast::null_arg(arg as *const _);
        !(native_ast::raises(inner as *const _)? != 0)
            && !(native_ast::volatile(inner as *const _)? != 0)
            && !(native_ast::subplans(inner as *const _)? != 0)
    } else {
        false
    };
    let act = classify_null_test_fold(direct_nn, direct_is_not_null, arg_nt, bt_t, disc) as i32;
    match act {
        1 | 2 => pg_make_const(BOOLOID, u64::from(act == 2), -1, 1, false, true, 0, false),
        3 => native_ast::copy(arg as *const _),
        4 => {
            let cur = native_ast::null_test(arg as *const _) & 0xff;
            let negated = if cur == IS_NULL_TEST {
                IS_NOT_NULL_TEST
            } else {
                IS_NULL_TEST
            };
            let inner = native_ast::copy((native_ast::null_arg(arg as *const _)) as *const _)?;
            pg_make_node(5, [inner, negated, 0, 0, 0, 0], 0)
        }
        _ => Ok(0),
    }
}
pub fn map_contains(vs: &VarsState, e: u64) -> Result<u64, SiftError> {
    if vs.member_fn == 0 || e == 0 {
        return Ok(0);
    }
    let Some((fid, args)) = op_or_func_info(e)? else {
        return Ok(0);
    };
    if fid != F_JSONB_CONTAINS || pg_fields::length(args as *const _) != 2 {
        return Ok(0);
    }
    let doc = pg_fields::strip((pg_fields::nth(args as *const _, 0)) as *const _);
    let pat = pg_fields::nth(args as *const _, 1);
    if doc == 0 || pg_fields::tag(doc as *const _) != TAG_VAR {
        return Ok(0);
    }
    let pc = jsonb_const_node(pat)?;
    if pc == 0 {
        return Ok(0);
    }
    let jb = s1_ast_q(31, pc, 0, 0, 0, 21)?;
    if jb[0] == 0 || jb[1] == 0 || jb[2] == 0 {
        return Ok(0);
    }
    let relid = s1_ast_q(31, vs.rel, 0, 0, 0, 1)?[0] & 0xffff_ffff;
    let mut it_state = [0u64; 4];
    if s1_ast_q(31, jb[0], it_state.as_mut_ptr() as usize as u64, 0, 0, 19)?[0] == 0 {
        return Ok(0);
    }
    let mut val_buf = [0u64; 8];
    let mut tests = Vec::new();
    loop {
        let step = s1_ast_q(
            31,
            it_state.as_mut_ptr() as usize as u64,
            val_buf.as_mut_ptr() as usize as u64,
            0,
            0,
            20,
        )?;
        if step[0] == 0 {
            break;
        }
        if step[3] != 0 {
            return Ok(0);
        }
        let kbytes = unsafe { opt_slice(step[1] as usize as *const u8, step[2] as usize) };
        let kconst = pg_make_const(
            TEXTOID,
            cstring_text_datum(kbytes)?,
            -1,
            -1,
            false,
            false,
            DEFAULT_COLLATION_OID,
            false,
        )?;
        let arrow = s1_ast_6(31, [doc, kconst, 0, 0, 0, 0], 26, 0)?[0];
        let mv = s1_ast_6(31, [vs.member_fn, vs.member_arg, arrow, 0, 0, 0], 27, 0)?;
        let att = mv[0] as i64 as i32;
        if att == 0 || (mv[1] as u32) != JSONBOID {
            return Ok(0);
        }
        let v = s1_ast_6(
            101,
            [relid, u64::from(JSONBOID), 0, 0, 0, 0],
            i64::from(att),
            -1,
        )?[0];
        let jbd = s1_ast_q(31, val_buf.as_ptr() as usize as u64, 0, 0, 0, 17)?[0];
        let vc = pg_make_const(JSONBOID, jbd, -1, -1, false, false, 0, false)?;
        let fargs = pg_list_op(2, [v, vc, 0, 0, 0, 0])?;
        tests.push(pg_make_node(
            7,
            [u64::from(F_JSONB_EQ), u64::from(BOOLOID), fargs, 0, 0, 0],
            COERCE_EXPLICIT_CALL,
        )?);
    }
    pg_node_list(&tests, true)
}
