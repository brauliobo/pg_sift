//! C-ABI FFI exports for `core/f2/ux.h`, replacing `src/core/f2/ux.c`.
//!
//! Pure formatting (no host callbacks or C `sift_fmt_*` calls) so `libsift_rs.a`
//! stays self-contained across PostgreSQL, SQLite, and MariaDB hosts.

use core::ffi::{CStr, c_char};
use core::fmt::Write as _;
use core::ptr;
use core::slice;

/// C-ABI mirror of `SiftF2Codecs` in `src/core/f2/ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Codecs {
    pub constant: u64,
    pub delta: u64,
    pub packed: u64,
    pub inlined: u64,
    pub coded: u64,
}

/// C-ABI mirror of `SiftF2Census` in `src/core/f2/ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Census {
    pub parts: u64,
    pub granules: u64,
    pub codecs: SiftF2Codecs,
}

/// C-ABI mirror of `SiftF2Choices` in `src/core/f2/ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Choices {
    pub key_order: bool,
    pub paths: bool,
    pub scope: bool,
}

/// C-ABI mirror of `SiftF2IndexFacts` in `src/core/f2/ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF2IndexFacts {
    pub name: *const c_char,
    pub elapsed_us: i64,
    pub dead_rows: u64,
    pub block_size: u32,
    pub pages_before: u64,
    pub pages_after: u64,
    pub before: SiftF2Census,
    pub after: SiftF2Census,
    pub shrink_deferred: bool,
    pub free_blocks: u64,
}

/// C-ABI mirror of `SiftF2TableFacts` in `src/core/f2/ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF2TableFacts {
    pub name: *const c_char,
    pub elapsed_us: i64,
    pub removed: u64,
    pub batches: u32,
    pub live: u64,
    pub dead_not_removable: u64,
    pub parts_before: u64,
    pub parts_after: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

/// C-ABI mirror of `SiftUxOp` in `src/core/format_ux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

unsafe fn write_cstr_buf(buf: *mut c_char, len: usize, text: &str) -> *const c_char {
    if buf.is_null() || len == 0 {
        return buf;
    }
    let bytes = text.as_bytes();
    let copy_len = bytes.len().min(len - 1);
    // SAFETY: `buf` has `len` writable bytes and `copy_len < len`.
    unsafe {
        let out = slice::from_raw_parts_mut(buf.cast::<u8>(), len);
        out[..copy_len].copy_from_slice(&bytes[..copy_len]);
        out[copy_len] = 0;
    }
    buf
}

fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let b = digits.as_bytes();
    let nd = b.len();
    let mut out = String::with_capacity(nd + nd / 3);
    for (i, &ch) in b.iter().enumerate() {
        if i > 0 && (nd - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(char::from(ch));
    }
    out
}

fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", (bytes as f64) / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", (bytes as f64) / (1024.0 * 1024.0 * 1024.0))
    }
}

fn fmt_duration(usecs: i64) -> String {
    let ms = (usecs as f64) / 1000.0;
    if ms < 1000.0 {
        let shown = if ms < 1.0 { 1.0 } else { ms };
        format!("{shown:.0} ms")
    } else if ms < 60_000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else {
        let mins = (ms / 60_000.0) as i64;
        let rem_s = (ms - (mins as f64) * 60_000.0) / 1000.0;
        format!("{mins}m {rem_s:.1}s")
    }
}

fn fmt_codecs(c: &SiftF2Codecs) -> String {
    let mut out = String::new();
    let items = [
        (c.constant, "const"),
        (c.delta, "delta"),
        (c.packed, "packed"),
        (c.inlined, "inline"),
        (c.coded, "coded"),
    ];
    for (n, label) in items {
        if n > 0 {
            if !out.is_empty() {
                out.push_str(", ");
            }
            let _ = write!(out, "{n} {label}");
        }
    }
    out
}

/// # Safety
/// `buf` must be writable for `len` bytes; `c` must point to a valid `SiftF2Census`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_build_extra(
    buf: *mut c_char,
    len: usize,
    c: *const SiftF2Census,
) -> *const c_char {
    if c.is_null() {
        // SAFETY: `buf` is valid for `len` bytes.
        return unsafe { write_cstr_buf(buf, len, "") };
    }
    // SAFETY: `c` is valid.
    let cr = unsafe { &*c };
    let mut out = format!(
        "{} parts, {} granules",
        fmt_count(cr.parts),
        fmt_count(cr.granules)
    );
    let codecs = fmt_codecs(&cr.codecs);
    if !codecs.is_empty() {
        out.push_str(", codecs: ");
        out.push_str(&codecs);
    }
    // SAFETY: `buf` is valid for `len` bytes.
    unsafe { write_cstr_buf(buf, len, &out) }
}

