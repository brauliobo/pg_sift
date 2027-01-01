#[cfg(feature = "host-pg")]
pub mod conv;
#[cfg(feature = "host-pg")]
pub mod conv_ops;
#[cfg(feature = "host-pg")]
pub mod string_lowering;
pub use crate::abi::consts::{INDEX_MAX_KEYS, SIFT_AGG_MAX_COLS};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::sift_agg_inset_filter;
use crate::pg::NodeOpt;
pub use crate::plan::abi::unnest::CSiftAggInCol;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::pg::{
    BOOLOID as PG_BOOLOID, JSONBOID as PG_JSONBOID, NUMERICOID as PG_NUMERICOID, TEXTOID as PG_TEXTOID,
    VARCHAROID as PG_VARCHAROID,
};
use sift_abi::{HostMemCtx, HostRel, PgList, PgNode, SiftStatus};
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_DATUM, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_DATUM, SVEC_STRVIEW, cmp_op_of, decode_const_datum,
    input_attno, input_col, plan_value_vec, prep_filter_mask,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_vexpr::CSiftVexprNode;
pub use sift_pg_agg_abi::input::{CSiftAggInMask, CSiftAggInput};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_agg_exec::shared::externs::vector as vx;
use sift_pg_agg_exec::shared::plan::expr_lower::SIFT_AGG_MAX_MASKS;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_sys::pg::Node;
use sift_vec::VEC_WORDS;
#[derive(Copy, Clone, Debug)]
pub struct VxInspect {
    pub kind: c_int,
    pub detail: c_int,
    pub att: c_int,
    pub typid: u32,
    pub base: u32,
    pub result: u32,
    pub coll: u32,
    pub value: u64,
    pub args: *mut PgNode,
    pub arg: *mut PgNode,
    pub fallback: *mut PgNode,
    pub name: *const c_char,
    pub flag: bool,
    pub catalog: bool,
}

