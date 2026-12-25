//! Live C-ABI cutover for `src/col/shred/pg.c` (PostgreSQL JSONB & array driver).
//!
//! Orchestrates JSONB container walking, wide-object key lookup, numeric fast-float
//! conversion, and native PostgreSQL array shredding in Rust; all PostgreSQL
//! iterator/Numeric/Array API calls go through `SIFT_HOST_TRY`-guarded hooks in
//! `src/col/shred/r3_shred_pg.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::dec::f8_exact_int;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::ffi_guard;
use crate::flip7_core_root::col_types::sift_col_numeric_key_exact;
use crate::r3_col_ffi::shred_abi::{
    CSiftShred, SIFT_SHRED_ASTEXT, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_INT2,
    SIFT_SHRED_INT8, SIFT_SHRED_SKIP, SIFT_SHRED_STOP, SIFT_SHRED_T_LEAF,
};
use crate::r3_col_ffi::shred_core::{
    shred_begin_impl, shred_bool_impl, shred_enter_impl, shred_finish_impl, shred_key_impl,
    shred_null_impl, shred_number_i64_impl, shred_number_impl, shred_number_range_impl,
    shred_string_impl, shred_value_f64_impl,
};
use crate::r3_col_ffi::shred_exports::{
    sift_shred_full, sift_shred_leave, sift_shred_object_key, sift_shred_object_keys,
    sift_shred_target,
};
use crate::r3_col_ffi::shred_recheck::{
    CSiftShredRecheck, recheck_settle_impl, recheck_value_impl,
};

const LOOKUP_RATIO: u32 = 3;

pub(crate) const JBV_NULL: c_int = 0;
pub(crate) const JBV_STRING: c_int = 1;
pub(crate) const JBV_NUMERIC: c_int = 2;
pub(crate) const JBV_BOOL: c_int = 3;
pub(crate) const JBV_BINARY: c_int = 0x12;

/// Decoded view of a PostgreSQL `JsonbValue` returned by C hooks.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3JsonbVal {
    pub ty: c_int,
    pub boolean: bool,
    pub ptr: *const c_void,
    pub len: c_int,
}

/// Decoded view of a PostgreSQL native array element returned by C hooks.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3ArrElem {
    pub isnull: bool,
    pub is_int: bool,
    pub ival: i64,
    pub str_ptr: *const c_char,
    pub str_len: c_int,
    pub str_free_ptr: *mut c_void,
}

