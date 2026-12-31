pub(super) use crate::am::index_options::SIFT_COL_PRESENT_NULLABLE;
use crate::host::sys::sift_col_numeric_key_exact;
use crate::leaves::values;
use crate::shred::abi::PayFn;
pub(super) use crate::shred::abi::{SIFT_SHRED_MAP, SIFT_SHRED_SKIP};
#[cfg(feature = "testing")]
pub use crate::shred::jsonb_values::sift_r3_recheck_init_fmgr;
pub use crate::shred::jsonb_values::{
    SiftFlip7JsonbShredRowFillArgs, col_shred_create_try, sift_flip7_jsonb_desc_attr_info,
    sift_flip7_jsonb_doc_group_info, sift_flip7_jsonb_doc_group_key, sift_flip7_jsonb_doc_pay,
    sift_flip7_jsonb_doc_slot, sift_flip7_jsonb_index_desc, sift_flip7_jsonb_present_mask,
    sift_flip7_jsonb_shred_ensure, sift_flip7_jsonb_shred_row_fill, sift_flip7_jsonb_shred_set_pay_fn,
    sift_flip7_jsonb_spec_col, sift_flip7_jsonb_spec_group, sift_flip7_jsonb_spec_parse, sift_r3_arr_iter_begin,
    sift_r3_arr_iter_end, sift_r3_arr_iter_next, sift_r3_int8_out, sift_r3_recheck_format_type,
    sift_r3_recheck_input_call_safe, sift_r3_recheck_json_null_cast_raises, sift_r3_recheck_save_error,
};
pub(crate) use crate::shred::jsonb_values::{sift_r3_recheck_numeric_int8, sift_r3_recheck_value_text};
use crate::shred::pg::{CR3JsonbVal, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub(super) use sift_col_api::shred_host_records::{
    JB_CMASK, JB_FARRAY, JB_FOBJECT, JB_FSCALAR, JENTRY_HAS_OFF, JENTRY_ISBOOL_FALSE, JENTRY_ISBOOL_TRUE,
    JENTRY_ISCONTAINER, JENTRY_ISNULL, JENTRY_ISNUMERIC, JENTRY_ISSTRING, JENTRY_OFFLENMASK, JENTRY_TYPEMASK,
    SIFT_COL_PRESENT_NONE, SIFT_SHRED_RECHECK_BYTES, SIFT_SHRED_RECHECK_ELEMS,
};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::sys::pg::NumericData;
use sift_pg_core::c::sift_host_free;
use sift_pg_sys::pg::{
    JsonbValue as PgJbv, JsonbValue__bindgen_ty_1 as PgJbvVal, JsonbValue__bindgen_ty_1__bindgen_ty_1 as PgJbvStr,
    JsonbValue__bindgen_ty_1__bindgen_ty_4 as PgJbvBin, jbvType,
};
unsafe extern "C" {
    pub fn sift_shred_pay_jsonb(ev: *const c_void, len: *mut u32) -> *const c_char;
}

/// Drops a `palloc`'d host buffer when it leaves scope.
#[derive(Debug)]
pub(super) struct HostFree<T>(pub(super) *mut T);

impl<T> Drop for HostFree<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by PostgreSQL (`palloc`).
            unsafe { sift_host_free(self.0) };
        }
    }
}

/// Validated zero-copy reference to a PostgreSQL `Numeric` varlena inside a detoasted `Jsonb`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct JbNumeric<'a>(&'a [u8]);

impl<'a> JbNumeric<'a> {
    #[inline]
    pub(crate) fn as_ptr(self) -> *const NumericData {
        self.0.as_ptr().cast()
    }

    pub(crate) fn scale(self) -> Result<c_int, SiftError> {
        let Some(&b0) = self.0.first() else {
            return Err(SiftError::corrupt_data("empty jsonb numeric"));
        };
        let payload = if (b0 & 1) != 0 && b0 != 1 {
            self.0.get(1..)
        } else if (b0 & 3) == 0 {
            self.0.get(4..)
        } else {
            None
        };
        if let Some(p) = payload
            && p.len() >= 2
        {
            let hdr = u16::from_le_bytes([p[0], p[1]]);
            let sb = hdr & 0xC000;
            if sb == 0x8000 {
                return Ok(i32::from((hdr & 0x1F80) >> 7));
            }
            if sb != 0xC000 {
                return Ok(i32::from(hdr & 0x3FFF));
            }
        }
        // SAFETY: `self.0` was sliced from a validated detoasted PostgreSQL JSONB container.
        let res =
            host_out(0i64, |o, eb| unsafe { values::sift_cm_numeric_scale(self.as_ptr().cast_mut().cast(), o, eb) })?;
        Ok(res as c_int)
    }

