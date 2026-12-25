//! Thin C-ABI shim for `src/core/explain.c` formatting helpers (`sift_maint::explain`).

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::r3_core_ffi::crt::misc_host::{
    sift_r3_host_explain_append, sift_r3_host_explain_init_buf, sift_r3_host_explain_is_text,
    sift_r3_host_explain_is_verbose, sift_r3_host_explain_prop_float,
    sift_r3_host_explain_prop_int, sift_r3_host_explain_prop_text,
};
use core::ffi::{c_char, c_void};

use sift_maint::explain::{
    EXPLAIN_XI_KEEP, EXPLAIN_XI_OPT, format_explain_item, format_explain_refusal,
};

use crate::guard::opt_slice_mut;

use super::{copy_cstr, cstr_or_empty};

pub use sift_abi::ffi::CStringInfoData;
#[repr(C)]
#[derive(Debug)]
pub struct CExplainLine {
    pub es: *mut c_void,
    pub label: *const c_char,
    pub buf: CStringInfoData,
    pub open: bool,
}

fn append_str(buf: *mut CStringInfoData, s: &str) {
    if !s.is_empty() {
        // SAFETY: appends UTF-8 bytes into PostgreSQL StringInfo.
        unsafe { sift_r3_host_explain_append(buf, s.as_ptr().cast::<c_char>(), s.len()) };
    }
}

fn text_item(
    ln: &mut CExplainLine,
    num: &str,
    unit: *const c_char,
    words: *const c_char,
    flags: i32,
) {
    // SAFETY: `unit` and `words` are null or NUL-terminated C strings.
    let (u, w) = unsafe {
        (
            (!unit.is_null()).then(|| cstr_or_empty(unit)),
            (!words.is_null()).then(|| cstr_or_empty(words)),
        )
    };
    let frag = format_explain_item(ln.buf.len > 0, &mut ln.open, num, u, w, flags);
    append_str(&raw mut ln.buf, &frag);
}

/// Replaces `sift_explain_begin` from `src/core/explain.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_begin(
    ln: *mut CExplainLine,
    es: *mut c_void,
    label: *const c_char,
) {
    // SAFETY: `ln` is valid writable `SiftExplainLine`.
    unsafe {
        (*ln).es = es;
        (*ln).label = label;
        (*ln).open = false;
        sift_r3_host_explain_init_buf(&raw mut (*ln).buf);
    }
}

/// Replaces `sift_explain_int` from `src/core/explain.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_int(
    ln_ptr: *mut CExplainLine,
    prop: *const c_char,
    unit: *const c_char,
    words: *const c_char,
    v: i64,
    flags: i32,
) {
    // SAFETY: `ln_ptr` is valid; queries `ExplainState` format/verbose.
    let (ln, is_text, is_verbose) = unsafe {
        let ln = &mut *ln_ptr;
        let is_text = sift_r3_host_explain_is_text(ln.es);
        let is_verbose = sift_r3_host_explain_is_verbose(ln.es);
        (ln, is_text, is_verbose)
    };
    if !is_text {
        if v != 0 || (flags & EXPLAIN_XI_OPT) == 0 {
            // SAFETY: emits structured integer property.
            unsafe { sift_r3_host_explain_prop_int(ln.es, prop, unit, v) };
        }
    } else if v != 0 || is_verbose || (flags & EXPLAIN_XI_KEEP) != 0 {
        let num = format!("{v}");
        text_item(ln, &num, unit, words, flags);
    }
}

/// Replaces `sift_explain_pct` from `src/core/explain.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_pct(
    ln_ptr: *mut CExplainLine,
    prop: *const c_char,
    words: *const c_char,
    pct: f64,
    flags: i32,
) {
    // SAFETY: `ln_ptr` is valid; queries `ExplainState` format.
    let (ln, is_text) = unsafe {
        let ln = &mut *ln_ptr;
        let is_text = sift_r3_host_explain_is_text(ln.es);
        (ln, is_text)
    };
    if !is_text {
        // SAFETY: emits structured float property.
        unsafe { sift_r3_host_explain_prop_float(ln.es, prop, c"%".as_ptr(), pct, 1) };
    } else {
        let num = format!("{pct:.1}%");
        text_item(ln, &num, core::ptr::null(), words, flags);
    }
}

/// Replaces `sift_explain_end` from `src/core/explain.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_end(ln_ptr: *mut CExplainLine) {
    // SAFETY: `ln_ptr` is valid.
    let ln = unsafe { &mut *ln_ptr };
    if ln.open {
        append_str(&raw mut ln.buf, ")");
    }
    // SAFETY: emits text line (when non-empty) and frees `StringInfoData.data`.
    unsafe {
        if ln.buf.len > 0 {
            sift_r3_host_explain_prop_text(ln.es, ln.label, ln.buf.data);
        }
        sift_r3_host_pfree(ln.buf.data.cast::<c_void>());
    }
}

/// Formats a refusal text line for `EXPLAIN (SIFT)` text format.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_explain_format_refusal(
    has_oid: bool,
    candidate: *const c_char,
    candidate_name: *const c_char,
    candidate_am: *const c_char,
    cube_ordinal: i32,
    coverage: f64,
    linked_ratio: f64,
    scan_cost: f64,
    slug: *const c_char,
    reason: *const c_char,
    out: *mut c_char,
    cap: usize,
) {
    // SAFETY: strings are NUL-terminated or null; `out` has capacity `cap`.
    let (cand, cname, cam, slug_s, reason_s, slice) = unsafe {
        (
            cstr_or_empty(candidate),
            (!candidate_name.is_null()).then(|| cstr_or_empty(candidate_name)),
            (!candidate_am.is_null()).then(|| cstr_or_empty(candidate_am)),
            cstr_or_empty(slug),
            cstr_or_empty(reason),
            opt_slice_mut(out, cap),
        )
    };
    let line = format_explain_refusal(
        has_oid,
        cand,
        cname,
        cam,
        cube_ordinal,
        coverage,
        linked_ratio,
        scan_cost,
        slug_s,
        reason_s,
    );
    if !slice.is_empty() {
        copy_cstr(slice, &line);
    }
}
