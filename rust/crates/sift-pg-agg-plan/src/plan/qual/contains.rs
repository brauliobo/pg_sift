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
    BOOL_IS_FALSE, BOOL_IS_NOT_TRUE, IS_NOT_NULL_TEST, SIFT_AGG_IXPR_VATT, SIFT_AGG_JTYPE_VATT,
    VarsState, col_def_has_kinds, col_def_is_present, cstr_from_u64, cstring_text_datum, doc_of,
    jq_run, rel_leaves_schema,
};
use crate::plan::s1::ast;
use crate::plan::s1::host::{pg_make_const, pg_make_op};
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_col_am::qual_contains::{
    classify_null_test_fold, classify_scalar_lower, format_leaf_path, plan_path_exists_arms,
};
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
fn jsonb_const_node(e: *mut PgNode) -> Result<*mut c_void, SiftError> {
    let p = pg_fields::strip(e.cast_const()).cast::<PgNode>();
    if p.is_null() || pg_fields::tag(p.cast_const()) != TAG_CONST {
        return Ok(ptr::null_mut());
    }
    let ci = pg_fields::const_info(p.cast_const());
    Ok(if (ci >> 32) == 0 && (ci as u32) == JSONBOID {
        p.cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    })
}
use crate::abi::consts::TEXT_EQUAL_OPERATOR;
fn op_or_func_info(e: *mut PgNode) -> Result<Option<(u32, *mut PgList)>, SiftError> {
    let tag = pg_fields::tag(e.cast_const());
    if tag == TAG_OPEXPR {
        Ok(Some((
            native_ast::opcode(e.cast_const())? as u32,
            pg_fields::op_args(e.cast_const()),
        )))
    } else if tag == TAG_FUNCEXPR {
        Ok(Some((
            pg_fields::function(e.cast_const()) as u32,
            pg_fields::func_args(e.cast_const()).cast::<PgList>(),
        )))
    } else {
        Ok(None)
    }
}
fn op2_info(clause: *mut PgNode) -> Result<Option<(u32, *mut PgNode, *mut PgNode)>, SiftError> {
    let op = pg_fields::strip(clause.cast_const()).cast::<PgNode>();
    if op.is_null() || pg_fields::tag(op.cast_const()) != TAG_OPEXPR {
        return Ok(None);
    }
    let args = pg_fields::op_args(op.cast_const());
    if pg_fields::length(args.cast_const()) != 2 {
        return Ok(None);
    }
    Ok(Some((
        native_ast::opcode(op.cast_const())? as u32,
        pg_fields::nth(args.cast_const(), 0).cast::<PgNode>(),
        pg_fields::nth(args.cast_const(), 1).cast::<PgNode>(),
    )))
}
struct Lower {
    rel: u64,
    relid: u64,
    doc: *mut PgNode,
    att: c_int,
    tests: Vec<u64>,
}
impl Lower {
    fn vatt(&self, base: i32, leaf: i32, typid: u32) -> Result<*mut c_void, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        Ok(ast::make_var(
            self.relid,
            u64::from(typid),
            u64::from(coll),
            i64::from(base + leaf),
            -1,
        )? as usize as *mut c_void)
    }
    fn equals_expr(&self, var: *mut c_void, typid: u32, value: u64) -> Result<u64, SiftError> {
        let coll = if typid == TEXTOID { C_COLLATION_OID } else { 0 };
        let opno = if typid == TEXTOID {
            TEXT_EQUAL_OPERATOR
        } else {
            crate::plan::s1::qual::jsonb::family_member()? as u32
        };
        let c = pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
            ty: typid,
            val: value,
            typmod: -1,
            len: if typid == TEXTOID { -1 } else { 8 },
            isnull: false,
            byval: typid != TEXTOID,
            collid: coll,
            num_from_i64: false,
        })?;
        pg_make_op(crate::plan::s1::host::PgMakeOpArgs {
            opno,
            restype: BOOLOID,
            l: var,
            r: c,
            collid: coll,
            name: None,
            lt: 0,
            rt: 0,
        })
    }
    fn compare_expr(
        &self,
        var: *mut c_void,
        typid: u32,
        ne: bool,
        value: u64,
    ) -> Result<u64, SiftError> {
        let e = self.equals_expr(var, typid, value)? as usize as *mut PgNode;
        if ne {
            let opno = pg_fields::operator(e.cast_const()) as u32;
            let neg = native_ast::negator(u32::from(opno))? as u32;
            let _ = crate::plan::s1::qual::jsonb::set_op(e.cast(), u64::from(neg))?;
        }
        Ok((e) as usize as u64)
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
                && let Some(fmt) =
                    format_leaf_path(cstr_from_u64(d.name.cast_mut().cast::<c_void>()), &kstrs)
                && fmt == cstr_from_u64(d.path.cast_mut().cast::<c_void>())
            {
                return Ok(c);
            }
        }
        Ok(-1)
    }
    fn numeric_member_test(
        &self,
        path: &[Vec<u8>],
        jbv_ptr: *mut c_void,
    ) -> Result<u64, SiftError> {
        let mut member = native_ast::copy(self.doc.cast_const())?;
        for k in path {
            let name = make_varlena_const(TEXTOID, cstring_text_datum(k)?, DEFAULT_COLLATION_OID)?;
            let args = ast::list2(member, name)?;
            member =
                ast::make_function(u64::from(F_JSONB_OBJECT_FIELD), u64::from(JSONBOID), args)?[0];
        }
        let jb_datum = crate::plan::s1::qual::jsonb::json_datum(jbv_ptr)?;
        let rhs = pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
            ty: JSONBOID,
            val: jb_datum,
            typmod: -1,
            len: -1,
            isnull: false,
            byval: false,
            collid: 0,
            num_from_i64: false,
        })? as usize as *mut c_void;
        let args = ast::list2(member, rhs)?;
        ast::make_function(u64::from(F_JSONB_EQ), u64::from(BOOLOID), args).map(|out| out[0])
    }
    fn lower_scalar(
        &mut self,
        path: &[Vec<u8>],
        jbv_ptr: *mut c_void,
        containment: bool,
    ) -> Result<bool, SiftError> {
        let leaf = self.path_leaf(path)?;
        let ri = crate::plan::s1::qual::jsonb::features(self.rel)?;
        let is_table = ((ri.0 >> 32) & 1) != 0;
        let doc_attno = ((pg_fields::var_info(self.doc.cast_const()) >> 16) & 0xffff) as i16 as i32;
        let vi = crate::plan::s1::qual::jsonb::json_literal(jbv_ptr)?;
        let kind = vi.0 as i64 as i32;
        let num_ok = (vi.1 & 1) != 0;
        let iv = vi.2 as i64;
        if leaf < 0 {
            if kind != 3 {
                return Ok(false);
            }
            let pl = keys_to_pg_list(path)?;
            let mo =
                crate::plan::s1::qual::jsonb::json_path_leaf(self.rel, pl, 1, i64::from(self.att))?;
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
            let mt = self.numeric_member_test(path, jbv_ptr)?;
            self.tests.push(mt);
            return Ok(true);
        }
        let sch = rel_leaves_schema(self.rel)?;
        let (store, ctype) = unsafe {
            let d = &*(*sch).cols.add(leaf as usize);
            (i32::from(d.store), i32::from(d.col_type))
        };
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
                let s = unsafe { opt_slice(vi.2 as usize as *const u8, vi.3 as usize) };
                self.tests
                    .push(self.equals_expr(v, TEXTOID, cstring_text_datum(s)?)?);
                Ok(true)
            }
            3 => {
                self.type_test(leaf, "boolean")?;
                let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                let bs: &[u8] = if vi.2 != 0 { b"true" } else { b"false" };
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
        if crate::plan::s1::qual::jsonb::json_iter(
            obj_ptr as usize as *mut c_void,
            it_state.as_mut_ptr().cast(),
        )? == 0
        {
            return Ok(false);
        }
        let mut val_buf = [0u64; 8];
        loop {
            let step = crate::plan::s1::qual::jsonb::json_next(
                it_state.as_mut_ptr().cast(),
                val_buf.as_mut_ptr().cast(),
            )?;
            if step.0 == 0 {
                return Ok(true);
            }
            let kbytes =
                unsafe { opt_slice(step.1 as usize as *const u8, step.2 as usize) }.to_vec();
            let mut at = path.to_vec();
            at.push(kbytes);
            if step.3 != 0 {
                if step.3 == 1 || !self.lower_object(&at, step.3)? {
                    return Ok(false);
                }
            } else if !self.lower_scalar(&at, val_buf.as_ptr().cast_mut().cast(), true)? {
                return Ok(false);
            }
        }
    }
    fn doc_path(&mut self, e: *mut c_void) -> Result<Option<Vec<Vec<u8>>>, SiftError> {
        let Some((p, _)) = jq_run(2, 0, 0, (e) as usize as u64)? else {
            return Ok(None);
        };
        let Some(att) = doc_of(self.rel, p.doc.0)? else {
            return Ok(None);
        };
        self.doc = p.doc.0 as usize as *mut PgNode;
        self.att = att;
        Ok(Some(p.keys))
    }
    fn lower_contains(&mut self, lhs: *mut c_void, rhs: *mut c_void) -> Result<bool, SiftError> {
        let rc = jsonb_const_node(rhs.cast())?;
        if rc.is_null() {
            return Ok(false);
        }
        let jb = crate::plan::s1::qual::jsonb::json_root(rc)?;
        if jb.0 == 0 || jb.1 == 0 {
            return Ok(false);
        }
        let Some(path) = self.doc_path(lhs)? else {
            return Ok(false);
        };
        self.lower_object(&path, jb.0)
    }
    fn lower_positive(&mut self, clause: *mut c_void) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause.cast())? else {
            return Ok(false);
        };
        if fid == F_JSONB_CONTAINS {
            self.lower_contains(a0.cast(), a1.cast())
        } else if fid == F_JSONB_CONTAINED {
            self.lower_contains(a1.cast(), a0.cast())
        } else if fid == F_JSONB_EQ {
            let c0 = jsonb_const_node(a0)?;
            let (lhs, rc) = if !c0.is_null() {
                (a1.cast::<c_void>(), c0)
            } else {
                (a0.cast::<c_void>(), jsonb_const_node(a1)?)
            };
            if rc.is_null() {
                return Ok(false);
            }
            let mut val_buf = [0u64; 8];
            if crate::plan::s1::qual::jsonb::jsonb_json_root(rc, val_buf.as_mut_ptr().cast())? == 0
            {
                return Ok(false);
            }
            let Some(path) = self.doc_path(lhs)? else {
                return Ok(false);
            };
            if path.is_empty() {
                return Ok(false);
            }
            self.lower_scalar(&path, val_buf.as_ptr().cast_mut().cast(), false)
        } else {
            Ok(false)
        }
    }
    fn lower_none(&mut self, clause: *mut c_void) -> Result<bool, SiftError> {
        if !self.lower_positive(clause)? {
            return Ok(false);
        }
        let expl = pg_node_list(&self.tests, true)?;
        let bt = ast::make_null_test(expl, BOOL_IS_NOT_TRUE, -1)?;
        self.tests = vec![bt];
        Ok(true)
    }
    fn lower_negated(&mut self, clause: *mut c_void) -> Result<bool, SiftError> {
        let Some((fid, a0, a1)) = op2_info(clause.cast())? else {
            return Ok(false);
        };
        let lhs = if fid == F_JSONB_CONTAINED {
            pg_fields::strip(a1.cast_const()).cast::<PgNode>()
        } else if fid == F_JSONB_CONTAINS {
            pg_fields::strip(a0.cast_const()).cast::<PgNode>()
        } else {
            ptr::null_mut::<PgNode>()
        };
        if lhs.is_null()
            || pg_fields::tag(lhs.cast_const()) != TAG_VAR
            || !self.lower_none(clause)?
        {
            return Ok(false);
        }
        let vatt = ((pg_fields::var_info(lhs.cast_const()) >> 16) & 0xffff) as i16;
        if crate::plan::s1::qual::jsonb::member(self.rel, i64::from(vatt))? != 0 {
            return Ok(true);
        }
        let sch = rel_leaves_schema(self.rel)?;
        let mut pres = ptr::null_mut::<c_void>();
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
        let arg = if !pres.is_null() {
            pres as usize as u64
        } else {
            native_ast::copy(lhs.cast_const())?
        };
        self.tests
            .push(ast::make_boolean_test(arg, IS_NOT_NULL_TEST)?[0]);
        Ok(true)
    }
    fn lower_path_exists(&mut self, e: *mut c_void) -> Result<bool, SiftError> {
        unsafe {
            let Some((fid, args)) = op_or_func_info(e.cast())? else {
                return Ok(false);
            };
            let nargs = pg_fields::length(args.cast_const());
            if !((fid == F_JSONB_PATH_EXISTS_OPR && nargs == 2)
                || (fid == F_JSONB_PATH_EXISTS && nargs == 4))
            {
                return Ok(false);
            }
            let vars_arg = if nargs == 4 {
                let s4 = pg_fields::strip((pg_fields::nth(args.cast_const(), 3)).cast())
                    .cast::<PgNode>();
                if s4.is_null() || pg_fields::tag(s4.cast_const()) != TAG_CONST {
                    return Ok(false);
                }
                let ci = pg_fields::const_info(s4.cast_const());
                if (ci >> 32) != 0 || (ast::const_value(s4.cast())? & 0xff) == 0 {
                    return Ok(false);
                }
                pg_fields::nth(args.cast_const(), 2)
            } else {
                ptr::null_mut::<c_void>()
            };
            let pc =
                pg_fields::strip((pg_fields::nth(args.cast_const(), 1)).cast()).cast::<PgNode>();
            if pc.is_null()
                || pg_fields::tag(pc.cast_const()) != TAG_CONST
                || (pg_fields::const_info(pc.cast_const()) >> 32) != 0
            {
                return Ok(false);
            }
            let mut jp_v = [0u64; 12];
            let mut jp_nx = [0u64; 12];
            let init = crate::plan::s1::qual::jsonb::path_vars(
                pc.cast(),
                jp_v.as_mut_ptr().cast(),
                vars_arg,
            )?;
            if init.0 == 0 {
                return Ok(false);
            }
            let jp_vars = init.1 as usize as *mut c_void;
            let Some(mut path) = self.doc_path(pg_fields::nth(args.cast_const(), 0))? else {
                return Ok(false);
            };
            loop {
                let st = crate::plan::s1::qual::jsonb::path_next(
                    jp_v.as_mut_ptr().cast(),
                    jp_nx.as_mut_ptr().cast(),
                )?;
                if st.0 == 1 {
                    path.push(opt_slice(st.1 as usize as *const u8, st.2 as usize).to_vec());
                } else if st.0 == 2 {
                    break;
                } else {
                    return Ok(false);
                }
            }
            let mut out_jp = [0u64; 8];
            if crate::plan::s1::qual::jsonb::path_arg(
                jp_nx.as_mut_ptr().cast(),
                jp_vars,
                out_jp.as_mut_ptr().cast(),
            )? == 0
            {
                return Ok(false);
            }
            let ne = out_jp[1] != 0;
            let lit_kind = out_jp[2] as u8;
            let num_ok = out_jp[3] != 0;
            let iv = out_jp[4] as i64;
            let lit_s = out_jp[5] as usize as *mut c_void;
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
                        ptr::null_mut::<PgNode>(),
                        pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
                            ty: BOOLOID,
                            val: u64::from(arm.const_val),
                            typmod: -1,
                            len: 1,
                            isnull: false,
                            byval: true,
                            collid: 0,
                            num_from_i64: false,
                        })?,
                    )
                } else if arm.kind == 1 {
                    let v = self.vatt(SIFT_AGG_JTEXT_VATT, leaf, TEXTOID)?;
                    let dv = if lit_kind == b's' {
                        cstring_text_datum(opt_slice(lit_s.cast::<u8>(), lit_len))?
                    } else {
                        cstring_text_datum(if lit_b { b"true" } else { b"false" })?
                    };
                    (
                        ptr::null_mut::<PgNode>(),
                        self.compare_expr(v, TEXTOID, ne, dv)?,
                    )
                } else {
                    let held = self
                        .vatt(SIFT_AGG_JHELD_VATT, leaf, INT8OID)?
                        .cast::<sift_abi::PgNode>();
                    let nt = ast::make_boolean_test(
                        native_ast::copy(held.cast_const())?,
                        IS_NOT_NULL_TEST,
                    )?[0] as usize as *mut c_void;
                    (
                        nt.cast::<PgNode>(),
                        self.compare_expr(held.cast(), INT8OID, ne, iv as u64)?,
                    )
                };
                let w_expr = if cond.is_null() {
                    is_t
                } else {
                    native_ast::conjunction(is_t as *const _, cond.cast_const())?
                };
                cw_nodes.push(ast::make_case_when(w_expr, res)?);
            }
            let def = pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
                ty: BOOLOID,
                val: 0,
                typmod: -1,
                len: 1,
                isnull: true,
                byval: true,
                collid: 0,
                num_from_i64: false,
            })?;
            let ce = ast::make_case(
                u64::from(BOOLOID),
                0,
                pg_node_list(&cw_nodes, false)?,
                def,
                0,
            )?;
            self.tests = vec![(ce) as usize as u64];
            Ok(true)
        }
    }
}
pub fn contains_quals(rel: u64, clause: u64) -> Result<u64, SiftError> {
    let ri = crate::plan::s1::qual::jsonb::features(rel)?;
    if ri.3 == 0 || ri.1 == 0 {
        return Ok(0);
    }
    let e = pg_fields::strip(clause as *const _).cast::<PgNode>();
    let mut l = Lower {
        rel,
        relid: ri.0 & 0xffff_ffff,
        doc: ptr::null_mut(),
        att: 0,
        tests: Vec::new(),
    };
    let not_arg = crate::plan::s1::qual::jsonb::is_not(e.cast())?;
    let ok = if !not_arg.is_null() {
        l.lower_negated(not_arg)?
    } else if pg_fields::tag(e.cast_const()) == TAG_BOOLTEST {
        let bt = ast::booleantest_arg_fields(e.cast())?;
        if bt.0 == BOOL_IS_TRUE {
            l.lower_path_exists(pg_fields::strip(bt.1 as *const _))?
                || l.lower_positive(bt.1 as usize as *mut c_void)?
        } else if bt.0 == BOOL_IS_FALSE {
            l.lower_negated(bt.1 as usize as *mut c_void)?
        } else if bt.0 == BOOL_IS_NOT_TRUE {
            l.lower_none(bt.1 as usize as *mut c_void)?
        } else {
            false
        }
    } else {
        l.lower_path_exists(e.cast())? || l.lower_positive(e.cast())?
    };
    if ok {
        pg_node_list(&l.tests, false)
    } else {
        Ok(0)
    }
}
pub fn null_test_folded(rel: u64, n: *mut PgNode) -> Result<u64, SiftError> {
    let tag = pg_fields::tag(n.cast_const());
    let is_nt = tag == TAG_NULLTEST;
    let is_bt = tag == TAG_BOOLTEST;
    let (mut direct_nn, mut direct_is_not_null) = (false, false);
    if is_nt {
        let nf = native_ast::null_test(n.cast_const());
        direct_is_not_null = (nf & 0xff) == IS_NOT_NULL_TEST;
        let arg = native_ast::null_arg(n.cast_const()) as usize as *mut PgNode;
        if ((nf >> 8) & 1) == 0 && pg_fields::tag(arg.cast_const()) == TAG_VAR {
            let vp = pg_fields::var_info(arg.cast_const());
            let relid = crate::plan::s1::qual::jsonb::features(rel)?.0 & 0xffff_ffff;
            let vno = vp & 0xffff;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = (vp >> 32) & 0xffff;
            let no_nulling = ((vp >> 48) & 1) != 0;
            direct_nn = vno == relid
                && vls == 0
                && no_nulling
                && crate::plan::s1::qual::jsonb::member(rel, i64::from(vatt))? != 0;
        }
    }
    let (arg, bt_t) = if is_bt {
        let bt = ast::booleantest_arg_fields(n.cast())?;
        (bt.1 as usize as *mut PgNode, bt.0 as i32)
    } else {
        (
            crate::plan::s1::qual::jsonb::is_not(n.cast())?.cast::<PgNode>(),
            -1,
        )
    };
    let arg_nt = !arg.is_null()
        && pg_fields::tag(arg.cast_const()) == TAG_NULLTEST
        && ((native_ast::null_test(arg.cast_const()) >> 8) & 1) == 0;
    let disc = if arg_nt {
        let inner = native_ast::null_arg(arg.cast_const()) as usize as *mut PgNode;
        !(native_ast::raises(inner.cast_const())? != 0)
            && !(native_ast::volatile(inner.cast_const())? != 0)
            && !(native_ast::subplans(inner.cast_const())? != 0)
    } else {
        false
    };
    let act = classify_null_test_fold(direct_nn, direct_is_not_null, arg_nt, bt_t, disc) as i32;
    match act {
        1 | 2 => pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
            ty: BOOLOID,
            val: u64::from(act == 2),
            typmod: -1,
            len: 1,
            isnull: false,
            byval: true,
            collid: 0,
            num_from_i64: false,
        }),
        3 => native_ast::copy(arg.cast_const()),
        4 => {
            let cur = native_ast::null_test(arg.cast_const()) & 0xff;
            let negated = if cur == IS_NULL_TEST {
                IS_NOT_NULL_TEST
            } else {
                IS_NULL_TEST
            };
            let inner = native_ast::copy((native_ast::null_arg(arg.cast_const())) as *const _)?;
            ast::make_boolean_test(inner, negated).map(|out| out[0])
        }
        _ => Ok(0),
    }
}
pub fn map_contains(vs: &VarsState, e: *mut c_void) -> Result<u64, SiftError> {
    if vs.member_fn == 0 || e.is_null() {
        return Ok(0);
    }
    let Some((fid, args)) = op_or_func_info(e.cast())? else {
        return Ok(0);
    };
    if fid != F_JSONB_CONTAINS || pg_fields::length(args.cast_const()) != 2 {
        return Ok(0);
    }
    let doc = pg_fields::strip((pg_fields::nth(args.cast_const(), 0)).cast()).cast::<PgNode>();
    let pat = pg_fields::nth(args.cast_const(), 1);
    if doc.is_null() || pg_fields::tag(doc.cast_const()) != TAG_VAR {
        return Ok(0);
    }
    let pc = jsonb_const_node(pat.cast())?;
    if pc.is_null() {
        return Ok(0);
    }
    let jb = crate::plan::s1::qual::jsonb::json_root(pc)?;
    if jb.0 == 0 || jb.1 == 0 || jb.2 == 0 {
        return Ok(0);
    }
    let relid = crate::plan::s1::qual::jsonb::features(vs.rel)?.0 & 0xffff_ffff;
    let mut it_state = [0u64; 4];
    if crate::plan::s1::qual::jsonb::json_iter(
        jb.0 as usize as *mut c_void,
        it_state.as_mut_ptr().cast(),
    )? == 0
    {
        return Ok(0);
    }
    let mut val_buf = [0u64; 8];
    let mut tests = Vec::new();
    loop {
        let step = crate::plan::s1::qual::jsonb::json_next(
            it_state.as_mut_ptr().cast(),
            val_buf.as_mut_ptr().cast(),
        )?;
        if step.0 == 0 {
            break;
        }
        if step.3 != 0 {
            return Ok(0);
        }
        let kbytes = unsafe { opt_slice(step.1 as usize as *const u8, step.2 as usize) };
        let kconst =
            make_varlena_const(TEXTOID, cstring_text_datum(kbytes)?, DEFAULT_COLLATION_OID)?;
        let arrow = crate::plan::s1::qual::jsonb::lookup_operator(doc.cast(), kconst)?;
        let mv = crate::plan::s1::qual::jsonb::jsonb_u2p(vs.member_fn, vs.member_arg, arrow)?;
        let att = mv.0 as i64 as i32;
        if att == 0 || (mv.1 as u32) != JSONBOID {
            return Ok(0);
        }
        let v = ast::make_var(relid, u64::from(JSONBOID), 0, i64::from(att), -1)?;
        let jbd = crate::plan::s1::qual::jsonb::json_datum(val_buf.as_ptr().cast_mut().cast())?;
        let vc = make_varlena_const(JSONBOID, jbd, 0)?;
        let fargs = ast::list2(v, vc)?;
        tests.push(ast::make_function(u64::from(F_JSONB_EQ), u64::from(BOOLOID), fargs)?[0]);
    }
    pg_node_list(&tests, true)
}

#[inline]
fn make_varlena_const(ty: u32, val: u64, collid: u32) -> Result<*mut c_void, SiftError> {
    Ok(pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
        ty,
        val,
        typmod: -1,
        len: -1,
        isnull: false,
        byval: false,
        collid,
        num_from_i64: false,
    })? as usize as *mut c_void)
}
