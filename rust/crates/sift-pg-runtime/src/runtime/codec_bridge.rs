//! Portable C-ABI FFI runtime for `src/col/codec/codec.h` and `sift_shred_spec_parse*`
//! (replaces `src/col/codec/ffi_bridge.c`), delegating directly to `f2_storage`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CStringInfoData;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_stringinfo_append};
use crate::codec_policy::SiftCcPolicy;
use crate::runtime::arena::{
    SIFT_ARENA_ALIGN, SIFT_ERR_CORRUPT, SIFT_ERR_INVALID_PARAM, SIFT_ERR_LIMIT, SIFT_ERR_RANGE,
    SIFT_ERR_UNSUPPORTED, arena_bump, arena_bump_zero, copy_cbytes, fill_arena_full, sift_alloc,
    sift_util_current_mcxt, sift_util_mcxt_register_cb, sift_util_raise, sift_util_scope_get,
    sift_util_scope_longjmp,
};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use sift_pg_f2_storage::storage::codec::blob::{
    CSiftCcScan, sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_encode_bits,
    sift_rs_cc_encode_strs, sift_rs_cc_strs_bytes,
};
use sift_pg_f2_storage::storage::codec::core::{
    CSiftCcInfo, sift_rs_cc_buf_free, sift_rs_cc_decode, sift_rs_cc_decode_f8,
    sift_rs_cc_decode_head, sift_rs_cc_decode_off32, sift_rs_cc_decode_range,
    sift_rs_cc_decode_sel, sift_rs_cc_decode_u32, sift_rs_cc_drop, sift_rs_cc_encode,
    sift_rs_cc_filter_live, sift_rs_cc_get, sift_rs_cc_kind, sift_rs_cc_max, sift_rs_cc_min,
    sift_rs_cc_nrows, sift_rs_cc_open, sift_rs_cc_order, sift_rs_cc_sum, sift_rs_cc_tag,
};

const CC_UPGRADE_HINT: &CStr = c"Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing).";
/// Opaque column-chunk handle (`struct SiftCc` in `col/codec/codec.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCc {
    pub(crate) rs: *mut c_void,
    pub(crate) lazy_blob: *const u8,
    pub(crate) lazy_len: usize,
    pub(crate) lazy_nrows: u32,
    registered: bool,
    pub(crate) arena_owned: bool,
    pub(crate) is_lazy: bool,
}

#[inline]
fn errbuf_msg_bytes(eb: &SiftErrBuf) -> &[u8] {
    if eb.msg[0] != 0 {
        &eb.msg
    } else {
        b"column chunk codec error\0"
    }
}

#[inline]
fn errbuf_hint_cstr(eb: &SiftErrBuf) -> &CStr {
    if eb.hint[0] != 0 {
        CStr::from_bytes_until_nul(&eb.hint).unwrap_or(CC_UPGRADE_HINT)
    } else {
        CC_UPGRADE_HINT
    }
}

#[inline]
pub(crate) unsafe fn fill_worker_err(dst: *mut CShmErr, st: SiftStatus, eb: &SiftErrBuf) {
    // SAFETY: caller passes a valid writable `SiftErr`.
    unsafe {
        ptr::write_bytes(dst, 0, 1);
        let (code, use_hint) = match st {
            SiftStatus::ErrUnsupported => (SIFT_ERR_UNSUPPORTED, true),
            SiftStatus::ErrLimit => (SIFT_ERR_LIMIT, true),
            SiftStatus::ErrInvalidParam => (SIFT_ERR_INVALID_PARAM, false),
            SiftStatus::ErrRange => (SIFT_ERR_RANGE, false),
            _ => (SIFT_ERR_CORRUPT, false),
        };
        (*dst).code = code;
        (*dst).hint = if use_hint {
            CC_UPGRADE_HINT.as_ptr()
        } else {
            ptr::null()
        };
        copy_cbytes(&mut (*dst).msg, errbuf_msg_bytes(eb));
    }
}

