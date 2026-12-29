#[cfg(feature = "host-pg")]
pub mod conv;
#[cfg(feature = "host-pg")]
pub mod conv_ops;
#[cfg(feature = "host-pg")]
pub mod string_lowering;
pub use crate::abi::consts::{INDEX_MAX_KEYS, SIFT_AGG_MAX_COLS};
use crate::guard::{call_host, opt_slice, opt_slice_mut};
use crate::hooks::sift_agg_inset_filter;
pub use crate::plan::abi::unnest::CSiftAggInCol;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::pg::BOOLOID as PG_BOOLOID;
pub use sift_abi::pg::JSONBOID as PG_JSONBOID;
pub use sift_abi::pg::NUMERICOID as PG_NUMERICOID;
pub use sift_abi::pg::TEXTOID as PG_TEXTOID;
pub use sift_abi::pg::VARCHAROID as PG_VARCHAROID;
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_DATUM, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_DATUM, SVEC_STRVIEW, cmp_op_of,
    decode_const_datum, input_attno, input_col, plan_value_vec, prep_filter_mask,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_vexpr::CSiftVexprNode;
pub use sift_pg_agg_abi::input::{CSiftAggInMask, CSiftAggInput};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_agg_exec::shared::externs::vector as vx;
pub use sift_pg_agg_exec::shared::plan::expr_lower::SIFT_AGG_MAX_MASKS;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_vec::VEC_WORDS;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVxArgs {
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub ptr_d: *mut c_void,
    pub str_a: *const c_char,
    pub str_b: *const c_char,
    pub u64_a: u64,
    pub u64_b: u64,
    pub i64_a: i64,
    pub u32_a: u32,
    pub u32_b: u32,
    pub u32_c: u32,
    pub u32_d: u32,
    pub i32_a: c_int,
    pub i32_b: c_int,
    pub i32_c: c_int,
    pub flag_a: bool,
    pub flag_b: bool,
    pub flag_c: bool,
}
impl Default for CVxArgs {
    fn default() -> Self {
        Self {
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            ptr_d: ptr::null_mut(),
            str_a: ptr::null(),
            str_b: ptr::null(),
            u64_a: 0,
            u64_b: 0,
            i64_a: 0,
            u32_a: 0,
            u32_b: 0,
            u32_c: 0,
            u32_d: 0,
            i32_a: 0,
            i32_b: 0,
            i32_c: 0,
            flag_a: false,
            flag_b: false,
            flag_c: false,
        }
    }
}
pub const VXO_INSPECT: u32 = 1;
pub const VXO_INPUT_HOLDS: u32 = 5;
pub const VXO_NUMERIC_DATUM: u32 = 7;
pub const VXO_NUMERIC_CONST: u32 = 8;
pub const VXO_PARAM_EVAL: u32 = 10;
pub const VXO_ZONE_RESOLVE: u32 = 13;
pub const VXO_DATE_COERCED: u32 = 14;
pub const VXO_UNWRAP_CONST: u32 = 15;
pub const VXO_LIST_NTH: u32 = 16;
pub const VXO_CASE_WHEN_NTH: u32 = 17;
pub const VXO_QUAL_PREPASS: u32 = 19;
pub const VXO_TEXT_CONST: u32 = 22;
pub fn vx_op(op: u32, a: &mut CVxArgs) -> Result<(), SiftError> {
    unsafe {
        match op {
            VXO_INSPECT => {
                use crate::plan::host::{client, fields, inlines, pg as hpg};
                use sift_pg_base::pg::{externs, pg_try_call, server};
                use sift_pg_sys as sys;

                hpg::ast_check_stack()?;
                let (mut kind, mut detail, mut att) = (i64::from(a.i32_a), 0i64, 0i64);
                let (mut typid, mut base, mut result, mut coll, mut value) =
                    (a.u64_a, a.u64_a, 0u64, 0u64, 0u64);
                let (mut flag, mut catalog) = (a.flag_a, false);
                let (mut args, mut arg, mut fallback) = (a.ptr_b, a.ptr_c, a.ptr_d);
                let mut name: *const c_char = ptr::null();

                let e = a.ptr_a.cast::<sys::Node>();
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
                    detail = i64::from(
                        client::fd_get(a.ptr_a.cast(), fields::FD_PARAM_PARAMTYPMOD) as i32,
                    );
                    typid = pt;
                    base = inlines::sift_base_type(pt)?;
                } else if tag == l.t_relabeltype {
                    let inner = sys::pg_relabel_arg(e.cast());
                    kind = 5;
                    let (t1, t2) = pg_try_call(|| {
                        (server::exprType(e.cast()), server::exprType(inner.cast()))
                    })?;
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
                    .cast();
                    args = al.cast();
                    typid = if detail >= 1 {
                        let e0 =
                            sys::pg_list_nth_ptr::<sys::Node>(al, 0).unwrap_or(ptr::null_mut());
                        inlines::sift_base_type(u64::from(pg_try_call(|| {
                            server::exprType(e0.cast())
                        })?))?
                    } else {
                        0
                    };
                    base = if detail >= 2 {
                        let e1 =
                            sys::pg_list_nth_ptr::<sys::Node>(al, 1).unwrap_or(ptr::null_mut());
                        inlines::sift_base_type(u64::from(pg_try_call(|| {
                            server::exprType(e1.cast())
                        })?))?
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
                    catalog = arr_const
                        && op_func != 0
                        && pg_try_call(|| server::get_func_namespace(op_func))? == 11;
                    typid = inlines::sift_base_type(u64::from(pg_try_call(|| {
                        server::exprType(a0.cast())
                    })?))?;
                    base = if arr_const {
                        let elem = pg_try_call(|| {
                            externs::get_element_type(sys::pg_const_type(arr.cast()))
                        })?;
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
                            externs::get_func_name(fid).cast_const()
                        }
                    })?;
                    if detail == 1 {
                        let a0 =
                            sys::pg_list_nth_ptr::<sys::Node>(al, 0).unwrap_or(ptr::null_mut());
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
                (a.i32_a, a.i32_b, a.i32_c) = (kind as c_int, detail as c_int, att as c_int);
                (a.u32_a, a.u32_b, a.u32_c, a.u32_d) =
                    (typid as u32, base as u32, result as u32, coll as u32);
                (a.u64_a, a.ptr_b, a.ptr_c, a.ptr_d) = (value, args, arg, fallback);
                a.str_a = name;
                (a.flag_a, a.flag_b) = (flag, catalog);
            }
            VXO_INPUT_HOLDS => {
                let mut holds_ok: bool = a.flag_a;
                call_host(|_| {
                    vx::sift_vx_holds(
                        a.ptr_a.cast(),
                        i64::from(a.i32_a),
                        u64::from(a.u32_a),
                        &raw mut holds_ok,
                    )
                })?;
                a.flag_a = holds_ok;
            }
            VXO_NUMERIC_DATUM => {
                let mut copy_result: u64 = a.u64_a;
                call_host(|err| {
                    vx::sift_vx_copy(a.ptr_a.cast(), a.u64_a, &raw mut copy_result, err)
                })?;
                a.u64_b = copy_result;
            }
            VXO_NUMERIC_CONST => {
                let mut scale_special: bool = a.flag_a;
                let mut scale_scale: i64 = Default::default();
                let mut scale_result: i64 = Default::default();
                let mut scale_failed: bool = Default::default();
                call_host(|err| {
                    vx::sift_vx_scale(
                        a.u64_a,
                        &raw mut scale_special,
                        a.i64_a,
                        &raw mut scale_scale,
                        &raw mut scale_result,
                        &raw mut scale_failed,
                        err,
                    )
                })?;
                {
                    (a.flag_a, a.flag_b, a.i32_a, a.i64_a) = (
                        scale_special,
                        scale_failed,
                        scale_scale as c_int,
                        scale_result,
                    );
                };
            }
            VXO_PARAM_EVAL => {
                let mut param_found: bool = a.flag_a;
                let mut param_null_out: bool = Default::default();
                let mut param_value: u64 = a.u64_a;
                call_host(|err| {
                    vx::sift_vx_param(
                        a.ptr_a.cast(),
                        a.ptr_b.cast(),
                        a.ptr_c.cast(),
                        &raw mut param_found,
                        &raw mut param_null_out,
                        &raw mut param_value,
                        err,
                    )
                })?;
                {
                    (a.flag_a, a.flag_b, a.u64_a) = (param_found, param_null_out, param_value)
                };
            }
            VXO_ZONE_RESOLVE => {
                let mut zone_found: bool = Default::default();
                let mut zone_utc: bool = Default::default();
                let mut zone_zone = a.ptr_c;
                call_host(|err| {
                    vx::sift_vx_zone(
                        a.ptr_a.cast(),
                        a.str_a.cast_mut().cast(),
                        a.flag_a,
                        &raw mut zone_found,
                        &raw mut zone_utc,
                        (&raw mut zone_zone).cast(),
                        err,
                    )
                })?;
                (a.flag_b, a.flag_c, a.ptr_b) = (zone_found, zone_utc, zone_zone);
            }
            VXO_DATE_COERCED => {
                let mut date_typid: u64 = a.u64_a;
                let mut date_arg = a.ptr_b;
                call_host(|err| {
                    vx::sift_vx_date(
                        a.ptr_a.cast(),
                        a.flag_a,
                        &raw mut date_typid,
                        &raw mut date_arg,
                        err,
                    )
                })?;
                (a.u32_a, a.ptr_b) = (date_typid as u32, date_arg);
            }
            VXO_UNWRAP_CONST => {
                let mut constant_found: bool = a.flag_a;
                let mut constant_value: u64 = a.u64_a;
                let mut constant_isnull: bool = Default::default();
                call_host(|_| {
                    vx::sift_vx_constant(
                        a.ptr_a.cast(),
                        &raw mut constant_found,
                        &raw mut constant_value,
                        &raw mut constant_isnull,
                    )
                })?;
                {
                    (a.flag_a, a.flag_b, a.u64_a) =
                        (constant_found, constant_isnull, constant_value)
                };
            }
            VXO_LIST_NTH => {
                let mut nth_item = a.ptr_b;
                call_host(|_| {
                    vx::sift_vx_nth(a.ptr_a.cast(), i64::from(a.i32_a), &raw mut nth_item)
                })?;
                a.ptr_b = nth_item;
            }
            VXO_CASE_WHEN_NTH => {
                let mut when_expr = a.ptr_b;
                let mut when_result = a.ptr_c;
                call_host(|_| {
                    vx::sift_vx_when(
                        a.ptr_a.cast(),
                        i64::from(a.i32_a),
                        (&raw mut when_expr).cast(),
                        (&raw mut when_result).cast(),
                    )
                })?;
                (a.ptr_b, a.ptr_c) = (when_expr, when_result);
            }
            VXO_QUAL_PREPASS => {
                let mut bounds_added: bool = a.flag_a;
                call_host(|err| {
                    vx::sift_vx_bounds(
                        a.ptr_a.cast(),
                        a.ptr_b.cast(),
                        a.ptr_c.cast(),
                        a.ptr_d.cast(),
                        u64::from(a.u32_a),
                        a.u64_a,
                        &raw mut bounds_added,
                        err,
                    )
                })?;
                a.flag_a = bounds_added;
            }
            VXO_TEXT_CONST => {
                let mut cstring_ok: bool = a.flag_a;
                let mut cstring_result = a.ptr_b;
                call_host(|err| {
                    vx::sift_vx_cstring(
                        a.ptr_a.cast(),
                        &raw mut cstring_ok,
                        (&raw mut cstring_result).cast(),
                        err,
                    )
                })?;
                {
                    a.flag_a = cstring_ok;
                    a.str_a = cstring_result.cast::<c_char>().cast_const();
                };
            }
            _ => {}
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}
pub fn input_add_inner(
    input: *mut CSiftAggInput,
    attno: i16,
    mut col: CSiftAggInCol,
    cls: u32,
) -> Result<c_int, SiftError> {
    let inp = unsafe { &mut *input };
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
    let mut ha = CVxArgs {
        ptr_a: input.cast(),
        i32_a: i32::from(col.attno),
        u32_a: cls,
        ..CVxArgs::default()
    };
    vx_op(VXO_INPUT_HOLDS, &mut ha)?;
    if !ha.flag_a {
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
pub unsafe extern "C" fn sift_agg_vec_type(
    typid: u32,
    typmod: i32,
    out: *mut CSiftAggInCol,
) -> bool {
    let Some(dst) = (unsafe { out.as_mut() }) else {
        return false;
    };
    *dst = CSiftAggInCol {
        typid,
        ..CSiftAggInCol::default()
    };
    let Some((vtype, prec, scale)) = agg_vec_type_decode(typid, typmod) else {
        return false;
    };
    dst.r#type = vtype;
    dst.prec = prec as u8;
    dst.scale = scale;
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_bind(
    input: *mut CSiftAggInput,
    estate: *mut sift_abi::PgExecutorState,
) {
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
    let slot = match mode {
        0 => {
            if let Some((vtype, prec, scale)) = agg_vec_type_decode(base_oid, typmod) {
                let cls = sift_agg_vexpr::vexpr_plan::agg_class_of(base_oid);
                input_add_inner(
                    input,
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
                    input,
                    attno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: SVEC_STRVIEW,
                        ..CSiftAggInCol::default()
                    },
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
                    input,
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
                    input,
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
    if let Some(o) = unsafe { slot_out.as_mut() } {
        *o = slot;
    }
    Ok(())
}
pub unsafe fn sift_rs_vexpr_filter_prep(
    src_mask: *const u64,
    n: u16,
    out: *mut u64,
    need_count: bool,
) -> u16 {
    let words = (n as usize).div_ceil(64).min(VEC_WORDS);
    let same = !src_mask.is_null() && src_mask == out.cast_const();
    let mut buf = [0u64; VEC_WORDS];
    let out_s = unsafe { opt_slice_mut(out, VEC_WORDS) };
    if same && out_s.len() == VEC_WORDS {
        buf[..words].copy_from_slice(&out_s[..words]);
    }
    let src_opt = if src_mask.is_null() {
        None
    } else if same {
        Some(&buf[..words])
    } else {
        Some(unsafe { opt_slice(src_mask, words) })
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
pub unsafe fn sift_rs_vexpr_compile(
    keep: *mut HostMemCtx,
    expr: *const sift_abi::PgNode,
    relid: u32,
    params: *mut sift_abi::PgNode,
    input: *mut CSiftAggInput,
    out: *mut sift_abi::PgNode,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = conv::compile_single(keep, expr, relid, params, input, out)?;
    if let Some(o) = unsafe { ok_out.as_mut() } {
        *o = ok;
    }
    Ok(())
}
pub unsafe fn sift_rs_vexpr_quals(
    keep: *mut HostMemCtx,
    clauses: *const sift_abi::PgList,
    nclauses: c_int,
    relid: u32,
    params: *mut sift_abi::PgNode,
    input: *mut CSiftAggInput,
    out: *mut sift_abi::PgNode,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = conv::compile_quals(keep, clauses, nclauses, relid, params, input, out)?;
    if let Some(o) = unsafe { ok_out.as_mut() } {
        *o = ok;
    }
    Ok(())
}
unsafe fn input_init_mode(inp: *mut CSiftAggInput, src: *mut u8, mode: i64) {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |_| {
            ptr::write_bytes(inp, 0, 1);
            match mode {
                0 => vx::sift_vx_index(inp.cast(), src.cast()),
                1 => vx::sift_vx_relation(inp.cast(), src.cast()),
                _ => vx::sift_vx_table(inp.cast(), src.cast()),
            }
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_info(
    inp: *mut CSiftAggInput,
    ix: *const sift_abi::HostIndexOptInfo,
) {
    unsafe { input_init_mode(inp, ix.cast_mut().cast(), 0) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_rel(inp: *mut CSiftAggInput, index: *mut HostRel) {
    unsafe { input_init_mode(inp, index.cast(), 1) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_table(
    inp: *mut CSiftAggInput,
    tbl: *mut sift_abi::HostRel,
) {
    unsafe { input_init_mode(inp, tbl.cast(), 2) };
}
unsafe fn input_add_var_mode(
    inp: *mut CSiftAggInput,
    v: *const sift_abi::PgNode,
    mode: u8,
) -> c_int {
    let mut slot: c_int = -1;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut var_att: i64 = Default::default();
            let mut var_typmod: i64 = Default::default();
            let mut var_typid: u64 = Default::default();
            let st = vx::sift_vx_var(
                v.cast_mut().cast(),
                &raw mut var_att,
                &raw mut var_typmod,
                &raw mut var_typid,
                eb,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_input_add(
                    inp,
                    var_att as i16,
                    var_typid as u32,
                    var_typmod as i32,
                    mode,
                    &mut slot,
                )
            })
        });
    }
    slot
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_var(
    inp: *mut CSiftAggInput,
    v: *const sift_abi::handles::Var,
) -> c_int {
    unsafe { input_add_var_mode(inp, v.cast(), 0) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_text(
    inp: *mut CSiftAggInput,
    v: *const sift_abi::handles::Var,
) -> c_int {
    unsafe { input_add_var_mode(inp, v.cast(), 1) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_value(
    inp: *mut CSiftAggInput,
    v: *const sift_abi::handles::Var,
) -> c_int {
    unsafe { input_add_var_mode(inp, v.cast(), 2) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_compile(
    cxt: *mut HostMemCtx,
    e: *const sift_abi::PgNode,
    relid: u32,
    params: *mut sift_abi::handles::ParamListInfoData,
    inp: *mut CSiftAggInput,
    out: *mut sift_abi::handles::SiftAggVexpr,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_compile(
                    cxt,
                    e.cast(),
                    relid,
                    params.cast(),
                    inp,
                    out.cast(),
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
    clauses: *const sift_abi::PgList,
    relid: u32,
    params: *mut sift_abi::handles::ParamListInfoData,
    inp: *mut CSiftAggInput,
    out: *mut sift_abi::handles::SiftAggVexpr,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut length_count: i64 = Default::default();
            let st = vx::sift_vx_length(clauses.cast_mut().cast(), &raw mut length_count);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_vexpr_quals(
                    cxt,
                    clauses,
                    length_count as c_int,
                    relid,
                    params.cast(),
                    inp,
                    out.cast(),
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
                            (&raw const q.prog).cast_mut().cast(),
                            br.col.cast_mut().cast(),
                            br.masks.cast_mut().cast(),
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
