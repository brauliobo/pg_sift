//! Rust cutover of `src/core/progress_sql.c` (aggregation, reason-mask formatting, notice formatting, reading classification).

use crate::flip7_core_root::format_ux::sift_fmt_bytes;
use crate::flip7_core_root::format_ux::sift_fmt_count;
use crate::flip7_core_root::format_ux::sift_fmt_duration;
pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_r3_host_prog_am_op, sift_r3_host_prog_emit_notice, sift_r3_host_prog_notices_enabled,
    sift_r3_host_prog_phase_op,
};
use crate::r3_core_ffi::worker::sift_job_name;
use core::ffi::c_char;

use super::progress::{
    CBoundValue, CProgressRow, CProgressSample, IO_COUNT, IO_TEMP_BLKS_WRITTEN, PROGRESS_OVERFLOW,
    PROGRESS_PARTICIPANTS, SIFT_JOB_NONE, sift_r3_host_prog_phase_count,
};
use super::{
    R3PhaseVisit, copy_cstr, cstr_or_empty, sift_r3_host_now_us, sift_r3_host_phase_visit,
};

const REBUILD_REASON_NAMES: [&str; 8] = [
    "new_part",
    "dv",
    "unsettled_dv",
    "col_delta",
    "lookup",
    "lineage",
    "dict_or_meta",
    "full_part",
];

const DEFER_REASON_NAMES: [&str; 4] = ["budget", "lock_waiter", "cursor", "unsettled_carry"];

#[inline]
fn merge_counter(loss: &mut i32, v: &mut u64, add: u64) {
    if u64::MAX - *v < add {
        *loss = PROGRESS_OVERFLOW;
    } else {
        *v += add;
    }
}

/// Replaces `sift_progress_sum` from `src/core/progress_sql.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_progress_sum(r: *const CProgressRow) -> CProgressSample {
    // SAFETY: phase visit + `r` is a valid `CProgressRow`.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlSum as i32) };
    // SAFETY: `r` is valid.
    let row = unsafe { &*r };
    let mut sum = row.participants[0];
    for i in 1..PROGRESS_PARTICIPANTS {
        let s = &row.participants[i];
        if s.pid == 0 {
            continue;
        }
        merge_counter(&mut sum.loss, &mut sum.bytes, s.bytes);
        merge_counter(&mut sum.loss, &mut sum.mem_bytes, s.mem_bytes);
        merge_counter(&mut sum.loss, &mut sum.mem_budget, s.mem_budget);
        merge_counter(&mut sum.loss, &mut sum.spills, s.spills);
        sum.updated = sum.updated.max(s.updated);
        merge_counter(&mut sum.loss, &mut sum.done, s.done);
        for j in 0..IO_COUNT {
            merge_counter(&mut sum.loss, &mut sum.io[j], s.io[j]);
        }
        if s.loss != 0 {
            sum.loss = s.loss;
        }
    }
    sum
}

/// Formats a rebuild or defer reason bitmask into `out[0..cap)`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_prog_format_reason(
    mask: u16,
    is_defer: bool,
    out: *mut c_char,
    cap: usize,
) -> u64 {
    let names: &[&str] = if is_defer {
        &DEFER_REASON_NAMES
    } else {
        &REBUILD_REASON_NAMES
    };
    let mut s = String::new();
    for (i, &name) in names.iter().enumerate() {
        if (mask & (1u16 << i)) == 0 {
            continue;
        }
        if !s.is_empty() {
            s.push('+');
        }
        s.push_str(name);
    }
    let text = if s.is_empty() { "none" } else { &s };
    if !out.is_null() && cap > 0 {
        // SAFETY: `out` has capacity `cap`.
        let slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
        copy_cstr(slice, text);
    }
    u64::from(mask.count_ones())
}

/// Resolves operation label for `ProgressRow`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_prog_operation(r: *const CProgressRow) -> *const c_char {
    // SAFETY: `r` is valid and host helpers read constant tables/catalog.
    unsafe {
        let row = &*r;
        if row.phase != sift_r3_host_prog_phase_count() {
            return sift_r3_host_prog_phase_op(row.phase);
        }
        if row.job != SIFT_JOB_NONE {
            return sift_job_name(row.job);
        }
        sift_r3_host_prog_am_op(row.am)
    }
}

fn fmt_ux(f: unsafe extern "C" fn(*mut c_char, usize, u64) -> *const c_char, v: u64) -> String {
    let mut buf: [c_char; 64] = [0; 64];
    // SAFETY: `buf` is 64 bytes writable, returned pointer is NUL-terminated.
    unsafe {
        let p = f(buf.as_mut_ptr(), buf.len(), v);
        cstr_or_empty(p).to_owned()
    }
}

fn fmt_dur(us: i64) -> String {
    let mut buf: [c_char; 64] = [0; 64];
    // SAFETY: `buf` is 64 bytes writable.
    unsafe {
        let p = sift_fmt_duration(buf.as_mut_ptr(), buf.len(), us);
        cstr_or_empty(p).to_owned()
    }
}