/// Raises a codec error either into the active `SiftScope` (`_longjmp`) or onto the backend.
/// Must only be called with ZERO live Rust `Drop` locals.
#[cold]
#[inline(never)]
unsafe fn cc_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    if !sc.is_null() {
        // SAFETY: populates `sc.err` and unwinds via `_longjmp` with zero live `Drop` locals.
        unsafe {
            fill_worker_err((*sc).err, st, eb);
            sift_util_scope_longjmp(sc);
        }
    }
    let mut out = SiftErrBuf::zeroed();
    let mapped = match st {
        SiftStatus::ErrUnsupported => {
            out.hint_len = copy_cbytes(&mut out.hint, errbuf_hint_cstr(eb).to_bytes());
            SiftStatus::ErrUnsupported
        }
        SiftStatus::ErrLimit => {
            out.hint_len = copy_cbytes(&mut out.hint, errbuf_hint_cstr(eb).to_bytes());
            SiftStatus::ErrLimit
        }
        SiftStatus::ErrInvalidParam => SiftStatus::ErrInvalidParam,
        SiftStatus::ErrRange => SiftStatus::ErrRange,
        _ => SiftStatus::ErrCorruptData,
    };
    out.status = mapped as u32;
    out.msg_len = copy_cbytes(&mut out.msg, errbuf_msg_bytes(eb));
    // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
    unsafe { sift_util_raise(ptr::null_mut(), mapped, &out) };
}

#[inline]
unsafe fn alloc_in_cx_or_raise(cx: *mut c_void, bytes: usize, zero: bool) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes, 0, zero, &mut eb) };
    if p.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        // SAFETY: zero live `Drop` locals.
        unsafe {
            sift_util_raise(
                ptr::null_mut(),
                if st.is_ok() { SiftStatus::ErrOom } else { st },
                &eb,
            )
        };
    }
    p
}

unsafe extern "C" fn cc_mcxt_reset_cb(arg: *mut c_void) {
    let c = arg.cast::<CSiftCc>();
    // SAFETY: `c` lives in the resetting memory context.
    unsafe {
        if !c.is_null() && !(*c).rs.is_null() {
            sift_rs_cc_drop((*c).rs);
            (*c).rs = ptr::null_mut();
        }
    }
}

/// Appends `src[..len]` to a `StringInfo`, using the active arena when scoped or
/// `sift_host_stringinfo_append` on the backend.
unsafe fn sb_append_try(
    out: *mut c_void,
    src: *const u8,
    len: usize,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if len == 0 {
        return Ok(());
    }
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    if sc.is_null() {
        // SAFETY: `sift_host_stringinfo_append` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
        let st = unsafe { sift_host_stringinfo_append(out, src, len, eb) };
        return if st.is_ok() { Ok(()) } else { Err(st) };
    }
    // SAFETY: arena-scoped `StringInfo` growth matching `src/core/par/portable.h`.
    unsafe {
        let s = &mut *out.cast::<CStringInfoData>();
        let cur_len = s.len as usize;
        let max_len = s.maxlen as usize;
        if cur_len + len >= max_len {
            let cap = (2 * max_len).max(cur_len + len + 1);
            let grown = arena_bump((*sc).arena, cap, SIFT_ARENA_ALIGN);
            if grown.is_null() {
                fill_arena_full((*sc).err, (*sc).arena, cap);
                sift_util_scope_longjmp(sc);
            }
            ptr::copy_nonoverlapping(s.data.cast::<u8>(), grown, cur_len + 1);
            s.data = grown.cast::<c_char>();
            s.maxlen = cap as i32;
        }
        ptr::copy_nonoverlapping(src, s.data.cast::<u8>().add(cur_len), len);
        s.len = (cur_len + len) as i32;
        *s.data.add(cur_len + len) = 0;
    }
    Ok(())
}