pub fn vx_inspect(expr: PgRef<'_, PgNode>) -> Result<VxInspect, SiftError> {
    let expr_p = expr.as_ptr();
    // SAFETY: `expr` is a live PostgreSQL expression node.
    unsafe {
        use crate::plan::host::{client, fields, inlines, pg as hpg};
        use sift_pg_base::pg::{pg_try_call, server};
        use sift_pg_sys as sys;

        hpg::ast_check_stack()?;
        let (mut kind, mut detail, mut att) = (0i64, 0i64, 0i64);
        let (mut typid, mut base, mut result, mut coll, mut value) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let (mut flag, mut catalog) = (false, false);
        let (mut args, mut arg, mut fallback) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut name: *const c_char = ptr::null();

        let e = expr_p.cast::<sys::Node>();
        let l = sys::pg_layout();
        let tag = sys::pg_node_tag(e);
        if tag == l.t_restrictinfo {
            kind = 1;
            args = sys::pg_rinfo_clause(e.cast()).cast();
        } else if tag == l.t_var {
            let vt = u64::from(sys::pg_var_type(e.cast()));
            kind = 2;
            detail = i64::from(sys::pg_var_typmod(e.cast()));
            att = i64::from(sys::pg_var_attno(e.cast()));
            typid = vt;
            base = inlines::sift_base_type(vt)?;
            result = u64::from(sys::pg_var_no(e.cast()) as u32);
            coll = u64::from(sys::pg_var_levelsup(e.cast()));
        } else if tag == l.t_const {
            kind = 3;
            detail = i64::from(sys::pg_const_typmod(e.cast()));
            typid = u64::from(sys::pg_const_type(e.cast()));
            value = sys::pg_const_value(e.cast()) as u64;
            flag = sys::pg_const_isnull(e.cast());
        } else if tag == l.t_param {
            let pt = u64::from(sys::pg_param_type(e.cast()));
            kind = 4;
            detail = i64::from(client::fd_get(expr_p.cast(), fields::FD_PARAM_PARAMTYPMOD) as i32);
            typid = pt;
            base = inlines::sift_base_type(pt)?;
        } else if tag == l.t_relabeltype {
            let inner = sys::pg_relabel_arg(e.cast());
            kind = 5;
            let (t1, t2) = pg_try_call(|| (server::exprType(e.cast()), server::exprType(inner.cast())))?;
            typid = inlines::sift_base_type(u64::from(t1))?;
            base = inlines::sift_base_type(u64::from(t2))?;
            args = inner.cast();
        } else if tag == l.t_casetestexpr {
            kind = 6;
        } else if tag == l.t_distinctexpr || tag == l.t_opexpr {
            let al = sys::pg_op_args(e.cast());
            kind = if tag == l.t_distinctexpr { 8 } else { 7 };
            detail = sys::pg_list_len(al) as i64;
            name = inlines::sift_pg_catalog_opname(
                u64::from(sys::pg_op_no(e.cast())),
                u64::from(sys::pg_op_funcid(e.cast())),
            )?
            .as_ptr()
            .cast();
            args = al.cast();
            typid = if detail >= 1 {
                let e0 = sys::pg_list_nth_ptr::<sys::Node>(al, 0).unwrap_or(ptr::null_mut());
                inlines::sift_base_type(u64::from(pg_try_call(|| server::exprType(e0.cast()))?))?
            } else {
                0
            };
            base = if detail >= 2 {
                let e1 = sys::pg_list_nth_ptr::<sys::Node>(al, 1).unwrap_or(ptr::null_mut());
                inlines::sift_base_type(u64::from(pg_try_call(|| server::exprType(e1.cast()))?))?
            } else {
                0
            };
            result = inlines::sift_base_type(u64::from(sys::pg_op_resulttype(e.cast())))?;
            coll = u64::from(sys::pg_op_inputcollid(e.cast()));
        } else if tag == l.t_scalararrayopexpr {
            let al = sys::pg_saop_args(e.cast());
            let use_or = sys::pg_saop_use_or(e.cast());
            let opno = sys::pg_saop_opno(e.cast());
            let eq = if use_or {
                u64::from(opno)
            } else if opno != 0 {
                hpg::operator_info(u64::from(opno))?.negator
            } else {
                0
            };
            let (op_name, op_func) = if eq != 0 {
                let oi = hpg::operator_info(eq)?;
                (oi.name.cast::<c_char>().cast_const(), oi.function as u32)
            } else {
                (ptr::null(), 0)
            };
            let a0 = sys::pg_list_nth_ptr::<sys::Node>(al, 0).unwrap_or(ptr::null_mut());
            let arr = sys::pg_list_nth_ptr::<sys::Node>(al, 1).unwrap_or(ptr::null_mut());
            let arr_const = !arr.is_null() && sys::pg_node_tag(arr) == l.t_const;
            kind = 9;
            name = op_name;
            args = a0.cast();
            flag = use_or;
            catalog = arr_const && op_func != 0 && pg_try_call(|| server::get_func_namespace(op_func))? == 11;
            typid = inlines::sift_base_type(u64::from(pg_try_call(|| server::exprType(a0.cast()))?))?;
            base = if arr_const {
                let elem = pg_try_call(|| sift_pg_sys::pg::get_element_type(sys::pg_const_type(arr.cast())))?;
                inlines::sift_base_type(u64::from(elem))?
            } else {
                0
            };
        } else if tag == l.t_funcexpr {
            let al = sys::pg_func_args(e.cast());
            let fid = sys::pg_func_id(e.cast());
            kind = 10;
            detail = sys::pg_list_len(al) as i64;
            args = al.cast();
            result = inlines::sift_base_type(u64::from(sys::pg_func_resulttype(e.cast())))?;
            name = pg_try_call(|| {
                if fid >= 10_000 && server::get_func_namespace(fid) != 11 {
                    ptr::null()
                } else {
                    sift_pg_sys::pg::get_func_name(fid).cast_const()
                }
            })?;
            if detail == 1 {
                let a0 = sys::pg_list_nth_ptr::<sys::Node>(al, 0).unwrap_or(ptr::null_mut());
                let t0 = u64::from(pg_try_call(|| server::exprType(a0.cast()))?);
                coll = t0;
                typid = inlines::sift_base_type(t0)?;
            }
        } else if tag == l.t_boolexpr {
            let al = sys::pg_bool_args(e.cast());
            kind = 11;
            args = al.cast();
            typid = u64::from(sys::pg_bool_op(e.cast()) as u32);
            detail = sys::pg_list_len(al) as i64;
        } else if tag == l.t_nulltest {
            kind = 12;
            flag = sys::pg_null_row(e.cast());
            catalog = sys::pg_null_test(e.cast()) == l.is_null;
            args = sys::pg_null_arg(e.cast()).cast();
        } else if tag == l.t_caseexpr {
            let al = sys::pg_case_args(e.cast());
            kind = 13;
            detail = sys::pg_list_len(al) as i64;
            args = al.cast();
            arg = sys::pg_case_arg(e.cast()).cast();
            fallback = sys::pg_case_defresult(e.cast()).cast();
        } else if tag == l.t_coalesceexpr {
            let al = sys::pg_coalesce_args(e.cast());
            kind = 14;
            detail = sys::pg_list_len(al) as i64;
            args = al.cast();
        }
        Ok(VxInspect {
            kind: kind as c_int,
            detail: detail as c_int,
            att: att as c_int,
            typid: typid as u32,
            base: base as u32,
            result: result as u32,
            coll: coll as u32,
            value,
            args,
            arg,
            fallback,
            name,
            flag,
            catalog,
        })
    }
}

