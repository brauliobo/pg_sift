use crate::guard::opt_slice_mut;
use core::ffi::{CStr, c_char};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, Ordering};
use sift_maint::format_ux::{
    UxOpView, format_build_line, format_check_line, format_maintain_line, format_upgrade_line, format_vacuum_line,
    should_emit_build, took_long, write_bytes, write_count, write_duration, write_ratio, write_size_summary,
};
use sift_pg_base::cstr::write_cstr_buf;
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
/// Non-null string fields must be readable for the lifetime of the descriptor.
unsafe fn op_view(op: &SiftUxOp) -> UxOpView<'_> {
    let text = |p: *const c_char| (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_str().unwrap_or(""));
    UxOpView {
        am: text(op.am).unwrap_or(""),
        name: text(op.name).unwrap_or(""),
        noun: text(op.noun).unwrap_or("rows"),
        extra: text(op.extra),
        format_before: text(op.format_before),
        format_after: text(op.format_after).unwrap_or(""),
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
        shrink_deferred: text(op.shrink_deferred),
        free_blocks: op.free_blocks,
    }
}
pub fn sift_rs_span_fail_msg(what: Option<&str>, need: usize, have: usize) -> [u8; 256] {
    let label = what.unwrap_or("?");
    let mut out = [0; 256];
    let text = format!("corrupt data: a read of {label} needs {need} bytes, {have} are left");
    write_cstr_buf(&mut out, text.as_bytes());
    out
}
pub unsafe extern "C" fn sift_fmt_duration(buf: *mut c_char, len: usize, usecs: i64) -> *const c_char {
    let mut s = String::new();
    write_duration(&mut s, usecs);
    write_cstr_buf(unsafe { opt_slice_mut(buf.cast(), len) }, s.as_bytes());
    buf
}
pub unsafe extern "C" fn sift_fmt_bytes(buf: *mut c_char, len: usize, bytes: u64) -> *const c_char {
    let mut s = String::new();
    write_bytes(&mut s, bytes);
    write_cstr_buf(unsafe { opt_slice_mut(buf.cast(), len) }, s.as_bytes());
    buf
}
pub unsafe extern "C" fn sift_fmt_count(buf: *mut c_char, len: usize, n: u64) -> *const c_char {
    let mut s = String::new();
    write_count(&mut s, n);
    write_cstr_buf(unsafe { opt_slice_mut(buf.cast(), len) }, s.as_bytes());
    buf
}
pub unsafe extern "C" fn sift_fmt_ratio(buf: *mut c_char, len: usize, heap_bytes: u64, bytes: u64) -> *const c_char {
    let mut s = String::new();
    let _ = write_ratio(&mut s, heap_bytes, bytes);
    write_cstr_buf(unsafe { opt_slice_mut(buf.cast(), len) }, s.as_bytes());
    buf
}
pub unsafe extern "C" fn sift_fmt_size_summary(
    buf: *mut c_char,
    len: usize,
    bytes: u64,
    rows: u64,
    heap_bytes: u64,
) -> *const c_char {
    let mut s = String::new();
    write_size_summary(&mut s, bytes, rows, heap_bytes);
    write_cstr_buf(unsafe { opt_slice_mut(buf.cast(), len) }, s.as_bytes());
    buf
}
pub extern "C" fn sift_ux_should_emit_build(
    elapsed_us: i64,
    rows: u64,
    chose_by_itself: bool,
    changed_format: bool,
) -> bool {
    should_emit_build(elapsed_us, rows, chose_by_itself, changed_format, quiet_build_notice())
}
pub extern "C" fn sift_ux_should_emit_timing(elapsed_us: i64) -> bool {
    took_long(elapsed_us, quiet_build_notice())
}
fn summary_line(dst: &mut [u8], op: Option<UxOpView<'_>>, format: fn(&UxOpView<'_>, bool) -> String) {
    let text = op.map(|op| format(&op, quiet_build_notice())).unwrap_or_default();
    write_cstr_buf(dst, text.as_bytes());
}
pub unsafe extern "C" fn sift_ux_build_line(buf: *mut c_char, len: usize, op: *const SiftUxOp) -> *const c_char {
    unsafe {
        summary_line(opt_slice_mut(buf.cast(), len), op.as_ref().map(|op| op_view(op)), format_build_line);
    }
    buf
}
pub unsafe extern "C" fn sift_ux_vacuum_line(buf: *mut c_char, len: usize, op: *const SiftUxOp) -> *const c_char {
    unsafe {
        summary_line(opt_slice_mut(buf.cast(), len), op.as_ref().map(|op| op_view(op)), format_vacuum_line);
    }
    buf
}
pub unsafe extern "C" fn sift_ux_maintain_line(buf: *mut c_char, len: usize, op: *const SiftUxOp) -> *const c_char {
    unsafe {
        summary_line(opt_slice_mut(buf.cast(), len), op.as_ref().map(|op| op_view(op)), format_maintain_line);
    }
    buf
}
pub unsafe extern "C" fn sift_ux_upgrade_line(buf: *mut c_char, len: usize, op: *const SiftUxOp) -> *const c_char {
    unsafe {
        summary_line(opt_slice_mut(buf.cast(), len), op.as_ref().map(|op| op_view(op)), format_upgrade_line);
    }
    buf
}
pub unsafe extern "C" fn sift_ux_check_line(buf: *mut c_char, len: usize, op: *const SiftUxOp) -> *const c_char {
    unsafe {
        summary_line(opt_slice_mut(buf.cast(), len), op.as_ref().map(|op| op_view(op)), format_check_line);
    }
    buf
}