/// Shared encode -> append-to-StringInfo -> free-temp-buffer helper (zero live `Drop` on raise).
#[inline]
unsafe fn encode_and_append(
    out: *mut c_void,
    append_when: bool,
    encode_fn: impl FnOnce(*mut *mut u8, *mut usize, *mut usize, *mut SiftErrBuf) -> (SiftStatus, bool),
) -> bool {
    let mut ptr_out = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let (st, flag) = encode_fn(&mut ptr_out, &mut len, &mut cap, &mut eb);
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
    let app_res = if append_when && flag && len > 0 {
        // SAFETY: appends encoded bytes to `out` without longjmp on backend.
        unsafe { sb_append_try(out, ptr_out, len, &mut eb) }
    } else {
        Ok(())
    };
    // SAFETY: releases temporary Rust buffer unconditionally before any raise.
    unsafe { sift_rs_cc_buf_free(ptr_out, len, cap) };
    if let Err(app_st) = app_res {
        // SAFETY: zero live `Drop` locals.
        unsafe { sift_util_raise(ptr::null_mut(), app_st, &eb) };
    }
    flag
}

#[inline]
unsafe fn cc_acquire_try(
    c: *const c_void,
    eb: &mut SiftErrBuf,
) -> Result<(*mut c_void, bool), SiftStatus> {
    if c.is_null() {
        return Ok((ptr::null_mut(), false));
    }
    // SAFETY: `c` is a valid `CSiftCc`.
    let cr = unsafe { &*c.cast::<CSiftCc>() };
    if !cr.rs.is_null() {
        return Ok((cr.rs, false));
    }
    if !cr.is_lazy {
        return Ok((ptr::null_mut(), false));
    }
    let mut rs = ptr::null_mut();
    // SAFETY: `lazy_blob` outlives `c`.
    let st = unsafe {
        sift_rs_cc_open(
            cr.lazy_blob,
            cr.lazy_len,
            false,
            true,
            cr.lazy_nrows,
            &mut rs,
            eb,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok((rs, true))
}

#[inline]
unsafe fn cc_call_rs(c: *const c_void, f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: acquires (possibly ephemeral) Rust handle.
    let (rs, eph) = match unsafe { cc_acquire_try(c, &mut eb) } {
        Ok(pair) => pair,
        Err(st) => {
            // SAFETY: zero live `Drop` locals.
            unsafe { cc_raise(st, &eb) };
        }
    };
    let st = f(rs, &mut eb);
    if eph {
        // SAFETY: drops ephemeral handle before checking error.
        unsafe { sift_rs_cc_drop(rs) };
    }
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
}

#[inline]
unsafe fn cc_query_rs<T>(c: *const c_void, f: impl FnOnce(*const c_void) -> T) -> T {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: acquires (possibly ephemeral) Rust handle.
    let (rs, eph) = match unsafe { cc_acquire_try(c, &mut eb) } {
        Ok(pair) => pair,
        Err(st) => {
            // SAFETY: zero live `Drop` locals.
            unsafe { cc_raise(st, &eb) };
        }
    };
    let val = f(rs.cast_const());
    if eph {
        // SAFETY: drops ephemeral handle.
        unsafe { sift_rs_cc_drop(rs) };
    }
    val
}

#[inline]
pub(crate) unsafe fn cc_call_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
) -> bool {
    // SAFETY: resets worker error output and records arena mark.
    let mark = unsafe {
        ptr::write_bytes(err, 0, 1);
        (*a).used
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: acquires (possibly ephemeral) Rust handle without longjmp.
    let (rs, eph) = match unsafe { cc_acquire_try(c, &mut eb) } {
        Ok(pair) => pair,
        Err(st) => {
            // SAFETY: writes `SiftErr` directly, no longjmp.
            unsafe { fill_worker_err(err, st, &eb) };
            return false;
        }
    };
    let st = f(rs, &mut eb);
    if eph {
        // SAFETY: drops ephemeral handle.
        unsafe { sift_rs_cc_drop(rs) };
    }
    if !st.is_ok() {
        // SAFETY: writes `SiftErr` directly, no longjmp.
        unsafe { fill_worker_err(err, st, &eb) };
        return false;
    }
    // SAFETY: rewinds arena on success matching `col/codec/a.c`.
    unsafe { (*a).used = mark };
    true
}

unsafe fn cc_open_common(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
    check_nrows: bool,
    nrows: u32,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    let (c, register_cx) = if sc.is_null() {
        // SAFETY: resolves target context and zero-allocates `CSiftCc`.
        let cx = if !mcxt.is_null() {
            mcxt
        } else {
            unsafe { sift_util_current_mcxt() }
        };
        let raw = unsafe { alloc_in_cx_or_raise(cx.cast(), core::mem::size_of::<CSiftCc>(), true) };
        (raw.cast::<CSiftCc>(), cx)
    } else if !mcxt.is_null() {
        // SAFETY: allocates in explicit `mcxt`.
        let raw =
            unsafe { alloc_in_cx_or_raise(mcxt.cast(), core::mem::size_of::<CSiftCc>(), true) };
        (raw.cast::<CSiftCc>(), ptr::null_mut())
    } else {
        // SAFETY: allocates in active scope arena.
        let raw = unsafe {
            arena_bump_zero(
                (*sc).arena,
                core::mem::size_of::<CSiftCc>(),
                SIFT_ARENA_ALIGN,
            )
        };
        if raw.is_null() {
            // SAFETY: zero live `Drop` locals; unwinds to `SIFT_ARENA_TRY`.
            unsafe {
                fill_arena_full((*sc).err, (*sc).arena, core::mem::size_of::<CSiftCc>());
                sift_util_scope_longjmp(sc);
            }
        }
        let cc = raw.cast::<CSiftCc>();
        // SAFETY: `cc` was just zero-allocated in the arena.
        unsafe { (*cc).arena_owned = true };
        (cc, ptr::null_mut())
    };

    if !register_cx.is_null() {
        // SAFETY: registers reset callback on `register_cx` so `rs` drops on context teardown.
        let st =
            unsafe { sift_util_mcxt_register_cb(register_cx, cc_mcxt_reset_cb, c.cast(), &mut eb) };
        if !st.is_ok() {
            // SAFETY: zero live `Drop` locals.
            unsafe { sift_util_raise(ptr::null_mut(), st, &eb) };
        }
        // SAFETY: `c` is valid.
        unsafe { (*c).registered = true };
    }

    let mut rs = ptr::null_mut();
    // SAFETY: validates and opens `blob` into `rs`.
    let st = unsafe { sift_rs_cc_open(blob, len, verify, check_nrows, nrows, &mut rs, &mut eb) };
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
    // SAFETY: `c` is valid.
    unsafe { (*c).rs = rs };
    c.cast()
}

// ---- Public C-ABI exports (matching `src/col/codec/codec.h`) ----

/// # Safety
/// `c` must be null or a valid `SiftCc`.
pub unsafe fn sift_cc_rs_handle(c: *const c_void) -> *mut c_void {
    if c.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `c` is valid.
        unsafe { (*c.cast::<CSiftCc>()).rs }
    }
}

/// # Safety
/// `blob` must outlive the returned handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_open(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
) -> *mut c_void {
    // SAFETY: forwarded to `cc_open_common`.
    unsafe { cc_open_common(mcxt, blob, len, verify, false, 0) }
}

