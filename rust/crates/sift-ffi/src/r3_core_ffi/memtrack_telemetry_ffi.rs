//! Thin C-ABI FFI shim for `src/core/memtrack_test.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::memtrack_telemetry`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::iter;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::memtrack_telemetry::{
    MemKinds, MemMark, MemTelemetry, assert_limit_bytes, classify_leak_kind, parse_rss_anon_kb,
};
use sift_host::SiftError;

use super::{copy_cstr, cstr_or_empty};
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};

thread_local! {
    static TELEMETRY: RefCell<MemTelemetry> = RefCell::new(MemTelemetry::default());
}

pub extern "C" fn sift_rs_memt_kinds_new() -> *mut c_void {
    Box::into_raw(Box::new(MemKinds::default())).cast::<c_void>()
}

/// # Safety
/// `ptr` must be null or returned by [`sift_rs_memt_kinds_new`], freed at most once.
pub unsafe extern "C" fn sift_rs_memt_kinds_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: allocated by `Box::into_raw` in `sift_rs_memt_kinds_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<MemKinds>()) };
    }
}

/// # Safety
/// `k` must be a valid [`MemKinds`] handle and `name` a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_memt_kinds_add(k: *mut c_void, name: *const c_char, bytes: u64) {
    // SAFETY: caller passes valid `MemKinds` handle.
    if let Some(mk) = unsafe { k.cast::<MemKinds>().as_mut() } {
        // SAFETY: caller passes valid NUL-terminated C string.
        let s = unsafe { cstr_or_empty(name) };
        mk.add(s, bytes);
    }
}

/// # Safety
/// `k` must be valid and `buf` writable for `cap` bytes.
pub unsafe extern "C" fn sift_rs_memt_kinds_top(k: *const c_void, buf: *mut c_char, cap: usize) {
    // SAFETY: caller passes writable buffer of `cap` bytes.
    let dst = unsafe { opt_slice_mut(buf, cap) };
    // SAFETY: caller passes valid `MemKinds` handle when non-null.
    if let Some(mk) = unsafe { k.cast::<MemKinds>().as_ref() } {
        let _ = copy_cstr(dst, &mk.format_top());
    } else if !dst.is_empty() {
        dst[0] = 0;
    }
}

/// # Safety
/// `name` must be a valid C string.
pub unsafe extern "C" fn sift_rs_memt_assert_limit(
    name: *const c_char,
    budget: u64,
    scale: f64,
) -> u64 {
    // SAFETY: caller passes valid C string.
    assert_limit_bytes(unsafe { cstr_or_empty(name) }, budget, scale)
}

/// # Safety
/// `name` and optional `parent` must be valid C strings.
pub unsafe extern "C" fn sift_rs_memt_begin(
    name: *const c_char,
    budget: u64,
    parent: *const c_char,
) {
    // SAFETY: caller passes valid C strings.
    let n = unsafe { cstr_or_empty(name) };
    let p = if parent.is_null() {
        None
    } else {
        // SAFETY: non-null `parent` is a valid C string.
        Some(unsafe { cstr_or_empty(parent) })
    };
    TELEMETRY.with(|t| t.borrow_mut().record_begin(n, budget, p));
}

/// # Safety
/// `name` must be valid; `kinds` null or a valid [`MemKinds`] handle.
pub unsafe extern "C" fn sift_rs_memt_note(
    name: *const c_char,
    used: u64,
    budget: u64,
    kinds: *const c_void,
    record_tree: bool,
    record_trace: bool,
    census_only: bool,
) {
    // SAFETY: caller passes valid C string and optional `MemKinds` pointer.
    let n = unsafe { cstr_or_empty(name) };
    // SAFETY: null or valid `MemKinds`.
    let mk = unsafe { kinds.cast::<MemKinds>().as_ref() };
    TELEMETRY.with(|t| {
        let mut tel = t.borrow_mut();
        if census_only {
            if let Some(k) = mk {
                tel.record_census(n, used, k, record_tree, record_trace);
            }
        } else {
            tel.record_note(n, used, budget, mk, record_tree, record_trace);
        }
    });
}

pub extern "C" fn sift_rs_memt_mark_count() -> c_int {
    TELEMETRY.with(|t| t.borrow().marks.len() as c_int)
}

/// # Safety
/// Output buffers and pointers must be valid.
pub unsafe extern "C" fn sift_rs_memt_mark_get(
    idx: c_int,
    name_buf: *mut c_char,
    name_cap: usize,
    parent_buf: *mut c_char,
    parent_cap: usize,
    has_parent: *mut bool,
    vals_out: *mut u64,
) -> bool {
    TELEMETRY.with(|t| {
        let tel = t.borrow();
        let Some(m) = tel.marks.get(idx.max(0) as usize) else {
            return false;
        };
        // SAFETY: caller provides valid output buffers and 5-u64 `vals_out`.
        unsafe {
            let _ = copy_cstr(opt_slice_mut(name_buf, name_cap), &m.name);
            let pbuf = opt_slice_mut(parent_buf, parent_cap);
            match &m.parent {
                Some(p) => {
                    let _ = copy_cstr(pbuf, p);
                    if let Some(hp) = has_parent.as_mut() {
                        *hp = true;
                    }
                }
                None => {
                    if !pbuf.is_empty() {
                        pbuf[0] = 0;
                    }
                    if let Some(hp) = has_parent.as_mut() {
                        *hp = false;
                    }
                }
            }
            let vo = opt_slice_mut(vals_out, 5);
            if vo.len() >= 5 {
                vo[0] = m.peak;
                vo[1] = m.budget;
                vo[2] = m.begins;
                vo[3] = m.checks;
                vo[4] = m.tree_peak;
            }
        }
        true
    })
}

pub extern "C" fn sift_rs_memt_reset() {
    TELEMETRY.with(|t| t.borrow_mut().reset_counters());
}

/// The `rows` of every telemetry mark, copied out before any host callback runs.
fn mark_rows<T>(rows: impl Fn(&MemMark) -> Vec<T>) -> Vec<T> {
    TELEMETRY.with(|t| t.borrow().marks.iter().flat_map(rows).collect())
}

/// Hands `scope` and `kind` to `emit` as NUL-terminated strings under `SIFT_HOST_TRY`.
fn emit_named(
    scope: String,
    kind: String,
    emit: impl FnOnce(*const c_char, *const c_char, &mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    let (mut s, mut k) = (scope.into_bytes(), kind.into_bytes());
    s.push(0);
    k.push(0);
    host_try(|eb| emit(s.as_ptr().cast(), k.as_ptr().cast(), eb))
}

/// Iterates trace rows (`emit_cb(ctx, scope, seq, kind, bytes, err)`) guarded by `SIFT_HOST_TRY`.
///
/// # Safety
/// `emit_cb` must be `SIFT_HOST_TRY`-guarded and never `siglongjmp` across Rust frames.
pub unsafe extern "C" fn sift_rs_memt_dump_trace(
    ctx: *mut c_void,
    emit_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        u64,
        *const c_char,
        u64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rows = mark_rows(|m| {
            let samples = m.trace.iter().flat_map(|tr| &tr.samples);
            let rows = samples.flat_map(|s| {
                let total = (m.name.clone(), s.seq, "(tree)".to_owned(), s.total);
                iter::once(total).chain(
                    s.kinds
                        .iter()
                        .map(|(k, b)| (m.name.clone(), s.seq, k.clone(), *b)),
                )
            });
            rows.collect()
        });
        for (scope, seq, kind, bytes) in rows {
            // SAFETY: both names are NUL-terminated and `emit_cb` is `SIFT_HOST_TRY`-guarded.
            emit_named(scope, kind, |s, k, eb| unsafe {
                emit_cb(ctx, s, seq, k, bytes, eb)
            })?;
        }
        Ok(())
    })
}

/// Iterates tree-kinds rows (`emit_cb(ctx, scope, kind, count, bytes, err)`) guarded by `SIFT_HOST_TRY`.
///
/// # Safety
/// `emit_cb` must be `SIFT_HOST_TRY`-guarded and never `siglongjmp` across Rust frames.
pub unsafe extern "C" fn sift_rs_memt_dump_kinds(
    ctx: *mut c_void,
    emit_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
        i64,
        u64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rows = mark_rows(|m| {
            let Some(k) = m.tree_kinds.as_ref().filter(|_| m.tree_peak != 0) else {
                return Vec::new();
            };
            let total = (m.name.clone(), "(tree)".to_owned(), 0, m.tree_peak);
            let kinds = k
                .entries
                .iter()
                .map(|e| (m.name.clone(), e.name.clone(), e.count, e.bytes));
            iter::once(total).chain(kinds).collect()
        });
        for (scope, kind, cnt, bytes) in rows {
            // SAFETY: both names are NUL-terminated and `emit_cb` is `SIFT_HOST_TRY`-guarded.
            emit_named(scope, kind, |s, k, eb| unsafe {
                emit_cb(ctx, s, k, cnt, bytes, eb)
            })?;
        }
        Ok(())
    })
}

/// Async-signal-safe parser for `RssAnon:` inside `/proc/self/status` bytes.
///
/// # Safety
/// `buf` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_parse_rss_anon_kb(buf: *const u8, len: usize) -> i64 {
    // SAFETY: caller provides `buf` valid for `len` bytes.
    parse_rss_anon_kb(unsafe { opt_slice(buf, len) })
}

/// Classifies `sift._test_leak` kind name.
///
/// # Safety
/// `kind` must be a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_classify_leak_kind(kind: *const c_char) -> c_int {
    // SAFETY: caller passes a valid C string.
    classify_leak_kind(unsafe { cstr_or_empty(kind) })
}
