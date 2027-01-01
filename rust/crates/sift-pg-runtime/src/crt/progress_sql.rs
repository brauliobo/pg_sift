use super::progress::{
    CBoundValue, CProgressRow, CProgressSample, IO_COUNT, IO_TEMP_BLKS_WRITTEN, PROGRESS_OVERFLOW,
    PROGRESS_PARTICIPANTS, SIFT_JOB_NONE, sift_r3_host_prog_phase_count,
};
use super::{PhaseVisit, cstr_or_empty, sift_r3_host_now_us, sift_r3_host_phase_visit};
pub(crate) use crate::crt::host::cache_prog::{
    sift_r3_host_prog_am_op, sift_r3_host_prog_emit_notice, sift_r3_host_prog_notices_enabled,
    sift_r3_host_prog_phase_op,
};
use crate::crt::worker::sift_job_name;
use crate::csys::sql_api::opt_cstr;
use core::ffi::CStr;
use sift_maint::progress_fmt::{
    ProgressNoticeView, format_progress_notice, format_reason_mask, merge_counter as pure_merge_counter, pages_to_bytes,
};
use sift_pg_base::cstr::cstring_lossy;
use std::ffi::CString;
#[inline]
fn merge_counter(loss: &mut i32, v: &mut u64, add: u64) {
    pure_merge_counter(loss, v, add, PROGRESS_OVERFLOW);
}
pub fn sift_progress_sum(row: &CProgressRow) -> CProgressSample {
    sift_r3_host_phase_visit(PhaseVisit::ProgressSqlSum as i32);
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
/// The reasons of `mask` as one text, and how many they are.
pub(crate) fn reason_text(mask: u16, is_defer: bool) -> (CString, u64) {
    let (text, count) = format_reason_mask(mask, is_defer);
    (cstring_lossy(text), count)
}
pub(crate) fn sift_rs_r3_prog_operation(row: &CProgressRow) -> Option<&'static CStr> {
    let operation = if row.phase != sift_r3_host_prog_phase_count() {
        sift_r3_host_prog_phase_op(row.phase)
    } else if row.job != SIFT_JOB_NONE {
        sift_job_name(row.job)
    } else {
        sift_r3_host_prog_am_op(row.am)
    };
    // SAFETY: each of these is null or a string literal.
    unsafe { opt_cstr(operation) }
}
pub(crate) unsafe fn sift_progress_notice(r: &CProgressRow, name: &CStr, since: i64, next: Option<&CStr>) {
    unsafe {
        if !sift_r3_host_prog_notices_enabled() {
            return;
        }
        let name_str = name.to_str().unwrap_or_default();
        let next_opt = next.map(|next| next.to_str().unwrap_or_default());
        let job_str = if r.job == SIFT_JOB_NONE { "build" } else { cstr_or_empty(sift_job_name(r.job)) };
        let (now, sum, label) = if r.phase_seq == 0 {
            (0i64, CProgressSample::default(), "")
        } else {
            (sift_r3_host_now_us(), sift_progress_sum(r), cstr_or_empty(r.label.as_ptr()))
        };
        let msg = format_progress_notice(&ProgressNoticeView {
            name: name_str,
            job: job_str,
            phase_seq: r.phase_seq,
            label,
            next: next_opt,
            inputs_recorded: r.inputs_recorded,
            inputs_published: r.inputs_published,
            inputs_remaining: r.inputs_remaining,
            done: sum.done,
            copied: r.copied,
            carried: r.carried,
            spills: sum.spills,
            temp_blks_written: sum.io[IO_TEMP_BLKS_WRITTEN],
            bytes: sum.bytes,
            prior_bytes: r.prior_bytes,
            step_more: r.step_more,
            elapsed_us: now - since,
            total_us: now - r.started,
        });
        if let Ok(cmsg) = std::ffi::CString::new(msg) {
            sift_r3_host_prog_emit_notice(&cmsg);
        }
    }
}
pub(crate) fn sift_rs_r3_prog_pages_to_bytes(pages: u64) -> CBoundValue {
    match pages_to_bytes(pages) {
        Some(b) => CBoundValue::known(b),
        None => CBoundValue::unknown(),
    }
}