unsafe extern "C" {
    pub(crate) fn sift_r3_check_stack_depth(err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_r3_jb_root_info(
        jb: *const c_void,
        is_scalar: *mut bool,
        cont_out: *mut *const c_void,
        cont_len_out: *mut c_int,
    );
    pub(crate) fn sift_r3_jb_container_size(c: *const c_void) -> u32;
    pub(crate) fn sift_r3_jb_container_is_array(c: *const c_void) -> bool;
    fn sift_r3_jb_get_key(
        c: *const c_void,
        key: *const c_char,
        len: c_int,
        jbv_buf: *mut c_void,
        out: *mut CR3JsonbVal,
        found_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_jb_iter_init(
        c: *const c_void,
        it_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_jb_iter_next(
        it_io: *mut *mut c_void,
        jbv_buf: *mut c_void,
        out: *mut CR3JsonbVal,
        tok_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_jb_iter_free(it: *mut c_void);
    fn sift_r3_numeric_scale(
        num: *const c_void,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_numeric_float8(
        num: *const c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_numeric_out(
        num: *const c_void,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_int8_out(v: i64, out: *mut *mut c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_arr_iter_begin(
        arr: *const c_void,
        elem_oid_out: *mut u32,
        it_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_arr_iter_next(
        it: *mut c_void,
        elem_oid: u32,
        out: *mut CR3ArrElem,
        has_next_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_arr_iter_end(it: *mut c_void);
}

const WJB_KEY: c_int = 1;
const WJB_ELEM: c_int = 3;
/// Generous aligned scratch space for a PostgreSQL `JsonbValue` (actual sizeof is 24 bytes).
const JBV_SCRATCH_WORDS: usize = 8;

#[inline]
fn check_interrupts() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS()` in `SIFT_HOST_TRY`.
    let st = unsafe { sift_host_check_interrupts(&mut eb) };
    if st.is_ok() {
        Ok(())
    } else {
        Err(SiftError::from_err_buf(st, &eb))
    }
}

fn numeric_fast_float(num: *const c_void, scale: c_int, f4: bool) -> Option<f64> {
    const POWERS: [f64; 16] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    if scale < 0 || scale > if f4 { 10 } else { 15 } {
        return None;
    }
    let mut v = 0i64;
    // SAFETY: `num` is a valid PG `Numeric` pointer (`NumericGetDatum(num) == num as usize`).
    if !unsafe { sift_col_numeric_key_exact(scale, num as usize, &mut v) } {
        return None;
    }
    if f4 {
        if !(-16_777_216..=16_777_216).contains(&v) {
            return None;
        }
        Some(f64::from((v as f32) / (POWERS[scale as usize] as f32)))
    } else {
        if !(-1_000_000_000_000_000..=1_000_000_000_000_000).contains(&v) {
            return None;
        }
        Some((v as f64) / POWERS[scale as usize])
    }
}

unsafe fn walk_number(sh: *mut CSiftShred, num: *const c_void) -> Result<(), SiftError> {
    let mut col = 0;
    // SAFETY: `sh` is valid.
    if unsafe { sift_shred_target(sh, &mut col) } != SIFT_SHRED_T_LEAF {
        // SAFETY: `sh` is valid.
        return unsafe { shred_number_impl(sh, ptr::null(), 0) };
    }
    // SAFETY: `col` is a valid column index from `sift_shred_target`.
    let ty = unsafe { (*(*(*sh).spec).cols.add(col as usize)).ty };
    let scale = if (SIFT_SHRED_INT2..=SIFT_SHRED_FLOAT8).contains(&ty) {
        let mut sc = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_numeric_scale` wraps `DirectFunctionCall1(numeric_scale, ...)`.
            unsafe { sift_r3_numeric_scale(num, &mut sc, eb) }
        })?;
        sc
    } else {
        0
    };
    let datum = num as usize;
    if (SIFT_SHRED_INT2..=SIFT_SHRED_INT8).contains(&ty) {
        let mut i = 0i64;
        if scale != 0 {
            // SAFETY: `sh` is valid.
            unsafe { shred_number_impl(sh, ptr::null(), 0) }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        } else if !unsafe { sift_col_numeric_key_exact(0, datum, &mut i) } {
            // SAFETY: `sh` is valid.
            unsafe { shred_number_range_impl(sh) }
        } else {
            // SAFETY: `sh` is valid.
            unsafe { shred_number_i64_impl(sh, i) }
        }
    } else if (ty == SIFT_SHRED_FLOAT4 || ty == SIFT_SHRED_FLOAT8)
        && let Some(f) = numeric_fast_float(num, scale, ty == SIFT_SHRED_FLOAT4)
    {
        // SAFETY: `sh` is valid.
        unsafe { shred_value_f64_impl(sh, f) }
    } else if ty == SIFT_SHRED_FLOAT8 {
        let mut f = 0.0f64;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_numeric_float8` wraps `numeric_float8_no_overflow`.
            unsafe { sift_r3_numeric_float8(num, &mut f, eb) }
        })?;
        let mut i = 0i64;
        if !f.is_finite()
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            || (f8_exact_int(f) && !unsafe { sift_col_numeric_key_exact(0, datum, &mut i) })
        {
            // SAFETY: `sh` is valid.
            unsafe { shred_number_range_impl(sh) }
        } else {
            // SAFETY: `sh` is valid.
            unsafe { shred_value_f64_impl(sh, if f == 0.0 { 0.0 } else { f }) }
        }
    } else if ty == SIFT_SHRED_FLOAT4 {
        let mut i = 0i64;
        // SAFETY: `datum` is a valid PG Numeric datum.
        if unsafe { sift_col_numeric_key_exact(0, datum, &mut i) } {
            // SAFETY: `sh` is valid.
            unsafe { shred_value_f64_impl(sh, f64::from(i as f32)) }
        } else {
            // SAFETY: `sh` and `num` are valid.
            unsafe { walk_number_text(sh, num) }
        }
    } else if ty == SIFT_SHRED_ASTEXT {
        // SAFETY: `sh` and `num` are valid.
        unsafe { walk_number_text(sh, num) }
    } else {
        // SAFETY: `sh` is valid.
        unsafe { shred_number_impl(sh, ptr::null(), 0) }
    }
}

unsafe fn walk_number_text(sh: *mut CSiftShred, num: *const c_void) -> Result<(), SiftError> {
    let mut text: *mut c_char = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_numeric_out` wraps `numeric_out`.
        unsafe { sift_r3_numeric_out(num, &mut text, eb) }
    })?;
    // SAFETY: `text` is a NUL-terminated palloc'd C string.
    let len = unsafe { CStr::from_ptr(text).to_bytes().len() as c_int };
    // SAFETY: `sh` and `text` are valid.
    let res = unsafe { shred_number_impl(sh, text, len) };
    // SAFETY: `text` was palloc'd by `numeric_out`.
    unsafe { sift_host_free(text.cast()) };
    res
}

unsafe fn lookup_members(
    sh: *mut CSiftShred,
    c: *const c_void,
    nkeys: c_int,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    let mut jbv_buf = [0u64; JBV_SCRATCH_WORDS];
    for i in 0..nkeys {
        check_interrupts()?;
        let mut len = 0;
        // SAFETY: `i < nkeys` in current object frame.
        let key = unsafe { sift_shred_object_key(sh, i, &mut len) };
        let mut val = CR3JsonbVal {
            ty: 0,
            boolean: false,
            ptr: ptr::null(),
            len: 0,
        };
        let mut found = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `jbv_buf` has 64 bytes of aligned scratch for `JsonbValue`.
            unsafe {
                sift_r3_jb_get_key(
                    c,
                    key,
                    len,
                    jbv_buf.as_mut_ptr().cast(),
                    &mut val,
                    &mut found,
                    eb,
                )
            }
        })?;
        if !found {
            continue;
        }
        // SAFETY: `sh` and `key[..len]` are valid.
        unsafe { shred_key_impl(sh, key, len)? };
        // SAFETY: `jbv_buf` holds the matching `JsonbValue`.
        unsafe { walk_value(sh, jbv_buf.as_ptr().cast(), &val, rc)? };
    }
    Ok(())
}

struct JbIterGuard(*mut c_void);

impl JbIterGuard {
    fn open(c: *const c_void) -> Result<Self, SiftError> {
        let mut it: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: initializes `JsonbIterator` for container `c`.
            unsafe { sift_r3_jb_iter_init(c, &mut it, eb) }
        })?;
        Ok(Self(it))
    }

    fn next(
        &mut self,
        buf: &mut [u64; JBV_SCRATCH_WORDS],
        val: &mut CR3JsonbVal,
    ) -> Result<c_int, SiftError> {
        let mut tok = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: advances `JsonbIterator` into caller scratch buffer.
            unsafe { sift_r3_jb_iter_next(&mut self.0, buf.as_mut_ptr().cast(), val, &mut tok, eb) }
        })?;
        Ok(tok)
    }

    fn disarm(&mut self) {
        self.0 = ptr::null_mut();
    }
}

