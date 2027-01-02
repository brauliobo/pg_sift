use crate::abi::consts::{SIFT_CLAUSE_MAX_PREDS, SPK_F64, SPK_INT, SPK_STR, SPO_IN, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL};
use crate::hooks::{pg_fields, sift_in_set_build, sift_like_parse};
use crate::pg::{NodeOpt, node_ptr, planner_ints};
use crate::pg::{opt_abi, planner_list, planner_node};
use crate::plan::consts::{
    BOOL_IS_TRUE_ID as BOOL_IS_TRUE, IS_NULL_TEST_ID as IS_NULL_TEST, OR_EXPR_ID as OR_EXPR, SIFT_LIKE_OTHER, SPO_EQ,
    TAG_BOOLEXPR, TAG_BOOLTEST, TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
use crate::plan::expr::compile;
use crate::plan::qual::predicate_map::{filter_num_map, filter_op_of, filter_pred_kind};
use crate::plan::s1::ast;
use crate::plan::s1::host::{pg_make_i32_const, pg_make_null_const};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT, SPO_LIKE, SPO_NOT_IN};
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, NUMERICOID, TEXTOID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred, CSiftPredStr, CSiftPredValue};
use sift_pg_base::guard;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::shred::SiftLikeNeedle;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{EState, ParamListInfoData, StringInfoData};
const SIFT_LIKE_PREFIX: u32 = 2;
use sift_pg_table::col_am::preds_core::SIFT_LIKE_EQUAL;
const F_TEXTLIKE: u32 = 850;
use crate::abi::consts::{PARAM_EXEC, PARAM_EXTERN};
enum FilterSpec<'a> {
    Existing(&'a CSiftAggSpec),
    Extend(&'a mut CSiftAggSpec),
}
impl FilterSpec<'_> {
    fn get(&self) -> &CSiftAggSpec {
        match self {
            Self::Existing(s) => s,
            Self::Extend(s) => s,
        }
    }
}
struct FBuild<'a> {
    cx: McxtRef<'a>,
    spec: FilterSpec<'a>,
    params: bool,
    exec_params: bool,
    allow_unbound: bool,
    param_list: Option<PgRef<'a, ParamListInfoData>>,
    estate: Option<PgRef<'a, EState>>,
    ngroups: c_int,
    canon: Option<PgRef<'a, StringInfoData>>,
}
impl FBuild<'_> {
    fn cput(&self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.canon.is_some() && !bytes.is_empty() {
            let _ = ast::bytes_put(
                unsafe { PgRef::from_raw(self.canon.as_ptr().cast()) },
                unsafe { PgRef::from_raw(bytes.as_ptr() as *mut PgNode) },
                bytes.len() as u64,
            )?;
        }
        Ok(())
    }
    fn fcol_idx(&mut self, var: PgRef<'_, PgNode>) -> Result<c_int, SiftError> {
        let var_p = var.as_ptr().cast_const();
        let vp = pg_fields::var_info(planner_node(&var_p.cast_mut().cast()));
        let varattno = ((vp >> 16) & 0xffff) as i16 as i32;
        let vartype = pg_fields::var_type(planner_node(&var_p.cast_mut().cast())) as u32;
        let vartypmod = native_ast::typmod(var_p)? as i32;
        let col = ast::spec_column(self.spec.get(), vartype, vartypmod, varattno)?;
        let spec = self.spec.get();
        let nf = spec.nfcols as usize;
        let fcol = &spec.fcol;
        for (i, existing) in fcol.iter().take(nf).enumerate() {
            // SAFETY: both are live columns for the comparison.
            let (a, b) = unsafe {
                (PgRef::from_raw(ptr::from_ref(existing).cast()), PgRef::from_raw(ptr::from_ref(&col).cast()))
            };
            if ast::col_same(a, b)? != 0 {
                return Ok(i as i32);
            }
        }
        let FilterSpec::Extend(spec) = &mut self.spec else { return Ok(-1) };
        if nf >= SIFT_AGG_MAX_FCOLS {
            return Ok(-1);
        }
        spec.fcol[nf] = col;
        spec.nfcols += 1;
        Ok(nf as i32)
    }
    fn str_of(&self, datum: u64) -> Result<CSiftPredStr, SiftError> {
        let out = ast::packed_bytes(datum, unsafe { PgRef::from_raw(self.cx.as_ptr().cast()) })?;
        Ok(CSiftPredStr { bytes: crate::pg::u64_const::<u8>(out.0), len: out.1 as u32 })
    }
    fn btree_op(opno: u32) -> Result<Option<u32>, SiftError> {
        let list = with_current(|memory| ast::op_strategies(memory, u64::from(opno)).map(|node| node.as_ptr()))?
            .cast::<PgList>();
        for st in planner_ints(&(list as *mut PgNode)).iter() {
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
    fn param_op(&self, n: NodeOpt<'_>) -> Result<bool, SiftError> {
        let n = n.as_ptr();
        if !self.params || pg_fields::tag(planner_node(&n.cast())) != TAG_PARAM {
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
            if (planner_list(&args.cast()).len() as u64) != 2 {
                return Ok(false);
            }
            let arg0 = opt_abi(planner_list(&args.cast()).get(0)).as_ptr().cast::<PgNode>();
            let arg1 = opt_abi(planner_list(&args.cast()).get(1)).as_ptr().cast::<PgNode>();
            let Some(arg0_ref) = PgRef::from_raw(arg0) else {
                return Ok(false);
            };
            if pg_fields::tag(planner_node(&arg0.cast())) != TAG_VAR {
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
            let vtype = pg_fields::var_type(planner_node(&arg0.cast())) as u32;
            p.op = if use_or { SPO_IN } else { SPO_NOT_IN };
            if self.param_op(PgRef::from_raw(arg1))? {
                let et = native_ast::element_type((native_ast::expr_type(arg1.cast_const())?) as u32)? as u32;
                let Some(k) = Self::pred_kind(vtype, et, SPO_EQ)? else {
                    return Ok(false);
                };
                p.kind = k;
                return Ok(true);
            }
            let tag1 = pg_fields::tag(planner_node(&arg1.cast()));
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
                    crate::plan::join::pg::u64_p(self.estate.as_ptr()),
                    crate::plan::join::pg::u64_p(self.param_list.as_ptr()),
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
                let ci = pg_fields::const_info(planner_node(&arg1.cast()));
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
                ad = ast::const_value(PgRef::from_raw(arg1.cast()))?;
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
            let vals_ptr =
                crate::plan::host::pg::context_alloc(self.cx.as_ptr().cast(), vals_bytes)?.cast::<CSiftPredValue>();
            p.set.values = vals_ptr;
            p.empty_array = n == 0;
            let col_scale = self.spec.get().fcol[p.vec as usize].scale;
            let mut k = 0usize;
            let free_arr = |df_flag: bool| -> Result<(), SiftError> {
                if df_flag {
                    let _ = ast::free(
                        PgRef::from_raw(arr_out.values),
                        PgRef::from_raw(arr_out.nulls),
                        PgRef::from_raw(arr_out.array),
                        ad,
                    )?;
                }
                Ok(())
            };
            let elements = sift_pg_base::guard::opt_slice(el_ptr, n);
            let nulls = sift_pg_base::guard::opt_slice(nl_ptr, n);
            let values = crate::guard::opt_slice_mut(vals_ptr.cast::<core::mem::MaybeUninit<_>>(), n);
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
            sift_in_set_build(&mut p.set, self.cx.as_ptr());
            Ok(true)
        }
    }
    fn add_pred(&mut self, q: PgRef<'_, PgNode>, mut grp: c_int, out: &mut CSiftClause) -> Result<bool, SiftError> {
        let q_p = q.as_ptr();
        // SAFETY: `self` fields and `q` are live PG nodes during `bind_clause`.
        unsafe {
            let tag = pg_fields::tag(planner_node(&q_p.cast()));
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
                let opno = pg_fields::operator(crate::pg::planner_operator(&q_p.cast())) as u32;
                let opcode = native_ast::opcode(q_p.cast_const())? as u32;
                let args =
                    pg_fields::op_args(crate::pg::planner_operator(&q_p.cast())).as_ptr().cast::<sift_abi::PgList>();
                let nargs = planner_list(&args.cast()).len() as u64;
                if opcode == F_TEXTLIKE {
                    if nargs == 2 {
                        let a0 = opt_abi(planner_list(&args.cast()).get(0)).as_ptr().cast::<PgNode>();
                        let a1 = opt_abi(planner_list(&args.cast()).get(1)).as_ptr().cast::<PgNode>();
                        if let Some(a0_ref) = PgRef::from_raw(a0)
                            && pg_fields::tag(planner_node(&a0.cast())) == TAG_VAR
                            && pg_fields::tag(planner_node(&a1.cast())) == TAG_CONST
                        {
                            let vtype = pg_fields::var_type(planner_node(&a0.cast())) as u32;
                            let ci = pg_fields::const_info(planner_node(&a1.cast()));
                            let ctype = ci as u32;
                            let cnull = (ci >> 32) != 0;
                            if vtype == TEXTOID && !cnull && ctype == TEXTOID {
                                let cval = ast::const_value(PgRef::from_raw(a1.cast()))?;
                                let pat = self.str_of(cval)?;
                                let lit = crate::plan::host::pg::context_alloc(
                                    self.cx.as_ptr().cast(),
                                    u64::from(pat.len.max(1)),
                                )?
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
                                    pred.needle = *SiftLikeNeedle::from_raw(lit, pred.s.len, false).as_abi();
                                    pred.vec = self.fcol_idx(a0_ref)?;
                                    ok = pred.vec >= 0;
                                }
                            }
                        }
                    }
                } else if nargs == 2 {
                    let a0 = opt_abi(planner_list(&args.cast()).get(0)).as_ptr().cast::<PgNode>();
                    let a1 = opt_abi(planner_list(&args.cast()).get(1)).as_ptr().cast::<PgNode>();
                    if let Some(a0_ref) = PgRef::from_raw(a0)
                        && pg_fields::tag(planner_node(&a0.cast())) == TAG_VAR
                    {
                        pred.vec = self.fcol_idx(a0_ref)?;
                        if pred.vec >= 0
                            && let Some(fop) = Self::filter_op(opno)?
                        {
                            pred.op = fop;
                            let vtype = pg_fields::var_type(planner_node(&a0.cast())) as u32;
                            if self.param_op(PgRef::from_raw(a1))? {
                                let et = native_ast::expr_type(a1.cast_const())? as u32;
                                if let Some(pk) = Self::pred_kind(vtype, et, pred.op)? {
                                    pred.kind = pk;
                                    ok = true;
                                }
                            } else if pg_fields::tag(planner_node(&a1.cast())) == TAG_CONST {
                                let ci = pg_fields::const_info(planner_node(&a1.cast()));
                                let ctype = ci as u32;
                                let cnull = (ci >> 32) != 0;
                                if cnull {
                                    if let Some(pk) = Self::pred_kind(vtype, ctype, pred.op)? {
                                        pred.kind = pk;
                                        Self::set_no_row(&mut pred);
                                        ok = true;
                                    }
                                } else {
                                    let cval = ast::const_value(PgRef::from_raw(a1.cast()))?;
                                    let sc = self.spec.get().fcol[pred.vec as usize].scale;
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
                let arg = node_ptr(native_ast::null_arg(q_p.cast_const()));
                if !isrow
                    && let Some(arg_ref) = PgRef::from_raw(arg)
                    && pg_fields::tag(planner_node(&arg.cast())) == TAG_VAR
                {
                    pred.vec = self.fcol_idx(arg_ref)?;
                    if pred.vec >= 0 {
                        pred.op = if ntt == IS_NULL_TEST { SPO_IS_NULL } else { SPO_NOT_NULL };
                        ok = true;
                    }
                }
            } else if tag == TAG_BOOLTEST {
                let bi = ast::booleantest_arg_fields(PgRef::from_raw(q_p.cast()))?;
                let btt = bi.0 as u32;
                let arg = node_ptr(bi.1);
                if btt == BOOL_IS_TRUE && pg_fields::tag(planner_node(&arg.cast())) == TAG_CONST {
                    let cval = ast::const_value(PgRef::from_raw(arg.cast()))?;
                    let vec = (cval as i32) - 1;
                    let nf = self.spec.get().nfcols;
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
            if self.canon.is_some() {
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
    fn build_clause(&mut self, quals: PgListRef<'_, PgNode>, out: &mut CSiftClause) -> Result<bool, SiftError> {
        *out = FromZeros::new_zeroed();
        for q in quals.iter() {
            let Some(q) = q else {
                return Ok(false);
            };
            if !self.add_pred(q, 0, out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
/// Where the values of the parameters of a clause come from.
#[derive(Clone, Copy, Debug)]
pub enum ParamSource<'a> {
    None { canon: Option<PgRef<'a, StringInfoData>> },
    Planner { canon: Option<PgRef<'a, StringInfoData>> },
    Executor { params: Option<PgRef<'a, ParamListInfoData>>, estate: Option<PgRef<'a, EState>>, allow_unbound: bool },
}
pub fn bind_clause<'a>(
    source: ParamSource<'a>,
    cx: McxtRef<'a>,
    quals: PgListRef<'_, PgNode>,
    spec: &'a mut CSiftAggSpec,
    out: &mut CSiftClause,
) -> Result<bool, SiftError> {
    FBuild::new(source, cx, FilterSpec::Extend(spec)).build_clause(quals, out)
}
pub fn bind_existing(
    cx: McxtRef<'_>,
    quals: PgListRef<'_, PgNode>,
    spec: &CSiftAggSpec,
) -> Result<Option<CSiftClause>, SiftError> {
    let mut clause = CSiftClause::new_zeroed();
    let mut build = FBuild::new(ParamSource::None { canon: None }, cx, FilterSpec::Existing(spec));
    Ok(build.build_clause(quals, &mut clause)?.then_some(clause))
}
impl<'a> FBuild<'a> {
    fn new(source: ParamSource<'a>, cx: McxtRef<'a>, spec: FilterSpec<'a>) -> Self {
        let mut b = FBuild {
            cx,
            spec,
            params: matches!(source, ParamSource::Planner { .. }),
            exec_params: matches!(source, ParamSource::Executor { .. }),
            allow_unbound: false,
            param_list: None,
            estate: None,
            ngroups: 0,
            canon: None,
        };
        match source {
            ParamSource::None { canon } | ParamSource::Planner { canon } => b.canon = canon,
            ParamSource::Executor { params, estate, allow_unbound } => {
                (b.param_list, b.estate, b.allow_unbound) = (params, estate, allow_unbound);
            }
        }
        b
    }
}
pub fn filter_as_case<'a>(a: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let args = pg_fields::agg_args(crate::plan::fields::typed(a)).as_ptr().cast::<PgList>();
    let aggfilter = native_ast::agg_filter(a.as_ptr().cast_const());
    let fl = native_ast::agg_flags(a.as_ptr().cast_const());
    let is_star = ((fl >> 8) & 1) != 0;
    let has_order = ((fl >> 10) & 1) != 0;
    let has_distinct = ((fl >> 11) & 1) != 0;
    let nargs = planner_list(&args.cast()).len() as u64;
    if has_order || has_distinct || nargs > 1 || !compile::pgexpr_exec(aggfilter)? {
        return Ok(None);
    }
    let arg = if is_star {
        node_ptr(pg_make_i32_const(1)?)
    } else {
        pg_fields::target_expr(planner_node(&(opt_abi(planner_list(&args.cast()).get(0)).as_ptr()).cast())).as_ptr()
    };
    let ctype = native_ast::expr_type(arg.cast_const())? as u32;
    let cmod = native_ast::typmod(arg.cast_const())? as i32;
    let ccoll = native_ast::collation(arg.cast_const())? as u32;
    let cw = ast::make_case_when(aggfilter, (arg) as usize as u64)?;
    let cw_list = ast::single_item_list(cw)?;
    let def = pg_make_null_const(ctype, cmod, ccoll)?;
    use crate::plan::s1::aggregate_nodes::{AggregateArgument, AggregateCopy, copy_aggregate};
    let copy = with_current(|memory| {
        let ce = ast::make_case(memory, u64::from(ctype), u64::from(ccoll), cw_list, def, 0)?;
        let argument = if is_star { AggregateArgument::CountValue(ce) } else { AggregateArgument::Retype(ce) };
        let change = AggregateCopy {
            argument,
            function: if is_star { 2147 } else { 0 },
            filter: Some(None),
            ..Default::default()
        };
        copy_aggregate(memory, a, change).map(PgRef::as_ptr)
    })?;
    Ok(unsafe { PgRef::from_raw(copy) })
}
