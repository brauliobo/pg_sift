use crate::abi::consts::{SIFT_CLAUSE_MAX_PREDS, SPK_F64, SPK_INT, SPK_STR, SPO_IN, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL};
use crate::hooks::sift_like_parse;
use crate::hooks::{pg_fields, sift_in_set_build};
use crate::plan::consts::{SIFT_LIKE_OTHER, SPO_EQ};
use crate::plan::expr::compile;
use crate::plan::qual::predicate_map::{filter_num_map, filter_op_of, filter_pred_kind};
use crate::plan::s1::ast;
use crate::plan::s1::host::{pg_make_i32_const, pg_make_null_const};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::agg::{SPO_LIKE, SPO_NOT_IN};
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, NUMERICOID, TEXTOID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred, CSiftPredStr, CSiftPredValue};
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::shred::SiftLikeNeedle;
use sift_pg_core::sys::crt::host_cb as native_ast;
const SIFT_LIKE_PREFIX: u32 = 2;
use sift_pg_table::col_am::preds_core::SIFT_LIKE_EQUAL;
const F_TEXTLIKE: u32 = 850;
use crate::abi::consts::{PARAM_EXEC, PARAM_EXTERN};
use crate::plan::consts::{
    BOOL_IS_TRUE_ID as BOOL_IS_TRUE, IS_NULL_TEST_ID as IS_NULL_TEST, OR_EXPR_ID as OR_EXPR, TAG_BOOLEXPR,
    TAG_BOOLTEST, TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
struct FBuild {
    cx: *mut sift_abi::HostMemCtx,
    spec: *mut CSiftAggSpec,
    fcol: *mut CSiftAggCol,
    nfcols: *mut c_int,
    add: bool,
    params: bool,
    exec_params: bool,
    allow_unbound: bool,
    param_list: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgNode,
    ngroups: c_int,
    canon: *mut sift_abi::PgNode,
}
impl FBuild {
    fn cput(&self, bytes: &[u8]) -> Result<(), SiftError> {
        if !self.canon.is_null() && !bytes.is_empty() {
            let _ = ast::bytes_put(self.canon, bytes.as_ptr() as *mut sift_abi::PgNode, bytes.len() as u64)?;
        }
        Ok(())
    }
    fn fcol_idx(&mut self, var: PgRef<'_, PgNode>) -> Result<c_int, SiftError> {
        let var_p = var.as_ptr().cast_const();
        let vp = pg_fields::var_info(var_p);
        let varattno = ((vp >> 16) & 0xffff) as i16 as i32;
        let vartype = pg_fields::var_type(var_p) as u32;
        let vartypmod = native_ast::typmod(var_p)? as i32;
        let mut col = CSiftAggCol::default();
        let _ = ast::spec_column(
            self.spec.cast(),
            u64::from(vartype),
            vartypmod as u32 as u64,
            (&mut col as *mut CSiftAggCol).cast(),
            i64::from(varattno),
        )?;
        // SAFETY: `self.fcol` and `self.nfcols` point to live `CSiftAggCol` array and count owned by `bind_clause`.
        unsafe {
            let nf = (*self.nfcols) as usize;
            for i in 0..nf {
                let existing = self.fcol.add(i);
                let same = ast::col_same(existing.cast(), (&col as *const CSiftAggCol) as *mut sift_abi::PgNode)?;
                if same != 0 {
                    return Ok(i as i32);
                }
            }
            if !self.add || nf >= SIFT_AGG_MAX_FCOLS {
                return Ok(-1);
            }
            sift_pg_base::guard::opt_slice_mut(self.fcol, SIFT_AGG_MAX_FCOLS)[nf] = col;
            *self.nfcols = (nf + 1) as i32;
            Ok(nf as i32)
        }
    }
    fn str_of(&self, datum: u64) -> Result<CSiftPredStr, SiftError> {
        let out = ast::packed_bytes(datum, self.cx.cast())?;
        Ok(CSiftPredStr { bytes: crate::pg::u64_const::<u8>(out.0), len: out.1 as u32 })
    }
    fn btree_op(opno: u32) -> Result<Option<u32>, SiftError> {
        let list = ast::op_strategies(u64::from(opno))?.cast::<PgList>();
        for st in unsafe { sift_pg_base::pg::ast::list_iter_int(list.cast()) } {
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
            let out = ast::numeric_key(constvalue, i64::from(sc))?;
            let Some((op, i)) = filter_num_map(p.op, out.0 as u32, out.1 as i64) else {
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
            let bits = if consttype == FLOAT4OID { ast::widen(constvalue)? } else { constvalue };
            p.f = f64::from_bits(bits);
        } else {
            p.s = self.str_of(constvalue)?;
        }
        Ok(true)
    }
    fn param_op(&self, n: *mut PgNode) -> Result<bool, SiftError> {
        if !self.params || pg_fields::tag(n.cast_const()) != TAG_PARAM {
            return Ok(false);
        }
        let pi = native_ast::param(n.cast_const());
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
    fn pred_in(&mut self, sa: PgRef<'_, PgNode>, p: &mut CSiftPred) -> Result<bool, SiftError> {
        let sa_p = sa.as_ptr().cast_const();
        // SAFETY: `self` fields and `sa` are live PG planner/executor nodes during `bind_clause`.
        unsafe {
            let hdr = native_ast::scalar_op(sa_p);
            let opno = hdr as u32;
            let use_or = (hdr >> 32) != 0;
            let args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(sa_p));
            if pg_fields::length(args.cast_const()) != 2 {
                return Ok(false);
            }
            let arg0 = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
            let arg1 = pg_fields::nth(args.cast_const(), 1).cast::<PgNode>();
            let Some(arg0_ref) = PgRef::from_raw(arg0) else {
                return Ok(false);
            };
            if pg_fields::tag(arg0.cast_const()) != TAG_VAR {
                return Ok(false);
            }
            p.vec = self.fcol_idx(arg0_ref)?;
            if p.vec < 0 {
                return Ok(false);
            }
            let want_op = if use_or { SPO_EQ } else { SPO_NE };
            if Self::filter_op(opno)? != Some(want_op) {
                return Ok(false);
            }
            let vtype = pg_fields::var_type(arg0.cast_const()) as u32;
            p.op = if use_or { SPO_IN } else { SPO_NOT_IN };
            if self.param_op(arg1)? {
                let et = native_ast::element_type((native_ast::expr_type(arg1.cast_const())?) as u32)? as u32;
                let Some(k) = Self::pred_kind(vtype, et, SPO_EQ)? else {
                    return Ok(false);
                };
                p.kind = k;
                return Ok(true);
            }
            let tag1 = pg_fields::tag(arg1.cast_const());
            let ad: u64;
            let df: bool;
            if self.exec_params && tag1 == TAG_PARAM {
                let pi = native_ast::param(arg1.cast_const());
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
                let res = ast::param_or_const_value(
                    (arg1) as usize as u64,
                    crate::plan::join::pg::u64_p(self.estate),
                    crate::plan::join::pg::u64_p(self.param_list),
                    i64::from(self.allow_unbound),
                )?;
                if res.0 == 0 {
                    return Ok(false);
                }
                if res.0 == 2 {
                    return Ok(true);
                }
                if res.2 != 0 {
                    Self::set_no_row(p);
                    p.empty_array = true;
                    return Ok(true);
                }
                ad = res.1;
                df = true;
            } else if tag1 == TAG_CONST {
                let ci = pg_fields::const_info(arg1.cast_const());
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
                ad = ast::const_value(arg1.cast())?;
                df = false;
            } else {
                return Ok(false);
            }
            let arr_out = ast::array_info(ad)?;
            let el_ptr = arr_out.values.cast::<u64>();
            let nl_ptr = arr_out.nulls.cast::<bool>();
            let n = arr_out.count;
            let elemtype = arr_out.elem_type;
            let vals_bytes = (n.max(1) * size_of::<CSiftPredValue>()) as u64;
            let vals_ptr = crate::plan::host::pg::context_alloc(self.cx.cast(), vals_bytes)?.cast::<CSiftPredValue>();
            p.set.values = vals_ptr;
            p.empty_array = n == 0;
            let col_scale = sift_pg_base::guard::opt_slice(self.fcol, *self.nfcols as usize)[p.vec as usize].scale;
            let mut k = 0usize;
            let free_arr = |df_flag: bool| -> Result<(), SiftError> {
                if df_flag {
                    let _ = ast::free(arr_out.values, arr_out.nulls, arr_out.array, ad)?;
                }
                Ok(())
            };
            let elements = sift_pg_base::guard::opt_slice(el_ptr, n);
            let nulls = sift_pg_base::guard::opt_slice(nl_ptr, n);
            let values = crate::plan::bridge::support::output_slots(vals_ptr, n);
            for (&ev, &is_nl) in elements.iter().zip(nulls) {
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
                if vtype == NUMERICOID && ast::numeric_key(ev, -1)?.0 != 0 {
                    p.set.has_nan = true;
                    continue;
                }
                let mut one: CSiftPred = FromZeros::new_zeroed();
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
                values[k].write(pv);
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
            sift_in_set_build(&mut p.set, self.cx);
            Ok(true)
        }
    }
    fn add_pred(&mut self, q: PgRef<'_, PgNode>, mut grp: c_int, out: &mut CSiftClause) -> Result<bool, SiftError> {
        let q_p = q.as_ptr();
        // SAFETY: `self` fields and `q` are live PG nodes during `bind_clause`.
        unsafe {
            let tag = pg_fields::tag(q_p.cast_const());
            if tag == TAG_BOOLEXPR {
                if (native_ast::bool_kind(q_p.cast_const()) as u32) != OR_EXPR {
                    return Ok(false);
                }
                if grp == 0 {
                    self.ngroups += 1;
                    grp = self.ngroups;
                }
                let args = crate::pg::u64_ptr::<PgList>(native_ast::bool_args(q_p.cast_const()));
                for arm in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(args.cast()) {
                    let Some(arm_ref) = PgRef::from_raw(arm) else {
                        return Ok(false);
                    };
                    if !self.add_pred(arm_ref, grp, out)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            let idx = out.npred as usize;
            if idx >= SIFT_CLAUSE_MAX_PREDS {
                return Ok(false);
            }
            let mut pred: CSiftPred = FromZeros::new_zeroed();
            pred.group = grp;
            let mut ok = false;
            if tag == TAG_OPEXPR {
                let opno = pg_fields::operator(q_p.cast_const()) as u32;
                let opcode = native_ast::opcode(q_p.cast_const())? as u32;
                let args = pg_fields::op_args(q_p.cast_const());
                let nargs = pg_fields::length(args.cast_const());
                if opcode == F_TEXTLIKE {
                    if nargs == 2 {
                        let a0 = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
                        let a1 = pg_fields::nth(args.cast_const(), 1).cast::<PgNode>();
                        if let Some(a0_ref) = PgRef::from_raw(a0)
                            && pg_fields::tag(a0.cast_const()) == TAG_VAR
                            && pg_fields::tag(a1.cast_const()) == TAG_CONST
                        {
                            let vtype = pg_fields::var_type(a0.cast_const()) as u32;
                            let ci = pg_fields::const_info(a1.cast_const());
                            let ctype = ci as u32;
                            let cnull = (ci >> 32) != 0;
                            if vtype == TEXTOID && !cnull && ctype == TEXTOID {
                                let cval = ast::const_value(a1.cast())?;
                                let pat = self.str_of(cval)?;
                                let lit =
                                    crate::plan::host::pg::context_alloc(self.cx.cast(), u64::from(pat.len.max(1)))?
                                        .cast::<u8>();
                                pred.like = sift_like_parse(pat.bytes, pat.len, lit, &mut pred.s.len);
                                let lk = pred.like as u32;
                                if lk == SIFT_LIKE_PREFIX
                                    || lk == SIFT_LIKE_EQUAL
                                    || (lk != SIFT_LIKE_OTHER && ast::pg_layout()? != 0)
                                {
                                    pred.op = SPO_LIKE;
                                    pred.kind = SPK_STR;
                                    pred.s.bytes = lit;
                                    pred.needle = SiftLikeNeedle::from_raw(lit, pred.s.len, false);
                                    pred.vec = self.fcol_idx(a0_ref)?;
                                    ok = pred.vec >= 0;
                                }
                            }
                        }
                    }
                } else if nargs == 2 {
                    let a0 = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
                    let a1 = pg_fields::nth(args.cast_const(), 1).cast::<PgNode>();
                    if let Some(a0_ref) = PgRef::from_raw(a0)
                        && pg_fields::tag(a0.cast_const()) == TAG_VAR
                    {
                        pred.vec = self.fcol_idx(a0_ref)?;
                        if pred.vec >= 0
                            && let Some(fop) = Self::filter_op(opno)?
                        {
                            pred.op = fop;
                            let vtype = pg_fields::var_type(a0.cast_const()) as u32;
                            if self.param_op(a1)? {
                                let et = native_ast::expr_type(a1.cast_const())? as u32;
                                if let Some(pk) = Self::pred_kind(vtype, et, pred.op)? {
                                    pred.kind = pk;
                                    ok = true;
                                }
                            } else if pg_fields::tag(a1.cast_const()) == TAG_CONST {
                                let ci = pg_fields::const_info(a1.cast_const());
                                let ctype = ci as u32;
                                let cnull = (ci >> 32) != 0;
                                if cnull {
                                    if let Some(pk) = Self::pred_kind(vtype, ctype, pred.op)? {
                                        pred.kind = pk;
                                        Self::set_no_row(&mut pred);
                                        ok = true;
                                    }
                                } else {
                                    let cval = ast::const_value(a1.cast())?;
                                    let sc = sift_pg_base::guard::opt_slice(self.fcol, *self.nfcols as usize)
                                        [pred.vec as usize]
                                        .scale;
                                    ok = self.set_const(&mut pred, vtype, sc, ctype, false, cval)?;
                                }
                            }
                        }
                    }
                }
            } else if tag == TAG_SAOP {
                ok = self.pred_in(q, &mut pred)?;
            } else if tag == TAG_NULLTEST {
                let nf = native_ast::null_test(q_p.cast_const());
                let ntt = (nf & 0xff) as u32;
                let isrow = ((nf >> 8) & 1) != 0;
                let arg = crate::pg::node_ptr(native_ast::null_arg(q_p.cast_const()));
                if !isrow
                    && let Some(arg_ref) = PgRef::from_raw(arg)
                    && pg_fields::tag(arg.cast_const()) == TAG_VAR
                {
                    pred.vec = self.fcol_idx(arg_ref)?;
                    if pred.vec >= 0 {
                        pred.op = if ntt == IS_NULL_TEST { SPO_IS_NULL } else { SPO_NOT_NULL };
                        ok = true;
                    }
                }
            } else if tag == TAG_BOOLTEST {
                let bi = ast::booleantest_arg_fields(q_p.cast())?;
                let btt = bi.0 as u32;
                let arg = crate::pg::node_ptr(bi.1);
                if btt == BOOL_IS_TRUE && pg_fields::tag(arg.cast_const()) == TAG_CONST {
                    let cval = ast::const_value(arg.cast())?;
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
            if !self.canon.is_null() {
                if grp != 0 {
                    self.cput(&grp.to_ne_bytes())?;
                }
                self.cput(&[pred.op as u8, pred.kind as u8, pred.like as u8])?;
                self.cput(&pred.vec.to_ne_bytes())?;
                self.cput(&pred.i.to_ne_bytes())?;
                self.cput(&pred.f.to_ne_bytes())?;
                self.cput(&pred.s.len.to_ne_bytes())?;
                if pred.s.len > 0 && !pred.s.bytes.is_null() {
                    let s = crate::guard::opt_slice(pred.s.bytes, pred.s.len as usize);
                    self.cput(s)?;
                }
                self.cput(&[u8::from(pred.empty_array)])?;
                self.cput(&[u8::from(pred.set.has_nan)])?;
                self.cput(&pred.set.n.to_ne_bytes())?;
                for &pv in guard::opt_slice(pred.set.values, pred.set.n as usize) {
                    if pred.kind == SPK_INT {
                        self.cput(&pv.i.to_ne_bytes())?;
                    } else if pred.kind == SPK_F64 {
                        self.cput(&pv.f.to_ne_bytes())?;
                    } else {
                        let st = pv.s;
                        self.cput(&st.len.to_ne_bytes())?;
                        if st.len > 0 && !st.bytes.is_null() {
                            let bs = crate::guard::opt_slice(st.bytes, st.len as usize);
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
    fn build_clause(&mut self, quals: *const PgList, out: &mut CSiftClause) -> Result<bool, SiftError> {
        *out = FromZeros::new_zeroed();
        for i in 0..(pg_fields::length(quals) as i64) {
            let q = pg_fields::nth(quals, i);
            // SAFETY: elements of `quals` are live PG expression nodes.
            let Some(q_ref) = (unsafe { PgRef::from_raw(q) }) else {
                return Ok(false);
            };
            if !self.add_pred(q_ref, 0, out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
#[derive(Clone, Copy, Debug)]
pub enum ParamSource {
    None,
    Planner,
    Executor,
    Detached,
}
#[allow(clippy::too_many_arguments)]
pub fn bind_clause(
    source: ParamSource,
    cx: *mut sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
    spec: &mut CSiftAggSpec,
    out: &mut CSiftClause,
    extra_a: *mut sift_abi::PgNode,
    extra_b: *mut sift_abi::PgNode,
    allow_unbound: bool,
) -> Result<bool, SiftError> {
    let spec_ptr: *mut CSiftAggSpec = spec;
    let (mut local_fc, mut local_nf) = (spec.fcol, spec.nfcols);
    let mut b = if matches!(source, ParamSource::Detached) {
        FBuild {
            cx: cx.cast(),
            spec: spec_ptr,
            fcol: local_fc.as_mut_ptr(),
            nfcols: &mut local_nf,
            add: false,
            params: false,
            exec_params: false,
            allow_unbound: false,
            param_list: ptr::null_mut(),
            estate: ptr::null_mut(),
            ngroups: 0,
            canon: ptr::null_mut(),
        }
    } else {
        FBuild {
            cx: cx.cast(),
            spec: spec_ptr,
            fcol: spec.fcol.as_mut_ptr(),
            nfcols: &mut spec.nfcols,
            add: true,
            params: matches!(source, ParamSource::Planner),
            exec_params: matches!(source, ParamSource::Executor),
            allow_unbound: matches!(source, ParamSource::Executor) && allow_unbound,
            param_list: if matches!(source, ParamSource::Executor) { extra_a } else { ptr::null_mut() },
            estate: if matches!(source, ParamSource::Executor) { extra_b } else { ptr::null_mut() },
            ngroups: 0,
            canon: if matches!(source, ParamSource::None | ParamSource::Planner) { extra_a } else { ptr::null_mut() },
        }
    };
    b.build_clause(quals.cast(), out)
}
pub fn filter_as_case(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let args = pg_fields::agg_args(a.cast_const()).cast::<PgList>();
    let aggfilter = native_ast::agg_filter(a.cast_const());
    let fl = native_ast::agg_flags(a.cast_const());
    let is_star = ((fl >> 8) & 1) != 0;
    let has_order = ((fl >> 10) & 1) != 0;
    let has_distinct = ((fl >> 11) & 1) != 0;
    let nargs = pg_fields::length(args.cast_const());
    if has_order || has_distinct || nargs > 1 || !compile::pgexpr_exec(aggfilter)? {
        return Ok(ptr::null_mut());
    }
    let arg = if is_star {
        crate::pg::node_ptr(pg_make_i32_const(1)?)
    } else {
        pg_fields::target_expr((pg_fields::nth(args.cast_const(), 0)).cast())
    };
    let ctype = native_ast::expr_type(arg.cast_const())? as u32;
    let cmod = native_ast::typmod(arg.cast_const())? as i32;
    let ccoll = native_ast::collation(arg.cast_const())? as u32;
    let cw = ast::make_case_when(aggfilter, (arg) as usize as u64)?;
    let cw_list = ast::single_item_list(cw)?;
    let def = pg_make_null_const(ctype, cmod, ccoll)?;
    let ce = ast::make_case(u64::from(ctype), u64::from(ccoll), cw_list, def, 0)?;
    let flags = if is_star { 2 | 32 } else { 2 | 16 };
    let fnoid = if is_star { 2147u64 } else { 0 };
    ast::copy_aggregate(a.cast(), fnoid, ce, flags)
}
