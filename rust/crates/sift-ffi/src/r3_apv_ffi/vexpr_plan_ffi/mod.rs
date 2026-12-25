//! Thin C-ABI shim and recursive Expr-lowering driver for `src/agg/vexpr.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_vexpr::{agg_root, vexpr_plan}`.
//!
//! All PostgreSQL-throwing calls go through `w14_vx_host` (`SIFT_HOST_TRY` in
//! `src/agg/vexpr.c`) so zero `siglongjmp` unwinds ever cross a Rust stack frame.

mod conv;
mod conv_ext;
mod conv_ops;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_DATUM, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_DATUM, SVEC_STRVIEW, cmp_op_of,
    decode_const_datum, input_attno, input_col, plan_value_vec, prep_filter_mask,
};
use sift_host::SiftError;
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::ffi_guard;
use crate::flip5_agg_exec::vexpr_types::CSiftVexprNode;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_agv_ffi::inset::sift_agg_inset_filter;
use crate::tgv_host::{
    CTgvIo, VX_OP_CASE_WHEN_NTH, VX_OP_DATE_COERCED, VX_OP_DATUM_COPY_VARLENA, VX_OP_INPUT_HOLDS,
    VX_OP_INPUT_INIT, VX_OP_INSPECT, VX_OP_LIST_LEN, VX_OP_LIST_NTH, VX_OP_NUMERIC_CONST,
    VX_OP_PARAM_EVAL, VX_OP_QUAL_PREPASS, VX_OP_TEXT_CONST, VX_OP_UNWRAP_CONST, VX_OP_VAR_INFO,
    VX_OP_VEXPR_FILTER, VX_OP_ZONE_RESOLVE, sift_tgv_vx_op, tgv_pg_rs_call,
};

pub(super) const INDEX_MAX_KEYS: usize = 32;
pub(super) const SIFT_AGG_MAX_COLS: usize = 256;
pub(super) const SIFT_AGG_MAX_MASKS: usize = 16;

pub(super) const PG_BOOLOID: u32 = 16;
pub(super) const PG_TEXTOID: u32 = 25;
pub(super) const PG_VARCHAROID: u32 = 1043;
pub(super) const PG_NUMERICOID: u32 = 1700;
pub(super) const PG_JSONBOID: u32 = 3802;

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

impl Default for CSiftAggInCol {
    fn default() -> Self {
        Self {
            attno: 0,
            typid: 0,
            r#type: 0,
            scale: 0,
            prec: 0,
            path: ptr::null(),
            numeric_match: ptr::null(),
            jsonb_cast: false,
            jint: false,
        }
    }
}

/// C-ABI mirror of `SiftAggInMask` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInMask {
    pub attno: i16,
    pub key: *mut c_char,
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInput {
    pub indexoid: u32,
    pub is_table: bool,
    pub nkeys: c_int,
    pub keys: [i16; INDEX_MAX_KEYS],
    pub ncols: c_int,
    pub col: [CSiftAggInCol; SIFT_AGG_MAX_COLS],
    pub nmasks: c_int,
    pub mask: [CSiftAggInMask; SIFT_AGG_MAX_MASKS],
    pub estate: *mut c_void,
    pub part_att: *const i16,
    pub sip: *const c_void,
    pub sip_slot: c_int,
    pub sip_stats: *mut c_void,
    pub par: *const c_void,
}

/// C-ABI transfer struct for `w14_vx_host` (`SIFT_HOST_TRY` in `src/agg/vexpr.c`).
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

pub(super) const VXO_INSPECT: u32 = 1;
pub(super) const VXO_INPUT_HOLDS: u32 = 5;
pub(super) const VXO_NUMERIC_DATUM: u32 = 7;
pub(super) const VXO_NUMERIC_CONST: u32 = 8;
pub(super) const VXO_PARAM_EVAL: u32 = 10;
pub(super) const VXO_ZONE_RESOLVE: u32 = 13;
pub(super) const VXO_DATE_COERCED: u32 = 14;
pub(super) const VXO_UNWRAP_CONST: u32 = 15;
pub(super) const VXO_LIST_NTH: u32 = 16;
pub(super) const VXO_CASE_WHEN_NTH: u32 = 17;
pub(super) const VXO_QUAL_PREPASS: u32 = 19;
pub(super) const VXO_TEXT_CONST: u32 = 22;

