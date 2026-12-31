//! The texts that a build, a `VACUUM` and maintenance print.

use core::fmt::Write as _;
#[cfg(feature = "host-pg")]
use core::ptr;
use std::ffi::CString;

pub use sift_f2_part::meta_ux_wire_types::{SiftF2Census, SiftF2Choices, SiftF2Codecs};

#[derive(Clone, Debug)]
pub struct SiftF2IndexFacts {
    pub name: CString,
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

#[derive(Clone, Debug)]
pub struct SiftF2TableFacts {
    pub name: String,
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
pub use sift_pg_core::sys::root::format_ux::SiftUxOp;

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
    let items =
        [(c.constant, "const"), (c.delta, "delta"), (c.packed, "packed"), (c.inlined, "inline"), (c.coded, "coded")];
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

pub fn sift_f2_ux_build_extra(census: &SiftF2Census) -> String {
    let mut out = format!("{} parts, {} granules", fmt_count(census.parts), fmt_count(census.granules));
    let codecs = fmt_codecs(&census.codecs);
    if !codecs.is_empty() {
        out.push_str(", codecs: ");
        out.push_str(&codecs);
    }
    out
}

pub fn sift_f2_ux_choices(choices: &SiftF2Choices) -> String {
    let all = [(choices.key_order, "key_order"), (choices.paths, "paths"), (choices.scope, "scope")];
    all.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect::<Vec<_>>().join(", ")
}

pub fn sift_f2_ux_chose(cr: &SiftF2Choices) -> bool {
    cr.key_order || cr.paths || cr.scope
}

pub fn sift_f2_ux_log_due(elapsed_us: i64, log_min_ms: i32) -> bool {
    log_min_ms >= 0 && (elapsed_us / 1000) >= i64::from(log_min_ms)
}

#[cfg(feature = "host-pg")]
/// The strings of the result live as long as `v`.
pub(crate) fn sift_f2_ux_index_op(v: &SiftF2IndexFacts) -> SiftUxOp {
    SiftUxOp {
        am: c"sift_col".as_ptr(),
        name: v.name.as_ptr(),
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
        shrink_deferred: if v.shrink_deferred { c"a lock is held on the index".as_ptr() } else { ptr::null() },
        free_blocks: v.free_blocks,
    }
}

#[cfg(feature = "host-pg")]
pub(crate) fn sift_f2_ux_vacuum_op(v: &SiftF2IndexFacts) -> SiftUxOp {
    let parts_before = if v.before.parts == v.after.parts { 0 } else { v.before.parts };
    SiftUxOp { parts_before, ..sift_f2_ux_index_op(v) }
}

pub fn sift_f2_ux_table_vacuum_line(t: &SiftF2TableFacts) -> String {
    let batch_word = if t.batches == 1 { "batch" } else { "batches" };
    let mut out = format!(
        "sift_table \"{}\": removed {} rows ({} {batch_word}), {} live, {} dead-not-removable; parts {}->{}, size {}",
        t.name,
        fmt_count(t.removed),
        t.batches,
        fmt_count(t.live),
        fmt_count(t.dead_not_removable),
        t.parts_before,
        t.parts_after,
        fmt_bytes(t.bytes_after),
    );
    if t.bytes_before > t.bytes_after {
        let _ = write!(out, " (reclaimed {})", fmt_bytes(t.bytes_before - t.bytes_after));
    }
    let _ = write!(out, " in {}", fmt_duration(t.elapsed_us));
    out
}