/// # Safety
/// `blob` must outlive the returned handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_open_rows(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
    nrows: u32,
) -> *mut c_void {
    // SAFETY: forwarded to `cc_open_common`.
    unsafe { cc_open_common(mcxt, blob, len, verify, true, nrows) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_close(c: *mut c_void) {
    if c.is_null() {
        return;
    }
    let cc = c.cast::<CSiftCc>();
    // SAFETY: drops Rust handle and frees `c` when neither arena-owned nor context-registered.
    unsafe {
        if !(*cc).rs.is_null() {
            sift_rs_cc_drop((*cc).rs);
            (*cc).rs = ptr::null_mut();
        }
        if (*cc).arena_owned || (*cc).registered {
            return;
        }
        sift_host_free(c);
    }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_kind(c: *const c_void) -> i32 {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_kind(rs)) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_nrows(c: *const c_void) -> u32 {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_nrows(rs)) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_min(c: *const c_void) -> i64 {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_min(rs)) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_max(c: *const c_void) -> i64 {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_max(rs)) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_tag(c: *const c_void) -> u8 {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_tag(rs)) }
}

/// # Safety
/// `c` must be null or a valid `SiftCc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_order(c: *const c_void) -> c_int {
    // SAFETY: forwarded through `cc_query_rs`.
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_order(rs)) }
}