#[inline]
pub(super) fn vx_op(op: u32, a: &mut CVxArgs) -> Result<(), SiftError> {
    let mapped = match op {
        VXO_INSPECT => VX_OP_INSPECT,
        VXO_INPUT_HOLDS => VX_OP_INPUT_HOLDS,
        VXO_NUMERIC_DATUM => VX_OP_DATUM_COPY_VARLENA,
        VXO_NUMERIC_CONST => VX_OP_NUMERIC_CONST,
        VXO_PARAM_EVAL => VX_OP_PARAM_EVAL,
        VXO_ZONE_RESOLVE => VX_OP_ZONE_RESOLVE,
        VXO_DATE_COERCED => VX_OP_DATE_COERCED,
        VXO_UNWRAP_CONST => VX_OP_UNWRAP_CONST,
        VXO_LIST_NTH => VX_OP_LIST_NTH,
        VXO_CASE_WHEN_NTH => VX_OP_CASE_WHEN_NTH,
        VXO_QUAL_PREPASS => VX_OP_QUAL_PREPASS,
        VXO_TEXT_CONST => VX_OP_TEXT_CONST,
        _ => return Ok(()),
    };
    let mut io = CTgvIo::default();
    io.p[0] = a.ptr_a;
    io.p[1] = if op == VXO_ZONE_RESOLVE {
        a.str_a.cast_mut().cast()
    } else {
        a.ptr_b
    };
    io.p[2] = a.ptr_c;
    io.p[3] = a.ptr_d;
    io.i[0] = if op == VXO_NUMERIC_CONST {
        a.i64_a
    } else {
        i64::from(a.i32_a)
    };
    io.u[0] = match op {
        VXO_INPUT_HOLDS | VXO_QUAL_PREPASS => u64::from(a.u32_a),
        _ => a.u64_a,
    };
    io.u[1] = a.u64_a;
    io.b[0] = a.flag_a;
    host_try(|eb| {
        // SAFETY: `sift_tgv_vx_op` wraps all PG calls in `SIFT_HOST_TRY`.
        unsafe { sift_tgv_vx_op(mapped, &mut io, eb) }
    })?;
    match op {
        VXO_INSPECT => {
            (a.i32_a, a.i32_b, a.i32_c) = (io.i[0] as c_int, io.i[1] as c_int, io.i[2] as c_int);
            (a.u32_a, a.u32_b, a.u32_c, a.u32_d) = (
                io.u[0] as u32,
                io.u[1] as u32,
                io.u[2] as u32,
                io.u[3] as u32,
            );
            (a.u64_a, a.ptr_b, a.ptr_c, a.ptr_d) = (io.u[4], io.p[1], io.p[2], io.p[3]);
            a.str_a = io.p[4].cast::<c_char>().cast_const();
            (a.flag_a, a.flag_b) = (io.b[0], io.b[1]);
        }
        VXO_INPUT_HOLDS | VXO_QUAL_PREPASS => a.flag_a = io.b[0],
        VXO_NUMERIC_DATUM => a.u64_b = io.u[1],
        VXO_NUMERIC_CONST => {
            (a.flag_a, a.flag_b, a.i32_a, a.i64_a) = (io.b[0], io.b[1], io.i[1] as c_int, io.i[2]);
        }
        VXO_PARAM_EVAL | VXO_UNWRAP_CONST => {
            (a.flag_a, a.flag_b, a.u64_a) = (io.b[0], io.b[1], io.u[0])
        }
        VXO_ZONE_RESOLVE => (a.flag_b, a.flag_c, a.ptr_b) = (io.b[1], io.b[2], io.p[2]),
        VXO_DATE_COERCED => (a.u32_a, a.ptr_b) = (io.u[0] as u32, io.p[1]),
        VXO_LIST_NTH => a.ptr_b = io.p[1],
        VXO_CASE_WHEN_NTH => (a.ptr_b, a.ptr_c) = (io.p[1], io.p[2]),
        VXO_TEXT_CONST => {
            a.flag_a = io.b[0];
            a.str_a = io.p[1].cast::<c_char>().cast_const();
        }
        _ => {}
    }
    Ok(())
}