    #[inline]
    pub(crate) fn exact_i64(self, scale: c_int) -> Option<i64> {
        let mut v = 0i64;
        // SAFETY: `self.0` is an aligned PostgreSQL Numeric varlena from a detoasted JSONB.
        unsafe { sift_col_numeric_key_exact(scale, self.as_ptr() as usize, &mut v) }.then_some(v)
    }

    pub(crate) fn to_f64(self) -> Result<f64, SiftError> {
        // SAFETY: `self.0` is a valid detoasted PostgreSQL Numeric varlena.
        host_out(0.0f64, |o, eb| unsafe { sift_r3_numeric_float8(self.as_ptr(), o, eb) })
    }

    pub(crate) fn to_pg_cstr(self) -> Result<*mut c_char, SiftError> {
        // SAFETY: `self.0` is a valid detoasted PostgreSQL Numeric varlena.
        host_out(ptr::null_mut(), |o, eb| unsafe { sift_r3_numeric_out(self.as_ptr(), o, eb) })
    }

    pub(crate) fn with_text<R>(self, f: impl FnOnce(&[u8]) -> R) -> Result<R, SiftError> {
        let raw = HostFree(self.to_pg_cstr()?);
        // SAFETY: `numeric_out` returns a NUL-terminated C string until `raw` drops.
        Ok(f(unsafe { sift_pg_base::cstr::cstr_bytes(raw.0) }))
    }
}

