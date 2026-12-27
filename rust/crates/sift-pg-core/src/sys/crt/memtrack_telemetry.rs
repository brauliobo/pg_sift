use super::{copy_cstr, cstr_or_empty};
use crate::guard::run_ffi;
use crate::guard::{opt_slice, opt_slice_mut};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::iter;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::memtrack_telemetry::{MemKinds, MemMark, MemTelemetry, parse_rss_anon_kb};
use sift_host::SiftError;
use sift_pg_base::host_result;
thread_local! {
    static TELEMETRY: RefCell<MemTelemetry> = RefCell::new(MemTelemetry::default());
}
pub extern "C" fn sift_rs_memt_kinds_new() -> *mut c_void {
    Box::into_raw(Box::new(MemKinds::default())).cast::<c_void>()
}
pub unsafe extern "C" fn sift_rs_memt_kinds_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<MemKinds>()) };
    }
}
pub unsafe extern "C" fn sift_rs_memt_kinds_add(k: *mut c_void, name: *const c_char, bytes: u64) {
    unsafe {
        if let Some(mk) = k.cast::<MemKinds>().as_mut() {
            let s = cstr_or_empty(name);
            mk.add(s, bytes);
        }
    }
}
pub unsafe extern "C" fn sift_rs_memt_kinds_top(k: *const c_void, buf: *mut c_char, cap: usize) {
    unsafe {
        let dst = opt_slice_mut(buf, cap);
        if let Some(mk) = k.cast::<MemKinds>().as_ref() {
            let _ = copy_cstr(dst, &mk.format_top());
        } else if !dst.is_empty() {
            dst[0] = 0;
        }
    }
}
pub unsafe extern "C" fn sift_rs_memt_begin(
    name: *const c_char,
    budget: u64,
    parent: *const c_char,
) {
    unsafe {
        let n = cstr_or_empty(name);
        let p = if parent.is_null() {
            None
        } else {
            Some(cstr_or_empty(parent))
        };
        TELEMETRY.with(|t| t.borrow_mut().record_begin(n, budget, p));
    }
}
pub unsafe extern "C" fn sift_rs_memt_note(
    name: *const c_char,
    used: u64,
    budget: u64,
    kinds: *const c_void,
    record_tree: bool,
    record_trace: bool,
    census_only: bool,
) {
    unsafe {
        let n = cstr_or_empty(name);
        let mk = kinds.cast::<MemKinds>().as_ref();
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
}
pub extern "C" fn sift_rs_memt_mark_count() -> c_int {
    TELEMETRY.with(|t| t.borrow().marks.len() as c_int)
}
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
fn mark_rows<T>(rows: impl Fn(&MemMark) -> Vec<T>) -> Vec<T> {
    TELEMETRY.with(|t| t.borrow().marks.iter().flat_map(rows).collect())
}
fn emit_named(
    scope: String,
    kind: String,
    emit: impl FnOnce(*const c_char, *const c_char, &mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    let (mut s, mut k) = (scope.into_bytes(), kind.into_bytes());
    s.push(0);
    k.push(0);
    host_result!(emit(s.as_ptr().cast(), k.as_ptr().cast()))
}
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
    unsafe {
        let _f = || {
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
                emit_named(scope, kind, |s, k, eb| emit_cb(ctx, s, seq, k, bytes, eb))?;
            }
            Ok(())
        };
        run_ffi(err, _f)
    }
}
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
    unsafe {
        let _f = || {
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
                emit_named(scope, kind, |s, k, eb| emit_cb(ctx, s, k, cnt, bytes, eb))?;
            }
            Ok(())
        };
        run_ffi(err, _f)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_parse_rss_anon_kb(buf: *const u8, len: usize) -> i64 {
    parse_rss_anon_kb(unsafe { opt_slice(buf, len) })
}