impl Drop for JbIterGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees active `JsonbIterator` on error or early exit.
            unsafe { sift_r3_jb_iter_free(self.0) };
        }
    }
}

fn empty_jbv() -> CR3JsonbVal {
    CR3JsonbVal {
        ty: 0,
        boolean: false,
        ptr: ptr::null(),
        len: 0,
    }
}

unsafe fn walk_object(
    sh: *mut CSiftShred,
    c: *const c_void,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    // SAFETY: `sh` is inside an object/map frame; `c` is a valid `JsonbContainer`.
    let nkeys = unsafe { sift_shred_object_keys(sh) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let csize = unsafe { sift_r3_jb_container_size(c) };
    if nkeys > 0 && csize > LOOKUP_RATIO.saturating_mul(nkeys as u32) {
        // SAFETY: `sh`, `c`, `rc` are valid.
        return unsafe { lookup_members(sh, c, nkeys, rc) };
    }
    let mut it = JbIterGuard::open(c)?;
    let mut k_buf = [0u64; JBV_SCRATCH_WORDS];
    let mut v_buf = [0u64; JBV_SCRATCH_WORDS];
    let mut kv = empty_jbv();
    let mut vv = empty_jbv();
    let _ = it.next(&mut v_buf, &mut vv)?;
    loop {
        let tok = it.next(&mut k_buf, &mut kv)?;
        if tok != WJB_KEY {
            it.disarm();
            break;
        }
        check_interrupts()?;
        // SAFETY: `kv` holds key string pointer/len.
        let act = unsafe { shred_key_impl(sh, kv.ptr.cast(), kv.len) }?;
        let _ = it.next(&mut v_buf, &mut vv)?;
        if act == SIFT_SHRED_SKIP {
            continue;
        }
        // SAFETY: `v_buf` holds the current `JsonbValue`.
        unsafe { walk_value(sh, v_buf.as_ptr().cast(), &vv, rc) }?;
        if act == SIFT_SHRED_STOP {
            return Ok(());
        }
    }
    Ok(())
}

unsafe fn walk_array(
    sh: *mut CSiftShred,
    c: *const c_void,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    let mut it = JbIterGuard::open(c)?;
    let mut v_buf = [0u64; JBV_SCRATCH_WORDS];
    let mut vv = empty_jbv();
    let _ = it.next(&mut v_buf, &mut vv)?;
    loop {
        let tok = it.next(&mut v_buf, &mut vv)?;
        if tok != WJB_ELEM {
            it.disarm();
            break;
        }
        check_interrupts()?;
        // SAFETY: `v_buf` holds element `JsonbValue`.
        unsafe { walk_value(sh, v_buf.as_ptr().cast(), &vv, rc) }?;
        // SAFETY: `sh` is valid.
        if unsafe { sift_shred_full(sh) } {
            return Ok(());
        }
    }
    Ok(())
}

unsafe fn walk_plain(
    sh: *mut CSiftShred,
    v: &CR3JsonbVal,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    // SAFETY: dispatches by PG `JsonbValue.type`.
    unsafe {
        match v.ty {
            JBV_NULL => shred_null_impl(sh),
            JBV_BOOL => shred_bool_impl(sh, v.boolean),
            JBV_STRING => shred_string_impl(sh, v.ptr.cast(), v.len),
            JBV_NUMERIC => walk_number(sh, v.ptr),
            JBV_BINARY => {
                let is_array = sift_r3_jb_container_is_array(v.ptr);
                if !shred_enter_impl(sh, is_array)? {
                    return Ok(());
                }
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_r3_check_stack_depth(&mut eb);
                if !st.is_ok() {
                    sift_shred_leave(sh);
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                let res = if is_array {
                    walk_array(sh, v.ptr, rc)
                } else {
                    walk_object(sh, v.ptr, rc)
                };
                sift_shred_leave(sh);
                res
            }
            other => Err(SiftError::Invariant {
                msg: format!("sift shred: unexpected jsonb value type {other}"),
            }),
        }
    }
}

unsafe fn walk_value(
    sh: *mut CSiftShred,
    jbv_raw: *const c_void,
    v: &CR3JsonbVal,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid; `jbv_raw` points to the live `JsonbValue` on caller's stack.
    unsafe {
        (*sh).ev = jbv_raw;
        if rc.is_null() {
            walk_plain(sh, v, ptr::null_mut())
        } else {
            if !recheck_value_impl(sh, v, rc)? {
                walk_plain(sh, v, rc)?;
            }
            recheck_settle_impl(sh, rc);
            Ok(())
        }
    }
}

unsafe fn shred_value_rc_impl(
    sh: *mut CSiftShred,
    jb: *const c_void,
    rc: *mut CSiftShredRecheck,
) -> Result<(), SiftError> {
    let mut is_scalar = false;
    let mut cont: *const c_void = ptr::null();
    let mut cont_len = 0;
    // SAFETY: `jb` is a valid PG `Jsonb *`.
    unsafe { sift_r3_jb_root_info(jb, &mut is_scalar, &mut cont, &mut cont_len) };
    if is_scalar {
        let mut it = JbIterGuard::open(cont)?;
        let mut v_buf = [0u64; JBV_SCRATCH_WORDS];
        let mut vv = empty_jbv();
        let _ = it.next(&mut v_buf, &mut vv)?;
        let _ = it.next(&mut v_buf, &mut vv)?;
        // SAFETY: walks the raw scalar value.
        unsafe { walk_value(sh, v_buf.as_ptr().cast(), &vv, rc) }?;
        let _ = it.next(&mut v_buf, &mut vv)?;
        it.disarm();
        return Ok(());
    }
    let mut jbv_buf = [0u64; JBV_SCRATCH_WORDS];
    // SAFETY: constructs a `jbvBinary` `JsonbValue` in `jbv_buf` via C helper when needed;
    // since `sift_shred_pay_jsonb` reads `JsonbValue` directly, populate via hook.
    let v = CR3JsonbVal {
        ty: JBV_BINARY,
        boolean: false,
        ptr: cont,
        len: cont_len,
    };
    unsafe extern "C" {
        fn sift_r3_jb_init_binary_val(jbv_buf: *mut c_void, c: *const c_void, len: c_int);
    }
    // SAFETY: `jbv_buf` has 64 bytes of aligned scratch for `JsonbValue`.
    unsafe {
        sift_r3_jb_init_binary_val(jbv_buf.as_mut_ptr().cast(), cont, cont_len);
        walk_value(sh, jbv_buf.as_ptr().cast(), &v, rc)
    }
}

/// # Safety
/// `sh` valid; `jb` valid PG `Jsonb *`; `rc` null or valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_value_rc(
    sh: *mut CSiftShred,
    jb: *const c_void,
    rc: *mut CSiftShredRecheck,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        unsafe { shred_value_rc_impl(sh, jb, rc) }
    })
}