/// # Safety
/// Caller upholds `sift_cc_encode` pointer/length contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode(
    out: *mut c_void,
    kind: i32,
    keys: *const i64,
    n: u32,
    nulls: *const u64,
    pol: *const SiftCcPolicy,
    info: *mut CSiftCcInfo,
) {
    // SAFETY: encodes into temporary Rust buffer, appends to `out`, and frees buffer.
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            (
                sift_pg_base::guard::run_ffi(eb, || {
                    sift_rs_cc_encode(kind, keys, n, nulls, pol, info, p, l, c)
                }),
                true,
            )
        });
    }
}

/// # Safety
/// Caller upholds `sift_cc_decode` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode(c: *const c_void, dst: *mut i64) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode(rs, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_head` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_head(c: *const c_void, w: u32, dst: *mut i64) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_head(rs, w, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_u32` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_u32(c: *const c_void, dst: *mut u32) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_u32(rs, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_f8` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_f8(c: *const c_void, dst: *mut f64) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_f8(rs, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_range` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_range(c: *const c_void, start: u32, n: u32, dst: *mut i64) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_range(rs, start, n, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_sel` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_sel(
    c: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_sel(rs, idx, m, dst))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_get` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_get(c: *const c_void, row: u32) -> i64 {
    let mut key = 0i64;
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe { cc_call_rs(c, |rs, eb| sift_rs_cc_get(rs, row, &mut key, eb)) };
    key
}

/// # Safety
/// Caller upholds `sift_cc_decode_off32` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_off32(c: *const c_void, dst: *mut u32) -> bool {
    let mut fits = false;
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_decode_off32(rs, dst, &mut fits))
        })
    };
    fits
}

/// # Safety
/// Caller upholds `sift_cc_filter_live` contracts.
pub unsafe fn sift_cc_filter_live(
    c: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_filter_live(rs, lo, hi, live, bits))
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_filter` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_filter(c: *const c_void, lo: i64, hi: i64, bits: *mut u64) {
    // SAFETY: delegates to `sift_cc_filter_live`.
    unsafe { sift_cc_filter_live(c, lo, hi, ptr::null(), bits) };
}

/// # Safety
/// Caller upholds `sift_cc_filter_member` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_filter_member(
    c: *const c_void,
    member: *const u64,
    nmember: u32,
    bits: *mut u64,
) {
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_pg_f2_storage::storage::codec::core::sift_rs_cc_filter_member_live(
                    rs,
                    member,
                    nmember,
                    ptr::null(),
                    bits,
                )
            })
        })
    };
}

/// # Safety
/// Caller upholds `sift_cc_sum` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_sum(c: *const c_void, bits: *const u64, sum: *mut i64) -> u64 {
    let mut cnt = 0u64;
    let mut s = 0i64;
    // SAFETY: forwarded through `cc_call_rs`.
    unsafe {
        cc_call_rs(c, |rs, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_cc_sum(rs, bits, &mut s, &mut cnt))
        })
    };
    if !sum.is_null() {
        // SAFETY: caller passes valid writable `sum`.
        unsafe { *sum = s };
    }
    cnt
}

/// # Safety
/// Caller upholds `sift_cc_encode_strs` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_strs(
    out: *mut c_void,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    scan: *mut CSiftCcScan,
) {
    // SAFETY: encodes into temporary Rust buffer, appends to `out`, and frees buffer.
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            let st = sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_cc_encode_strs(
                    off,
                    bytes,
                    n,
                    pol,
                    scan,
                    ptr::null(),
                    ptr::null_mut(),
                    p,
                    l,
                    c,
                )
            });
            (st, true)
        });
    }
}