#[inline]
pub(super) unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

pub(super) fn input_add_inner(
    input: *mut CSiftAggInput,
    attno: i16,
    mut col: CSiftAggInCol,
    cls: u32,
) -> Result<c_int, SiftError> {
    // SAFETY: `input` is a valid writable `CSiftAggInput`.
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

// ============================================================================
// Direct non-throwing C-ABI exports
// ============================================================================

/// Direct C-ABI replacement for `sift_agg_cmp_op_of` (`src/agg/vexpr.h`).
///
/// # Safety
/// `name` is a valid C string; `op` is a valid writable `c_int` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cmp_op_of(name: *const c_char, op: *mut c_int) -> bool {
    // SAFETY: `name` is null-checked inside `cstr_opt`; `op` is checked before writing.
    let (Some(s), Some(out)) = (unsafe { cstr_opt(name) }, unsafe { op.as_mut() }) else {
        return false;
    };
    let Some(code) = cmp_op_of(s) else {
        return false;
    };
    *out = code;
    true
}

/// Direct C-ABI replacement for `sift_vexpr_const_set` (`src/agg/vexpr/vexpr.h`).
///
/// # Safety
/// `n` must be a valid writable `SiftVexprNode` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vexpr_const_set(n: *mut CSiftVexprNode, typid: u32, d: u64) {
    // SAFETY: `n` is null-checked before writing.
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

/// Direct C-ABI replacement for `sift_agg_vec_type` (`src/agg/vexpr.h`).
///
/// # Safety
/// `out` must be a valid writable `SiftAggInCol` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_type(
    typid: u32,
    typmod: i32,
    out: *mut CSiftAggInCol,
) -> bool {
    // SAFETY: `out` is null-checked before writing.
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

/// Direct C-ABI replacement for `sift_agg_input_bind` (`src/agg/vexpr.h`).
///
/// # Safety
/// `input` must be a valid writable `SiftAggInput` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_bind(input: *mut CSiftAggInput, estate: *mut c_void) {
    // SAFETY: `input` is null-checked before writing.
    if let Some(inp) = unsafe { input.as_mut() } {
        inp.estate = estate;
    }
}

/// Direct C-ABI replacement for `sift_agg_input_attno` (`src/agg/vexpr.h`).
///
/// # Safety
/// `input` must be a valid readable `SiftAggInput` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_attno(input: *const CSiftAggInput, col: c_int) -> c_int {
    // SAFETY: `input` is null-checked before reading.
    let Some(inp) = (unsafe { input.as_ref() }) else {
        return 0;
    };
    input_attno(inp.is_table, &inp.keys, col)
}

/// Adds a typed variable column to `input` (`sift_agg_input_add_var/text/value` driver).
/// `mode`: `0 = var`, `1 = text`, `2 = value`.
///
/// # Safety
/// `input`, `slot_out`, and `err` satisfy C-ABI contracts.
pub(crate) unsafe fn sift_rs_vexpr_input_add(
    input: *mut CSiftAggInput,
    attno: i16,
    base_oid: u32,
    typmod: i32,
    mode: u8,
    slot_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
        // SAFETY: `slot_out` is null-checked before writing.
        if let Some(o) = unsafe { slot_out.as_mut() } {
            *o = slot;
        }
        Ok(())
    })
}

