//! C-ABI exports for `src/col/shred/shred.c` (`sift_shred_*`, `sift_rs_shred_*`).

use core::ffi::{c_char, c_int};
use core::sync::atomic::Ordering;
use core::{ptr, slice};
#[cfg(feature = "host-pg")]
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shred::jsonb::shred_held_int as rs_shred_held_int;

use crate::ffi_guard;
use crate::host::types::CSiftShredSpec;
#[cfg(not(feature = "host-pg"))]
use crate::shred::abi::SIFT_SHRED_SKIP;
use crate::{
    shred::abi::CSiftShred, shred::abi::CSiftShredDoc, shred::abi::CSiftShredLimits,
    shred::abi::N_LEAF, shred::abi::N_OBJ, shred::abi::ctx_delete, shred::abi::is_numeric,
    shred::abi::pay_hash,
};
#[cfg(feature = "host-pg")]
use crate::{
    shred::abi::SIFT_SHRED_OVERFLOW, shred::abi::SIFT_SHRED_OVF_SHAPE,
    shred::abi::SIFT_SHRED_T_ELEM, shred::abi::SIFT_SHRED_T_LEAF, shred::abi::SIFT_SHRED_T_LIST,
    shred::abi::SIFT_SHRED_T_NONE, shred::abi::SIFT_SHRED_T_OBJECT,
};
#[cfg(feature = "host-pg")]
use crate::{shred::core::flag_leaves, shred::core::list_set};
use crate::{
    shred::core::peek_target, shred::core::shred_begin_impl, shred::core::shred_bool_impl,
    shred::core::shred_create_impl, shred::core::shred_enter_impl, shred::core::shred_finish_impl,
    shred::core::shred_key_impl, shred::core::shred_null_impl, shred::core::shred_number_impl,
    shred::core::shred_string_impl,
};

