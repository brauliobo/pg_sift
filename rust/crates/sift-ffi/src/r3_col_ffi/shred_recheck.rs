//! Live C-ABI cutover for `src/col/shred/recheck.c` (`sift_shred_recheck_*`).
//!
//! Handles recheck routing, JSON cast/text-IO dispatch, recordset poisoning, and
//! error capture in Rust; delegates PG `InputFunctionCallSafe`, `fmgr_info`,
//! `errsave`, `format_type_be`, and `JsonbToCString` to tiny `SIFT_HOST_TRY`
//! hooks in `src/col/shred/r3_shred_pg.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::ffi_guard;
use crate::flip3_f2_storage::shred_spec_ffi::CSiftShredSpec;
use crate::r3_col_ffi::shred_abi::{
    CSiftShred, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_INT2,
    SIFT_SHRED_INT4, SIFT_SHRED_INT8, SIFT_SHRED_T_ELEM, SIFT_SHRED_T_LEAF, SIFT_SHRED_T_LIST,
    SIFT_SHRED_T_OBJECT, is_textual,
};
use crate::r3_col_ffi::shred_core::{
    shred_bool_impl, shred_null_impl, shred_string_impl, shred_value_f64_impl, shred_value_i64_impl,
};
use crate::r3_col_ffi::shred_exports::{sift_shred_at_root, sift_shred_poison, sift_shred_target};
use crate::r3_col_ffi::shred_pg::{
    CR3JsonbVal, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING,
};

const SRC_JSONCAST: u8 = 1;
const SRC_TEXTIO: u8 = 2;
const SRG_RECORDSET: u8 = 1;

const ERRCODE_INVALID_PARAM_TAG: c_int = 1;
const ERRCODE_NUMERIC_OUT_OF_RANGE_TAG: c_int = 2;

/// C-ABI mirror of `SiftShredRecheck` in `src/col/shred/pg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredRecheck {
    pub spec: *const CSiftShredSpec,
    pub col: *mut u8,
    pub grp: *mut u8,
    pub in_fns: *mut c_void,
    pub err: *mut c_void,
    pub poison_grp: c_int,
    pub err_cx: *mut HostMemCtx,
}

const _: () = assert!(core::mem::size_of::<CSiftShredRecheck>() == 56);

