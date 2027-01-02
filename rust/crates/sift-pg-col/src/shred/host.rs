pub(super) use crate::am::index_options::SIFT_COL_PRESENT_NULLABLE;
use crate::host::sys::sift_col_numeric_key_exact;
use crate::shred::abi::CSiftShred;
pub(super) use crate::shred::abi::{SIFT_SHRED_MAP, SIFT_SHRED_SKIP};
#[cfg(feature = "testing")]
pub use crate::shred::jsonb_values::sift_r3_recheck_init_fmgr;
pub(crate) use crate::shred::jsonb_values::sift_r3_recheck_numeric_int8;
pub use crate::shred::jsonb_values::{
    col_shred_create_try, sift_flip7_jsonb_desc_attr_info, sift_flip7_jsonb_index_desc, sift_flip7_jsonb_present_mask,
    sift_flip7_jsonb_shred_ensure, sift_flip7_jsonb_shred_row_fill, sift_flip7_jsonb_spec_parse,
    sift_r3_arr_iter_begin, sift_r3_arr_iter_end, sift_r3_arr_iter_next, sift_r3_int8_out, sift_r3_recheck_format_type,
    sift_r3_recheck_input_call_safe, sift_r3_recheck_json_null_cast_raises, sift_r3_recheck_save_error,
};
use crate::shred::pg::{CR3JsonbVal, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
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
use sift_shred::jsonb::{advance_offset, cmp_jsonb_key};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_pay_jsonb(ev: *const c_void, len: *mut u32) -> *const c_char {
    // SAFETY: `ev` is a valid `JsonbValue *` and `len` is writable.
    unsafe {
        let jb = sift_pg_sys::pg::JsonbValueToJsonb(ev.cast_mut().cast());
        *len = sift_pg_sys::pg::VARSIZE(jb.cast()) as u32;
        jb.cast()
    }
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
        Ok(crate::leaves::safe::numeric_scale(self)? as c_int)
    }

    #[inline]
    pub(crate) fn exact_i64(self, scale: c_int) -> Option<i64> {
        sift_col_numeric_key_exact(scale, self.as_ptr() as usize)
    }

    pub(crate) fn to_f64(self) -> Result<f64, SiftError> {
        crate::leaves::safe::numeric_float8(self)
    }

    pub(crate) fn with_text<R>(self, f: impl FnOnce(&[u8]) -> R) -> Result<R, SiftError> {
        // SAFETY: `numeric_out` returns a NUL-terminated C string valid until `raw` drops.
        unsafe {
            let raw = HostFree(host_out(ptr::null_mut(), |o, eb| sift_r3_numeric_out(self.as_ptr(), o, eb))?);
            Ok(f(sift_pg_base::cstr::cstr_bytes(raw.0)))
        }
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

impl<'a> JbContainer<'a> {
    /// # Safety
    /// `jb` must point to a valid detoasted 4-byte-header PostgreSQL `Jsonb` varlena for `'a`.
    pub(crate) fn from_pg_jsonb(
        jb: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Jsonb>>,
    ) -> Result<Self, SiftError> {
        let jb = jb.ok_or_else(|| SiftError::invalid("null jsonb pointer"))?.as_ptr();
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
        let trunc = || SiftError::corrupt_data("truncated jsonb header or table");
        let header = read_u32_le(bytes, 0).ok_or_else(trunc)?;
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
            .ok_or_else(trunc)?;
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
    fn entry_word(self, idx: usize) -> Result<u32, SiftError> {
        read_u32_le(self.bytes, 4 + idx * 4).ok_or_else(|| SiftError::corrupt_data("jsonb entry out of range"))
    }

    #[inline]
    fn key_slice(self, start: usize, end: usize) -> Result<&'a [u8], SiftError> {
        self.bytes
            .get(self.data_base + start..self.data_base + end)
            .ok_or_else(|| SiftError::corrupt_data("jsonb key slice out of bounds"))
    }

    fn start_off(self, idx: usize) -> Result<usize, SiftError> {
        let mut off = 0usize;
        for i in (0..idx).rev() {
            let je = self.entry_word(i)?;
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
        let je = self.entry_word(0)?;
        self.decode(je, 0, advance_offset(0, je)?)
    }

    pub(crate) fn get_key(self, key: &[u8]) -> Result<Option<JbVal<'a>>, SiftError> {
        if !self.is_object() || self.count == 0 {
            return Ok(None);
        }
        let found = sift_host::sort::try_binary_search_u64(0, self.count as u64, |mid| {
            let idx = mid as usize;
            let (je, start) = (self.entry_word(idx)?, self.start_off(idx)?);
            let k = self.key_slice(start, advance_offset(start, je)?)?;
            Ok(cmp_jsonb_key(k, key))
        })?;
        let Ok(mid) = found else { return Ok(None) };
        let vidx = self.count + mid as usize;
        let (vje, vstart) = (self.entry_word(vidx)?, self.start_off(vidx)?);
        self.decode(vje, vstart, advance_offset(vstart, vje)?).map(Some)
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
            let (kje, kstart) = (self.cont.entry_word(i)?, self.key_off);
            self.key_off = advance_offset(kstart, kje)?;
            let key = self.cont.key_slice(kstart, self.key_off)?;
            let (vje, vstart) = (self.cont.entry_word(self.count + i)?, self.val_off);
            self.val_off = advance_offset(vstart, vje)?;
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
            let (je, start) = (self.cont.entry_word(i)?, self.off);
            self.off = advance_offset(start, je)?;
            self.cont.decode(je, start, self.off)
        })();
        if step.is_err() {
            self.idx = self.count;
        }
        Some(step)
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub(super) struct PayloadEvent(core::ptr::NonNull<PgJbv>);

impl PayloadEvent {
    pub(super) fn payload(&self) -> Result<sift_pg_base::pg::PgSlice<'_, u8>, SiftError> {
        let mut len = 0;
        // JsonbValueToJsonb returns a fresh allocation in the current context.
        unsafe {
            let data = sift_pg_base::pg::guard(|| sift_shred_pay_jsonb(self.0.as_ptr().cast(), &mut len))?;
            sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast_mut().cast(), len as usize))
        }
        .ok_or_else(|| SiftError::invariant("null JSONB payload"))
    }
}
pub(super) struct EventGuard<'a> {
    pub(super) shred: &'a mut CSiftShred,
    previous: Option<PayloadEvent>,
    _value: &'a PgJbv,
}
impl<'a> EventGuard<'a> {
    /// The value and its backing bytes must remain live until all frames entered here have been popped.
    pub(super) fn enter(shred: &'a mut CSiftShred, value: &'a PgJbv) -> Self {
        let previous = shred.ev.replace(PayloadEvent(value.into()));
        Self { shred, previous, _value: value }
    }
}
impl Drop for EventGuard<'_> {
    fn drop(&mut self) {
        self.shred.ev = self.previous;
    }
}
#[inline]
pub fn sift_r3_check_stack_depth() -> Result<(), SiftError> {
    crate::leaves::safe::check_stack_depth()
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_numeric_float8(num: *const NumericData, out: *mut f64) => *out = f64::from_bits(sift_pg_sys::pg::DirectFunctionCall1Coll(Some(sift_pg_sys::pg::numeric_float8_no_overflow), 0, sift_pg_sys::pg::PointerGetDatum(num)) as u64);
    pub sift_r3_numeric_out(num: *const NumericData, out: *mut *mut c_char) => *out = sift_pg_sys::pg::DatumGetPointer(sift_pg_sys::pg::DirectFunctionCall1Coll(Some(sift_pg_sys::pg::numeric_out), 0, sift_pg_sys::pg::PointerGetDatum(num)));
}
sift_pg_base::pg_plain_fns! {
    pub sift_r3_shred_limit(which: c_int, def: u32) -> u32 => {
        let name = match which {
            0 => c"shred_elems",
            1 => c"shred_keys",
            3 => c"shred_spec_bytes",
            4 => c"shred_leaves",
            5 => c"shred_groups",
            6 => c"shred_steps",
            7 => c"shred_text",
            _ => c"shred_key_bytes",
        };
        sift_pg_base::c::sift_host_limit_get(name.as_ptr(), i64::from(def)) as u32
    };
}