#[inline]
pub fn vx_input_holds(input: &mut CSiftAggInput, attno: i32, cls: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    // SAFETY: `input` is a live `CSiftAggInput`.
    sift_pg_base::guard::call_host(|_| unsafe {
        vx::sift_vx_holds((input as *mut CSiftAggInput).cast(), i64::from(attno), u64::from(cls), &raw mut ok)
    })?;
    Ok(ok)
}

#[inline]
pub fn vx_numeric_copy(cx: PgRef<'_, HostMemCtx>, datum: u64) -> Result<u64, SiftError> {
    let mut out = datum;
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    unsafe { sift_pg_base::host_result!(vx::sift_vx_copy(cx.as_ptr().cast(), datum, &raw mut out))? };
    Ok(out)
}

#[inline]
pub fn vx_numeric_scale(datum: u64, special_in: bool, pow10: i64) -> Result<(bool, bool, c_int, i64), SiftError> {
    let (mut special, mut scale, mut result, mut failed) = (special_in, 0i64, 0i64, false);
    // SAFETY: `sift_vx_scale` inspects the numeric datum and writes stack out-parameters.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_scale(
            datum,
            &raw mut special,
            pow10,
            &raw mut scale,
            &raw mut result,
            &raw mut failed,
        ))?;
    }
    Ok((special, failed, scale as c_int, result))
}

#[inline]
pub fn vx_param_eval(
    p: PgRef<'_, PgNode>,
    params: NodeOpt<'_>,
    estate: NodeOpt<'_>,
) -> Result<(bool, bool, u64), SiftError> {
    let (mut found, mut isnull, mut val) = (false, false, 0u64);
    let params_p = params.map_or(ptr::null_mut(), PgRef::as_ptr);
    let estate_p = estate.map_or(ptr::null_mut(), PgRef::as_ptr);
    // SAFETY: `p`, `params_p`, and `estate_p` are live PG handles (or null for optional params/estate).
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_param(
            p.as_ptr().cast(),
            params_p.cast(),
            estate_p.cast(),
            &raw mut found,
            &raw mut isnull,
            &raw mut val,
        ))?;
    }
    Ok((found, isnull, val))
}

#[inline]
pub fn vx_zone_resolve(
    keep: PgRef<'_, HostMemCtx>,
    name: Option<&CStr>,
    explicit: bool,
) -> Result<(bool, bool, *mut PgNode), SiftError> {
    let (mut found, mut utc, mut zone) = (false, false, ptr::null_mut::<PgNode>());
    let name_p = name.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    // SAFETY: `keep` is a live `MemoryContext` and `name_p` is null or NUL-terminated.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_zone(
            keep.as_ptr().cast(),
            name_p,
            explicit,
            &raw mut found,
            &raw mut utc,
            (&raw mut zone).cast(),
        ))?;
    }
    Ok((found, utc, zone))
}

