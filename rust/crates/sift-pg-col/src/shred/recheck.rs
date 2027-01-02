use crate::common::{SRC_JSONCAST, SRC_TEXTIO};
use crate::host::types::CSiftShredSpec;
use crate::shred::abi::{
    CSiftShred, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_INT2, SIFT_SHRED_INT4,
    SIFT_SHRED_INT8, is_textual,
};
use crate::shred::core::ShredTarget;
#[cfg(feature = "testing")]
use crate::shred::host::sift_r3_recheck_init_fmgr;
use crate::shred::host::{
    HostFree, JbNumeric, JbVal, sift_r3_recheck_format_type, sift_r3_recheck_input_call_safe,
    sift_r3_recheck_json_null_cast_raises, sift_r3_recheck_numeric_int8, sift_r3_recheck_save_error,
};
use crate::views::ShredSpecView;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
#[cfg(feature = "testing")]
use sift_pg_base::pg::{McxtOps, McxtRef};

const SRG_RECORDSET: u8 = 1;
const ERRCODE_INVALID_PARAM_TAG: c_int = 1;
const ERRCODE_NUMERIC_OUT_OF_RANGE_TAG: c_int = 2;

/// C-ABI mirror of `SiftShredRecheck` in `src/col/shred/ffi.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftShredRecheck {
    spec: *const CSiftShredSpec,
    col: *mut u8,
    grp: *mut u8,
    in_fns: *mut c_void,
    err: *mut sift_abi::PgErrorData,
    poison_grp: c_int,
    err_cx: *mut HostMemCtx,
}
const _: () = assert!(core::mem::size_of::<CSiftShredRecheck>() == 56);

fn leaf_type(t: c_int) -> u32 {
    match t {
        SIFT_SHRED_INT2 => INT2OID,
        SIFT_SHRED_INT4 => INT4OID,
        SIFT_SHRED_INT8 => INT8OID,
        SIFT_SHRED_FLOAT4 => FLOAT4OID,
        _ => FLOAT8OID,
    }
}

fn format_type_string(to: u32) -> Result<String, SiftError> {
    // SAFETY: `sift_r3_recheck_format_type` returns a `palloc`'d NUL-terminated C string.
    let raw = HostFree(host_out(ptr::null_mut(), |output, eb| unsafe { sift_r3_recheck_format_type(to, output, eb) })?);
    // SAFETY: `raw.0` stays valid until `raw` drops.
    Ok(unsafe { sift_pg_base::cstr::cstr_lossy(raw.0) }.into_owned())
}

