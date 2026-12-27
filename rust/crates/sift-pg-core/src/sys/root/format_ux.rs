use crate::guard::opt_slice_mut;
use core::ffi::{CStr, c_char};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, Ordering};
use sift_maint::format_ux::{
    UxOpView, format_build_line, format_check_line, format_maintain_line, format_upgrade_line,
    format_vacuum_line, should_emit_build, took_long, write_bytes, write_count, write_duration,
    write_ratio, write_size_summary,
};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_quiet_build_notice: AtomicBool = AtomicBool::new(false);
/// Operation summary descriptor (`src/core/format_ux.h` `SiftUxOp`).
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftUxOp {
    pub am: *const c_char,
    pub name: *const c_char,
    pub noun: *const c_char,
    pub extra: *const c_char,
    pub format_before: *const c_char,
    pub format_after: *const c_char,
    pub elapsed_us: i64,
    pub rows: u64,
    pub dead_rows: u64,
    pub parts_before: u64,
    pub parts_after: u64,
    pub granules: u64,
    pub bytes_before: u64,
    pub bytes: u64,
    pub heap_bytes: u64,
    pub pages_before: u64,
    pub pages_after: u64,
    pub shrink_deferred: *const c_char,
    pub free_blocks: u64,
}
#[inline]
fn quiet_build_notice() -> bool {
    #[cfg(feature = "testing")]
    {
        sift_test_quiet_build_notice.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "testing"))]
    {
        false
    }
}
fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(p) }.to_str().unwrap_or(""))
}
fn op_view(op: &SiftUxOp) -> UxOpView<'_> {
    UxOpView {
        am: cstr_opt(op.am).unwrap_or(""),
        name: cstr_opt(op.name).unwrap_or(""),
        noun: cstr_opt(op.noun).unwrap_or("rows"),
        extra: cstr_opt(op.extra),
        format_before: cstr_opt(op.format_before),
        format_after: cstr_opt(op.format_after).unwrap_or(""),
        elapsed_us: op.elapsed_us,
        rows: op.rows,
        dead_rows: op.dead_rows,
        parts_before: op.parts_before,
        parts_after: op.parts_after,
        granules: op.granules,
        bytes_before: op.bytes_before,
        bytes: op.bytes,
        heap_bytes: op.heap_bytes,
        pages_before: op.pages_before,
        pages_after: op.pages_after,
        shrink_deferred: cstr_opt(op.shrink_deferred),
        free_blocks: op.free_blocks,
    }
}
fn write_buf(buf: *mut c_char, len: usize, text: &str) -> *const c_char {
    let dst = unsafe { opt_slice_mut(buf.cast::<u8>(), len) };
    if !dst.is_empty() {
        let take = text.len().min(dst.len() - 1);
        dst[..take].copy_from_slice(&text.as_bytes()[..take]);
        dst[take] = 0;
    }
    buf
}
fn with_ux_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
    f: impl FnOnce(&UxOpView<'_>, bool) -> String,
) -> *const c_char {
    let text = match unsafe { op.as_ref() } {
        Some(op_ref) => f(&op_view(op_ref), quiet_build_notice()),
        None => String::new(),
    };
    write_buf(buf, len, &text)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmt_duration(
    buf: *mut c_char,
    len: usize,
    usecs: i64,
) -> *const c_char {
    let mut s = String::new();
    write_duration(&mut s, usecs);
    write_buf(buf, len, &s)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmt_bytes(buf: *mut c_char, len: usize, bytes: u64) -> *const c_char {
    let mut s = String::new();
    write_bytes(&mut s, bytes);
    write_buf(buf, len, &s)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmt_count(buf: *mut c_char, len: usize, n: u64) -> *const c_char {
    let mut s = String::new();
    write_count(&mut s, n);
    write_buf(buf, len, &s)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmt_ratio(
    buf: *mut c_char,
    len: usize,
    heap_bytes: u64,
    bytes: u64,
) -> *const c_char {
    let mut s = String::new();
    let _ = write_ratio(&mut s, heap_bytes, bytes);
    write_buf(buf, len, &s)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmt_size_summary(
    buf: *mut c_char,
    len: usize,
    bytes: u64,
    rows: u64,
    heap_bytes: u64,
) -> *const c_char {
    let mut s = String::new();
    write_size_summary(&mut s, bytes, rows, heap_bytes);
    write_buf(buf, len, &s)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_ux_should_emit_build(
    elapsed_us: i64,
    rows: u64,
    chose_by_itself: bool,
    changed_format: bool,
) -> bool {
    should_emit_build(
        elapsed_us,
        rows,
        chose_by_itself,
        changed_format,
        quiet_build_notice(),
    )
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_ux_should_emit_timing(elapsed_us: i64) -> bool {
    took_long(elapsed_us, quiet_build_notice())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ux_build_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
) -> *const c_char {
    with_ux_line(buf, len, op, format_build_line)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ux_vacuum_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
) -> *const c_char {
    with_ux_line(buf, len, op, format_vacuum_line)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ux_maintain_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
) -> *const c_char {
    with_ux_line(buf, len, op, format_maintain_line)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ux_upgrade_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
) -> *const c_char {
    with_ux_line(buf, len, op, format_upgrade_line)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ux_check_line(
    buf: *mut c_char,
    len: usize,
    op: *const SiftUxOp,
) -> *const c_char {
    with_ux_line(buf, len, op, format_check_line)
}
