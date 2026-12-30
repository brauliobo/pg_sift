use super::progress::{
    CBoundValue, CProgressRow, CProgressSample, IO_COUNT, IO_TEMP_BLKS_WRITTEN, PROGRESS_OVERFLOW,
    PROGRESS_PARTICIPANTS, SIFT_JOB_NONE, sift_r3_host_prog_phase_count,
};
use super::{PhaseVisit, copy_cstr, cstr_or_empty, sift_r3_host_now_us, sift_r3_host_phase_visit};
pub(crate) use crate::crt::host::cache_prog::{
    sift_r3_host_prog_am_op, sift_r3_host_prog_emit_notice, sift_r3_host_prog_notices_enabled,
    sift_r3_host_prog_phase_op,
};
use crate::crt::worker::sift_job_name;
use core::ffi::c_char;
use sift_maint::progress_fmt::{
    ProgressNoticeView, format_progress_notice, format_reason_mask,
    merge_counter as pure_merge_counter, pages_to_bytes,
};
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
pub(crate) unsafe fn sift_rs_r3_prog_format_reason(
    mask: u16,
    is_defer: bool,
    out: *mut c_char,
    cap: usize,
) -> u64 {
    let (text, count) = format_reason_mask(mask, is_defer);
    if !out.is_null() && cap > 0 {
        let slice = unsafe { sift_pg_base::guard::opt_slice_mut(out, cap) };
        copy_cstr(slice, &text);
    }
    count
}
pub(crate) fn sift_rs_r3_prog_operation(row: &CProgressRow) -> *const c_char {
    {
        if row.phase != sift_r3_host_prog_phase_count() {
            return sift_r3_host_prog_phase_op(row.phase);
        }
        if row.job != SIFT_JOB_NONE {
            return sift_job_name(row.job);
        }
        sift_r3_host_prog_am_op(row.am)
    }
}
pub(crate) unsafe fn sift_progress_notice(
    r: &CProgressRow,
    name: *const c_char,
    since: i64,
    next: *const c_char,
) {
    unsafe {
        if !sift_r3_host_prog_notices_enabled() {
            return;
        }
        let name_str = cstr_or_empty(name);
        let next_opt = (!next.is_null()).then(|| cstr_or_empty(next));
        let job_str = if r.job == SIFT_JOB_NONE {
            "build"
        } else {
            cstr_or_empty(sift_job_name(r.job))
        };
        let (now, sum, label) = if r.phase_seq == 0 {
            (0i64, CProgressSample::default(), "")
        } else {
            (
                sift_r3_host_now_us(),
                sift_progress_sum(r),
                cstr_or_empty(r.label.as_ptr()),
            )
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
        let mut cbuf: [c_char; 512] = [0; 512];
        copy_cstr(&mut cbuf, &msg);
        sift_r3_host_prog_emit_notice(cbuf.as_ptr());
    }
}
pub(crate) fn sift_rs_r3_prog_pages_to_bytes(pages: u64) -> CBoundValue {
    match pages_to_bytes(pages) {
        Some(b) => CBoundValue::known(b),
        None => CBoundValue::unknown(),
    }
}
pub(crate) unsafe fn sift_rs_r3_prog_count_workers(
    row: &CProgressRow,
    local: bool,
    sum: &mut CProgressSample,
    out_attached: *mut i32,
    out_finished: *mut i32,
) {
    unsafe {
        let (mut attached, mut finished) = (0i32, 0i32);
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
        if sum.loss == 0 && row.launched != finished {
            sum.loss = if local {
                super::progress::PROGRESS_MISSING
            } else {
                super::progress::PROGRESS_PARTIAL
            };
        }
    }
}