/// Replaces `sift_progress_notice` from `src/core/progress_sql.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_progress_notice(
    r: *const CProgressRow,
    name: *const c_char,
    since: i64,
    next: *const c_char,
) {
    // SAFETY: checks `sift_progress_notices` and `message_level_is_interesting(NOTICE)`.
    if !unsafe { sift_r3_host_prog_notices_enabled() } {
        return;
    }
    // SAFETY: `r`, `name`, `next` are valid C inputs.
    let (row, name_str, next_opt, job_str) = unsafe {
        let row = &*r;
        let name_str = cstr_or_empty(name);
        let next_opt = if next.is_null() {
            None
        } else {
            Some(cstr_or_empty(next))
        };
        let job_str = if row.job == SIFT_JOB_NONE {
            "build"
        } else {
            cstr_or_empty(sift_job_name(row.job))
        };
        (row, name_str, next_opt, job_str)
    };

    if row.phase_seq == 0 {
        let next_s = next_opt.unwrap_or("");
        let msg = format!("sift: {name_str} {job_str}: starting {next_s}");
        let mut cbuf: [c_char; 512] = [0; 512];
        copy_cstr(&mut cbuf, &msg);
        // SAFETY: emits NOTICE in C host.
        unsafe { sift_r3_host_prog_emit_notice(cbuf.as_ptr()) };
        return;
    }

    // SAFETY: reads timestamp and sums participants.
    let now = unsafe { sift_r3_host_now_us() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sum = unsafe { sift_progress_sum(r) };
    // SAFETY: `row.label` is NUL-terminated.
    let label = unsafe { cstr_or_empty(row.label.as_ptr()) };
    let mut line = format!("{label} done (");
    if row.inputs_recorded && (label == "checkpoint" || label == "publish") {
        let pub_s = fmt_ux(sift_fmt_count, row.inputs_published);
        let tot_s = fmt_ux(sift_fmt_count, row.inputs_published + row.inputs_remaining);
        let rem_s = fmt_ux(sift_fmt_count, row.inputs_remaining);
        line.push_str(&format!("{pub_s}/{tot_s} inputs, {rem_s} remaining, "));
    } else if sum.done != 0 || label == "scan" {
        let amt = fmt_ux(sift_fmt_count, sum.done);
        let unit = if label == "scan" {
            "rows"
        } else if sum.done == 1 {
            "unit"
        } else {
            "units"
        };
        line.push_str(&format!("{amt} {unit}, "));
    }
    if label == "scan" && row.copied != 0 {
        let amt = fmt_ux(sift_fmt_count, row.copied);
        line.push_str(&format!("{amt} copied, "));
    }
    if label == "scan" && row.carried != 0 {
        let amt = fmt_ux(sift_fmt_count, row.carried);
        line.push_str(&format!("{amt} carried, "));
    }
    if sum.spills != 0 {
        line.push_str(&format!("{} spills, ", sum.spills));
    }
    if sum.io[IO_TEMP_BLKS_WRITTEN] != 0 {
        let amt = fmt_ux(sift_fmt_bytes, sum.io[IO_TEMP_BLKS_WRITTEN] * 8192);
        line.push_str(&format!("{amt} temp, "));
    }
    if sum.bytes != 0 {
        let amt = fmt_ux(sift_fmt_bytes, sum.bytes);
        line.push_str(&format!("{amt} written, "));
    }
    line.push_str(&fmt_dur(now - since));

    let msg = if let Some(next_s) = next_opt {
        format!("sift: {name_str} {job_str}: {line}); starting {next_s}")
    } else {
        let status = if row.step_more { "more" } else { "finished" };
        let written = fmt_ux(sift_fmt_bytes, sum.bytes + row.prior_bytes);
        let total_dur = fmt_dur(now - row.started);
        format!(
            "sift: {name_str} {job_str}: {line}); {status} ({written} written, {total_dur} total)"
        )
    };
    let mut cbuf: [c_char; 512] = [0; 512];
    copy_cstr(&mut cbuf, &msg);
    // SAFETY: emits NOTICE in C host.
    unsafe { sift_r3_host_prog_emit_notice(cbuf.as_ptr()) };
}

/// Computes `SiftBoundValue` byte multiplication with overflow check (`v * 8192`).
pub(crate) extern "C" fn sift_rs_r3_prog_pages_to_bytes(pages: u64) -> CBoundValue {
    match pages.checked_mul(8192) {
        Some(b) => CBoundValue::known(b),
        None => CBoundValue::unknown(),
    }
}

/// Helper to count attached and finished parallel participants for `report_row`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_prog_count_workers(
    r: *const CProgressRow,
    local: bool,
    sum: *mut CProgressSample,
    out_attached: *mut i32,
    out_finished: *mut i32,
) {
    // SAFETY: `r`, `sum`, `out_attached`, `out_finished` are valid pointers.
    unsafe {
        let row = &*r;
        let mut attached = 0i32;
        let mut finished = 0i32;
        for i in 1..PROGRESS_PARTICIPANTS {
            let s = &row.participants[i];
            if s.pid == 0 {
                continue;
            }
            attached += 1;
            if s.state == super::progress::PROGRESS_COMPLETE {
                finished += 1;
            }
        }
        *out_attached = attached;
        *out_finished = finished;
        if (*sum).loss == 0 && row.launched != finished {
            (*sum).loss = if local {
                super::progress::PROGRESS_MISSING
            } else {
                super::progress::PROGRESS_PARTIAL
            };
        }
    }
}