/// Zero-copy value decoded from a PostgreSQL `JsonbContainer`.
#[derive(Copy, Clone, Debug)]
pub(crate) enum JbVal<'a> {
    Null,
    Bool(bool),
    String(&'a [u8]),
    Numeric(JbNumeric<'a>),
    Binary(JbContainer<'a>),
}

impl<'a> JbVal<'a> {
    #[inline]
    pub(crate) fn to_pg_jbv(self) -> PgJbv {
        match self {
            Self::Null => PgJbv { type_: jbvType(JBV_NULL as u32), val: PgJbvVal { boolean: false } },
            Self::Bool(boolean) => PgJbv { type_: jbvType(JBV_BOOL as u32), val: PgJbvVal { boolean } },
            Self::String(s) => PgJbv {
                type_: jbvType(JBV_STRING as u32),
                val: PgJbvVal { string: PgJbvStr { len: s.len() as c_int, val: s.as_ptr().cast_mut().cast() } },
            },
            Self::Numeric(n) => {
                PgJbv { type_: jbvType(JBV_NUMERIC as u32), val: PgJbvVal { numeric: n.as_ptr().cast_mut().cast() } }
            }
            Self::Binary(c) => PgJbv {
                type_: jbvType(JBV_BINARY as u32),
                val: PgJbvVal {
                    binary: PgJbvBin {
                        len: c.as_bytes().len() as c_int,
                        data: c.as_bytes().as_ptr().cast_mut().cast(),
                    },
                },
            },
        }
    }

    #[inline]
    pub(crate) fn to_cr3(self) -> CR3JsonbVal {
        match self {
            Self::Null => CR3JsonbVal { ty: JBV_NULL, boolean: false, ptr: ptr::null(), len: 0 },
            Self::Bool(boolean) => CR3JsonbVal { ty: JBV_BOOL, boolean, ptr: ptr::null(), len: 0 },
            Self::String(s) => {
                CR3JsonbVal { ty: JBV_STRING, boolean: false, ptr: s.as_ptr().cast(), len: s.len() as c_int }
            }
            Self::Numeric(n) => CR3JsonbVal { ty: JBV_NUMERIC, boolean: false, ptr: n.as_ptr().cast(), len: 0 },
            Self::Binary(c) => CR3JsonbVal {
                ty: JBV_BINARY,
                boolean: false,
                ptr: c.as_bytes().as_ptr().cast(),
                len: c.as_bytes().len() as c_int,
            },
        }
    }
}

/// Validated zero-copy view over a detoasted PostgreSQL `JsonbContainer`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct JbContainer<'a> {
    bytes: &'a [u8],
    header: u32,
    count: usize,
    data_base: usize,
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

#[inline]
fn advance_off(off: usize, je: u32) -> Result<usize, SiftError> {
    let field = (je & JENTRY_OFFLENMASK) as usize;
    if (je & JENTRY_HAS_OFF) != 0 {
        (field >= off).then_some(field).ok_or_else(|| SiftError::corrupt_data("corrupt jsonb offset"))
    } else {
        off.checked_add(field).ok_or_else(|| SiftError::corrupt_data("jsonb offset overflow"))
    }
}

impl<'a> JbContainer<'a> {
    /// # Safety
    /// `jb` must point to a valid detoasted 4-byte-header PostgreSQL `Jsonb` varlena for `'a`.
    pub(crate) unsafe fn from_pg_jsonb(jb: *const c_void) -> Result<Self, SiftError> {
        if jb.is_null() {
            return Err(SiftError::invalid("null jsonb pointer"));
        }
        // SAFETY: caller guarantees `jb` is a valid 4-byte-header detoasted PostgreSQL `Jsonb` for `'a`.
        let body = unsafe {
            let hdr = opt_slice(jb.cast::<u8>(), 4);
            let varsize = (u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) >> 2) as usize;
            if varsize < 8 {
                return Err(SiftError::corrupt_data("truncated jsonb varlena"));
            }
            &opt_slice(jb.cast::<u8>(), varsize)[4..]
        };
        Self::parse(body)
    }

    fn parse(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let header = read_u32_le(bytes, 0).ok_or_else(|| SiftError::corrupt_data("truncated jsonb container"))?;
        let (is_obj, is_arr, count) =
            ((header & JB_FOBJECT) != 0, (header & JB_FARRAY) != 0, (header & JB_CMASK) as usize);
        if is_obj == is_arr {
            return Err(SiftError::corrupt_data("invalid jsonb container flags"));
        }
        let nentries = if is_obj { count.checked_mul(2) } else { Some(count) };
        let data_base = nentries
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| n.checked_add(4))
            .filter(|&b| b <= bytes.len())
            .ok_or_else(|| SiftError::corrupt_data("truncated jsonb container"))?;
        Ok(Self { bytes, header, count, data_base })
    }

    #[inline]
    pub(crate) const fn as_bytes(self) -> &'a [u8] {
        self.bytes
    }
    #[inline]
    pub(crate) const fn len(self) -> usize {
        self.count
    }
    #[inline]
    pub(crate) const fn is_array(self) -> bool {
        (self.header & JB_FARRAY) != 0
    }
    #[inline]
    pub(crate) const fn is_object(self) -> bool {
        (self.header & JB_FOBJECT) != 0
    }
    #[inline]
    pub(crate) const fn is_scalar(self) -> bool {
        (self.header & JB_FSCALAR) != 0
    }

    #[inline]
    fn jentry(self, idx: usize) -> Result<u32, SiftError> {
        read_u32_le(self.bytes, 4 + idx * 4).ok_or_else(|| SiftError::corrupt_data("truncated jsonb jentry"))
    }

    fn start_off(self, idx: usize) -> Result<usize, SiftError> {
        let mut off = 0usize;
        for i in (0..idx).rev() {
            let je = self.jentry(i)?;
            off = off
                .checked_add((je & JENTRY_OFFLENMASK) as usize)
                .ok_or_else(|| SiftError::corrupt_data("jsonb offset"))?;
            if (je & JENTRY_HAS_OFF) != 0 {
                break;
            }
        }
        Ok(off)
    }

    fn decode(self, je: u32, start: usize, end: usize) -> Result<JbVal<'a>, SiftError> {
        let slice = self
            .bytes
            .get(self.data_base + start..self.data_base + end)
            .ok_or_else(|| SiftError::corrupt_data("jsonb entry out of bounds"))?;
        match je & JENTRY_TYPEMASK {
            JENTRY_ISNULL => Ok(JbVal::Null),
            JENTRY_ISBOOL_FALSE => Ok(JbVal::Bool(false)),
            JENTRY_ISBOOL_TRUE => Ok(JbVal::Bool(true)),
            JENTRY_ISSTRING => Ok(JbVal::String(slice)),
            JENTRY_ISNUMERIC | JENTRY_ISCONTAINER => {
                let pad = ((self.data_base + start + 3) & !3) - (self.data_base + start);
                let aligned = slice.get(pad..).ok_or_else(|| SiftError::corrupt_data("jsonb aligned entry"))?;
                if (je & JENTRY_TYPEMASK) == JENTRY_ISNUMERIC {
                    Ok(JbVal::Numeric(JbNumeric(aligned)))
                } else {
                    Ok(JbVal::Binary(Self::parse(aligned)?))
                }
            }
            _ => Err(SiftError::corrupt_data("unknown jsonb entry tag")),
        }
    }

    pub(crate) fn extract_scalar(self) -> Result<JbVal<'a>, SiftError> {
        if !self.is_scalar() || self.count != 1 {
            return Err(SiftError::corrupt_data("expected scalar jsonb"));
        }
        let je = self.jentry(0)?;
        self.decode(je, 0, advance_off(0, je)?)
    }

    pub(crate) fn get_key(self, key: &[u8]) -> Result<Option<JbVal<'a>>, SiftError> {
        if !self.is_object() || self.count == 0 {
            return Ok(None);
        }
        let found = sift_host::sort::try_binary_search_u64(0, self.count as u64, |mid| {
            let idx = mid as usize;
            let (je, start) = (self.jentry(idx)?, self.start_off(idx)?);
            let k = self
                .bytes
                .get(self.data_base + start..self.data_base + advance_off(start, je)?)
                .ok_or_else(|| SiftError::corrupt_data("jsonb key out of bounds"))?;
            Ok(k.len().cmp(&key.len()).then_with(|| k.cmp(key)))
        })?;
        let Ok(mid) = found else { return Ok(None) };
        let vidx = self.count + mid as usize;
        let (vje, vstart) = (self.jentry(vidx)?, self.start_off(vidx)?);
        self.decode(vje, vstart, advance_off(vstart, vje)?).map(Some)
    }

    pub(crate) fn object_iter(self) -> Result<JbObjectIter<'a>, SiftError> {
        let count = if self.is_object() { self.count } else { 0 };
        let val_off = if count > 0 { self.start_off(count)? } else { 0 };
        Ok(JbObjectIter { cont: self, idx: 0, count, key_off: 0, val_off })
    }

    pub(crate) fn array_iter(self) -> JbArrayIter<'a> {
        JbArrayIter { cont: self, idx: 0, count: if self.is_array() { self.count } else { 0 }, off: 0 }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct JbObjectIter<'a> {
    cont: JbContainer<'a>,
    idx: usize,
    count: usize,
    key_off: usize,
    val_off: usize,
}