/// # Safety
/// `buf` must be writable for `len` bytes; `c` must point to a valid `SiftF2Choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_choices(
    buf: *mut c_char,
    len: usize,
    c: *const SiftF2Choices,
) -> *const c_char {
    if c.is_null() {
        // SAFETY: `buf` is valid for `len` bytes.
        return unsafe { write_cstr_buf(buf, len, "") };
    }
    // SAFETY: `c` is valid.
    let cr = unsafe { &*c };
    let mut out = String::new();
    if cr.key_order {
        out.push_str("key_order");
    }
    if cr.paths {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str("paths");
    }
    if cr.scope {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str("scope");
    }
    // SAFETY: `buf` is valid for `len` bytes.
    unsafe { write_cstr_buf(buf, len, &out) }
}

/// # Safety
/// `c` must point to a valid `SiftF2Choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_chose(c: *const SiftF2Choices) -> bool {
    if c.is_null() {
        return false;
    }
    // SAFETY: `c` is valid.
    let cr = unsafe { &*c };
    cr.key_order || cr.paths || cr.scope
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_ux_log_due(elapsed_us: i64, log_min_ms: i32) -> bool {
    log_min_ms >= 0 && (elapsed_us / 1000) >= i64::from(log_min_ms)
}

fn fill_index_op(v: &SiftF2IndexFacts) -> SiftUxOp {
    SiftUxOp {
        am: c"sift_col".as_ptr(),
        name: v.name,
        noun: ptr::null(),
        extra: ptr::null(),
        format_before: ptr::null(),
        format_after: ptr::null(),
        elapsed_us: v.elapsed_us,
        rows: 0,
        dead_rows: v.dead_rows,
        parts_before: v.before.parts,
        parts_after: v.after.parts,
        granules: v.after.granules,
        bytes_before: v.pages_before.wrapping_mul(u64::from(v.block_size)),
        bytes: v.pages_after.wrapping_mul(u64::from(v.block_size)),
        heap_bytes: 0,
        pages_before: v.pages_before,
        pages_after: v.pages_after,
        shrink_deferred: if v.shrink_deferred {
            c"a lock is held on the index".as_ptr()
        } else {
            ptr::null()
        },
        free_blocks: v.free_blocks,
    }
}

/// # Safety
/// `op` and `v` must point to valid `SiftUxOp` and `SiftF2IndexFacts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_vacuum_op(op: *mut SiftUxOp, v: *const SiftF2IndexFacts) {
    if op.is_null() || v.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `op` and `v`.
    let vr = unsafe { &*v };
    let mut out = fill_index_op(vr);
    if vr.before.parts == vr.after.parts {
        out.parts_before = 0;
    }
    // SAFETY: `op` is valid writable storage.
    unsafe { ptr::write(op, out) };
}

/// # Safety
/// `op` and `v` must point to valid `SiftUxOp` and `SiftF2IndexFacts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_maintain_op(op: *mut SiftUxOp, v: *const SiftF2IndexFacts) {
    if op.is_null() || v.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `op` and `v`.
    let out = fill_index_op(unsafe { &*v });
    // SAFETY: `op` is valid writable storage.
    unsafe { ptr::write(op, out) };
}

/// # Safety
/// `buf` must be writable for `len` bytes; `t` must be valid with a NUL-terminated `t.name`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ux_table_vacuum_line(
    buf: *mut c_char,
    len: usize,
    t: *const SiftF2TableFacts,
) -> *const c_char {
    if t.is_null() {
        // SAFETY: `buf` is valid for `len` bytes.
        return unsafe { write_cstr_buf(buf, len, "") };
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    let name = if tr.name.is_null() {
        ""
    } else {
        // SAFETY: `t.name` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(tr.name) }.to_str().unwrap_or("")
    };
    let batch_word = if tr.batches == 1 { "batch" } else { "batches" };
    let mut out = format!(
        "sift_table \"{name}\": removed {} rows ({} {batch_word}), {} live, {} dead-not-removable; parts {}->{}, size {}",
        fmt_count(tr.removed),
        tr.batches,
        fmt_count(tr.live),
        fmt_count(tr.dead_not_removable),
        tr.parts_before,
        tr.parts_after,
        fmt_bytes(tr.bytes_after),
    );
    if tr.bytes_before > tr.bytes_after {
        let _ = write!(
            out,
            " (reclaimed {})",
            fmt_bytes(tr.bytes_before - tr.bytes_after)
        );
    }
    let _ = write!(out, " in {}", fmt_duration(tr.elapsed_us));
    // SAFETY: `buf` is valid for `len` bytes.
    unsafe { write_cstr_buf(buf, len, &out) }
}
