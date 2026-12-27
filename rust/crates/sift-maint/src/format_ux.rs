//! Pure-Rust UX quantity and summary line formatters (`src/core/format_ux.c`).

use core::fmt::Write;

pub(crate) const SIFT_UX_QUICK_US: i64 = 1_000_000;
pub(crate) const SIFT_UX_SMALL_ROWS: u64 = 10_000;
pub(crate) const SIFT_UX_RATIO_FLOOR: u64 = 64 * 1024;

/// Borrowed operation summary fields mirrored from C `SiftUxOp`.
#[derive(Clone, Copy, Debug, Default)]
pub struct UxOpView<'a> {
    pub am: &'a str,
    pub name: &'a str,
    pub noun: &'a str,
    pub extra: Option<&'a str>,
    pub format_before: Option<&'a str>,
    pub format_after: &'a str,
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
    pub shrink_deferred: Option<&'a str>,
    pub free_blocks: u64,
}

pub fn write_duration(w: &mut impl Write, usecs: i64) {
    let ms = (usecs as f64) / 1000.0;
    if ms < 1000.0 {
        let shown = if ms < 1.0 { 1.0 } else { ms };
        let _ = write!(w, "{shown:.0} ms");
    } else if ms < 60_000.0 {
        let _ = write!(w, "{:.2} s", ms / 1000.0);
    } else {
        let mins = (ms / 60_000.0) as i64;
        let rem_s = (ms - (mins as f64) * 60_000.0) / 1000.0;
        let _ = write!(w, "{mins}m {rem_s:.1}s");
    }
}

pub fn write_bytes(w: &mut impl Write, bytes: u64) {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes < KIB {
        let _ = write!(w, "{bytes} B");
    } else if bytes < MIB {
        let _ = write!(w, "{:.1} KB", (bytes as f64) / (KIB as f64));
    } else if bytes < GIB {
        let _ = write!(w, "{:.1} MB", (bytes as f64) / (MIB as f64));
    } else {
        let _ = write!(w, "{:.2} GB", (bytes as f64) / (GIB as f64));
    }
}

pub fn write_count(w: &mut impl Write, n: u64) {
    let mut digits = [0u8; 24];
    let mut v = n;
    let mut nd = 0usize;
    if v == 0 {
        digits[0] = b'0';
        nd = 1;
    } else {
        while v > 0 {
            digits[nd] = b'0' + (v % 10) as u8;
            v /= 10;
            nd += 1;
        }
        digits[..nd].reverse();
    }
    for (i, &ch) in digits[..nd].iter().enumerate() {
        if i > 0 && (nd - i).is_multiple_of(3) {
            let _ = w.write_char(',');
        }
        let _ = w.write_char(ch as char);
    }
}

pub fn write_ratio(w: &mut impl Write, heap_bytes: u64, bytes: u64) -> bool {
    if heap_bytes >= SIFT_UX_RATIO_FLOOR && bytes > 0 {
        let _ = write!(w, "{:.1}x vs heap", (heap_bytes as f64) / (bytes as f64));
        true
    } else {
        false
    }
}

pub fn write_size_summary(w: &mut impl Write, bytes: u64, rows: u64, heap_bytes: u64) {
    write_bytes(w, bytes);
    if rows > 0 {
        let _ = write!(w, ", {:.1} B/row", (bytes as f64) / (rows as f64));
    }
    if heap_bytes >= SIFT_UX_RATIO_FLOOR && bytes > 0 {
        let _ = w.write_str(", ");
        let _ = write_ratio(w, heap_bytes, bytes);
    }
}

#[inline]
pub const fn took_long(elapsed_us: i64, quiet: bool) -> bool {
    !quiet && elapsed_us >= SIFT_UX_QUICK_US
}

#[inline]
pub const fn should_emit_build(
    elapsed_us: i64,
    rows: u64,
    chose_by_itself: bool,
    changed_format: bool,
    quiet: bool,
) -> bool {
    took_long(elapsed_us, quiet) || rows >= SIFT_UX_SMALL_ROWS || chose_by_itself || changed_format
}

fn put_took(w: &mut impl Write, elapsed_us: i64, quiet: bool) {
    if quiet {
        return;
    }
    let _ = w.write_str(" in ");
    write_duration(w, elapsed_us);
}

fn put_parts(w: &mut impl Write, op: &UxOpView<'_>, lead: &str) {
    if op.parts_before > 0 && op.parts_after > 0 {
        let _ = write!(
            w,
            "{lead}compacted {}->{} parts",
            op.parts_before, op.parts_after
        );
    }
    if op.granules > 0 {
        let _ = w.write_str(" (");
        write_count(w, op.granules);
        let _ = w.write_str(" granules)");
    }
}