/// # Safety
/// Caller upholds `sift_cc_encode_strs_dict` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_strs_dict(
    out: *mut c_void,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    cdict: *const c_void,
) -> bool {
    // SAFETY: encodes with zstd dict, appends only when dictionary won, and frees buffer.
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            let mut used = false;
            let st = sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_cc_encode_strs(
                    off,
                    bytes,
                    n,
                    pol,
                    ptr::null_mut(),
                    cdict,
                    &mut used,
                    p,
                    l,
                    c,
                )
            });
            (st, used)
        })
    }
}

/// # Safety
/// Caller upholds `sift_cc_strs_bytes` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_strs_bytes(blob: *const u8, len: usize, n: u32) -> u32 {
    let mut total = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: validates string list header and returns total byte count.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_cc_strs_bytes(blob, len, n, &mut total))
    };
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
    total
}

/// # Safety
/// Caller upholds `sift_cc_decode_strs_dict` contracts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs_dict(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    ddict: *const c_void,
) {
    // SAFETY: validates header and computes byte length.
    let total = unsafe { sift_cc_strs_bytes(blob, len, n) };
    let ocnt = (n.max(min_n) as usize) + 1;
    let bcap = ((total as usize) + 1).max(min_bytes);
    let obytes = core::mem::size_of::<u32>() * ocnt;
    let (o, b) = if !mcxt.is_null() {
        // SAFETY: allocates both arrays in explicit `mcxt`.
        unsafe {
            (
                alloc_in_cx_or_raise(mcxt.cast(), obytes, false).cast::<u32>(),
                alloc_in_cx_or_raise(mcxt.cast(), bcap, false).cast::<c_char>(),
            )
        }
    } else {
        // SAFETY: allocates via arena-aware `sift_alloc`.
        unsafe {
            (
                sift_alloc(obytes).cast::<u32>(),
                sift_alloc(bcap).cast::<c_char>(),
            )
        }
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: decodes string list into `(o, b)`.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_cc_decode_strs_into(blob, len, n, ddict, o, b, bcap)
        })
    };
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
    // SAFETY: writes non-null out pointers.
    unsafe {
        *off = o;
        *bytes = b;
    }
}

/// # Safety
/// Caller upholds `sift_cc_decode_strs` contracts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
) {
    // SAFETY: delegates to `sift_cc_decode_strs_dict`.
    unsafe {
        sift_cc_decode_strs_dict(
            mcxt,
            blob,
            len,
            n,
            min_n,
            min_bytes,
            off,
            bytes,
            ptr::null(),
        )
    };
}

/// # Safety
/// Caller upholds `sift_cc_decode_strs_into` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs_into(
    blob: *const u8,
    len: usize,
    n: u32,
    off: *mut u32,
    bytes: *mut c_char,
    capacity: usize,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: decodes into caller-owned buffers.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_cc_decode_strs_into(blob, len, n, ptr::null(), off, bytes, capacity)
        })
    };
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
}

/// # Safety
/// Caller upholds `sift_cc_encode_bits` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_bits(
    out: *mut c_void,
    words: *const u64,
    nbits: u32,
    pol: *const SiftCcPolicy,
) {
    // SAFETY: encodes into temporary Rust buffer, appends to `out`, and frees buffer.
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            (
                sift_pg_base::guard::run_ffi(eb, || {
                    sift_rs_cc_encode_bits(words, nbits, pol, p, l, c)
                }),
                true,
            )
        });
    }
}

/// # Safety
/// Caller upholds `sift_cc_decode_bits` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_bits(
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: decodes bit vector into caller-owned `words`.
    let st = unsafe { sift_rs_cc_decode_bits(blob, len, nbits, words, &mut eb) };
    if !st.is_ok() {
        // SAFETY: zero live `Drop` locals.
        unsafe { cc_raise(st, &eb) };
    }
}
