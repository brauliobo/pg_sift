#![forbid(unsafe_code)]

//! Pure progress formatting, reason masks, and cache-budget accounting helpers.
//!
//! Extracted from `sift-pg-runtime/src/crt/{progress_sql,cachebudget,cachebudget_evict}.rs`
//! so string formatting, counter overflow handling, and victim selection are
//! unit-tested without PostgreSQL FFI.

use crate::format_ux::{write_bytes, write_count, write_duration};
use core::fmt::Write;

/* ---- Progress reason masks & counter math ---- */

pub const REBUILD_REASON_NAMES: [&str; 8] = [
    "new_part",
    "dv",
    "unsettled_dv",
    "col_delta",
    "lookup",
    "lineage",
    "dict_or_meta",
    "full_part",
];

pub const DEFER_REASON_NAMES: [&str; 4] = ["budget", "lock_waiter", "cursor", "unsettled_carry"];

/// Formats a rebuild or defer reason bitmask into a `'+'`-joined label string
/// (or `"none"` when no known bits are set), returning `(text, popcount)`.
pub fn format_reason_mask(mask: u16, is_defer: bool) -> (String, u64) {
    let names: &[&str] = if is_defer {
        &DEFER_REASON_NAMES
    } else {
        &REBUILD_REASON_NAMES
    };
    let mut out = String::new();
    for (i, &name) in names.iter().enumerate() {
        if (mask & (1u16 << i)) == 0 {
            continue;
        }
        if !out.is_empty() {
            out.push('+');
        }
        out.push_str(name);
    }
    if out.is_empty() {
        out.push_str("none");
    }
    (out, u64::from(mask.count_ones()))
}

/// Saturating-checked counter addition that records `overflow_code` on `u64` overflow.
#[inline]
pub fn merge_counter(loss: &mut i32, val: &mut u64, add: u64, overflow_code: i32) {
    if u64::MAX - *val < add {
        *loss = overflow_code;
    } else {
        *val += add;
    }
}

/// Converts 8 KiB PostgreSQL pages to bytes, returning `None` on overflow.
#[inline]
pub const fn pages_to_bytes(pages: u64) -> Option<u64> {
    pages.checked_mul(8192)
}

/* ---- Progress NOTICE line formatting ---- */

/// Borrowed snapshot of a progress row used to format a `sift:` NOTICE line.
#[derive(Copy, Clone, Debug, Default)]
pub struct ProgressNoticeView<'a> {
    pub name: &'a str,
    pub job: &'a str,
    pub phase_seq: u64,
    pub label: &'a str,
    pub next: Option<&'a str>,
    pub inputs_recorded: bool,
    pub inputs_published: u64,
    pub inputs_remaining: u64,
    pub done: u64,
    pub copied: u64,
    pub carried: u64,
    pub spills: u64,
    pub temp_blks_written: u64,
    pub bytes: u64,
    pub prior_bytes: u64,
    pub step_more: bool,
    pub elapsed_us: i64,
    pub total_us: i64,
}

fn fmt_count_str(v: u64) -> String {
    let mut s = String::new();
    write_count(&mut s, v);
    s
}

fn fmt_bytes_str(v: u64) -> String {
    let mut s = String::new();
    write_bytes(&mut s, v);
    s
}

fn fmt_dur_str(us: i64) -> String {
    let mut s = String::new();
    write_duration(&mut s, us);
    s
}

/// Formats a human-readable progress NOTICE message matching `sift_progress_notice`.
pub fn format_progress_notice(v: &ProgressNoticeView<'_>) -> String {
    if v.phase_seq == 0 {
        let next_s = v.next.unwrap_or("");
        return format!("sift: {} {}: starting {next_s}", v.name, v.job);
    }
    let mut line = format!("{} done (", v.label);
    if v.inputs_recorded && (v.label == "checkpoint" || v.label == "publish") {
        let pub_s = fmt_count_str(v.inputs_published);
        let tot_s = fmt_count_str(v.inputs_published.saturating_add(v.inputs_remaining));
        let rem_s = fmt_count_str(v.inputs_remaining);
        let _ = write!(line, "{pub_s}/{tot_s} inputs, {rem_s} remaining, ");
    } else if v.done != 0 || v.label == "scan" {
        let amt = fmt_count_str(v.done);
        let unit = if v.label == "scan" {
            "rows"
        } else if v.done == 1 {
            "unit"
        } else {
            "units"
        };
        let _ = write!(line, "{amt} {unit}, ");
    }
    if v.label == "scan" && v.copied != 0 {
        let _ = write!(line, "{} copied, ", fmt_count_str(v.copied));
    }
    if v.label == "scan" && v.carried != 0 {
        let _ = write!(line, "{} carried, ", fmt_count_str(v.carried));
    }
    if v.spills != 0 {
        let _ = write!(line, "{} spills, ", v.spills);
    }
    if v.temp_blks_written != 0 {
        let _ = write!(
            line,
            "{} temp, ",
            fmt_bytes_str(v.temp_blks_written.saturating_mul(8192))
        );
    }
    if v.bytes != 0 {
        let _ = write!(line, "{} written, ", fmt_bytes_str(v.bytes));
    }
    write_duration(&mut line, v.elapsed_us);

    if let Some(next_s) = v.next {
        format!("sift: {} {}: {line}); starting {next_s}", v.name, v.job)
    } else {
        let status = if v.step_more { "more" } else { "finished" };
        let written = fmt_bytes_str(v.bytes.saturating_add(v.prior_bytes));
        let total_dur = fmt_dur_str(v.total_us);
        format!(
            "sift: {} {}: {line}); {status} ({written} written, {total_dur} total)",
            v.name, v.job
        )
    }
}

/* ---- Cache budget accounting & eviction victim selection ---- */

/// Applies a tracked-byte delta `(before -> after)` to `(tracked_bytes, unseen_room)`.
#[inline]
pub fn apply_cache_delta(
    tracked_bytes: &mut usize,
    unseen_room: &mut usize,
    before: usize,
    after: usize,
) {
    if after >= before {
        let gain = after - before;
        *tracked_bytes += gain;
        *unseen_room = unseen_room.saturating_sub(gain);
    } else {
        *tracked_bytes = tracked_bytes.saturating_sub(before - after);
    }
}

/// Clamps a scan cache cap according to shared-memory admission pressure.
#[inline]
pub const fn clamp_scan_budget(
    cap: usize,
    min_query_bytes: usize,
    pressure: i32,
    admit_deny: i32,
    admit_spill: i32,
) -> usize {
    if pressure == admit_deny {
        if cap < min_query_bytes {
            cap
        } else {
            min_query_bytes
        }
    } else if pressure == admit_spill {
        let half = cap / 2;
        let floor = if half > min_query_bytes {
            half
        } else {
            min_query_bytes
        };
        if cap < floor { cap } else { floor }
    } else {
        cap
    }
}

/// Selects the cache-kind index with the strictly smallest tick below `keep_from`.
#[inline]
pub fn pick_oldest_victim(oldest: &[u64], keep_from: u64) -> Option<usize> {
    let mut victim: Option<usize> = None;
    let mut best = u64::MAX;
    for (i, &tick) in oldest.iter().enumerate() {
        if tick < best {
            best = tick;
            victim = Some(i);
        }
    }
    victim.filter(|_| best < keep_from)
}