fn write_bytes_transition(w: &mut impl Write, before: u64, after: u64) {
    write_bytes(w, before);
    let _ = w.write_str(" -> ");
    write_bytes(w, after);
}

pub fn format_build_line(op: &UxOpView<'_>, quiet: bool) -> String {
    let mut w = String::new();
    let _ = write!(w, "{} \"{}\": ", op.am, op.name);
    if let Some(fb) = op.format_before {
        let _ = write!(w, "upgraded Format {fb} -> {} (", op.format_after);
        write_count(&mut w, op.rows);
        let _ = write!(w, " {}, ", op.noun);
        write_bytes_transition(&mut w, op.bytes_before, op.bytes);
        let _ = w.write_char(')');
        put_took(&mut w, op.elapsed_us, quiet);
        return w;
    }
    let _ = w.write_str("built ");
    write_count(&mut w, op.rows);
    let _ = write!(w, " {}", op.noun);
    put_took(&mut w, op.elapsed_us, quiet);
    let _ = w.write_str(" (");
    write_size_summary(&mut w, op.bytes, op.rows, op.heap_bytes);
    if let Some(extra) = op.extra {
        let _ = write!(w, ", {extra}");
    }
    let _ = w.write_char(')');
    w
}

pub fn format_vacuum_line(op: &UxOpView<'_>, quiet: bool) -> String {
    let mut w = String::new();
    let _ = write!(w, "{} \"{}\": removed ", op.am, op.name);
    write_count(&mut w, op.dead_rows);
    let _ = write!(w, " dead {}", op.noun);
    put_parts(&mut w, op, ", ");
    let _ = w.write_str(", size ");
    write_bytes(&mut w, op.bytes);
    if let Some(reason) = op.shrink_deferred {
        let _ = write!(w, " (tail shrink deferred: {reason}, ");
        write_count(&mut w, op.free_blocks);
        let _ = w.write_str(" free blocks remain)");
    } else if op.bytes_before > op.bytes {
        let _ = w.write_str(" (reclaimed ");
        write_bytes(&mut w, op.bytes_before - op.bytes);
        let _ = write!(w, ", {}->{} pages)", op.pages_before, op.pages_after);
    }
    put_took(&mut w, op.elapsed_us, quiet);
    w
}

pub fn format_maintain_line(op: &UxOpView<'_>, quiet: bool) -> String {
    let mut w = String::new();
    let _ = write!(w, "sift.maintain(\"{}\"): ", op.name);
    if op.parts_before == op.parts_after && op.bytes_before <= op.bytes {
        let _ = w.write_str("already compact (0 parts changed)");
    } else {
        put_parts(&mut w, op, "");
        let _ = w.write_str(", reclaimed ");
        write_bytes(&mut w, op.bytes_before.saturating_sub(op.bytes));
        let _ = w.write_str(" (");
        write_bytes_transition(&mut w, op.bytes_before, op.bytes);
        let _ = w.write_char(')');
        put_took(&mut w, op.elapsed_us, quiet);
    }
    w
}

pub fn format_upgrade_line(op: &UxOpView<'_>, quiet: bool) -> String {
    let mut w = String::new();
    let fb = op.format_before.unwrap_or("");
    let _ = write!(
        w,
        "{} \"{}\": upgraded Format {fb} -> {} (",
        op.am, op.name, op.format_after
    );
    write_count(&mut w, op.rows);
    let _ = write!(w, " {}", op.noun);
    if op.parts_after > 0 {
        let _ = write!(w, ", {} parts", op.parts_after);
    }
    let _ = w.write_str(", ");
    write_bytes_transition(&mut w, op.bytes_before, op.bytes);
    if op.bytes > 0 && op.bytes_before > op.bytes {
        let _ = write!(
            w,
            ", {:.1}x smaller",
            (op.bytes_before as f64) / (op.bytes as f64)
        );
    }
    let _ = w.write_char(')');
    put_took(&mut w, op.elapsed_us, quiet);
    w
}

pub fn format_check_line(op: &UxOpView<'_>, quiet: bool) -> String {
    let mut w = String::new();
    let _ = write!(
        w,
        "sift.check(\"{}\"): ok (Format {}",
        op.name, op.format_after
    );
    if op.parts_after > 0 {
        let _ = write!(w, ", {} parts", op.parts_after);
    }
    if op.granules > 0 {
        let _ = w.write_str(", ");
        write_count(&mut w, op.granules);
        let _ = w.write_str(" granules");
    }
    let _ = w.write_str(", ");
    write_count(&mut w, op.rows);
    let _ = write!(w, " {} verified", op.noun);
    put_took(&mut w, op.elapsed_us, quiet);
    let _ = w.write_char(')');
    w
}
