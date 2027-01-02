use super::conv::ConvCtx;
use super::{PG_JSONBOID, PG_TEXTOID, PG_VARCHAROID, sift_vexpr_const_set};
use crate::c::limit_of;
use crate::guard::call_host;
use crate::hooks::{
    like_fold_ascii_inplace, like_has_high, sift_in_set_build, sift_like_parse, sift_vexpr_compile, sift_vx_strview,
};
use crate::plan::expr::vector_runtime::CSiftVexprPat;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::pg::INT4OID as PG_INT4OID;
use sift_abi::{HostMemCtx, PgNode};
use sift_col_am::vexpr_eval::{ExtFuncKind, ExtOpKind, classify_ext_func, classify_ext_op};
use sift_host::SiftError;
use sift_pg_agg_abi::core_filter_eval::{CSiftInSet, CSiftPredValue};
use sift_pg_agg_abi::core_vexpr::{CSiftVexprNode, CSiftVexprProg};
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_pg_agg_exec::shared::externs::vector as vx;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::shred::SiftLikeNeedle;
const PG_UNKNOWNOID: u32 = 705;
use crate::plan::consts::{SIFT_LIKE_OTHER, SVX_CONST, SVX_NULL, VEXPR_FLAG_NEGATE};
use sift_pg_agg_exec::vexpr::types::{SVX_JSONB_TEXT, SVX_STR_CONCAT, SVX_STR_MATCH, SVX_STR_SUBSTR, SVX_STR_UNARY};
const VEXPR_FLAG_ICASE: u16 = 128;
const VEXPR_FLAG_REGEX: u16 = 256;
use sift_agg_vexpr::vexpr_plan::SPK_NUM;
const SIFT_VEXPR_MAX_IN_ELEMS: i64 = 4096;
use crate::abi::consts::MAX_ALLOC_SIZE;
pub fn str_const_raw<'a>(keep: PgRef<'a, HostMemCtx>, bytes: &[u8]) -> Result<&'a CSiftStrView, SiftError> {
    let memory = unsafe { McxtRef::from_raw(keep.as_ptr()) };
    let data = if bytes.len() > 12 {
        memory.alloc_slice(bytes)?.as_ptr()
    } else if bytes.is_empty() {
        ptr::null()
    } else {
        bytes.as_ptr()
    };
    Ok(memory.alloc(unsafe { sift_vx_strview(data, bytes.len() as u32) })?)
}
pub fn str_const_datum(keep: PgRef<'_, HostMemCtx>, val: u64) -> Result<&CSiftStrView, SiftError> {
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
    arg: *mut PgNode,
    value: *mut PgNode,
}
fn inspect_literal(expr: PgRef<'_, PgNode>, mode: i64) -> Result<Literal, SiftError> {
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
impl<'a> ConvCtx<'a> {
    fn node_base_type(&self, e: PgRef<'_, PgNode>) -> Result<u32, SiftError> {
        let mut type_typid: u64 = Default::default();
        // SAFETY: `e` is a live PostgreSQL expression node.
        unsafe {
            sift_pg_base::host_result!(vx::sift_vx_type(e.as_ptr().cast(), &raw mut type_typid,))?;
        }
        Ok(type_typid as u32)
    }
    fn pair_n(
        &mut self,
        args: PgListRef<'_, PgNode>,
        kind: u32,
        lt: u32,
        rt: u32,
    ) -> Result<Option<&'a mut CSiftVexprNode>, SiftError> {
        let a = self.conv(args.get(0))?;

        let b = self.conv(args.get(1))?;
        if a.is_none_or(|v| v.r#type != lt) || b.is_none_or(|v| v.r#type != rt) {
            return Ok(None);
        }
        let n = self.alloc_node(kind, SVEC_STRVIEW)?;
        {
            n.args[0] = a.map_or(ptr::null(), ptr::from_ref);
            n.args[1] = b.map_or(ptr::null(), ptr::from_ref);
            n.nargs = 2;
        }
        Ok(Some(n))
    }
    fn tcat_n(&mut self, args: PgListRef<'_, PgNode>) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
            return Ok(None);
        };
        if !is_txt_oid(self.node_base_type(l)?) || !is_txt_oid(self.node_base_type(r)?) {
            return Ok(None);
        }
        let mut n = self.pair_n(args, SVX_STR_CONCAT, SVEC_STRVIEW, SVEC_STRVIEW)?;
        if let Some(node) = n.as_mut() {
            node.flag = true;
        }
        Ok(n.map(|v| &*v))
    }
    fn match_node(
        &mut self,
        args: PgListRef<'_, PgNode>,
        collid: u32,
        rx: bool,
        ic: bool,
        neg: bool,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
            return Ok(None);
        };
        if !is_txt_oid(self.node_base_type(l)?) {
            return Ok(None);
        }
        let literal = inspect_literal(r, 1)?;
        if !literal.found {
            return Ok(None);
        }
        let a = self.conv(Some(l))?;
        if a.is_none_or(|v| v.r#type != SVEC_STRVIEW) {
            return Ok(None);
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
            return Ok(None);
        }
        let p_ptr = literal.arg.cast::<u8>().cast_const();
        let pl = literal.typid as u32;
        let memory = unsafe { McxtRef::from_raw(self.keep.as_ptr()) };
        let pat = memory.alloc(CSiftVexprPat {
            collid,
            cflags: 0,
            is_regex: rx,
            icase: ic,
            ascii_fast: false,
            c_ctype: false,
            shape: 0,
            nd: sift_pg_core::shred::CSiftLikeNeedle::zero(),
            lit: ptr::null_mut(),
            litlen: 0,
            pat_text: ptr::null_mut(),
        })?;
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
        let pr = &mut *pat;
        pr.pat_text = pattern_result.cast();
        if rx {
            pr.cflags = pattern_flags as c_int;
        } else {
            let lit = memory.alloc_zeroed_slice::<u8>((pl as usize).max(1))?.as_mut_ptr();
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
                    pr.nd = *SiftLikeNeedle::borrow(lit_sl, ic).unwrap_or_else(SiftLikeNeedle::zero).as_abi();
                }
            }
        }
        let n = self.alloc_node(SVX_STR_MATCH, SVEC_BOOL)?;
        {
            n.args[0] = a.map_or(ptr::null(), ptr::from_ref);
            n.nargs = 1;
            n.collid = collid;
            n.flags = (if rx { VEXPR_FLAG_REGEX } else { 0 })
                | (if ic { VEXPR_FLAG_ICASE } else { 0 })
                | (if neg { VEXPR_FLAG_NEGATE } else { 0 });
            n.ext = ptr::from_ref(pat).cast();
        }
        Ok(Some(n))
    }
    pub fn ext_op_node(
        &mut self,
        args: PgListRef<'_, PgNode>,
        nargs: c_int,
        collid: u32,
        name: &str,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        if nargs != 2 {
            return Ok(None);
        }
        match classify_ext_op(name) {
            ExtOpKind::None => Ok(None),
            ExtOpKind::Concat => self.tcat_n(args),
            ExtOpKind::JsonbText => {
                let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
                    return Ok(None);
                };
                if self.node_base_type(l)? == PG_JSONBOID && is_txt_oid(self.node_base_type(r)?) {
                    Ok(self.pair_n(args, SVX_JSONB_TEXT, SVEC_DATUM, SVEC_STRVIEW)?.map(|v| &*v))
                } else {
                    Ok(None)
                }
            }
            ExtOpKind::Match { rx, ic, neg } => self.match_node(args, collid, rx, ic, neg),
        }
    }
    pub fn ext_func_node(
        &mut self,
        func_expr: PgRef<'_, PgNode>,
        args: PgListRef<'_, PgNode>,
        nargs: c_int,
        name: &str,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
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
                return Ok(None);
            };
            if !is_txt_oid(self.node_base_type(arg0)?) {
                return Ok(None);
            }
            let a = self.conv(Some(arg0))?;
            if a.is_none_or(|v| v.r#type != SVEC_STRVIEW) {
                return Ok(None);
            }
            let n = self.alloc_node(SVX_STR_UNARY, SVEC_STRVIEW)?;
            {
                n.args[0] = a.map_or(ptr::null(), ptr::from_ref);
                n.nargs = 1;
                n.aux = i32::from(kind == ExtFuncKind::Upper);
                n.collid = collid;
            }
            return Ok(Some(n));
        }
        if kind == ExtFuncKind::Substr {
            let (Some(s), Some(st)) = (args.get(0), args.get(1)) else {
                return Ok(None);
            };
            let ln = if nargs == 3 { args.get(2) } else { None };
            if !is_txt_oid(self.node_base_type(s)?)
                || self.node_base_type(st)? != PG_INT4OID
                || match ln {
                    Some(ln_r) => self.node_base_type(ln_r)? != PG_INT4OID,
                    None => false,
                }
            {
                return Ok(None);
            }
            let a = self.conv(Some(s))?;
            let b = self.conv(Some(st))?;
            let c = if let Some(ln_e) = ln { self.conv(Some(ln_e))? } else { None };
            if a.is_none_or(|v| v.r#type != SVEC_STRVIEW)
                || b.is_none_or(|v| v.r#type != SVEC_I32)
                || (ln.is_some() && c.is_none_or(|v| v.r#type != SVEC_I32))
            {
                return Ok(None);
            }
            let n = self.alloc_node(SVX_STR_SUBSTR, SVEC_STRVIEW)?;
            {
                n.args[0] = a.map_or(ptr::null(), ptr::from_ref);
                n.args[1] = b.map_or(ptr::null(), ptr::from_ref);
                n.nargs = 2;
                if c.is_some() {
                    n.args[2] = c.map_or(ptr::null(), ptr::from_ref);
                    n.nargs = 3;
                }
            }
            return Ok(Some(n));
        }
        if kind == ExtFuncKind::Concat {
            let mut elements_items = core::ptr::null_mut();
            // SAFETY: `args` is the live argument list of `func_expr`.
            call_host(|_| unsafe {
                vx::sift_vx_elements(args.as_ptr().cast(), i64::from(nargs), &raw mut elements_items)
            })?;
            // SAFETY: `elements_items` is NIL or a live PG `List` returned by `sift_vx_elements`.
            let el_list = unsafe { PgListRef::<PgNode>::from_raw(elements_items.cast()) };
            if el_list.is_empty() {
                return Ok(None);
            }
            let mut acc: Option<&CSiftVexprNode> = None;
            for raw_e in el_list.iter() {
                let Some(raw_e) = raw_e else {
                    return Ok(None);
                };
                let literal = inspect_literal(raw_e, 4)?;
                // SAFETY: `literal.arg` is null or a live unwrapped expression node.
                let Some(unwrapped) = (unsafe { PgRef::from_raw(literal.arg) }) else {
                    return Ok(None);
                };
                let x: &CSiftVexprNode = if literal.kind == 1 {
                    self.alloc_node(SVX_NULL, SVEC_STRVIEW)?
                } else if literal.kind == 2 && literal.typid as u32 == PG_UNKNOWNOID {
                    // SAFETY: `literal.value` holds `literal.len` bytes from `inspect_literal`.
                    let cs = unsafe {
                        crate::guard::opt_slice(literal.value.cast::<u8>().cast_const(), literal.len as usize)
                    };
                    let nx = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                    {
                        nx.ext = ptr::from_ref(str_const_raw(self.keep, cs)?).cast()
                    };
                    nx
                } else {
                    if !is_txt_oid(self.node_base_type(unwrapped)?) {
                        return Ok(None);
                    }
                    let Some(nx) = self.conv(Some(unwrapped))? else { return Ok(None) };
                    nx
                };
                if x.r#type != SVEC_STRVIEW {
                    return Ok(None);
                }
                if acc.is_none() {
                    acc = Some(x);
                } else {
                    let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                    {
                        n.args[0] = acc.map_or(ptr::null(), ptr::from_ref);
                        n.args[1] = x;
                        n.nargs = 2;
                    }
                    acc = Some(n);
                }
            }
            if el_list.len() == 1 {
                let em = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                {
                    em.ext = ptr::from_ref(str_const_raw(self.keep, b"")?).cast();
                    n.args[0] = acc.map_or(ptr::null(), ptr::from_ref);
                    n.args[1] = em;
                    n.nargs = 2;
                }
                acc = Some(n);
            }
            return Ok(acc);
        }
        if kind == ExtFuncKind::TextCat {
            return self.tcat_n(args);
        }
        Ok(None)
    }
    pub fn build_in_set(
        &mut self,
        sa_expr: PgRef<'_, PgNode>,
        set_kind: u32,
        scale: c_int,
        is_num: bool,
        is_f64: bool,
    ) -> Result<Option<&'a CSiftInSet>, SiftError> {
        // SAFETY: reads host integer limit.
        let max_elems = limit_of(c"vexpr_in_elems", SIFT_VEXPR_MAX_IN_ELEMS);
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
            return Ok(None);
        }
        let arr_isnull = array_isnull;
        let elt = array_typid as u32;
        let n = array_count.max(0) as usize;
        let elems_ptr = array_values.cast::<u64>();
        let nulls_ptr = array_flags.cast::<bool>();
        let memory = unsafe { McxtRef::from_raw(self.keep.as_ptr()) };
        let vals = sift_pg_base::pg::mem::alloc_typed_in::<CSiftPredValue>(self.keep.as_ptr(), n.max(1), false)?;
        let sr = memory.alloc(CSiftInSet {
            kind: set_kind,
            n: 0,
            values: vals,
            lookup: ptr::null_mut(),
            mask: 0,
            empty: !arr_isnull && n == 0,
            has_null: arr_isnull,
            has_nan: false,
        })?;
        // SAFETY: `nulls_ptr`/`elems_ptr`/`vals` cover `n` elements; `set` and `self.keep` are live.
        unsafe {
            for i in 0..n {
                let (is_null, datum) = (*nulls_ptr.add(i), *elems_ptr.add(i));
                if is_null {
                    sr.has_null = true;
                } else if is_num && sr.kind != SPK_NUM {
                    sift_pg_base::host_result!(vx::sift_vx_add(ptr::from_mut(sr).cast(), datum, i64::from(scale),))?;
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
                    *sr.values.add(idx) = CSiftPredValue { num: numeric_copy_result as usize };
                } else {
                    let mut tmp: CSiftVexprNode = sift_pg_base::zero::FromZeros::new_zeroed();
                    sift_vexpr_const_set(&mut tmp, elt, datum);
                    let idx = sr.n as usize;
                    sr.n += 1;
                    let pv = if is_f64 { CSiftPredValue { f: tmp.f64_val } } else { CSiftPredValue { i: tmp.i64_val } };
                    *sr.values.add(idx) = pv;
                }
            }
            sift_in_set_build(sr, self.keep.as_ptr());
        }
        Ok(Some(sr))
    }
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
    zone: crate::pg::NodeOpt<'_>,
    has_insets: bool,
    require_bool: bool,
) -> bool {
    out.zone = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(zone).cast();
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