#[inline]
pub fn vx_date_coerced(expr: PgRef<'_, PgNode>, allow_tz: bool) -> Result<(u32, NodeOpt<'_>), SiftError> {
    let (mut typid, mut arg) = (0u64, ptr::null_mut::<PgNode>());
    // SAFETY: `expr` is a live PostgreSQL expression node.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_date(
            expr.as_ptr().cast(),
            allow_tz,
            &raw mut typid,
            (&raw mut arg).cast(),
        ))?;
        Ok((typid as u32, PgRef::from_raw(arg)))
    }
}

#[inline]
pub fn vx_unwrap_const(expr: PgRef<'_, PgNode>) -> Result<Option<(u64, bool)>, SiftError> {
    let (mut found, mut val, mut isnull) = (false, 0u64, false);
    // SAFETY: `expr` is a live PostgreSQL expression node.
    sift_pg_base::guard::call_host(|_| unsafe {
        vx::sift_vx_constant(expr.as_ptr().cast(), &raw mut found, &raw mut val, &raw mut isnull)
    })?;
    Ok(found.then_some((val, isnull)))
}

#[inline]
pub fn vx_case_when_nth<'a>(list: PgRef<'_, PgNode>, idx: c_int) -> Result<(NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    let (mut cond, mut res) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
    // SAFETY: `list` is a live `CaseWhen` list.
    sift_pg_base::guard::call_host(|_| unsafe {
        vx::sift_vx_when(list.as_ptr().cast(), i64::from(idx), (&raw mut cond).cast(), (&raw mut res).cast())
    })?;
    // SAFETY: `cond` and `res` are child expression nodes of the live `CaseWhen`.
    Ok(unsafe { (PgRef::from_raw(cond), PgRef::from_raw(res)) })
}

#[inline]
pub fn vx_qual_prepass(
    keep: PgRef<'_, HostMemCtx>,
    clause: PgRef<'_, PgNode>,
    params: NodeOpt<'_>,
    out: &mut string_lowering::CSiftAggVexprFull,
    relid: u32,
    input: &mut CSiftAggInput,
) -> Result<bool, SiftError> {
    let mut added = false;
    let params_p = params.map_or(ptr::null_mut(), PgRef::as_ptr);
    // SAFETY: `keep`, `clause`, `params_p`, `out`, and `input` are live handles for compilation.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_bounds(
            keep.as_ptr().cast(),
            clause.as_ptr().cast(),
            params_p.cast(),
            (out as *mut string_lowering::CSiftAggVexprFull).cast(),
            u64::from(relid),
            crate::plan::join::pg::u64_p(input),
            &raw mut added,
        ))?;
    }
    Ok(added)
}

