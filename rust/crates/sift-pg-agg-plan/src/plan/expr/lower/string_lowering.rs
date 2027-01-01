use super::conv::ConvCtx;
use super::{PG_JSONBOID, PG_TEXTOID, PG_VARCHAROID, sift_vexpr_const_set};
use crate::c::{sift_host_alloc, sift_host_limit_get};
use crate::guard::call_host;
use crate::hooks::{
    like_fold_ascii_inplace, like_has_high, sift_in_set_build, sift_like_parse, sift_vexpr_compile,
    sift_vexpr_value_type, sift_vx_strview,
};
use crate::plan::expr::vector_runtime::CSiftVexprPat;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::pg::INT4OID as PG_INT4OID;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_col_am::vexpr_eval::{ExtFuncKind, ExtOpKind, classify_ext_func, classify_ext_op};
use sift_host::SiftError;
use sift_pg_agg_abi::core_filter_eval::{CSiftInSet, CSiftPredValue};
use sift_pg_agg_abi::core_vexpr::{CSiftVexprNode, CSiftVexprProg};
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_pg_agg_exec::shared::externs::vector as vx;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_core::shred::SiftLikeNeedle;
const PG_UNKNOWNOID: u32 = 705;
use crate::plan::consts::{SVX_CONST, SVX_NULL, VEXPR_FLAG_NEGATE};
use sift_pg_agg_exec::vexpr::types::{SVX_JSONB_TEXT, SVX_STR_CONCAT, SVX_STR_MATCH, SVX_STR_SUBSTR, SVX_STR_UNARY};
const VEXPR_FLAG_ICASE: u16 = 128;
const VEXPR_FLAG_REGEX: u16 = 256;
use crate::plan::consts::SIFT_LIKE_OTHER;
use sift_agg_vexpr::vexpr_plan::SPK_NUM;
const SIFT_VEXPR_MAX_IN_ELEMS: i64 = 4096;
use crate::abi::consts::MAX_ALLOC_SIZE;
pub fn host_alloc_in(cx: PgRef<'_, HostMemCtx>, bytes: usize, align: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut out = core::ptr::null_mut();
    call_host(|eb| {
        // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
        let p = unsafe { sift_host_alloc(cx.as_ptr(), ptr::null_mut(), bytes.max(1), align, zero, eb) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            out = p;
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}
pub fn str_const_raw(keep: PgRef<'_, HostMemCtx>, bytes: &[u8]) -> Result<*const CSiftStrView, SiftError> {
    let len = bytes.len() as u32;
    let sv = host_alloc_in(keep, size_of::<CSiftStrView>(), 16, true)?.cast::<CSiftStrView>();
    let bytes_ptr = if len > 12 {
        let c = host_alloc_in(keep, bytes.len(), 0, false)?;
        // SAFETY: `c` has `bytes.len()` writable bytes in `keep`.
        unsafe { sift_pg_base::guard::copy_opt(bytes.as_ptr(), c, bytes.len()) };
        c.cast_const()
    } else if bytes.is_empty() {
        ptr::null()
    } else {
        bytes.as_ptr()
    };
    // SAFETY: `sv` was freshly allocated in `keep` and `bytes_ptr` holds `len` bytes.
    unsafe { *sv = sift_vx_strview(bytes_ptr, len) };
    Ok(sv.cast_const())
}
pub fn str_const_datum(keep: PgRef<'_, HostMemCtx>, val: u64) -> Result<*const CSiftStrView, SiftError> {
    let mut text_data = core::ptr::null_mut();
    let mut text_len: u64 = Default::default();
    // SAFETY: `val` is a live text Datum.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_text(val, &raw mut text_data, &raw mut text_len))?;
    }
    // SAFETY: `text_data` holds `text_len` bytes from `sift_vx_text`.
    let bytes = unsafe { crate::guard::opt_slice(text_data.cast::<u8>().cast_const(), text_len as usize) };
    str_const_raw(keep, bytes)
}
#[inline]
fn is_txt_oid(t: u32) -> bool {
    t == PG_TEXTOID || t == PG_VARCHAROID
}
#[derive(Default)]
struct Literal {
    kind: i64,
    typid: u64,
    len: u64,
    found: bool,
    arg: *mut sift_abi::PgNode,
    value: *mut sift_abi::PgNode,
}
fn inspect_literal(expr: PgRef<'_, sift_abi::PgNode>, mode: i64) -> Result<Literal, SiftError> {
    let mut literal = Literal::default();
    // SAFETY: `expr` is a live PostgreSQL expression node.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_literal(
            expr.as_ptr().cast(),
            mode,
            &raw mut literal.kind,
            &raw mut literal.typid,
            &raw mut literal.len,
            &raw mut literal.found,
            (&raw mut literal.arg).cast(),
            (&raw mut literal.value).cast(),
        ))?;
    }
    Ok(literal)
}
impl ConvCtx<'_> {
    fn node_base_type(&self, e: PgRef<'_, sift_abi::PgNode>) -> Result<u32, SiftError> {
        let mut type_typid: u64 = Default::default();
        // SAFETY: `e` is a live PostgreSQL expression node.
        unsafe {
            sift_pg_base::host_result!(vx::sift_vx_type(e.as_ptr().cast(), &raw mut type_typid,))?;
        }
        Ok(type_typid as u32)
    }
    fn pair_n(
        &mut self,
        args: PgListRef<'_, sift_abi::PgNode>,
        kind: u32,
        lt: u32,
        rt: u32,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let a = self.conv(args.get(0))?;
        if a.is_null() {
            return Ok(ptr::null_mut());
        }
        let b = self.conv(args.get(1))?;
        // SAFETY: `a` and `b` are allocated in `self.cxt` when non-null.
        if b.is_null() || unsafe { (*a).r#type != lt || (*b).r#type != rt } {
            return Ok(ptr::null_mut());
        }
        let n = self.alloc_node(kind, SVEC_STRVIEW)?;
        // SAFETY: `n` was freshly allocated by `alloc_node`.
        unsafe {
            (*n).args[0] = a.cast_const();
            (*n).args[1] = b.cast_const();
            (*n).nargs = 2;
        }
        Ok(n)
    }
    fn tcat_n(&mut self, args: PgListRef<'_, sift_abi::PgNode>) -> Result<*mut CSiftVexprNode, SiftError> {
        let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
            return Ok(ptr::null_mut());
        };
        if !is_txt_oid(self.node_base_type(l)?) || !is_txt_oid(self.node_base_type(r)?) {
            return Ok(ptr::null_mut());
        }
        let n = self.pair_n(args, SVX_STR_CONCAT, SVEC_STRVIEW, SVEC_STRVIEW)?;
        // SAFETY: `n` was freshly allocated by `pair_n`.
        if !n.is_null() {
            unsafe { (*n).flag = true };
        }
        Ok(n)
    }
    fn match_node(
        &mut self,
        args: PgListRef<'_, sift_abi::PgNode>,
        collid: u32,
        rx: bool,
        ic: bool,
        neg: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
            return Ok(ptr::null_mut());
        };
        if !is_txt_oid(self.node_base_type(l)?) {
            return Ok(ptr::null_mut());
        }
        let literal = inspect_literal(r, 1)?;
        if !literal.found {
            return Ok(ptr::null_mut());
        }
        let a = self.conv(Some(l))?;
        // SAFETY: `a` is allocated in `self.cxt` when non-null.
        if a.is_null() || unsafe { (*a).r#type != SVEC_STRVIEW } {
            return Ok(ptr::null_mut());
        }
        let mut collation_binary: bool = Default::default();
        let mut collation_deterministic: bool = Default::default();
        let mut collation_ctype: bool = Default::default();
        let mut collation_ascii: bool = Default::default();
        // SAFETY: catalog lookup for `collid`.
        unsafe {
            sift_pg_base::host_result!(vx::sift_vx_collation(
                u64::from(collid),
                &raw mut collation_binary,
                &raw mut collation_deterministic,
                &raw mut collation_ctype,
                &raw mut collation_ascii,
            ))?;
        }
        let det = collid == 0 || collation_deterministic;
        let c_ctype = collid == 0 || collation_ctype;
        let ascii_lower = collation_ascii;
        if (rx && collid == 0) || (collid != 0 && !det) {
            return Ok(ptr::null_mut());
        }
        let p_ptr = literal.arg.cast::<u8>().cast_const();
        let pl = literal.typid as u32;
        let pat = host_alloc_in(self.keep, size_of::<CSiftVexprPat>(), 0, true)?.cast::<CSiftVexprPat>();
        let mut pattern_result = core::ptr::null_mut();
        let mut pattern_flags: i64 = Default::default();
        // SAFETY: `self.keep` is live and `p_ptr` holds `pl` bytes from `inspect_literal`.
        unsafe {
            sift_pg_base::host_result!(vx::sift_vx_pattern(
                self.keep.as_ptr().cast(),
                p_ptr.cast_mut().cast::<core::ffi::c_char>(),
                u64::from(pl),
                ic,
                &raw mut pattern_result,
                &raw mut pattern_flags,
            ))?;
        }
        // SAFETY: `pat` was freshly allocated in `self.keep`.
        let pr = unsafe { &mut *pat };
        pr.collid = collid;
        pr.is_regex = rx;
        pr.icase = ic;
        pr.pat_text = pattern_result.cast();
        pr.nd = SiftLikeNeedle::zero();
        if rx {
            pr.cflags = pattern_flags as c_int;
        } else {
            let lit = host_alloc_in(self.keep, (pl as usize).max(1), 0, false)?;
            let mut ll = 0u32;
            // SAFETY: `p_ptr` holds `pl` bytes and `lit` has at least `pl` bytes.
            pr.shape = unsafe { sift_like_parse(p_ptr, pl, lit, &mut ll) } as u32;
            pr.lit = lit;
            pr.litlen = ll;
            pr.c_ctype = c_ctype;
            if pr.shape != SIFT_LIKE_OTHER {
                // SAFETY: `lit` holds `ll` writable parsed literal bytes in `self.keep`.
                let lit_sl = unsafe { sift_pg_base::guard::opt_slice_mut(lit, ll as usize) };
                let has_hi = like_has_high(lit_sl);
                pr.ascii_fast = det && (!ic || (!has_hi && (c_ctype || ascii_lower)));
                if pr.ascii_fast {
                    if ic {
                        like_fold_ascii_inplace(lit_sl);
                    }
                    pr.nd = SiftLikeNeedle::borrow(lit_sl, ic).unwrap_or_else(SiftLikeNeedle::zero);
                }
            }
        }
        let n = self.alloc_node(SVX_STR_MATCH, SVEC_BOOL)?;
        // SAFETY: `n` was freshly allocated by `alloc_node`.
        unsafe {
            (*n).args[0] = a.cast_const();
            (*n).nargs = 1;
            (*n).collid = collid;
            (*n).flags = (if rx { VEXPR_FLAG_REGEX } else { 0 })
                | (if ic { VEXPR_FLAG_ICASE } else { 0 })
                | (if neg { VEXPR_FLAG_NEGATE } else { 0 });
            (*n).ext = pat.cast();
        }
        Ok(n)
    }
    pub fn ext_op_node(
        &mut self,
        args: PgListRef<'_, sift_abi::PgNode>,
        nargs: c_int,
        collid: u32,
        name: &str,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 {
            return Ok(ptr::null_mut());
        }
        match classify_ext_op(name) {
            ExtOpKind::None => Ok(ptr::null_mut()),
            ExtOpKind::Concat => self.tcat_n(args),
            ExtOpKind::JsonbText => {
                let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
                    return Ok(ptr::null_mut());
                };
                if self.node_base_type(l)? == PG_JSONBOID && is_txt_oid(self.node_base_type(r)?) {
                    self.pair_n(args, SVX_JSONB_TEXT, SVEC_DATUM, SVEC_STRVIEW)
                } else {
                    Ok(ptr::null_mut())
                }
            }
            ExtOpKind::Match { rx, ic, neg } => self.match_node(args, collid, rx, ic, neg),
        }
    }
    pub fn ext_func_node(
        &mut self,
        func_expr: PgRef<'_, sift_abi::PgNode>,
        args: PgListRef<'_, sift_abi::PgNode>,
        nargs: c_int,
        name: &str,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let mut function_coll: u64 = Default::default();
        let mut function_variadic: bool = Default::default();
        // SAFETY: `func_expr` is a live `FuncExpr` node.
        call_host(|_| unsafe {
            vx::sift_vx_function(func_expr.as_ptr().cast(), &raw mut function_coll, &raw mut function_variadic)
        })?;
        let collid = function_coll as u32;
        let variadic = function_variadic;
        let kind = classify_ext_func(name, nargs, variadic);
        if matches!(kind, ExtFuncKind::Lower | ExtFuncKind::Upper) {
            let Some(arg0) = args.get(0) else {
                return Ok(ptr::null_mut());
            };
            if !is_txt_oid(self.node_base_type(arg0)?) {
                return Ok(ptr::null_mut());
            }
            let a = self.conv(Some(arg0))?;
            // SAFETY: `a` is allocated in `self.cxt` when non-null.
            if a.is_null() || unsafe { (*a).r#type != SVEC_STRVIEW } {
                return Ok(ptr::null_mut());
            }
            let n = self.alloc_node(SVX_STR_UNARY, SVEC_STRVIEW)?;
            // SAFETY: `n` was freshly allocated by `alloc_node`.
            unsafe {
                (*n).args[0] = a.cast_const();
                (*n).nargs = 1;
                (*n).aux = i32::from(kind == ExtFuncKind::Upper);
                (*n).collid = collid;
            }
            return Ok(n);
        }
        if kind == ExtFuncKind::Substr {
            let (Some(s), Some(st)) = (args.get(0), args.get(1)) else {
                return Ok(ptr::null_mut());
            };
            let ln = if nargs == 3 { args.get(2) } else { None };
            if !is_txt_oid(self.node_base_type(s)?)
                || self.node_base_type(st)? != PG_INT4OID
                || match ln {
                    Some(ln_r) => self.node_base_type(ln_r)? != PG_INT4OID,
                    None => false,
                }
            {
                return Ok(ptr::null_mut());
            }
            let a = self.conv(Some(s))?;
            let b = self.conv(Some(st))?;
            let c = if let Some(ln_e) = ln { self.conv(Some(ln_e))? } else { ptr::null_mut() };
            // SAFETY: `a`, `b`, `c` are allocated in `self.cxt` when non-null.
            if a.is_null()
                || b.is_null()
                || (ln.is_some() && c.is_null())
                || unsafe {
                    (*a).r#type != SVEC_STRVIEW || (*b).r#type != SVEC_I32 || (!c.is_null() && (*c).r#type != SVEC_I32)
                }
            {
                return Ok(ptr::null_mut());
            }
            let n = self.alloc_node(SVX_STR_SUBSTR, SVEC_STRVIEW)?;
            // SAFETY: `n` was freshly allocated by `alloc_node`.
            unsafe {
                (*n).args[0] = a.cast_const();
                (*n).args[1] = b.cast_const();
                (*n).nargs = 2;
                if !c.is_null() {
                    (*n).args[2] = c.cast_const();
                    (*n).nargs = 3;
                }
            }
            return Ok(n);
        }
        if kind == ExtFuncKind::Concat {
            let mut elements_items = core::ptr::null_mut();
            // SAFETY: `args` is the live argument list of `func_expr`.
            call_host(|_| unsafe {
                vx::sift_vx_elements(args.as_ptr().cast(), i64::from(nargs), &raw mut elements_items)
            })?;
            // SAFETY: `elements_items` is NIL or a live PG `List` returned by `sift_vx_elements`.
            let el_list = unsafe { PgListRef::<sift_abi::PgNode>::from_raw(elements_items.cast()) };
            if el_list.is_empty() {
                return Ok(ptr::null_mut());
            }
            let mut acc: *mut CSiftVexprNode = ptr::null_mut();
            for raw_e in el_list.iter() {
                let Some(raw_e) = raw_e else {
                    return Ok(ptr::null_mut());
                };
                let literal = inspect_literal(raw_e, 4)?;
                // SAFETY: `literal.arg` is null or a live unwrapped expression node.
                let Some(unwrapped) = (unsafe { PgRef::from_raw(literal.arg) }) else {
                    return Ok(ptr::null_mut());
                };
                let x = if literal.kind == 1 {
                    self.alloc_node(SVX_NULL, SVEC_STRVIEW)?
                } else if literal.kind == 2 && literal.typid as u32 == PG_UNKNOWNOID {
                    // SAFETY: `literal.value` holds `literal.len` bytes from `inspect_literal`.
                    let cs = unsafe {
                        crate::guard::opt_slice(literal.value.cast::<u8>().cast_const(), literal.len as usize)
                    };
                    let nx = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                    // SAFETY: `nx` was freshly allocated by `alloc_node`.
                    unsafe { (*nx).ext = str_const_raw(self.keep, cs)?.cast() };
                    nx
                } else {
                    if !is_txt_oid(self.node_base_type(unwrapped)?) {
                        return Ok(ptr::null_mut());
                    }
                    let nx = self.conv(Some(unwrapped))?;
                    if nx.is_null() {
                        return Ok(ptr::null_mut());
                    }
                    nx
                };
                // SAFETY: `x` is allocated in `self.cxt`.
                if unsafe { (*x).r#type != SVEC_STRVIEW } {
                    return Ok(ptr::null_mut());
                }
                if acc.is_null() {
                    acc = x;
                } else {
                    let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                    // SAFETY: `n` was freshly allocated by `alloc_node`.
                    unsafe {
                        (*n).args[0] = acc.cast_const();
                        (*n).args[1] = x.cast_const();
                        (*n).nargs = 2;
                    }
                    acc = n;
                }
            }
            if el_list.len() == 1 {
                let em = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                // SAFETY: `em` and `n` were freshly allocated by `alloc_node`.
                unsafe {
                    (*em).ext = str_const_raw(self.keep, b"")?.cast();
                    (*n).args[0] = acc.cast_const();
                    (*n).args[1] = em.cast_const();
                    (*n).nargs = 2;
                }
                acc = n;
            }
            return Ok(acc);
        }
        if kind == ExtFuncKind::TextCat {
            return self.tcat_n(args);
        }
        Ok(ptr::null_mut())
    }
    pub fn build_in_set(
        &mut self,
        sa_expr: PgRef<'_, sift_abi::PgNode>,
        set_kind: u32,
        scale: c_int,
        is_num: bool,
        is_f64: bool,
    ) -> Result<*mut sift_abi::PgNode, SiftError> {
        // SAFETY: reads host integer limit.
        let max_elems = unsafe { sift_host_limit_get(c"vexpr_in_elems".as_ptr(), SIFT_VEXPR_MAX_IN_ELEMS) };
        let max_by_alloc = (MAX_ALLOC_SIZE / size_of::<CSiftPredValue>()) as i64;
        let mut array_isnull: bool = Default::default();
        let mut array_typid: u64 = Default::default();
        let mut array_large: bool = Default::default();
        let mut array_count: i64 = Default::default();
        let mut array_values = core::ptr::null_mut();
        let mut array_flags = core::ptr::null_mut();
        // SAFETY: `sa_expr` is a live `ScalarArrayOpExpr`.
        unsafe {
            sift_pg_base::host_result!(vx::sift_vx_array(
                sa_expr.as_ptr().cast(),
                max_elems.min(max_by_alloc),
                &raw mut array_isnull,
                &raw mut array_typid,
                &raw mut array_large,
                &raw mut array_count,
                &raw mut array_values,
                &raw mut array_flags,
            ))?;
        }
        if array_large {
            return Ok(ptr::null_mut());
        }
        let arr_isnull = array_isnull;
        let elt = array_typid as u32;
        let n = array_count.max(0) as usize;
        let elems_ptr = array_values.cast::<u64>();
        let nulls_ptr = array_flags.cast::<bool>();
        let set = host_alloc_in(self.keep, size_of::<CSiftInSet>(), 0, true)?.cast::<CSiftInSet>();
        let vals = host_alloc_in(self.keep, n.max(1) * size_of::<CSiftPredValue>(), 0, false)?.cast::<CSiftPredValue>();
        let sr = unsafe { &mut *set };
        sr.has_null = arr_isnull;
        sr.empty = !arr_isnull && n == 0;
        sr.kind = set_kind;
        sr.values = vals;
        // SAFETY: `nulls_ptr`/`elems_ptr`/`vals` cover `n` elements; `set` and `self.keep` are live.
        unsafe {
            for i in 0..n {
                let (is_null, datum) = (*nulls_ptr.add(i), *elems_ptr.add(i));
                if is_null {
                    sr.has_null = true;
                } else if is_num && sr.kind != SPK_NUM {
                    sift_pg_base::host_result!(vx::sift_vx_add(set.cast(), datum, i64::from(scale),))?;
                } else if is_num {
                    let mut numeric_copy_result: u64 = Default::default();
                    let mut numeric_copy_nan: bool = Default::default();
                    sift_pg_base::host_result!(vx::sift_vx_numeric_copy(
                        self.keep.as_ptr().cast(),
                        datum,
                        &raw mut numeric_copy_result,
                        &raw mut numeric_copy_nan,
                    ))?;
                    sr.has_nan |= numeric_copy_nan;
                    let idx = sr.n as usize;
                    sr.n += 1;
                    *vals.add(idx) = CSiftPredValue { num: numeric_copy_result as usize };
                } else {
                    let mut tmp: CSiftVexprNode = sift_pg_base::zero::FromZeros::new_zeroed();
                    sift_vexpr_const_set(&mut tmp, elt, datum);
                    let idx = sr.n as usize;
                    sr.n += 1;
                    let pv = if is_f64 { CSiftPredValue { f: tmp.f64_val } } else { CSiftPredValue { i: tmp.i64_val } };
                    *vals.add(idx) = pv;
                }
            }
            sift_in_set_build(set, self.keep.as_ptr());
        }
        Ok(set.cast())
    }
}
pub fn value_type_of(node: &CSiftVexprNode) -> Option<(u32, c_int)> {
    let (mut xt, mut xs) = (0u32, 0);
    // SAFETY: `node` is a valid `CSiftVexprNode` reference.
    if unsafe { sift_vexpr_value_type(node, &mut xt, &mut xs) } { Some((xt, xs)) } else { None }
}
/// C-ABI mirror of `SiftAggVexpr` (`src/agg/vexpr.h`, size 41616).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVexprFull {
    pub prog: CSiftVexprProg,
    pub zone: *mut c_void,
    pub nbounds: c_int,
    pub _pad_b: u32,
    pub _bounds: [u8; 256],
    pub ninsets: c_int,
    pub _pad_in: u32,
    pub inset: [sift_pg_agg_abi::core_inset::CSiftAggInSet; 4],
    pub nsets: c_int,
    pub _pad_s: u32,
    pub _sets: [u8; 96],
}
const _: () = assert!(size_of::<CSiftAggVexprFull>() == 41616);
pub fn finish_vexpr_out(
    out: &mut CSiftAggVexprFull,
    root: Option<&CSiftVexprNode>,
    zone: *mut sift_abi::PgNode,
    has_insets: bool,
    require_bool: bool,
) -> bool {
    out.zone = zone.cast();
    if !has_insets {
        out.ninsets = 0;
    }
    let Some(root_ref) = root else {
        return out.ninsets > 0;
    };
    // SAFETY: `root_ref` and `out.prog` are valid references.
    let compiled = unsafe { sift_vexpr_compile(root_ref, &mut out.prog) };
    compiled && (!require_bool || out.prog.out_is_bool)
}
