//! Extended string/JSONB/LIKE/regex AST lowering, `SiftInSet` building, and
//! `SiftAggVexpr` finalization in Rust (replaces `ext_node.c` and cases 18/20
//! of the C host switch).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::{HostMemCtx, SiftStatus};
use sift_col_am::vexpr_ext_ops::{ExtFuncKind, ExtOpKind, classify_ext_func, classify_ext_op};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_limit_get};
use crate::guard::host_try;
use crate::hooks::sift_in_set_build;
use crate::hooks::sift_vx_strview;
use crate::hooks::{
    sift_like_fold_ascii, sift_like_has_high, sift_like_needle_borrow, sift_like_parse,
};
use crate::hooks::{sift_vexpr_compile, sift_vexpr_value_type};
use crate::plan::expr::vector_runtime::CSiftVexprPat;
use sift_pg_agg_abi::core_filter_eval::{CSiftInSet, CSiftPredValue};
use sift_pg_agg_abi::core_vexpr::{CSiftVexprNode, CSiftVexprProg};
use sift_pg_agg_abi::externs::sift_tgv_vx_op;
use sift_pg_agg_abi::f2_agg_source_pred::CSiftLikeNeedle;
use sift_pg_agg_abi::pg_host::{
    CTgvIo, VX_OP_ARRAY_UNPACK, VX_OP_COLL_INFO, VX_OP_EXT_NODE_INFO, VX_OP_EXT_PAT_TEXT,
    VX_OP_IN_SET_ADD_NUM, VX_OP_IN_SET_NUM_COPY, VX_OP_LIST_LEN, VX_OP_TEXT_PARTS,
};
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_pg_core::shred::SiftLikeNeedle;

use super::conv::ConvCtx;
use super::{PG_JSONBOID, PG_TEXTOID, PG_VARCHAROID, cstr_opt, sift_vexpr_const_set};

use sift_abi::pg::INT4OID as PG_INT4OID;
const PG_UNKNOWNOID: u32 = 705;

use crate::plan::consts::SVX_CONST;
use crate::plan::consts::SVX_NULL;
use sift_pg_agg_exec::vexpr::types::SVX_JSONB_TEXT;
use sift_pg_agg_exec::vexpr::types::SVX_STR_CONCAT;
use sift_pg_agg_exec::vexpr::types::SVX_STR_MATCH;
use sift_pg_agg_exec::vexpr::types::SVX_STR_SUBSTR;
use sift_pg_agg_exec::vexpr::types::SVX_STR_UNARY;

use crate::plan::consts::VOP_FLAG_NEGATE;
const VOP_FLAG_ICASE: u16 = 128;
const VOP_FLAG_REGEX: u16 = 256;

use crate::plan::consts::SIFT_LIKE_OTHER;
use sift_agg_vexpr::vexpr_plan::SPK_NUM;
const SIFT_VEXPR_MAX_IN_ELEMS: i64 = 4096;
use crate::abi::consts::MAX_ALLOC_SIZE;

#[inline]
fn pg_vx_op(op: u32, io: &mut CTgvIo) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `sift_tgv_vx_op` wraps all PG calls in `SIFT_HOST_TRY`.
        unsafe { sift_tgv_vx_op(op, io, eb) }
    })
}