#[inline]
pub fn vx_text_const<'a>(expr: PgRef<'_, PgNode>) -> Result<Option<&'a CStr>, SiftError> {
    let (mut ok, mut res) = (false, ptr::null_mut::<PgNode>());
    // SAFETY: `expr` is a live PostgreSQL expression node.
    unsafe {
        sift_pg_base::host_result!(vx::sift_vx_cstring(expr.as_ptr().cast(), &raw mut ok, (&raw mut res).cast(),))?;
        Ok((ok && !res.is_null()).then(|| CStr::from_ptr(res.cast::<c_char>())))
    }
}
#[inline]
pub unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `p` is a NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}
pub fn input_add_inner(
    inp: &mut CSiftAggInput,
    attno: i16,
    mut col: CSiftAggInCol,
    cls: u32,
) -> Result<c_int, SiftError> {
    let i = input_col(inp.is_table, inp.nkeys, &inp.keys, attno);
    if i < 0 {
        return Ok(-1);
    }
    col.attno = (i + 1) as i16;
    let ncols = (inp.ncols.max(0) as usize).min(SIFT_AGG_MAX_COLS);
    for (k, existing) in inp.col.iter().enumerate().take(ncols) {
        if existing.attno == col.attno {
            return Ok(k as c_int);
        }
    }
    if ncols >= SIFT_AGG_MAX_COLS {
        return Ok(-1);
    }
    if !vx_input_holds(inp, i32::from(col.attno), cls)? {
        return Ok(-1);
    }
    inp.col[ncols] = col;
    inp.ncols += 1;
    Ok(ncols as c_int)
}
pub unsafe fn sift_agg_cmp_op_of(name: *const c_char, op: *mut c_int) -> bool {
    unsafe {
        let (Some(s), Some(out)) = (cstr_opt(name), op.as_mut()) else {
            return false;
        };
        let Some(code) = cmp_op_of(s) else {
            return false;
        };
        *out = code;
        true
    }
}
pub unsafe fn sift_vexpr_const_set(n: *mut CSiftVexprNode, typid: u32, d: u64) {
    let Some(node) = (unsafe { n.as_mut() }) else {
        return;
    };
    let (is_f64, iv, fv) = decode_const_datum(typid, d);
    if is_f64 {
        node.f64_val = fv;
    } else {
        node.i64_val = iv;
    }
}
pub unsafe extern "C" fn sift_agg_vec_type(typid: u32, typmod: i32, out: *mut CSiftAggInCol) -> bool {
    let Some(dst) = (unsafe { out.as_mut() }) else {
        return false;
    };
    *dst = CSiftAggInCol { typid, ..CSiftAggInCol::default() };
    let Some((vtype, prec, scale)) = agg_vec_type_decode(typid, typmod) else {
        return false;
    };
    dst.r#type = vtype;
    dst.prec = prec as u8;
    dst.scale = scale;
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_bind(input: *mut CSiftAggInput, estate: *mut sift_abi::PgExecutorState) {
    if let Some(inp) = unsafe { input.as_mut() } {
        inp.estate = estate;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_attno(input: *const CSiftAggInput, col: c_int) -> c_int {
    let Some(inp) = (unsafe { input.as_ref() }) else {
        return 0;
    };
    input_attno(inp.is_table, &inp.keys, col)
}
pub unsafe fn sift_rs_vexpr_input_add(
    input: *mut CSiftAggInput,
    attno: i16,
    base_oid: u32,
    typmod: i32,
    mode: u8,
    slot_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes a live `CSiftAggInput` pointer.
    let inp = unsafe { &mut *input };
    let slot = match mode {
        0 => {
            if let Some((vtype, prec, scale)) = agg_vec_type_decode(base_oid, typmod) {
                let cls = sift_agg_vexpr::vexpr_plan::agg_class_of(base_oid);
                input_add_inner(
                    inp,
                    attno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: vtype,
                        prec: prec as u8,
                        scale,
                        ..CSiftAggInCol::default()
                    },
                    cls,
                )?
            } else {
                -1
            }
        }
        1 => {
            if base_oid == PG_TEXTOID || base_oid == PG_VARCHAROID {
                input_add_inner(
                    inp,
                    attno,
                    CSiftAggInCol { typid: base_oid, r#type: SVEC_STRVIEW, ..CSiftAggInCol::default() },
                    SAGG_C_TEXT,
                )?
            } else {
                -1
            }
        }
        _ => {
            let mut s = -1;
            if let Some((vtype, prec, scale, cls)) = plan_value_vec(base_oid, typmod) {
                s = input_add_inner(
                    inp,
                    attno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: vtype,
                        prec: prec as u8,
                        scale,
                        ..CSiftAggInCol::default()
                    },
                    cls,
                )?;
            }
            if s >= 0 {
                s
            } else {
                input_add_inner(
                    inp,
                    attno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: SVEC_DATUM,
                        scale: SIFT_AGG_SCALE_DATUM,
                        ..CSiftAggInCol::default()
                    },
                    SAGG_C_DATUM,
                )?
            }
        }
    };
    // SAFETY: `slot_out` is null or a valid out-pointer.
    if let Some(o) = unsafe { slot_out.as_mut() } {
        *o = slot;
    }
    Ok(())
}
pub unsafe fn sift_rs_vexpr_filter_prep(src_mask: *const u64, n: u16, out: *mut u64, need_count: bool) -> u16 {
    unsafe {
        let words = (n as usize).div_ceil(64).min(VEC_WORDS);
        let same = !src_mask.is_null() && src_mask == out.cast_const();
        let mut buf = [0u64; VEC_WORDS];
        let out_s = opt_slice_mut(out, VEC_WORDS);
        if same && out_s.len() == VEC_WORDS {
            buf[..words].copy_from_slice(&out_s[..words]);
        }
        let src_opt = if src_mask.is_null() {
            None
        } else if same {
            Some(&buf[..words])
        } else {
            Some(opt_slice(src_mask, words))
        };
        let mut dst = [0u64; VEC_WORDS];
        if same {
            dst[..words].copy_from_slice(&buf[..words]);
        }
        let left = prep_filter_mask(src_opt, same, n, &mut dst, need_count);
        if out_s.len() == VEC_WORDS {
            out_s.copy_from_slice(&dst);
        }
        left
    }
}
pub unsafe fn sift_rs_vexpr_compile(
    keep: *mut HostMemCtx,
    expr: NodeOpt<'_>,
    relid: u32,
    params: NodeOpt<'_>,
    input: *mut CSiftAggInput,
    out: NodeOpt<'_>,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes live PG context, optional expression/params, input, and output pointers.
    let ok = unsafe {
        let keep_r = PgRef::from_raw(keep).ok_or_else(|| SiftError::invalid("sift: null vexpr context"))?;
        conv::compile_single(keep_r, expr, relid, params, &mut *input, &mut *out.as_ptr().cast())?
    };
    // SAFETY: `ok_out` is null or a valid out-pointer.
    if let Some(o) = unsafe { ok_out.as_mut() } {
        *o = ok;
    }
    Ok(())
}
pub unsafe fn sift_rs_vexpr_quals(
    keep: *mut HostMemCtx,
    clauses: *const PgList,
    nclauses: c_int,
    relid: u32,
    params: NodeOpt<'_>,
    input: *mut CSiftAggInput,
    out: NodeOpt<'_>,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes live PG context, clause list, optional params, input, and output pointers.
    let ok = unsafe {
        let keep_r = PgRef::from_raw(keep).ok_or_else(|| SiftError::invalid("sift: null vexpr context"))?;
        let cl = PgListRef::<Node>::from_raw(clauses.cast());
        conv::compile_quals(keep_r, cl, nclauses, relid, params, &mut *input, &mut *out.as_ptr().cast())?
    };
    // SAFETY: `ok_out` is null or a valid out-pointer.
    if let Some(o) = unsafe { ok_out.as_mut() } {
        *o = ok;
    }
    Ok(())
}
unsafe fn input_init_mode(inp: *mut CSiftAggInput, src: *const u8, mode: i64) {
    let src = src.cast_mut();
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |_| {
            *inp = sift_pg_base::zero::FromZeros::new_zeroed();
            match mode {
                0 => vx::sift_vx_index(inp.cast(), src.cast()),
                1 => vx::sift_vx_relation(inp.cast(), src.cast()),
                _ => vx::sift_vx_table(inp.cast(), src.cast()),
            }
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_info(inp: *mut CSiftAggInput, ix: *const sift_abi::HostIndexOptInfo) {
    unsafe { input_init_mode(inp, ix.cast(), 0) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_rel(inp: *mut CSiftAggInput, index: *mut HostRel) {
    unsafe { input_init_mode(inp, index.cast(), 1) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_table(inp: *mut CSiftAggInput, tbl: *mut sift_abi::HostRel) {
    unsafe { input_init_mode(inp, tbl.cast(), 2) };
}
unsafe fn input_add_var_mode(inp: *mut CSiftAggInput, v: NodeOpt<'_>, mode: u8) -> c_int {
    let mut slot: c_int = -1;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut var_att: i64 = Default::default();
            let mut var_typmod: i64 = Default::default();
            let mut var_typid: u64 = Default::default();
            let st =
                vx::sift_vx_var(v.as_ptr() as *mut _, &raw mut var_att, &raw mut var_typmod, &raw mut var_typid, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_input_add(inp, var_att as i16, var_typid as u32, var_typmod as i32, mode, &mut slot)
            })
        });
    }
    slot
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_var(inp: *mut CSiftAggInput, v: *const sift_pg_sys::pg::Var) -> c_int {
    unsafe { input_add_var_mode(inp, PgRef::from_raw(v.cast()), 0) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_text(inp: *mut CSiftAggInput, v: *const sift_pg_sys::pg::Var) -> c_int {
    unsafe { input_add_var_mode(inp, PgRef::from_raw(v.cast()), 1) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_value(inp: *mut CSiftAggInput, v: *const sift_pg_sys::pg::Var) -> c_int {
    unsafe { input_add_var_mode(inp, PgRef::from_raw(v.cast()), 2) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_compile(
    cxt: *mut HostMemCtx,
    e: *const PgNode,
    relid: u32,
    params: *mut sift_pg_sys::pg::ParamListInfoData,
    inp: *mut CSiftAggInput,
    out: *mut sift_abi::handles::SiftAggVexpr,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_compile(
                    cxt,
                    PgRef::from_raw(e.cast()),
                    relid,
                    PgRef::from_raw(params.cast()),
                    inp,
                    PgRef::from_raw(out.cast()),
                    &mut ok,
                )
            })
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_quals(
    cxt: *mut HostMemCtx,
    clauses: *const PgList,
    relid: u32,
    params: *mut sift_pg_sys::pg::ParamListInfoData,
    inp: *mut CSiftAggInput,
    out: *mut sift_abi::handles::SiftAggVexpr,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let length_count = sift_pg_base::pg::ast::list_len(clauses.cast());
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_quals(
                    cxt,
                    clauses,
                    length_count as c_int,
                    relid,
                    PgRef::from_raw(params.cast()),
                    inp,
                    PgRef::from_raw(out.cast()),
                    &mut ok,
                )
            })
        });
    }
    ok
}
/// C-ABI mirror of `SiftAggBatch` (`src/agg/planning.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBatchFull {
    pub n: u16,
    pub _pad: [u8; 6],
    pub col: *const CSiftVec,
    pub masks: *const c_void,
    pub mask: *const u64,
    pub tag: *const u64,
    pub raises: *const *const u64,
}
pub unsafe extern "C" fn sift_agg_vexpr_filter(
    ctx: *mut sift_abi::handles::SiftVexprCtx,
    quals: *const sift_pg_agg_exec::abi::agg::CSiftAggVexpr,
    b: *const CSiftAggBatchFull,
    out: *mut u64,
) -> u16 {
    unsafe {
        let br = &*b;
        let q_opt = quals.cast::<string_lowering::CSiftAggVexprFull>().as_ref();
        let has_prog = q_opt.is_some_and(|q| q.prog.n_ops > 0);
        let mut left = { sift_rs_vexpr_filter_prep(br.mask, br.n, out, !has_prog) };
        if let Some(q) = q_opt {
            if has_prog {
                {
                    tgv_pg_rs_call(ptr::null_mut(), |eb| {
                        let mut filter_result: u64 = Default::default();
                        let st = vx::sift_vx_filter(
                            ctx.cast(),
                            (&raw const q.prog) as *mut _,
                            br.col as *mut _,
                            br.masks as *mut _,
                            out.cast(),
                            u64::from(br.n),
                            &raw mut filter_result,
                            eb,
                        );
                        if st == SiftStatus::Ok {
                            left = filter_result as u16;
                        }
                        st
                    });
                }
            }
            let nin = (q.ninsets.max(0) as usize).min(4);
            for i in 0..nin {
                let slot = q.inset[i].slot as usize;
                left = sift_agg_inset_filter(&q.inset[i], br.col.add(slot), br.n, out, left);
            }
        }
        left
    }
}