/// # Safety
/// `sh` valid; `jb` valid PG `Jsonb *`; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_jsonb(
    sh: *mut CSiftShred,
    jb: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh` and `jb`.
        unsafe {
            shred_begin_impl(sh)?;
            shred_value_rc_impl(sh, jb, ptr::null_mut())?;
            shred_finish_impl(sh)
        }
    })
}

/// # Safety
/// `sh` valid; `arr` valid PG `ArrayType *`; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_array(
    sh: *mut CSiftShred,
    arr: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: enters list frame in `sh`.
        if !unsafe { shred_enter_impl(sh, true)? } {
            return Ok(());
        }
        let mut elem_oid = 0u32;
        let mut it: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates PG `ArrayIterator`.
        let st = unsafe { sift_r3_arr_iter_begin(arr, &mut elem_oid, &mut it, &mut eb) };
        if !st.is_ok() {
            // SAFETY: leaves frame entered above.
            unsafe { sift_shred_leave(sh) };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: iterates array elements while `!sift_shred_full(sh)`.
            while !unsafe { sift_shred_full(sh) } {
                let mut elem = CR3ArrElem {
                    isnull: false,
                    is_int: false,
                    ival: 0,
                    str_ptr: ptr::null(),
                    str_len: 0,
                    str_free_ptr: ptr::null_mut(),
                };
                let mut has_next = false;
                // SAFETY: reads next array element via PG `array_iterate`.
                host_try(|eb| unsafe {
                    sift_r3_arr_iter_next(it, elem_oid, &mut elem, &mut has_next, eb)
                })?;
                if !has_next {
                    break;
                }
                check_interrupts()?;
                if elem.isnull {
                    // SAFETY: `sh` is valid.
                    unsafe { shred_null_impl(sh)? };
                } else if elem.is_int {
                    let mut col = 0;
                    // SAFETY: checks whether target leaf is `ASTEXT`.
                    let is_astext = unsafe {
                        sift_shred_target(sh, &mut col) == SIFT_SHRED_T_LEAF
                            && (*(*(*sh).spec).cols.add(col as usize)).ty == SIFT_SHRED_ASTEXT
                    };
                    if is_astext {
                        let mut text: *mut c_char = ptr::null_mut();
                        // SAFETY: formats `elem.ival` via `int8out`.
                        host_try(|eb| unsafe { sift_r3_int8_out(elem.ival, &mut text, eb) })?;
                        // SAFETY: `text` is a NUL-terminated palloc'd string.
                        let len = unsafe { CStr::from_ptr(text).to_bytes().len() as c_int };
                        // SAFETY: shreds formatted number and frees `text`.
                        let r = unsafe { shred_number_impl(sh, text, len) };
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        unsafe { sift_host_free(text.cast()) };
                        r?;
                    } else {
                        // SAFETY: `sh` is valid.
                        unsafe { shred_number_i64_impl(sh, elem.ival)? };
                    }
                } else {
                    // SAFETY: `elem.str_ptr[..elem.str_len]` is readable; free detoasted `text *` if owned.
                    let r = unsafe { shred_string_impl(sh, elem.str_ptr, elem.str_len) };
                    if !elem.str_free_ptr.is_null() {
                        // SAFETY: detoasted `text *` returned by `DatumGetTextPP`.
                        unsafe { sift_host_free(elem.str_free_ptr) };
                    }
                    r?;
                }
            }
            Ok(())
        })();
        // SAFETY: always frees array iterator and leaves frame.
        unsafe {
            sift_r3_arr_iter_end(it);
            sift_shred_leave(sh);
        }
        res
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_array_elem_ok(elem: u32) -> bool {
    matches!(elem, TEXTOID | VARCHAROID | INT2OID | INT4OID | INT8OID)
}