/// Initializes/copies the active bitmap for `sift_agg_vexpr_filter`.
///
/// # Safety
/// `out` covers `VEC_WORDS` writable `u64`s; `src_mask` is null or covers `ceil(n/64)` words.
pub(crate) unsafe fn sift_rs_vexpr_filter_prep(
    src_mask: *const u64,
    n: u16,
    out: *mut u64,
    need_count: bool,
) -> u16 {
    let words = (n as usize).div_ceil(64).min(VEC_WORDS);
    let same = !src_mask.is_null() && src_mask == out.cast_const();
    let mut buf = [0u64; VEC_WORDS];
    // SAFETY: `out` covers `VEC_WORDS` writable `u64`s.
    let out_s = unsafe { opt_slice_mut(out, VEC_WORDS) };
    if same && out_s.len() == VEC_WORDS {
        buf[..words].copy_from_slice(&out_s[..words]);
    }
    // SAFETY: `src_mask` covers `words` readable `u64`s when non-null.
    let src_opt = if src_mask.is_null() {
        None
    } else if same {
        Some(&buf[..words])
    } else {
        // SAFETY: `src_mask` is non-null and covers `words` readable `u64`s.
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

/// Entrypoint for `sift_agg_vexpr_compile` (`src/agg/vexpr.c`).
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vexpr_compile(
    keep: *mut HostMemCtx,
    expr: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut CSiftAggInput,
    out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = conv::compile_single(keep, expr, relid, params, input, out)?;
        // SAFETY: `ok_out` is null-checked before writing.
        if let Some(o) = unsafe { ok_out.as_mut() } {
            *o = ok;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_agg_vexpr_quals` (`src/agg/vexpr.c`).
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vexpr_quals(
    keep: *mut HostMemCtx,
    clauses: *const c_void,
    nclauses: c_int,
    relid: u32,
    params: *mut c_void,
    input: *mut CSiftAggInput,
    out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = conv::compile_quals(keep, clauses, nclauses, relid, params, input, out)?;
        // SAFETY: `ok_out` is null-checked before writing.
        if let Some(o) = unsafe { ok_out.as_mut() } {
            *o = ok;
        }
        Ok(())
    })
}

// ============================================================================
// Direct C-ABI Public Entrypoints (`src/agg/vexpr.h`)
// ============================================================================

unsafe fn input_init_mode(inp: *mut CSiftAggInput, src: *mut c_void, mode: i64) {
    // SAFETY: zero-initializes `inp` and populates index/table metadata via PG leaf.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            ptr::write_bytes(inp, 0, 1);
            let mut io = CTgvIo::default();
            io.i[0] = mode;
            io.p[0] = inp.cast();
            io.p[1] = src;
            sift_tgv_vx_op(VX_OP_INPUT_INIT, &mut io, eb)
        });
    }
}

/// Initializes `SiftAggInput` from `IndexOptInfo` (`sift_agg_input_init_info`).
///
/// # Safety
/// `inp` and `ix` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_info(inp: *mut CSiftAggInput, ix: *const c_void) {
    unsafe { input_init_mode(inp, ix.cast_mut(), 0) };
}

/// Initializes `SiftAggInput` from index `Relation` (`sift_agg_input_init_rel`).
///
/// # Safety
/// `inp` and `index` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_rel(inp: *mut CSiftAggInput, index: *mut c_void) {
    unsafe { input_init_mode(inp, index, 1) };
}

/// Initializes `SiftAggInput` from table `Relation` (`sift_agg_input_init_table`).
///
/// # Safety
/// `inp` and `tbl` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_init_table(inp: *mut CSiftAggInput, tbl: *mut c_void) {
    unsafe { input_init_mode(inp, tbl, 2) };
}

unsafe fn input_add_var_mode(inp: *mut CSiftAggInput, v: *const c_void, mode: u8) -> c_int {
    let mut slot: c_int = -1;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.p[0] = v.cast_mut();
            let st = sift_tgv_vx_op(VX_OP_VAR_INFO, &mut io, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_rs_vexpr_input_add(
                inp,
                io.i[0] as i16,
                io.u[0] as u32,
                io.i[1] as i32,
                mode,
                &mut slot,
                eb,
            )
        });
    }
    slot
}

/// Adds a typed variable column (`sift_agg_input_add_var`).
///
/// # Safety
/// `inp` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_var(
    inp: *mut CSiftAggInput,
    v: *const c_void,
) -> c_int {
    // SAFETY: forwards to `input_add_var_mode`.
    unsafe { input_add_var_mode(inp, v, 0) }
}

/// Adds a text variable column (`sift_agg_input_add_text`).
///
/// # Safety
/// `inp` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_text(
    inp: *mut CSiftAggInput,
    v: *const c_void,
) -> c_int {
    // SAFETY: forwards to `input_add_var_mode`.
    unsafe { input_add_var_mode(inp, v, 1) }
}

/// Adds a value/datum variable column (`sift_agg_input_add_value`).
///
/// # Safety
/// `inp` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_add_value(
    inp: *mut CSiftAggInput,
    v: *const c_void,
) -> c_int {
    // SAFETY: forwards to `input_add_var_mode`.
    unsafe { input_add_var_mode(inp, v, 2) }
}

/// Compiles a single PG `Node` expression (`sift_agg_vexpr_compile`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_compile(
    cxt: *mut HostMemCtx,
    e: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut CSiftAggInput,
    out: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_vexpr_compile(cxt, e, relid, params, inp, out, &mut ok, eb)
        });
    }
    ok
}

/// Compiles a PG `List` of qual clauses (`sift_agg_vexpr_quals`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_quals(
    cxt: *mut HostMemCtx,
    clauses: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut CSiftAggInput,
    out: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut li = CTgvIo::default();
            li.p[0] = clauses.cast_mut();
            let st = sift_tgv_vx_op(VX_OP_LIST_LEN, &mut li, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_rs_vexpr_quals(
                cxt,
                clauses,
                li.i[0] as c_int,
                relid,
                params,
                inp,
                out,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// C-ABI mirror of `SiftAggBatch` (`src/agg/batch_source.h`, 48 bytes).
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

/// Evaluates compiled quals and integer in-sets over a batch (`sift_agg_vexpr_filter`).
///
/// # Safety
/// `ctx`, `b`, and `out` must be valid (`quals` may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_filter(
    ctx: *mut c_void,
    quals: *const c_void,
    b: *const CSiftAggBatchFull,
    out: *mut u64,
) -> u16 {
    // SAFETY: `b` is non-null; `quals` is checked before dereference.
    let br = unsafe { &*b };
    let q_opt = unsafe { quals.cast::<conv_ext::CSiftAggVexprFull>().as_ref() };
    let has_prog = q_opt.is_some_and(|q| q.prog.n_ops > 0);
    // SAFETY: prepares active mask bitmap.
    let mut left = unsafe { sift_rs_vexpr_filter_prep(br.mask, br.n, out, !has_prog) };
    if let Some(q) = q_opt {
        if has_prog {
            // SAFETY: invokes `sift_vexpr_filter` inside `tgv_pg_rs_call` with zero live `Drop` locals.
            unsafe {
                tgv_pg_rs_call(ptr::null_mut(), |eb| {
                    let mut io = CTgvIo::default();
                    io.p[0] = ctx;
                    io.p[1] = (&raw const q.prog).cast_mut().cast();
                    io.p[2] = br.col.cast_mut().cast();
                    io.p[3] = br.masks.cast_mut().cast();
                    io.p[4] = out.cast();
                    io.u[0] = u64::from(br.n);
                    let st = sift_tgv_vx_op(VX_OP_VEXPR_FILTER, &mut io, eb);
                    if st == SiftStatus::Ok {
                        left = io.u[1] as u16;
                    }
                    st
                });
            }
        }
        let nin = (q.ninsets.max(0) as usize).min(4);
        for i in 0..nin {
            let slot = q.inset[i].slot as usize;
            // SAFETY: `br.col` covers `slot` and `q.inset[i]` is valid.
            left = unsafe { sift_agg_inset_filter(&q.inset[i], br.col.add(slot), br.n, out, left) };
        }
    }
    left
}