impl CSiftShredRecheck {
    #[cfg(feature = "testing")]
    pub fn create<'a>(mcxt: McxtRef<'a>, spec: &'a CSiftShredSpec) -> Result<&'a mut Self, SiftError> {
        let col = mcxt.alloc_zeroed_slice::<u8>(spec.ncols.max(1) as usize)?;
        let grp = mcxt.alloc_zeroed_slice::<u8>(spec.ngroups.max(1) as usize)?;
        let mut err_cx = ptr::null_mut();
        let in_fns = host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_r3_recheck_init_fmgr(mcxt.as_ptr(), spec, &mut err_cx, output, eb)
        })?;
        mcxt.alloc(Self {
            spec,
            col: col.as_mut_ptr(),
            grp: grp.as_mut_ptr(),
            in_fns,
            err: ptr::null_mut(),
            poison_grp: 0,
            err_cx,
        })
    }

    #[cfg(feature = "testing")]
    pub fn fill_col_modes(&mut self, mode: u8) {
        let ncols = self.spec().cols.len();
        // SAFETY: `self.col` was allocated with `ncols.max(1)` bytes.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.col, ncols) }.fill(mode);
    }

    #[inline]
    pub fn error_data(&self) -> Option<&sift_abi::PgErrorData> {
        unsafe { self.err.as_ref() }
    }

    pub fn begin(&mut self) {
        // SAFETY: `self.err_cx` is owned by this recheck state.
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_reset(self.err_cx) };
        self.err = ptr::null_mut();
        self.poison_grp = -1;
    }

    #[inline]
    fn spec(&self) -> ShredSpecView<'_> {
        // SAFETY: `self.spec` stays valid for the lifetime of `self`.
        unsafe { ShredSpecView::from_ref(&*self.spec) }
    }

    #[inline]
    fn col_mode(&self, col: usize) -> u8 {
        let ncols = self.spec().cols.len();
        // SAFETY: `self.col` has `ncols` entries.
        unsafe { opt_slice(self.col, ncols) }.get(col).copied().unwrap_or(0)
    }

    #[inline]
    fn grp_mode(&self, grp: usize) -> u8 {
        let ngroups = self.spec().groups().len();
        // SAFETY: `self.grp` has `ngroups` entries.
        unsafe { opt_slice(self.grp, ngroups) }.get(grp).copied().unwrap_or(0)
    }

    fn save_error(&mut self, code_tag: c_int, msg: &str) -> Result<(), SiftError> {
        let mut buf = Vec::with_capacity(msg.len() + 1);
        buf.extend_from_slice(msg.as_bytes());
        buf.push(0);
        // SAFETY: `self.err_cx` is valid and `buf` is NUL-terminated.
        let edata = host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_r3_recheck_save_error(self.err_cx, code_tag, buf.as_ptr().cast(), output, eb)
        })?;
        if self.err.is_null() {
            self.err = edata;
        }
        Ok(())
    }

    fn convert(&mut self, sh: &mut CSiftShred, col: usize, value: JbVal<'_>) -> Result<bool, SiftError> {
        let (ty, grp) = {
            let cd = &self.spec().cols[col];
            (cd.ty, cd.group)
        };
        let cr3 = value.to_cr3();
        let (mut ok, mut ival, mut fval) = (false, 0i64, 0.0f64);
        // SAFETY: `self.in_fns` has `ncols` entries, `self.err_cx` is valid, and `text` is a `palloc`'d C string.
        let edata = unsafe {
            let text = host_out(ptr::null_mut(), |o, eb| {
                crate::leaves::values::sift_cm_recheck_value_text(ptr::from_ref(&cr3).cast_mut().cast(), o, eb)
            })?
            .cast::<core::ffi::c_char>();
            if is_textual(ty) && self.col_mode(col) == SRC_TEXTIO {
                let text = HostFree(text);
                sh.with_any_length(|sh| sh.string(sift_pg_base::cstr::cstr_bytes(text.0)))?;
                return Ok(true);
            }
            host_out(ptr::null_mut(), |output, eb| {
                sift_r3_recheck_input_call_safe(
                    self.in_fns,
                    col as c_int,
                    ty,
                    self.err_cx,
                    text,
                    &mut ok,
                    &mut ival,
                    &mut fval,
                    output,
                    eb,
                )
            })?
        };
        if !ok {
            if self.err.is_null() {
                self.err = edata;
            }
            if grp >= 0 && self.grp_mode(grp as usize) == SRG_RECORDSET {
                self.poison_grp = grp;
            }
            return Ok(false);
        }
        match ty {
            SIFT_SHRED_BOOL | SIFT_SHRED_INT2 | SIFT_SHRED_INT4 | SIFT_SHRED_INT8 => sh.value_i64(ival)?,
            _ => sh.value_f64(if fval == 0.0 { 0.0 } else { fval })?,
        }
        Ok(true)
    }

    fn cast_error(&mut self, v: JbVal<'_>, to: u32) -> Result<(), SiftError> {
        let kind = match v {
            JbVal::String(_) => "string",
            JbVal::Bool(_) => "boolean",
            JbVal::Null => "null",
            JbVal::Numeric(_) => "number",
            JbVal::Binary(cont) => {
                if cont.is_array() {
                    "array"
                } else {
                    "object"
                }
            }
        };
        let tname = format_type_string(to)?;
        let msg = format!("cannot cast jsonb {kind} to type {tname}");
        self.save_error(ERRCODE_INVALID_PARAM_TAG, &msg)
    }

    fn cast_number(&mut self, sh: &mut CSiftShred, col: usize, num: JbNumeric<'_>, to: u32) -> Result<bool, SiftError> {
        if to == FLOAT4OID || to == FLOAT8OID {
            return self.convert(sh, col, JbVal::Numeric(num));
        }
        let (i, err_flag) = sift_r3_recheck_numeric_int8(num);
        let out_of_range =
            err_flag || (to == INT4OID && i != i64::from(i as i32)) || (to == INT2OID && i != i64::from(i as i16));
        if out_of_range {
            let tname = format_type_string(to)?;
            let msg = format!("{tname} out of range");
            self.save_error(ERRCODE_NUMERIC_OUT_OF_RANGE_TAG, &msg)?;
            return Ok(false);
        }
        let ty = self.spec().cols[col].ty;
        if ty == SIFT_SHRED_FLOAT4 || ty == SIFT_SHRED_FLOAT8 {
            sh.value_f64(i as f64)?;
        } else {
            sh.value_i64(i)?;
        }
        Ok(true)
    }

    fn recheck_leaf(&mut self, sh: &mut CSiftShred, v: JbVal<'_>, col: usize) -> Result<bool, SiftError> {
        let mode = self.col_mode(col);
        let ty = self.spec().cols[col].ty;
        if mode == SRC_JSONCAST {
            let to = leaf_type(ty);
            if let JbVal::Numeric(num) = v {
                return self.cast_number(sh, col, num, to);
            }
            // SAFETY: reads PG version constant `SIFT_JSON_NULL_CAST_RAISES`.
            let null_raises = unsafe { sift_r3_recheck_json_null_cast_raises() };
            let is_null = matches!(v, JbVal::Null);
            if !is_null || null_raises {
                self.cast_error(v, to)?;
                if is_null {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if mode != SRC_TEXTIO || matches!(v, JbVal::Null) {
            return Ok(false);
        }
        self.convert(sh, col, v)
    }

    pub(crate) fn value(&mut self, sh: &mut CSiftShred, v: JbVal<'_>) -> Result<bool, SiftError> {
        let (arr, obj) = match v {
            JbVal::Binary(cont) => (cont.is_array(), !cont.is_array()),
            _ => (false, false),
        };
        match sh.target() {
            ShredTarget::Leaf(col) => self.recheck_leaf(sh, v, col),
            ShredTarget::Object(_) => {
                if sh.at_root() && (arr || !obj) {
                    return Ok(true);
                }
                if !arr {
                    return Ok(false);
                }
                sh.null()?;
                Ok(true)
            }
            ShredTarget::Elem(grp) => {
                if obj {
                    return Ok(false);
                }
                if self.grp_mode(grp) == SRG_RECORDSET {
                    self.save_error(
                        ERRCODE_INVALID_PARAM_TAG,
                        "argument of jsonb_to_recordset must be an array of objects",
                    )?;
                    self.poison_grp = grp as c_int;
                }
                sh.null()?;
                Ok(true)
            }
            ShredTarget::List(grp) => {
                if arr || self.grp_mode(grp) != SRG_RECORDSET {
                    return Ok(false);
                }
                self.save_error(ERRCODE_INVALID_PARAM_TAG, "cannot call jsonb_to_recordset on a non-array")?;
                if !matches!(v, JbVal::Null) {
                    return Ok(false);
                }
                sh.bool_val(false)?;
                Ok(true)
            }
            ShredTarget::None => Ok(false),
        }
    }

    pub(crate) fn settle(&mut self, sh: &mut CSiftShred) {
        if self.poison_grp >= 0 {
            sh.poison();
            self.poison_grp = -1;
        }
    }
}
