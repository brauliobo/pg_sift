#[cfg(feature = "testing")]
use crate::c::sift_host_alloc;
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
    HostFree, JbNumeric, JbVal, sift_r3_memctx_reset, sift_r3_recheck_format_type, sift_r3_recheck_input_call_safe,
    sift_r3_recheck_json_null_cast_raises, sift_r3_recheck_numeric_int8, sift_r3_recheck_save_error,
    sift_r3_recheck_value_text,
};
use crate::views::ShredSpecView;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID};
#[cfg(feature = "testing")]
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};

const SRG_RECORDSET: u8 = 1;
const ERRCODE_INVALID_PARAM_TAG: c_int = 1;
const ERRCODE_NUMERIC_OUT_OF_RANGE_TAG: c_int = 2;

/// C-ABI mirror of `SiftShredRecheck` in `src/col/shred/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
    /// Exclusively borrows a [`CSiftShredRecheck`] from a nullable C pointer.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, initialized [`CSiftShredRecheck`] for `'a`.
    #[inline]
    pub unsafe fn from_raw_mut<'a>(ptr: *mut Self) -> Option<&'a mut Self> {
        // SAFETY: caller upholds pointer validity and exclusivity.
        unsafe { ptr.as_mut() }
    }

    #[cfg(feature = "testing")]
    pub unsafe fn create<'a>(mcxt: *mut HostMemCtx, spec: *const CSiftShredSpec) -> Result<&'a mut Self, SiftError> {
        // SAFETY: caller guarantees `mcxt` and `spec` are valid for `'a`.
        unsafe {
            let mut eb = SiftErrBuf::default();
            let rc_ptr =
                sift_host_alloc(mcxt, ptr::null_mut(), core::mem::size_of::<Self>(), 8, true, &mut eb).cast::<Self>();
            if rc_ptr.is_null() {
                return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
            }
            let sp = &*spec;
            let (ncols, ngroups) = (sp.ncols.max(1) as usize, sp.ngroups.max(1) as usize);
            let col = sift_host_alloc(mcxt, ptr::null_mut(), ncols, 1, true, &mut eb).cast::<u8>();
            if col.is_null() {
                return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
            }
            let grp = sift_host_alloc(mcxt, ptr::null_mut(), ngroups, 1, true, &mut eb).cast::<u8>();
            if grp.is_null() {
                return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
            }
            let mut err_cx = ptr::null_mut();
            let in_fns =
                host_out(ptr::null_mut(), |output, eb| sift_r3_recheck_init_fmgr(mcxt, spec, &mut err_cx, output, eb))?;
            *rc_ptr = Self { spec, col, grp, in_fns, err: ptr::null_mut(), poison_grp: 0, err_cx };
            Ok(&mut *rc_ptr)
        }
    }

    #[cfg(feature = "testing")]
    pub fn fill_col_modes(&mut self, mode: u8) {
        let ncols = self.spec().cols.len();
        // SAFETY: `self.col` was allocated with `ncols.max(1)` bytes.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.col, ncols) }.fill(mode);
    }

    #[inline]
    pub const fn error_data(&self) -> Option<*mut sift_abi::PgErrorData> {
        if self.err.is_null() { None } else { Some(self.err) }
    }

    pub fn begin(&mut self) {
        // SAFETY: `self.err_cx` is owned by this recheck state.
        unsafe { sift_r3_memctx_reset(self.err_cx) };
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
        let ngroups = self.spec().groups.len();
        // SAFETY: `self.grp` has `ngroups` entries.
        unsafe { opt_slice(self.grp, ngroups) }.get(grp).copied().unwrap_or(0)
    }

    fn keep_error(&mut self, edata: *mut sift_abi::PgErrorData) {
        if self.err.is_null() {
            self.err = edata;
        }
    }

    fn save_error(&mut self, code_tag: c_int, msg: &str) -> Result<(), SiftError> {
        let mut buf = Vec::with_capacity(msg.len() + 1);
        buf.extend_from_slice(msg.as_bytes());
        buf.push(0);
        // SAFETY: `self.err_cx` is valid and `buf` is NUL-terminated.
        let edata = host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_r3_recheck_save_error(self.err_cx, code_tag, buf.as_ptr().cast(), output, eb)
        })?;
        self.keep_error(edata);
        Ok(())
    }

    fn convert(&mut self, sh: &mut CSiftShred, col: usize, text: *mut c_char) -> Result<bool, SiftError> {
        let (ty, grp) = {
            let cd = &self.spec().cols[col];
            (cd.ty, cd.group)
        };
        let (mut ok, mut ival, mut fval) = (false, 0i64, 0.0f64);
        // SAFETY: `self.in_fns` has `ncols` entries, `self.err_cx` is valid, and `text` is a `palloc`'d C string consumed by the callee.
        let edata = host_out(ptr::null_mut(), |output, eb| unsafe {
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
        })?;
        if !ok {
            self.keep_error(edata);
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
            let text = num.to_pg_cstr()?;
            return self.convert(sh, col, text);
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
        let text = sift_r3_recheck_value_text(v)?;
        if !is_textual(ty) {
            return self.convert(sh, col, text);
        }
        let text = HostFree(text);
        // SAFETY: `text.0` is a valid NUL-terminated C string until `text` drops.
        let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(text.0) };
        sh.with_any_length(|sh| sh.string(bytes))?;
        Ok(true)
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