impl<'a> Iterator for JbObjectIter<'a> {
    type Item = Result<(&'a [u8], JbVal<'a>), SiftError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.count {
            return None;
        }
        let i = self.idx;
        self.idx += 1;
        let step = (|| {
            let (kje, kstart) = (self.cont.jentry(i)?, self.key_off);
            self.key_off = advance_off(kstart, kje)?;
            let key = self
                .cont
                .bytes
                .get(self.cont.data_base + kstart..self.cont.data_base + self.key_off)
                .ok_or_else(|| SiftError::corrupt_data("jsonb key out of bounds"))?;
            let (vje, vstart) = (self.cont.jentry(self.count + i)?, self.val_off);
            self.val_off = advance_off(vstart, vje)?;
            Ok((key, self.cont.decode(vje, vstart, self.val_off)?))
        })();
        if step.is_err() {
            self.idx = self.count;
        }
        Some(step)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct JbArrayIter<'a> {
    cont: JbContainer<'a>,
    idx: usize,
    count: usize,
    off: usize,
}

impl<'a> Iterator for JbArrayIter<'a> {
    type Item = Result<JbVal<'a>, SiftError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.count {
            return None;
        }
        let i = self.idx;
        self.idx += 1;
        let step = (|| {
            let (je, start) = (self.cont.jentry(i)?, self.off);
            self.off = advance_off(start, je)?;
            self.cont.decode(je, start, self.off)
        })();
        if step.is_err() {
            self.idx = self.count;
        }
        Some(step)
    }
}

pub unsafe fn sift_r3_shred_ctx_create(
    parent: *mut HostMemCtx,
    _name: *const c_char,
    cached: bool,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: `parent` is null or a valid PostgreSQL `MemoryContext`.
    host_out(ptr::null_mut(), |o, eb| unsafe { values::sift_cm_shred_ctx_create(small, parent.cast(), cached, o, eb) })
        .map(|p| p.cast())
}
pub unsafe fn sift_r3_shred_ctx_delete(cx: *mut HostMemCtx) {
    unsafe { sift_pg_base::pg::mcxt::pg_mcxt_delete(cx) };
}
pub unsafe fn sift_r3_memctx_reset(cx: *mut HostMemCtx) {
    unsafe { sift_pg_base::pg::mcxt::pg_mcxt_reset(cx) };
}
pub unsafe fn sift_r3_shred_call_pay_fn(pay_fn: PayFn, ev: *const c_void) -> Result<(*const c_char, u32), SiftError> {
    sift_pg_base::pg::guard(|| {
        let mut len = 0u32;
        // SAFETY: caller guarantees `pay_fn` is callable with `ev` inside a PG guard.
        (unsafe { pay_fn(ev, &mut len) }, len)
    })
    .map_err(Into::into)
}
#[inline]
pub fn sift_r3_check_stack_depth() -> Result<(), SiftError> {
    // SAFETY: `check_stack_depth` is safe to invoke on the backend thread inside a PG guard.
    sift_pg_base::pg::guard(|| unsafe { sift_pg_base::pg::externs::check_stack_depth() }).map_err(Into::into)
}
sift_pg_base::pg_status! {
    pub fn sift_r3_numeric_float8(num: *const NumericData, out: *mut f64);
    pub fn sift_r3_numeric_out(num: *const NumericData, out: *mut *mut c_char);
}
unsafe extern "C" {
    pub fn sift_r3_shred_limit(which: c_int, def: u32) -> u32;
}
