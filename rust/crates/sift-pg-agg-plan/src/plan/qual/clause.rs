use crate::abi::consts::{
    SIFT_CLAUSE_MAX_PREDS, SPK_F64, SPK_INT, SPK_STR, SPO_IN, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL,
};
use crate::hooks::pg_fields;
use crate::hooks::sift_in_set_build;
use crate::hooks::{sift_like_needle_borrow, sift_like_parse};
use crate::plan::consts::{SIFT_LIKE_OTHER, SPO_EQ};
use crate::plan::qual::predicate_map::{filter_num_map, filter_op_of, filter_pred_kind};
use crate::plan::s1::host::{
    S1Io, pg_list_op, pg_make_i32_const, pg_make_node, pg_make_null_const, s1_ast_6, s1_ast_q,
    s1_exec_q,
};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::agg::{SPO_LIKE, SPO_NOT_IN};
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred, CSiftPredStr, CSiftPredValue};
use sift_pg_core::sys::crt::host_cb as native_ast;
const SIFT_LIKE_PREFIX: u32 = 2;
use sift_pg_table::col_am::preds_core::SIFT_LIKE_EQUAL;
const F_TEXTLIKE: u32 = 850;
use crate::abi::consts::{PARAM_EXEC, PARAM_EXTERN};
use crate::plan::consts::{
    BOOL_IS_TRUE_ID as BOOL_IS_TRUE, IS_NULL_TEST_ID as IS_NULL_TEST, OR_EXPR_ID as OR_EXPR,
    TAG_BOOLEXPR, TAG_BOOLTEST, TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
struct FBuild {
    cx: u64,
    spec: u64,
    fcol: *mut CSiftAggCol,
    nfcols: *mut c_int,
    add: bool,
    params: bool,
    exec_params: bool,
    allow_unbound: bool,
    param_list: u64,
    estate: u64,
    ngroups: c_int,
    canon: u64,
}
impl FBuild {
    fn cput(&self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.canon != 0 && !bytes.is_empty() {
            let _ = s1_ast_q(
                10,
                self.canon,
                bytes.as_ptr() as usize as u64,
                bytes.len() as u64,
                0,
                0,
            )?;
        }
        Ok(())
    }
    fn fcol_idx(&mut self, var: u64) -> Result<c_int, SiftError> {
        unsafe {
            let vp = pg_fields::var_info(var as *const _);
            let varattno = ((vp >> 16) & 0xffff) as i16 as i32;
            let vartype = pg_fields::var_type(var as *const _) as u32;
            let vartypmod = native_ast::typmod(var as *const _)? as i32;
            let mut col = CSiftAggCol::default();
            let _ = s1_ast_6(
                1,
                [
                    self.spec,
                    u64::from(vartype),
                    vartypmod as u32 as u64,
                    (&mut col as *mut CSiftAggCol) as usize as u64,
                    0,
                    0,
                ],
                i64::from(varattno),
                0,
            )?;
            let nf = (*self.nfcols) as usize;
            for i in 0..nf {
                let existing = self.fcol.add(i) as usize as u64;
                let same = s1_ast_q(
                    21,
                    existing,
                    (&col as *const CSiftAggCol) as usize as u64,
                    0,
                    0,
                    10,
                )?[0];
                if same != 0 {
                    return Ok(i as c_int);
                }
            }
            if !self.add || nf >= SIFT_AGG_MAX_FCOLS {
                return Ok(-1);
            }
            *self.fcol.add(nf) = col;
            *self.nfcols = (nf + 1) as c_int;
            Ok(nf as c_int)
        }
    }
    fn str_of(&self, datum: u64) -> Result<CSiftPredStr, SiftError> {
        let out = s1_ast_q(4, datum, self.cx, 0, 0, 0)?;
        Ok(CSiftPredStr {
            bytes: out[0] as usize as *const u8,
            len: out[1] as u32,
        })
    }
    fn btree_op(opno: u32) -> Result<Option<u32>, SiftError> {
        let list = s1_ast_q(3, u64::from(opno), 0, 0, 0, 0)?[0];
        let len = pg_fields::length(list as *const _) as i64;
        for i in 0..len {
            let st = s1_ast_q(2, list, 0, 0, 0, i)?[0] as c_int;
            if let Some(op) = filter_op_of(st) {
                return Ok(Some(op));
            }
        }
        Ok(None)
    }
    fn filter_op(opno: u32) -> Result<Option<u32>, SiftError> {
        if let Some(op) = Self::btree_op(opno)? {
            return Ok(Some(op));
        }
        let neg = native_ast::negator(u32::from(opno))? as u32;
        if neg != 0 && Self::btree_op(neg)? == Some(SPO_EQ) {
            return Ok(Some(SPO_NE));
        }
        Ok(None)
    }
    fn pred_kind(ct: u32, vt: u32, op: u32) -> Result<Option<u32>, SiftError> {
        let cls = native_ast::type_class(u32::from(ct))? as u32;
        Ok(filter_pred_kind(cls, ct, vt, op))
    }
    fn set_const(
        &self,
        p: &mut CSiftPred,
        ct: u32,
        sc: c_int,
        consttype: u32,
        constisnull: bool,
        constvalue: u64,
    ) -> Result<bool, SiftError> {
        if ct == NUMERICOID {
            p.kind = SPK_INT;
            if constisnull || consttype != NUMERICOID {
                return Ok(false);
            }
            let out = s1_ast_q(6, constvalue, 0, 0, 0, i64::from(sc))?;
            let Some((op, i)) = filter_num_map(p.op, out[0] as u32, out[1] as i64) else {
                return Ok(false);
            };
            p.op = op;
            p.i = i;
            return Ok(true);
        }
        if constisnull {
            return Ok(false);
        }
        let Some(k) = Self::pred_kind(ct, consttype, p.op)? else {
            return Ok(false);
        };
        p.kind = k;
        if k == SPK_INT {
            p.i = match consttype {
                INT2OID => constvalue as i16 as i64,
                INT4OID | DATEOID => constvalue as i32 as i64,
                BOOLOID => i64::from((constvalue & 0xff) != 0),
                _ => constvalue as i64,
            };
        } else if k == SPK_F64 {
            let bits = if consttype == FLOAT4OID {
                s1_ast_q(5, constvalue, 1, 0, 0, 0)?[0]
            } else {
                constvalue
            };
            p.f = f64::from_bits(bits);
        } else {
            p.s = self.str_of(constvalue)?;
        }
        Ok(true)
    }
    fn param_op(&self, n: u64) -> Result<bool, SiftError> {
        if !self.params || pg_fields::tag(n as *const _) != TAG_PARAM {
            return Ok(false);
        }
        let pi = native_ast::param(n as *const _);
        if (pi & 0xff) as u32 != PARAM_EXTERN {
            return Ok(false);
        }
        let pid = i32::from(((pi >> 8) & 0xffff) as i16);
        self.cput(&[0xFFu8])?;
        self.cput(&pid.to_ne_bytes())?;
        Ok(true)
    }
    fn set_no_row(p: &mut CSiftPred) {
        p.op = SPO_IN;
        p.set.n = 0;
        p.set.has_nan = false;
    }
    fn pred_in(&mut self, sa: u64, p: &mut CSiftPred) -> Result<bool, SiftError> {
        unsafe {
            let hdr = native_ast::scalar_op(sa as *const _);
            let opno = hdr as u32;
            let use_or = (hdr >> 32) != 0;
            let args = native_ast::scalar_args(sa as *const _);
            if pg_fields::length(args as *const _) != 2 {
                return Ok(false);
            }
            let arg0 = pg_fields::nth(args as *const _, 0);
            let arg1 = pg_fields::nth(args as *const _, 1);
            if pg_fields::tag(arg0 as *const _) != TAG_VAR {
                return Ok(false);
            }
            p.vec = self.fcol_idx(arg0)?;
            if p.vec < 0 {
                return Ok(false);
            }
            let want_op = if use_or { SPO_EQ } else { SPO_NE };
            if Self::filter_op(opno)? != Some(want_op) {
                return Ok(false);
            }
            let vtype = pg_fields::var_type(arg0 as *const _) as u32;
            p.op = if use_or { SPO_IN } else { SPO_NOT_IN };
            if self.param_op(arg1)? {
                let et =
                    native_ast::element_type((native_ast::expr_type(arg1 as *const _)?) as u32)?
                        as u32;
                let Some(k) = Self::pred_kind(vtype, et, SPO_EQ)? else {
                    return Ok(false);
                };
                p.kind = k;
                return Ok(true);
            }
            let tag1 = pg_fields::tag(arg1 as *const _);
            let ad: u64;
            let df: bool;
            if self.exec_params && tag1 == TAG_PARAM {
                let pi = native_ast::param(arg1 as *const _);
                let pkind = (pi & 0xff) as u32;
                let ptype = (pi >> 32) as u32;
                let et = native_ast::element_type(u32::from(ptype))? as u32;
                if !use_or || et == 0 || vtype == NUMERICOID {
                    return Ok(false);
                }
                let Some(k) = Self::pred_kind(vtype, et, SPO_EQ)? else {
                    return Ok(false);
                };
                p.kind = k;
                if pkind != PARAM_EXEC && pkind != PARAM_EXTERN {
                    return Ok(false);
                }
                let res = s1_ast_q(
                    8,
                    arg1,
                    self.estate,
                    self.param_list,
                    0,
                    i64::from(self.allow_unbound),
                )?;
                if res[0] == 0 {
                    return Ok(false);
                }
                if res[0] == 2 {
                    return Ok(true);
                }
                if res[2] != 0 {
                    Self::set_no_row(p);
                    p.empty_array = true;
                    return Ok(true);
                }
                ad = res[1];
                df = true;
            } else if tag1 == TAG_CONST {
                let ci = pg_fields::const_info(arg1 as *const _);
                let ctype = ci as u32;
                let cnull = (ci >> 32) != 0;
                if cnull {
                    Self::set_no_row(p);
                    let et = native_ast::element_type(u32::from(ctype))? as u32;
                    let Some(k) = Self::pred_kind(vtype, et, SPO_EQ)? else {
                        return Ok(false);
                    };
                    p.kind = k;
                    return Ok(true);
                }
                ad = s1_ast_q(5, arg1, 0, 0, 0, 0)?[0];
                df = false;
            } else {
                return Ok(false);
            }
            let arr_out = s1_ast_q(9, ad, 0, 0, 0, 0)?;
            let el_ptr = arr_out[0] as usize as *const u64;
            let nl_ptr = arr_out[1] as usize as *const bool;
            let n = arr_out[2] as u32 as usize;
            let elemtype = (arr_out[2] >> 32) as u32;
            let arr_ptr = arr_out[3];
            let vals_bytes = (n.max(1) * size_of::<CSiftPredValue>()) as u64;
            let vals_ptr =
                s1_exec_q(1, self.cx, vals_bytes, 0, 0, 0)?[0] as usize as *mut CSiftPredValue;
            p.set.values = vals_ptr;
            p.empty_array = n == 0;
            let col_scale = (*self.fcol.add(p.vec as usize)).scale;
            let mut k = 0usize;
            let free_arr = |df_flag: bool| -> Result<(), SiftError> {
                if df_flag {
                    let _ = s1_ast_q(9, arr_out[0], arr_out[1], arr_ptr, ad, 1)?;
                }
                Ok(())
            };
            for i in 0..n {
                let (ev, is_nl) = (*el_ptr.add(i), *nl_ptr.add(i));
                if is_nl && !use_or {
                    Self::set_no_row(p);
                    free_arr(df)?;
                    let Some(pk) = Self::pred_kind(vtype, elemtype, SPO_EQ)? else {
                        return Ok(false);
                    };
                    p.kind = pk;
                    return Ok(true);
                }
                if is_nl {
                    continue;
                }
                if vtype == NUMERICOID && s1_ast_q(6, ev, 0, 0, 0, -1)?[0] != 0 {
                    p.set.has_nan = true;
                    continue;
                }
                let mut one: CSiftPred = core::mem::zeroed();
                one.op = SPO_EQ;
                if !self.set_const(&mut one, vtype, col_scale, elemtype, false, ev)?
                    || (one.op != SPO_EQ && one.op != SPO_IN)
                {
                    free_arr(df)?;
                    return Ok(false);
                }
                if one.op == SPO_IN {
                    continue;
                }
                p.kind = one.kind;
                let pv = if one.kind == SPK_INT {
                    CSiftPredValue { i: one.i }
                } else if one.kind == SPK_F64 {
                    CSiftPredValue { f: one.f }
                } else {
                    CSiftPredValue { s: one.s }
                };
                *vals_ptr.add(k) = pv;
                k += 1;
            }
            free_arr(df)?;
            p.set.n = k as u32;
            if k == 0 {
                let cls = native_ast::type_class(u32::from(vtype))? as u32;
                p.kind = if cls == SAGG_C_F64 {
                    SPK_F64
                } else if cls == SAGG_C_TEXT {
                    SPK_STR
                } else {
                    SPK_INT
                };
            }
            p.set.kind = p.kind;
            sift_in_set_build(&mut p.set, self.cx as usize as *mut HostMemCtx);
            Ok(true)
        }
    }
    fn add_pred(
        &mut self,
        q: u64,
        mut grp: c_int,
        out: &mut CSiftClause,
    ) -> Result<bool, SiftError> {
        unsafe {
            let tag = pg_fields::tag(q as *const _);
            if tag == TAG_BOOLEXPR {
                if (native_ast::bool_kind(q as *const _) as u32) != OR_EXPR {
                    return Ok(false);
                }
                if grp == 0 {
                    self.ngroups += 1;
                    grp = self.ngroups;
                }
                let args = native_ast::bool_args(q as *const _);
                let n = pg_fields::length(args as *const _) as i64;
                for i in 0..n {
                    let arm = pg_fields::nth(args as *const _, i);
                    if !self.add_pred(arm, grp, out)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            let idx = out.npred as usize;
            if idx >= SIFT_CLAUSE_MAX_PREDS {
                return Ok(false);
            }
            let mut pred: CSiftPred = core::mem::zeroed();
            pred.group = grp;
            let mut ok = false;
            if tag == TAG_OPEXPR {
                let opno = pg_fields::operator(q as *const _) as u32;
                let opcode = native_ast::opcode(q as *const _)? as u32;
                let args = pg_fields::op_args(q as *const _);
                let nargs = pg_fields::length(args as *const _);
                if opcode == F_TEXTLIKE {
                    if nargs == 2 {
                        let a0 = pg_fields::nth(args as *const _, 0);
                        let a1 = pg_fields::nth(args as *const _, 1);
                        if pg_fields::tag(a0 as *const _) == TAG_VAR
                            && pg_fields::tag(a1 as *const _) == TAG_CONST
                        {
                            let vtype = pg_fields::var_type(a0 as *const _) as u32;
                            let ci = pg_fields::const_info(a1 as *const _);
                            let ctype = ci as u32;
                            let cnull = (ci >> 32) != 0;
                            if vtype == TEXTOID && !cnull && ctype == TEXTOID {
                                let cval = s1_ast_q(5, a1, 0, 0, 0, 0)?[0];
                                let pat = self.str_of(cval)?;
                                let lit = s1_exec_q(1, self.cx, u64::from(pat.len.max(1)), 0, 0, 0)?
                                    [0] as usize
                                    as *mut u8;
                                pred.like =
                                    sift_like_parse(pat.bytes, pat.len, lit, &mut pred.s.len);
                                let lk = pred.like as u32;
                                if lk == SIFT_LIKE_PREFIX
                                    || lk == SIFT_LIKE_EQUAL
                                    || (lk != SIFT_LIKE_OTHER
                                        && s1_ast_q(11, 0, 0, 0, 0, 0)?[0] != 0)
                                {
                                    pred.op = SPO_LIKE;
                                    pred.kind = SPK_STR;
                                    pred.s.bytes = lit;
                                    sift_like_needle_borrow(
                                        &mut pred.needle,
                                        lit,
                                        pred.s.len,
                                        false,
                                    );
                                    pred.vec = self.fcol_idx(a0)?;
                                    ok = pred.vec >= 0;
                                }
                            }
                        }
                    }
                } else if nargs == 2 {
                    let a0 = pg_fields::nth(args as *const _, 0);
                    let a1 = pg_fields::nth(args as *const _, 1);
                    if pg_fields::tag(a0 as *const _) == TAG_VAR {
                        pred.vec = self.fcol_idx(a0)?;
                        if pred.vec >= 0
                            && let Some(fop) = Self::filter_op(opno)?
                        {
                            pred.op = fop;
                            let vtype = pg_fields::var_type(a0 as *const _) as u32;
                            if self.param_op(a1)? {
                                let et = native_ast::expr_type(a1 as *const _)? as u32;
                                if let Some(pk) = Self::pred_kind(vtype, et, pred.op)? {
                                    pred.kind = pk;
                                    ok = true;
                                }
                            } else if pg_fields::tag(a1 as *const _) == TAG_CONST {
                                let ci = pg_fields::const_info(a1 as *const _);
                                let ctype = ci as u32;
                                let cnull = (ci >> 32) != 0;
                                if cnull {
                                    if let Some(pk) = Self::pred_kind(vtype, ctype, pred.op)? {
                                        pred.kind = pk;
                                        Self::set_no_row(&mut pred);
                                        ok = true;
                                    }
                                } else {
                                    let cval = s1_ast_q(5, a1, 0, 0, 0, 0)?[0];
                                    let sc = (*self.fcol.add(pred.vec as usize)).scale;
                                    ok =
                                        self.set_const(&mut pred, vtype, sc, ctype, false, cval)?;
                                }
                            }
                        }
                    }
                }
            } else if tag == TAG_SAOP {
                ok = self.pred_in(q, &mut pred)?;
            } else if tag == TAG_NULLTEST {
                let nf = native_ast::null_test(q as *const _);
                let ntt = (nf & 0xff) as u32;
                let isrow = ((nf >> 8) & 1) != 0;
                let arg = native_ast::null_arg(q as *const _);
                if !isrow && pg_fields::tag(arg as *const _) == TAG_VAR {
                    pred.vec = self.fcol_idx(arg)?;
                    if pred.vec >= 0 {
                        pred.op = if ntt == IS_NULL_TEST {
                            SPO_IS_NULL
                        } else {
                            SPO_NOT_NULL
                        };
                        ok = true;
                    }
                }
            } else if tag == TAG_BOOLTEST {
                let bi = s1_ast_q(7, q, 0, 0, 0, 0)?;
                let btt = bi[0] as u32;
                let arg = bi[1];
                if btt == BOOL_IS_TRUE && pg_fields::tag(arg as *const _) == TAG_CONST {
                    let cval = s1_ast_q(5, arg, 0, 0, 0, 0)?[0];
                    let vec = (cval as i32) - 1;
                    let nf = *self.nfcols;
                    if vec >= 0 && vec < nf {
                        pred.op = SPO_EQ;
                        pred.kind = SPK_INT;
                        pred.vec = vec;
                        pred.i = 1;
                        pred.group = grp;
                        ok = true;
                    }
                }
            }
            if !ok {
                return Ok(false);
            }
            if self.canon != 0 {
                if grp != 0 {
                    self.cput(&grp.to_ne_bytes())?;
                }
                self.cput(&[pred.op as u8, pred.kind as u8, pred.like as u8])?;
                self.cput(&pred.vec.to_ne_bytes())?;
                self.cput(&pred.i.to_ne_bytes())?;
                self.cput(&pred.f.to_ne_bytes())?;
                self.cput(&pred.s.len.to_ne_bytes())?;
                if pred.s.len > 0 && !pred.s.bytes.is_null() {
                    let s = core::slice::from_raw_parts(pred.s.bytes, pred.s.len as usize);
                    self.cput(s)?;
                }
                self.cput(&[u8::from(pred.empty_array)])?;
                self.cput(&[u8::from(pred.set.has_nan)])?;
                self.cput(&pred.set.n.to_ne_bytes())?;
                for &pv in sift_pg_base::guard::opt_slice(pred.set.values, pred.set.n as usize) {
                    if pred.kind == SPK_INT {
                        self.cput(&pv.i.to_ne_bytes())?;
                    } else if pred.kind == SPK_F64 {
                        self.cput(&pv.f.to_ne_bytes())?;
                    } else {
                        let st = pv.s;
                        self.cput(&st.len.to_ne_bytes())?;
                        if st.len > 0 && !st.bytes.is_null() {
                            let bs = core::slice::from_raw_parts(st.bytes, st.len as usize);
                            self.cput(bs)?;
                        }
                    }
                }
            }
            out.pred[idx] = pred;
            out.npred += 1;
            Ok(true)
        }
    }
    fn build_clause(&mut self, quals: u64, out: &mut CSiftClause) -> Result<bool, SiftError> {
        *out = unsafe { core::mem::zeroed() };
        let len = pg_fields::length(quals as *const _) as i64;
        for i in 0..len {
            let q = pg_fields::nth(quals as *const _, i);
            if !self.add_pred(q, 0, out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        1..=4 => {
            let cx = r.a[0];
            let quals = r.a[1];
            let spec_ptr = r.a[2] as usize as *mut CSiftAggSpec;
            let out_ptr = r.a[3] as usize as *mut CSiftClause;
            let (spec, out) = unsafe { (&mut *spec_ptr, &mut *out_ptr) };
            let (mut local_fc, mut local_nf) = (spec.fcol, spec.nfcols);
            let mut b = if entry == 4 {
                FBuild {
                    cx,
                    spec: r.a[2],
                    fcol: local_fc.as_mut_ptr(),
                    nfcols: &mut local_nf,
                    add: false,
                    params: false,
                    exec_params: false,
                    allow_unbound: false,
                    param_list: 0,
                    estate: 0,
                    ngroups: 0,
                    canon: 0,
                }
            } else {
                FBuild {
                    cx,
                    spec: r.a[2],
                    fcol: spec.fcol.as_mut_ptr(),
                    nfcols: &mut spec.nfcols,
                    add: true,
                    params: entry == 2,
                    exec_params: entry == 3,
                    allow_unbound: entry == 3 && r.i[0] != 0,
                    param_list: if entry == 3 { r.a[4] } else { 0 },
                    estate: if entry == 3 { r.a[5] } else { 0 },
                    ngroups: 0,
                    canon: if entry == 1 || entry == 2 { r.a[4] } else { 0 },
                }
            };
            r.out[0] = u64::from(b.build_clause(quals, out)?);
            Ok(())
        }
        5 => {
            let a = r.a[0];
            let args = pg_fields::agg_args(a as *const _);
            let aggfilter = pg_fields::agg_filter(a as *const _);
            let fl = native_ast::agg_flags(a as *const _);
            let is_star = ((fl >> 8) & 1) != 0;
            let has_order = ((fl >> 10) & 1) != 0;
            let has_distinct = ((fl >> 11) & 1) != 0;
            let nargs = pg_fields::length(args as *const _);
            if has_order
                || has_distinct
                || nargs > 1
                || !crate::plan::expr::compile::pgexpr_exec(aggfilter)?
            {
                r.out[0] = 0;
                return Ok(());
            }
            let arg = if is_star {
                pg_make_i32_const(1)?
            } else {
                pg_fields::target_expr((pg_fields::nth(args as *const _, 0)) as *const _)
            };
            let ctype = native_ast::expr_type(arg as *const _)? as u32;
            let cmod = native_ast::typmod(arg as *const _)? as i32;
            let ccoll = native_ast::collation(arg as *const _)? as u32;
            let cw = pg_make_node(1, [aggfilter, arg, 0, 0, 0, 0], -1)?;
            let cw_list = pg_list_op(5, [cw, 0, 0, 0, 0, 0])?;
            let def = pg_make_null_const(ctype, cmod, ccoll)?;
            let ce = pg_make_node(
                2,
                [u64::from(ctype), u64::from(ccoll), cw_list, def, 0, 0],
                -1,
            )?;
            let flags = if is_star { 2 | 32 } else { 2 | 16 };
            let fnoid = if is_star { 2147u64 } else { 0 };
            r.out[0] = pg_make_node(8, [a, fnoid, 0, ce, 0, 0], flags)?;
            Ok(())
        }
        _ => Err(SiftError::invalid(format!(
            "s1_filter: unknown entry {entry}"
        ))),
    }
}