// ---- Direct infallible C-ABI exports (both host-pg and host-embed) ----

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_reset_keys(sh: *mut CSiftShred) {
    if sh.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        if !(*sh).dict_cx.is_null() {
            ctx_delete((*sh).dict_cx);
            (*sh).dict_cx = ptr::null_mut();
            (*sh).dict = ptr::null_mut();
        }
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred` created by `sift_shred_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_free(sh: *mut CSiftShred) {
    if sh.is_null() {
        return;
    }
    // SAFETY: deletes `sh.mcxt`, which owns `sh` and all its child contexts/allocations.
    unsafe {
        let mcxt = (*sh).mcxt;
        ctx_delete(mcxt);
    }
}

/// # Safety
/// `sh` must have at least one open frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_leave(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees `sh.nframes > 0`.
    unsafe {
        let sh = &mut *sh;
        sh.nframes -= 1;
        let f = &*sh.frames.add(sh.nframes as usize);
        if (*f.node).kind != N_OBJ {
            let p = ((*sh.doc.grp.add((*f.node).pgroup as usize)).n - 1) as usize;
            let gr = &mut *sh.doc.grp.add((*f.node).group as usize);
            *gr.end.add(p) = gr.n;
        }
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_full(sh: *const CSiftShred) -> bool {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &*sh;
        sh.nframes > 0 && (*sh.frames.add((sh.nframes - 1) as usize)).truncated
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred` with an entered container.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_object_keys(sh: *const CSiftShred) -> c_int {
    // SAFETY: caller guarantees `sh.nframes > 0`.
    unsafe {
        let sh = &*sh;
        if sh.nframes <= 0 {
            return 0;
        }
        let n = (*sh.frames.add((sh.nframes - 1) as usize)).node;
        if (*n).kind == N_OBJ { (*n).nmembers } else { 0 }
    }
}

/// # Safety
/// `sh` must be inside an object with `0 <= i < nmembers`; `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_object_key(
    sh: *const CSiftShred,
    i: c_int,
    len: *mut c_int,
) -> *const c_char {
    // SAFETY: caller guarantees valid frame and `i`.
    unsafe {
        let n = (*(*sh).frames.add(((*sh).nframes - 1) as usize)).node;
        let m = &*(*n).members.add(i as usize);
        *len = m.len;
        m.key
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_wants_number(sh: *const CSiftShred) -> bool {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let t = peek_target(&*sh);
        !t.is_null() && (*t).kind == N_LEAF && is_numeric((*t).ty)
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`; `id` must be writable.
#[cfg(feature = "host-pg")]
pub unsafe extern "C" fn sift_shred_target(sh: *const CSiftShred, id: *mut c_int) -> c_int {
    // SAFETY: caller guarantees valid `sh` and writable `id`.
    unsafe {
        let sh = &*sh;
        let t = peek_target(sh);
        if t.is_null() {
            return SIFT_SHRED_T_NONE;
        }
        match (*t).kind {
            N_LEAF => {
                *id = (*t).col;
                SIFT_SHRED_T_LEAF
            }
            N_OBJ => {
                *id = (*t).group;
                if sh.nframes > 0
                    && (*(*sh.frames.add((sh.nframes - 1) as usize)).node).kind != N_OBJ
                {
                    SIFT_SHRED_T_ELEM
                } else {
                    SIFT_SHRED_T_OBJECT
                }
            }
            _ => {
                *id = (*t).group;
                SIFT_SHRED_T_LIST
            }
        }
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_in_row(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        (*sh).docdepth = 1;
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
pub unsafe fn sift_shred_at_root(sh: *const CSiftShred) -> bool {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &*sh;
        sh.nframes == sh.docdepth && (sh.docdepth > 0 || !sh.root_done)
    }
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(feature = "host-pg")]
pub unsafe fn sift_shred_poison(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        for i in (0..sh.nframes.max(0) as usize).rev() {
            let n = (*sh.frames.add(i)).node;
            if (*n).kind == N_OBJ {
                continue;
            }
            list_set(sh, n, SIFT_SHRED_OVERFLOW, SIFT_COLTAG_UNKNOWN);
            flag_leaves(sh, (*n).elem, SIFT_SHRED_OVF_SHAPE);
            return;
        }
    }
}

/// # Safety
/// `doc` must be a valid `SiftShredDoc`; `len` and `tag` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_pay(
    doc: *const CSiftShredDoc,
    key: i32,
    slot: u32,
    len: *mut u32,
    tag: *mut u8,
) -> *const c_char {
    // SAFETY: caller guarantees valid `doc`, `len`, and `tag`.
    unsafe {
        let doc = &*doc;
        let mut found = doc.npay;
        if !doc.pay_ht.is_null() {
            let mask = doc.pay_ht_cap - 1;
            let mut at = pay_hash(key, slot) & mask;
            while *doc.pay_ht.add(at as usize) != 0 {
                let idx = *doc.pay_ht.add(at as usize) - 1;
                let p = &*doc.pay.add(idx as usize);
                if p.key == key && p.slot == slot {
                    found = idx;
                    break;
                }
                at = (at + 1) & mask;
            }
        } else {
            let mut i = doc.npay;
            while i > 0 {
                i -= 1;
                let p = &*doc.pay.add(i as usize);
                if p.key == key && p.slot == slot {
                    found = i;
                    break;
                }
            }
        }
        if found >= doc.npay {
            return ptr::null();
        }
        let p = &*doc.pay.add(found as usize);
        *len = p.len;
        *tag = p.tag;
        if !p.ptr.is_null() {
            p.ptr
        } else {
            doc.paytext.add(p.off as usize)
        }
    }
}

/// # Safety
/// `doc` must be valid for `g`; `parent` must have space for `grp[g].n` u32s plus `SIFT_COL_PAD`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_expand_parents(
    doc: *const CSiftShredDoc,
    g: c_int,
    parent: *mut u32,
) {
    // SAFETY: invokes active SIMD `expand_parents` kernel on `doc.grp[g]`.
    unsafe {
        let gr = &*(*doc).grp.add(g as usize);
        let colk = crate::colk::SIFT_COLK_STORAGE.load(Ordering::Acquire);
        ((*colk).expand_parents)(gr.end, gr.pn, parent);
    }
}

/// Pure-Rust `sift_shred_held_int` core backed by `sift_shred::jsonb::shred_held_int`.
///
/// Returns `1` if an exact `i64` was extracted into `*out`, `0` if not an exact int,
/// or `-1` if the payload is corrupt.
///
/// # Safety
/// If `payload` is non-null and `8 <= len <= PG_MAX_ALLOC_SIZE`, `payload` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_held_int(
    payload: *const c_char,
    len: u32,
    out: *mut i64,
) -> c_int {
    if payload.is_null() {
        return 0;
    }
    let ulen = len as usize;
    if !(8..=PG_MAX_ALLOC_SIZE).contains(&ulen) {
        return -1;
    }
    // SAFETY: `ulen` is in `8..=PG_MAX_ALLOC_SIZE`; caller guarantees `payload` has `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(payload.cast::<u8>(), ulen) };
    match rs_shred_held_int(Some(bytes)) {
        Ok(Some(v)) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is writable.
                unsafe { *out = v };
            }
            1
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}

// ---- Fallible `SiftStatus` exports (called via `SIFT_RS_CALL` on PG, or direct on host-embed) ----

/// # Safety
/// `spec` valid; `limits` null or valid; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
    out: *mut *mut CSiftShred,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `spec`, `limits`, `out`.
        let sh = unsafe { shred_create_impl(spec, limits, cached)? };
        // SAFETY: caller guarantees `out` is writable.
        unsafe { *out = sh };
        Ok(())
    })
}

/// # Safety
/// `sh` valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_begin(
    sh: *mut CSiftShred,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh`.
        unsafe { shred_begin_impl(sh) }
    })
}

/// # Safety
/// `sh` valid; `key[..len]` readable; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh` and `key[..len]`.
        let act = unsafe { shred_key_impl(sh, key, len)? };
        // SAFETY: caller guarantees `out` is writable.
        unsafe { *out = act };
        Ok(())
    })
}