unsafe extern "C" {
    fn sift_r3_recheck_init_fmgr(
        mcxt: *mut HostMemCtx,
        spec: *const CSiftShredSpec,
        err_cx_out: *mut *mut HostMemCtx,
        in_fns_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_memctx_reset(cx: *mut HostMemCtx);
    fn sift_r3_recheck_save_error(
        err_cx: *mut HostMemCtx,
        code_tag: c_int,
        msg: *const c_char,
        edata_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_recheck_input_call_safe(
        in_fns: *mut c_void,
        col: c_int,
        shred_ty: c_int,
        err_cx: *mut HostMemCtx,
        text: *mut c_char,
        ok_out: *mut bool,
        ival_out: *mut i64,
        fval_out: *mut f64,
        edata_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_recheck_value_text(
        v: *const CR3JsonbVal,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_recheck_numeric_int8(num: *const c_void, err_flag: *mut bool) -> i64;
    fn sift_r3_numeric_out(
        num: *const c_void,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_recheck_format_type(
        typid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_recheck_json_null_cast_raises() -> bool;
    fn sift_r3_jb_container_is_array(c: *const c_void) -> bool;
}

fn leaf_type(t: c_int) -> u32 {
    match t {
        SIFT_SHRED_INT2 => INT2OID,
        SIFT_SHRED_INT4 => INT4OID,
        SIFT_SHRED_INT8 => INT8OID,
        SIFT_SHRED_FLOAT4 => FLOAT4OID,
        _ => FLOAT8OID,
    }
}

unsafe fn keep_error(rc: &mut CSiftShredRecheck, edata: *mut c_void) {
    if rc.err.is_null() {
        rc.err = edata;
    }
}

unsafe fn save_error(
    rc: &mut CSiftShredRecheck,
    code_tag: c_int,
    msg: &str,
) -> Result<(), SiftError> {
    let mut buf = Vec::with_capacity(msg.len() + 1);
    buf.extend_from_slice(msg.as_bytes());
    buf.push(0);
    let mut edata: *mut c_void = ptr::null_mut();
    // SAFETY: `sift_r3_recheck_save_error` saves ErrorData in `rc.err_cx`.
    host_try(|eb| unsafe {
        sift_r3_recheck_save_error(rc.err_cx, code_tag, buf.as_ptr().cast(), &mut edata, eb)
    })?;
    // SAFETY: `rc` is valid.
    unsafe { keep_error(rc, edata) };
    Ok(())
}

unsafe fn convert(
    sh: *mut CSiftShred,
    rc: &mut CSiftShredRecheck,
    col: c_int,
    text: *mut c_char,
) -> Result<bool, SiftError> {
    // SAFETY: `col` is within `rc.spec.ncols`.
    let ty = unsafe { (*(*rc.spec).cols.add(col as usize)).ty };
    let mut ok = false;
    let mut ival = 0i64;
    let mut fval = 0.0f64;
    let mut edata: *mut c_void = ptr::null_mut();
    // SAFETY: calls `InputFunctionCallSafe` in `rc.err_cx` and frees `text`.
    host_try(|eb| unsafe {
        sift_r3_recheck_input_call_safe(
            rc.in_fns, col, ty, rc.err_cx, text, &mut ok, &mut ival, &mut fval, &mut edata, eb,
        )
    })?;
    if !ok {
        // SAFETY: records first error and poisons recordset group if applicable.
        unsafe {
            keep_error(rc, edata);
            let grp = (*(*rc.spec).cols.add(col as usize)).group;
            if grp >= 0 && *rc.grp.add(grp as usize) == SRG_RECORDSET {
                rc.poison_grp = grp;
            }
        }
        return Ok(false);
    }
    match ty {
        SIFT_SHRED_BOOL | SIFT_SHRED_INT2 | SIFT_SHRED_INT4 | SIFT_SHRED_INT8 => {
            // SAFETY: `sh` is valid.
            unsafe { shred_value_i64_impl(sh, ival)? };
        }
        _ => {
            let f = if fval == 0.0 { 0.0 } else { fval };
            // SAFETY: `sh` is valid.
            unsafe { shred_value_f64_impl(sh, f)? };
        }
    }
    Ok(true)
}

unsafe fn format_type_string(to: u32) -> Result<String, SiftError> {
    let mut raw: *mut c_char = ptr::null_mut();
    // SAFETY: `sift_r3_recheck_format_type` wraps `format_type_be`.
    host_try(|eb| unsafe { sift_r3_recheck_format_type(to, &mut raw, eb) })?;
    // SAFETY: `raw` is a NUL-terminated palloc'd string.
    let s = unsafe { CStr::from_ptr(raw).to_string_lossy().into_owned() };
    // SAFETY: `raw` was palloc'd by `format_type_be`.
    unsafe { sift_host_free(raw.cast()) };
    Ok(s)
}

unsafe fn cast_error(
    rc: &mut CSiftShredRecheck,
    v: &CR3JsonbVal,
    to: u32,
) -> Result<(), SiftError> {
    let kind = match v.ty {
        JBV_STRING => "string",
        JBV_BOOL => "boolean",
        JBV_NULL => "null",
        _ => {
            // SAFETY: `v.ptr` is a `JsonbContainer *` for `JBV_BINARY`.
            if unsafe { sift_r3_jb_container_is_array(v.ptr) } {
                "array"
            } else {
                "object"
            }
        }
    };
    // SAFETY: formats target type name via PG `format_type_be`.
    let tname = unsafe { format_type_string(to)? };
    let msg = format!("cannot cast jsonb {kind} to type {tname}");
    // SAFETY: saves error into `rc.err_cx`.
    unsafe { save_error(rc, ERRCODE_INVALID_PARAM_TAG, &msg) }
}

unsafe fn cast_number(
    sh: *mut CSiftShred,
    rc: &mut CSiftShredRecheck,
    col: c_int,
    num: *const c_void,
    to: u32,
) -> Result<bool, SiftError> {
    if to == FLOAT4OID || to == FLOAT8OID {
        let mut text: *mut c_char = ptr::null_mut();
        // SAFETY: formats `num` via `numeric_out`.
        host_try(|eb| unsafe { sift_r3_numeric_out(num, &mut text, eb) })?;
        // SAFETY: `convert` consumes and frees `text`.
        return unsafe { convert(sh, rc, col, text) };
    }
    let mut err_flag = false;
    // SAFETY: `sift_r3_recheck_numeric_int8` calls `sift_numeric_int8` (no longjmp).
    let i = unsafe { sift_r3_recheck_numeric_int8(num, &mut err_flag) };
    let out_of_range = err_flag
        || (to == INT4OID && i != i64::from(i as i32))
        || (to == INT2OID && i != i64::from(i as i16));
    if out_of_range {
        // SAFETY: formats target type name.
        let tname = unsafe { format_type_string(to)? };
        let msg = format!("{tname} out of range");
        // SAFETY: saves range error into `rc.err_cx`.
        unsafe { save_error(rc, ERRCODE_NUMERIC_OUT_OF_RANGE_TAG, &msg)? };
        return Ok(false);
    }
    // SAFETY: `col` is valid in `rc.spec`.
    let ty = unsafe { (*(*rc.spec).cols.add(col as usize)).ty };
    if ty == SIFT_SHRED_FLOAT4 || ty == SIFT_SHRED_FLOAT8 {
        // SAFETY: `sh` is valid.
        unsafe { shred_value_f64_impl(sh, i as f64)? };
    } else {
        // SAFETY: `sh` is valid.
        unsafe { shred_value_i64_impl(sh, i)? };
    }
    Ok(true)
}

unsafe fn recheck_leaf(
    sh: *mut CSiftShred,
    v: &CR3JsonbVal,
    rc: &mut CSiftShredRecheck,
    col: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `col` is within `rc.spec.ncols`.
    let mode = unsafe { *rc.col.add(col as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ty = unsafe { (*(*rc.spec).cols.add(col as usize)).ty };
    if mode == SRC_JSONCAST {
        let to = leaf_type(ty);
        if v.ty == JBV_NUMERIC {
            // SAFETY: `v.ptr` is a PG `Numeric`.
            return unsafe { cast_number(sh, rc, col, v.ptr, to) };
        }
        // SAFETY: queries compile-time PG version flag.
        let null_raises = unsafe { sift_r3_recheck_json_null_cast_raises() };
        if v.ty != JBV_NULL || null_raises {
            // SAFETY: records cast error.
            unsafe { cast_error(rc, v, to)? };
        }
        return Ok(false);
    }
    if mode != SRC_TEXTIO || v.ty == JBV_NULL {
        return Ok(false);
    }
    let mut text: *mut c_char = ptr::null_mut();
    // SAFETY: extracts text representation of `v`.
    host_try(|eb| unsafe { sift_r3_recheck_value_text(v, &mut text, eb) })?;
    if !is_textual(ty) {
        // SAFETY: `convert` consumes and frees `text`.
        return unsafe { convert(sh, rc, col, text) };
    }
    // SAFETY: `text` is a NUL-terminated palloc'd string; temporarily sets `any_length`.
    unsafe {
        let len = CStr::from_ptr(text).to_bytes().len() as c_int;
        (*sh).any_length = true;
        let res = shred_string_impl(sh, text, len);
        sift_host_free(text.cast());
        (*sh).any_length = false;
        res?;
    }
    Ok(true)
}

pub(crate) unsafe fn recheck_value_impl(
    sh: *mut CSiftShred,
    v: &CR3JsonbVal,
    rc_ptr: *mut CSiftShredRecheck,
) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees valid `sh` and `rc_ptr`.
    let rc = unsafe { &mut *rc_ptr };
    // SAFETY: `v.ptr` is a `JsonbContainer *` iff `v.ty == JBV_BINARY`.
    let arr = v.ty == JBV_BINARY && unsafe { sift_r3_jb_container_is_array(v.ptr) };
    let obj = v.ty == JBV_BINARY && !arr;
    let mut id = 0;
    // SAFETY: `sh` is valid.
    match unsafe { sift_shred_target(sh, &mut id) } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        SIFT_SHRED_T_LEAF => unsafe { recheck_leaf(sh, v, rc, id) },
        SIFT_SHRED_T_OBJECT => {
            // SAFETY: `sh` is valid.
            if unsafe { sift_shred_at_root(sh) } && (arr || v.ty != JBV_BINARY) {
                return Ok(true);
            }
            if !arr {
                return Ok(false);
            }
            // SAFETY: `sh` is valid.
            unsafe { shred_null_impl(sh)? };
            Ok(true)
        }
        SIFT_SHRED_T_ELEM => {
            if obj {
                return Ok(false);
            }
            // SAFETY: `id` is a valid group index.
            if unsafe { *rc.grp.add(id as usize) } == SRG_RECORDSET {
                // SAFETY: saves recordset error.
                unsafe {
                    save_error(
                        rc,
                        ERRCODE_INVALID_PARAM_TAG,
                        "argument of jsonb_to_recordset must be an array of objects",
                    )?;
                }
                rc.poison_grp = id;
            }
            // SAFETY: `sh` is valid.
            unsafe { shred_null_impl(sh)? };
            Ok(true)
        }
        SIFT_SHRED_T_LIST => {
            // SAFETY: `id` is a valid group index.
            if arr || unsafe { *rc.grp.add(id as usize) } != SRG_RECORDSET {
                return Ok(false);
            }
            // SAFETY: saves recordset error.
            unsafe {
                save_error(
                    rc,
                    ERRCODE_INVALID_PARAM_TAG,
                    "cannot call jsonb_to_recordset on a non-array",
                )?;
            }
            if v.ty != JBV_NULL {
                return Ok(false);
            }
            // SAFETY: `sh` is valid.
            unsafe { shred_bool_impl(sh, false)? };
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(crate) unsafe fn recheck_settle_impl(sh: *mut CSiftShred, rc: *mut CSiftShredRecheck) {
    // SAFETY: caller guarantees valid `sh` and `rc`.
    unsafe {
        if (*rc).poison_grp >= 0 {
            sift_shred_poison(sh);
            (*rc).poison_grp = -1;
        }
    }
}

/// # Safety
/// `mcxt` valid `MemoryContext`; `spec` valid; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_recheck_create(
    mcxt: *mut HostMemCtx,
    spec: *const CSiftShredSpec,
    out: *mut *mut CSiftShredRecheck,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates `CSiftShredRecheck` and `col`/`grp` mode arrays in `mcxt`.
        let rc_ptr = unsafe {
            sift_host_alloc(
                mcxt,
                ptr::null_mut(),
                core::mem::size_of::<CSiftShredRecheck>(),
                8,
                true,
                &mut eb,
            )
        }
        .cast::<CSiftShredRecheck>();
        if rc_ptr.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        // SAFETY: `spec` is valid.
        let (ncols, ngroups) = unsafe {
            (
                (*spec).ncols.max(1) as usize,
                (*spec).ngroups.max(1) as usize,
            )
        };
        // SAFETY: allocates zeroed `col` and `grp` arrays in `mcxt`.
        let col =
            unsafe { sift_host_alloc(mcxt, ptr::null_mut(), ncols, 1, true, &mut eb) }.cast::<u8>();
        if col.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        // SAFETY: allocates zeroed `grp` array in `mcxt`.
        let grp = unsafe { sift_host_alloc(mcxt, ptr::null_mut(), ngroups, 1, true, &mut eb) }
            .cast::<u8>();
        if grp.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        let mut err_cx: *mut HostMemCtx = ptr::null_mut();
        let mut in_fns: *mut c_void = ptr::null_mut();
        // SAFETY: initializes `err_cx` and `FmgrInfo` array in `mcxt`.
        host_try(|eb| unsafe {
            sift_r3_recheck_init_fmgr(mcxt, spec, &mut err_cx, &mut in_fns, eb)
        })?;
        // SAFETY: `rc_ptr` and `out` are valid writable pointers.
        unsafe {
            *rc_ptr = CSiftShredRecheck {
                spec,
                col,
                grp,
                in_fns,
                err: ptr::null_mut(),
                poison_grp: 0,
                err_cx,
            };
            *out = rc_ptr;
        }
        Ok(())
    })
}

/// # Safety
/// `rc` must be a valid `SiftShredRecheck`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_recheck_begin(rc: *mut CSiftShredRecheck) {
    if rc.is_null() {
        return;
    }
    // SAFETY: resets `rc.err_cx` and clears per-document error/poison state.
    unsafe {
        sift_r3_memctx_reset((*rc).err_cx);
        (*rc).err = ptr::null_mut();
        (*rc).poison_grp = -1;
    }
}