pub fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut out: *mut c_void = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY`.
        let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, eb) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            out = p;
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}

pub fn str_const_raw(
    keep: *mut HostMemCtx,
    p: *const u8,
    len: u32,
) -> Result<*const CSiftStrView, SiftError> {
    let sv = host_alloc_in(keep, size_of::<CSiftStrView>(), 16, true)?.cast::<CSiftStrView>();
    let bytes_ptr = if len > 12 {
        let c = host_alloc_in(keep, len as usize, 0, false)?.cast::<u8>();
        // SAFETY: `p` has `len` readable bytes and `c` has `len` writable bytes.
        unsafe { ptr::copy_nonoverlapping(p, c, len as usize) };
        c.cast_const()
    } else {
        p
    };
    // SAFETY: writes initialized `CSiftStrView` into `sv`.
    unsafe { *sv = sift_vx_strview(bytes_ptr, len) };
    Ok(sv.cast_const())
}

pub fn str_const_datum(keep: *mut HostMemCtx, val: u64) -> Result<*const CSiftStrView, SiftError> {
    let mut io = CTgvIo::default();
    io.u[0] = val;
    pg_vx_op(VX_OP_TEXT_PARTS, &mut io)?;
    str_const_raw(keep, io.p[0].cast::<u8>().cast_const(), io.u[1] as u32)
}

#[inline]
fn is_txt_oid(t: u32) -> bool {
    t == PG_TEXTOID || t == PG_VARCHAROID
}

impl ConvCtx {
    fn node_base_type(&self, e: *const c_void) -> Result<u32, SiftError> {
        let mut io = CTgvIo::default();
        io.i[0] = 0; // base_type(exprType(e))
        io.p[0] = e.cast_mut();
        pg_vx_op(VX_OP_EXT_NODE_INFO, &mut io)?;
        Ok(io.u[0] as u32)
    }

    fn pair_n(
        &mut self,
        args: *const c_void,
        kind: u32,
        lt: u32,
        rt: u32,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let l = self.list_nth(args, 0)?;
        let r = self.list_nth(args, 1)?;
        let a = self.conv(l)?;
        if a.is_null() {
            return Ok(ptr::null_mut());
        }
        let b = self.conv(r)?;
        // SAFETY: `a` and `b` are checked non-null before dereference.
        if b.is_null() || unsafe { (*a).r#type != lt || (*b).r#type != rt } {
            return Ok(ptr::null_mut());
        }
        let n = self.alloc_node(kind, SVEC_STRVIEW)?;
        // SAFETY: `n` is freshly allocated.
        unsafe {
            (*n).args[0] = a.cast_const();
            (*n).args[1] = b.cast_const();
            (*n).nargs = 2;
        }
        Ok(n)
    }

    fn tcat_n(&mut self, args: *const c_void) -> Result<*mut CSiftVexprNode, SiftError> {
        let l = self.list_nth(args, 0)?;
        let r = self.list_nth(args, 1)?;
        if !is_txt_oid(self.node_base_type(l)?) || !is_txt_oid(self.node_base_type(r)?) {
            return Ok(ptr::null_mut());
        }
        let n = self.pair_n(args, SVX_STR_CONCAT, SVEC_STRVIEW, SVEC_STRVIEW)?;
        if !n.is_null() {
            // SAFETY: `n` is freshly allocated.
            unsafe { (*n).flag = true };
        }
        Ok(n)
    }

    fn match_node(
        &mut self,
        args: *const c_void,
        collid: u32,
        rx: bool,
        ic: bool,
        neg: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let l = self.list_nth(args, 0)?;
        let r = self.list_nth(args, 1)?;
        if !is_txt_oid(self.node_base_type(l)?) {
            return Ok(ptr::null_mut());
        }
        let mut ri = CTgvIo::default();
        ri.i[0] = 1; // strip relabel & check non-null Const text/varchar -> return (ptr, len)
        ri.p[0] = r.cast_mut();
        pg_vx_op(VX_OP_EXT_NODE_INFO, &mut ri)?;
        if !ri.b[0] {
            return Ok(ptr::null_mut());
        }
        let a = self.conv(l)?;
        // SAFETY: `a` is null-checked before dereference.
        if a.is_null() || unsafe { (*a).r#type != SVEC_STRVIEW } {
            return Ok(ptr::null_mut());
        }
        let mut ci = CTgvIo::default();
        ci.u[0] = u64::from(collid);
        pg_vx_op(VX_OP_COLL_INFO, &mut ci)?;
        let det = collid == 0 || ci.b[1];
        let c_ctype = collid == 0 || ci.b[2];
        let ascii_lower = ci.b[3];
        if (rx && collid == 0) || (collid != 0 && !det) {
            return Ok(ptr::null_mut());
        }
        let p_ptr = ri.p[1].cast::<u8>().cast_const();
        let pl = ri.u[0] as u32;
        let pat =
            host_alloc_in(self.keep, size_of::<CSiftVexprPat>(), 0, true)?.cast::<CSiftVexprPat>();
        let mut pt_io = CTgvIo::default();
        pt_io.p[0] = self.keep.cast();
        pt_io.p[1] = p_ptr.cast_mut().cast();
        pt_io.u[0] = u64::from(pl);
        pt_io.b[0] = rx;
        pt_io.b[1] = ic;
        pg_vx_op(VX_OP_EXT_PAT_TEXT, &mut pt_io)?;
        // SAFETY: `pat` was freshly allocated in `self.keep`.
        let pr = unsafe { &mut *pat };
        pr.collid = collid;
        pr.is_regex = rx;
        pr.icase = ic;
        pr.pat_text = pt_io.p[2];
        pr.nd = CSiftLikeNeedle::zeroed();
        if rx {
            pr.cflags = pt_io.i[0] as c_int;
        } else {
            let lit = host_alloc_in(self.keep, (pl as usize).max(1), 0, false)?.cast::<u8>();
            let mut ll = 0u32;
            // SAFETY: `p_ptr` covers `pl` bytes and `lit` covers `max(pl, 1)` bytes.
            pr.shape = unsafe { sift_like_parse(p_ptr, pl, lit, &mut ll) } as u32;
            pr.lit = lit;
            pr.litlen = ll;
            pr.c_ctype = c_ctype;
            if pr.shape != SIFT_LIKE_OTHER {
                // SAFETY: `lit` covers `ll` bytes.
                let has_hi = unsafe { sift_like_has_high(lit.cast_const(), ll as usize) };
                pr.ascii_fast = det && (!ic || (!has_hi && (c_ctype || ascii_lower)));
                if pr.ascii_fast {
                    if ic {
                        // SAFETY: folds ASCII in place in `lit[..ll]`.
                        unsafe { sift_like_fold_ascii(lit.cast_const(), lit, ll as usize) };
                    }
                    // SAFETY: borrows `lit[..ll]` into `pr.nd`.
                    unsafe {
                        sift_like_needle_borrow(
                            (&raw mut pr.nd).cast::<SiftLikeNeedle>(),
                            lit.cast_const(),
                            ll,
                            ic,
                        );
                    }
                }
            }
        }
        let n = self.alloc_node(SVX_STR_MATCH, SVEC_BOOL)?;
        // SAFETY: `n` is freshly allocated.
        unsafe {
            (*n).args[0] = a.cast_const();
            (*n).nargs = 1;
            (*n).collid = collid;
            (*n).flags = (if rx { VOP_FLAG_REGEX } else { 0 })
                | (if ic { VOP_FLAG_ICASE } else { 0 })
                | (if neg { VOP_FLAG_NEGATE } else { 0 });
            (*n).ext = pat.cast();
        }
        Ok(n)
    }

    pub fn ext_op_node(
        &mut self,
        args: *const c_void,
        nargs: c_int,
        collid: u32,
        name_c: *const c_char,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `name_c` is null or a valid C string.
        let Some(name) = (unsafe { cstr_opt(name_c) }) else {
            return Ok(ptr::null_mut());
        };
        match classify_ext_op(name) {
            ExtOpKind::None => Ok(ptr::null_mut()),
            ExtOpKind::Concat => self.tcat_n(args),
            ExtOpKind::JsonbText => {
                let l = self.list_nth(args, 0)?;
                let r = self.list_nth(args, 1)?;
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
        func_expr: *const c_void,
        args: *const c_void,
        nargs: c_int,
        name_c: *const c_char,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let mut fi = CTgvIo::default();
        fi.i[0] = 2; // FuncExpr: inputcollid + funcvariadic
        fi.p[0] = func_expr.cast_mut();
        pg_vx_op(VX_OP_EXT_NODE_INFO, &mut fi)?;
        let collid = fi.u[0] as u32;
        let variadic = fi.b[0];
        // SAFETY: `name_c` is null or a valid C string.
        let Some(name) = (unsafe { cstr_opt(name_c) }) else {
            return Ok(ptr::null_mut());
        };
        let kind = classify_ext_func(name, nargs, variadic);
        if matches!(kind, ExtFuncKind::Lower | ExtFuncKind::Upper) {
            let arg0 = self.list_nth(args, 0)?;
            if !is_txt_oid(self.node_base_type(arg0)?) {
                return Ok(ptr::null_mut());
            }
            let a = self.conv(arg0)?;
            // SAFETY: `a` is null-checked.
            if a.is_null() || unsafe { (*a).r#type != SVEC_STRVIEW } {
                return Ok(ptr::null_mut());
            }
            let n = self.alloc_node(SVX_STR_UNARY, SVEC_STRVIEW)?;
            // SAFETY: `n` is freshly allocated.
            unsafe {
                (*n).args[0] = a.cast_const();
                (*n).nargs = 1;
                (*n).aux = i32::from(kind == ExtFuncKind::Upper);
                (*n).collid = collid;
            }
            return Ok(n);
        }
        if kind == ExtFuncKind::Substr {
            let s = self.list_nth(args, 0)?;
            let st = self.list_nth(args, 1)?;
            let ln = if nargs == 3 {
                Some(self.list_nth(args, 2)?)
            } else {
                None
            };
            if !is_txt_oid(self.node_base_type(s)?)
                || self.node_base_type(st)? != PG_INT4OID
                || (ln.is_some() && self.node_base_type(ln.unwrap_or(ptr::null()))? != PG_INT4OID)
            {
                return Ok(ptr::null_mut());
            }
            let a = self.conv(s)?;
            let b = self.conv(st)?;
            let c = if let Some(ln_e) = ln {
                self.conv(ln_e)?
            } else {
                ptr::null_mut()
            };
            // SAFETY: checks types of non-null child nodes.
            if a.is_null()
                || b.is_null()
                || (ln.is_some() && c.is_null())
                || unsafe {
                    (*a).r#type != SVEC_STRVIEW
                        || (*b).r#type != SVEC_I32
                        || (!c.is_null() && (*c).r#type != SVEC_I32)
                }
            {
                return Ok(ptr::null_mut());
            }
            let n = self.alloc_node(SVX_STR_SUBSTR, SVEC_STRVIEW)?;
            // SAFETY: `n` is freshly allocated.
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
            let mut ai = CTgvIo::default();
            ai.i[0] = 3; // unwrap single ArrayExpr in f->args
            ai.p[0] = args.cast_mut();
            ai.i[1] = i64::from(nargs);
            pg_vx_op(VX_OP_EXT_NODE_INFO, &mut ai)?;
            let el_list = ai.p[1];
            let mut li = CTgvIo::default();
            li.p[0] = el_list;
            pg_vx_op(VX_OP_LIST_LEN, &mut li)?;
            let nel = li.i[0] as c_int;
            if nel < 1 {
                return Ok(ptr::null_mut());
            }
            let mut acc: *mut CSiftVexprNode = ptr::null_mut();
            for i in 0..nel {
                let raw_e = self.list_nth(el_list, i)?;
                let mut ci = CTgvIo::default();
                ci.i[0] = 4; // strip RelabelType -> classify Const null / UNKNOWNOID cstring / expr
                ci.p[0] = raw_e.cast_mut();
                pg_vx_op(VX_OP_EXT_NODE_INFO, &mut ci)?;
                let unwrapped = ci.p[1];
                if unwrapped.is_null() {
                    return Ok(ptr::null_mut());
                }
                let x = if ci.i[1] == 1 {
                    self.alloc_node(SVX_NULL, SVEC_STRVIEW)?
                } else if ci.i[1] == 2 && ci.u[0] as u32 == PG_UNKNOWNOID {
                    let cs = ci.p[2].cast::<u8>().cast_const();
                    let clen = ci.u[1] as u32;
                    let nx = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                    // SAFETY: `nx` is freshly allocated.
                    unsafe { (*nx).ext = str_const_raw(self.keep, cs, clen)?.cast() };
                    nx
                } else {
                    if !is_txt_oid(self.node_base_type(unwrapped)?) {
                        return Ok(ptr::null_mut());
                    }
                    let nx = self.conv(unwrapped)?;
                    if nx.is_null() {
                        return Ok(ptr::null_mut());
                    }
                    nx
                };
                // SAFETY: `x` is non-null.
                if unsafe { (*x).r#type != SVEC_STRVIEW } {
                    return Ok(ptr::null_mut());
                }
                if acc.is_null() {
                    acc = x;
                } else {
                    let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                    // SAFETY: `n` is freshly allocated.
                    unsafe {
                        (*n).args[0] = acc.cast_const();
                        (*n).args[1] = x.cast_const();
                        (*n).nargs = 2;
                    }
                    acc = n;
                }
            }
            if nel == 1 {
                let em = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                let n = self.alloc_node(SVX_STR_CONCAT, SVEC_STRVIEW)?;
                // SAFETY: `em` and `n` are freshly allocated.
                unsafe {
                    (*em).ext = str_const_raw(self.keep, c"".as_ptr().cast::<u8>(), 0)?.cast();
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
        sa_expr: *const c_void,
        set_kind: u32,
        scale: c_int,
        is_num: bool,
        is_f64: bool,
    ) -> Result<*mut c_void, SiftError> {
        // SAFETY: reads `vexpr_in_elems` limit.
        let max_elems =
            unsafe { sift_host_limit_get(c"vexpr_in_elems".as_ptr(), SIFT_VEXPR_MAX_IN_ELEMS) };
        let max_by_alloc = (MAX_ALLOC_SIZE / size_of::<CSiftPredValue>()) as i64;
        let mut io = CTgvIo::default();
        io.p[0] = sa_expr.cast_mut();
        io.i[0] = max_elems.min(max_by_alloc);
        pg_vx_op(VX_OP_ARRAY_UNPACK, &mut io)?;
        if io.b[1] {
            return Ok(ptr::null_mut());
        }
        let arr_isnull = io.b[0];
        let elt = io.u[0] as u32;
        let n = io.i[1].max(0) as usize;
        let elems_ptr = io.p[1].cast::<u64>();
        let nulls_ptr = io.p[2].cast::<bool>();
        let set = host_alloc_in(self.keep, size_of::<CSiftInSet>(), 0, true)?.cast::<CSiftInSet>();
        let vals = host_alloc_in(self.keep, n.max(1) * size_of::<CSiftPredValue>(), 0, false)?
            .cast::<CSiftPredValue>();
        // SAFETY: `set` and `vals` were freshly allocated in `self.keep`.
        let sr = unsafe { &mut *set };
        sr.has_null = arr_isnull;
        sr.empty = !arr_isnull && n == 0;
        sr.kind = set_kind;
        sr.values = vals;
        for i in 0..n {
            // SAFETY: `elems_ptr` and `nulls_ptr` cover `n` elements.
            let (is_null, datum) = unsafe { (*nulls_ptr.add(i), *elems_ptr.add(i)) };
            if is_null {
                sr.has_null = true;
            } else if is_num && sr.kind != SPK_NUM {
                let mut ai = CTgvIo::default();
                ai.p[0] = set.cast();
                ai.u[0] = datum;
                ai.i[0] = i64::from(scale);
                pg_vx_op(VX_OP_IN_SET_ADD_NUM, &mut ai)?;
            } else if is_num {
                let mut ci = CTgvIo::default();
                ci.p[0] = self.keep.cast();
                ci.u[0] = datum;
                pg_vx_op(VX_OP_IN_SET_NUM_COPY, &mut ci)?;
                sr.has_nan |= ci.b[0];
                let idx = sr.n as usize;
                sr.n += 1;
                // SAFETY: `idx < n` within allocated `vals`.
                unsafe {
                    *vals.add(idx) = CSiftPredValue {
                        num: ci.u[1] as usize,
                    }
                };
            } else {
                let mut tmp: CSiftVexprNode = unsafe { core::mem::zeroed() };
                // SAFETY: decodes scalar constant datum into `tmp`.
                unsafe { sift_vexpr_const_set(&mut tmp, elt, datum) };
                let idx = sr.n as usize;
                sr.n += 1;
                let pv = if is_f64 {
                    CSiftPredValue { f: tmp.f64_val }
                } else {
                    CSiftPredValue { i: tmp.i64_val }
                };
                // SAFETY: `idx < n` within allocated `vals`.
                unsafe { *vals.add(idx) = pv };
            }
        }
        // SAFETY: builds hash lookup table in `self.keep`.
        unsafe { sift_in_set_build(set, self.keep) };
        Ok(set.cast())
    }
}

pub fn value_type_of(node: *const CSiftVexprNode) -> Option<(u32, c_int)> {
    let mut xt = 0u32;
    let mut xs = 0;
    // SAFETY: delegates to Rust `sift_vexpr_value_type`.
    if unsafe { sift_vexpr_value_type(node, &mut xt, &mut xs) } {
        Some((xt, xs))
    } else {
        None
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
    out_raw: *mut c_void,
    root: *const CSiftVexprNode,
    zone: *mut c_void,
    has_insets: bool,
    require_bool: bool,
) -> bool {
    // SAFETY: `out_raw` points to a valid `SiftAggVexpr`.
    let out = unsafe { &mut *out_raw.cast::<CSiftAggVexprFull>() };
    out.zone = zone;
    if !has_insets {
        out.ninsets = 0;
    }
    if root.is_null() && out.ninsets <= 0 {
        return false;
    }
    if root.is_null() {
        return true;
    }
    // SAFETY: compiles AST into `out.prog` directly in Rust.
    let compiled = unsafe { sift_vexpr_compile(root, &mut out.prog) };
    compiled && (!require_bool || out.prog.out_is_bool)
}