/// # Safety
/// `sh` valid; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_enter(
    sh: *mut CSiftShred,
    is_array: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh`.
        let entered = unsafe { shred_enter_impl(sh, is_array)? };
        // SAFETY: caller guarantees `out` is writable.
        unsafe { *out = entered };
        Ok(())
    })
}

/// # Safety
/// `sh` valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_null(
    sh: *mut CSiftShred,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh`.
        unsafe { shred_null_impl(sh) }
    })
}

/// # Safety
/// `sh` valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_bool(
    sh: *mut CSiftShred,
    b: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh`.
        unsafe { shred_bool_impl(sh, b) }
    })
}

/// # Safety
/// `sh` valid; `s[..len]` readable; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_string(
    sh: *mut CSiftShred,
    s: *const c_char,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh` and `s[..len]`.
        unsafe { shred_string_impl(sh, s, len) }
    })
}

/// # Safety
/// `sh` valid; `text[..len]` readable when non-null; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_number(
    sh: *mut CSiftShred,
    text: *const c_char,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh` and `text`.
        unsafe { shred_number_impl(sh, text, len) }
    })
}

/// # Safety
/// `sh` valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_finish(
    sh: *mut CSiftShred,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `sh`.
        unsafe { shred_finish_impl(sh) }
    })
}

// ---- Embedded host (`host-embed`) direct C-ABI symbols ----

/// # Safety
/// `spec` must be valid; `limits` must be null or valid.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    // SAFETY: caller guarantees valid pointers.
    unsafe { shred_create_impl(spec, limits, cached) }.unwrap_or(ptr::null_mut())
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees valid `sh`.
    let _ = unsafe { shred_begin_impl(sh) };
}

/// # Safety
/// `sh` must be valid; `key[..len]` must be readable.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: caller guarantees valid `sh` and `key[..len]`.
    unsafe { shred_key_impl(sh, key, len) }.unwrap_or(SIFT_SHRED_SKIP)
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    // SAFETY: caller guarantees valid `sh`.
    unsafe { shred_enter_impl(sh, is_array) }.unwrap_or(false)
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees valid `sh`.
    let _ = unsafe { shred_null_impl(sh) };
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    // SAFETY: caller guarantees valid `sh`.
    let _ = unsafe { shred_bool_impl(sh, b) };
}

/// # Safety
/// `sh` must be valid; `s[..len]` must be readable.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    // SAFETY: caller guarantees valid `sh` and `s[..len]`.
    let _ = unsafe { shred_string_impl(sh, s, len) };
}

/// # Safety
/// `sh` must be valid; `text[..len]` must be readable when non-null.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    // SAFETY: caller guarantees valid `sh` and `text`.
    let _ = unsafe { shred_number_impl(sh, text, len) };
}

/// # Safety
/// `sh` must be a valid `SiftShred`.
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees valid `sh`.
    let _ = unsafe { shred_finish_impl(sh) };
}
