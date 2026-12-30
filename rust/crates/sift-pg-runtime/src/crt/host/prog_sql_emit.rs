use super::cache_prog::{
    sift_r3_host_mcxt_delete, sift_r3_host_my_db, sift_r3_host_phase_visit,
    sift_r3_host_prog_phase_count,
};
use super::pg;
use super::prog_sql::{
    ExplainEmitter, Fields, IO_NAMES, PROG_LOSSES, PROG_STATES, Reading, ReportCtx,
    SIFT_BOUND_OBSERVED, SIFT_BOUND_UNBOUNDED, SIFT_REDUCE_GAUGE, datum_cstr, datum_lim_ids,
    datum_num, io_byte_name, phases_slice, resources_slice,
};
use crate::crt::host::leaf::q;
use crate::crt::host::sql_inspect;
use crate::crt::progress::{
    CBoundValue, CProgressRow, CProgressSample, IO_COUNT, IO_PAGES, IO_TEMP_BLKS_WRITTEN,
    IO_WAL_BYTES, IO_WAL_RECORDS, PROGRESS_PARTICIPANTS, PROGRESS_SPILLING, PROGRESS_TRUNCATED,
    PROGRESS_WAITING, SIFT_JOB_NONE, SIFT_JOB_ROLLUP, sift_progress_last, sift_progress_visit,
};
use crate::crt::progress_sql::{
    sift_progress_sum, sift_rs_r3_prog_count_workers, sift_rs_r3_prog_format_reason,
    sift_rs_r3_prog_operation, sift_rs_r3_prog_pages_to_bytes,
};
use crate::crt::worker::sift_job_name;
use crate::crt::{PhaseVisit, cstr_or_empty};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgExplainState, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
unsafe fn explain_reading(
    es: *mut PgExplainState,
    r: &CProgressRow,
    m: &Reading,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let em = ExplainEmitter::new(es, err);
        let s = &r.participants[0];
        let phases = phases_slice();
        let resources = resources_slice();
        let phase = &phases[r.phase as usize];
        em.open(c"Resource", None, true)?;
        if let Some(ri) = m.res_idx {
            let res = &resources[ri];
            em.resource(ri as i32)?;
            em.text(c"Action", res.action)?;
            em.text(c"Owner ID", res.site)?;
            em.text(c"Bound Source", phase.source)?;
        } else {
            let ver = pg::sift_crt_pg_bounds_version() as i64;
            let dig = (pg::sift_crt_pg_bounds_digest() as usize as *mut u8).cast::<c_char>();
            em.int(c"Schema Version", ver)?;
            em.text(c"Schema Digest", dig)?;
            em.text(c"Operation ID", phase.operation)?;
            em.text(c"Phase ID", phase.id)?;
            em.text(c"Resource ID", m.id)?;
            em.text(c"Unit", m.unit)?;
            em.text(c"Kind", c"observed".as_ptr())?;
        }
        em.text(c"Path ID", phase.variant)?;
        em.opt_uint(
            c"Generation",
            (r.handle.generation != 0).then_some(r.handle.generation),
        )?;
        em.uint(c"Update Sequence", r.seq)?;
        em.uint(c"Phase Sequence", r.phase_seq)?;
        em.opt_uint(c"Pass", (r.pass != 0).then_some(r.pass))?;
        em.text(c"Scope", c"aggregate".as_ptr())?;
        let st_lbl = if m.exceeded {
            c"exceeded".as_ptr()
        } else {
            PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)].as_ptr()
        };
        em.text(c"Status", st_lbl)?;
        let ms_lbl = if s.loss != 0 {
            c"incomplete".as_ptr()
        } else {
            m.state
        };
        em.text(c"Measurement State", ms_lbl)?;
        em.text(c"Bound State", m.bound_state)?;
        em.opt_uint(c"Effective Bound", m.bound.known.then_some(m.bound.value))?;
        em.opt_uint(
            if m.gauge { c"Current Value" } else { c"Total" },
            m.value.known.then_some(m.value.value),
        )?;
        em.opt_uint(c"Concurrent Peak", m.peak.known.then_some(m.peak.value))?;
        em.opt_uint(c"Reserved", m.reserved.known.then_some(m.reserved.value))?;
        if m.has_rem() {
            let used = if m.reserved.known {
                m.reserved.value
            } else {
                m.value.value
            };
            if used <= m.bound.value {
                em.uint(c"Remaining", m.bound.value - used)?;
            } else {
                let diff = used - m.bound.value;
                if diff <= i64::MAX as u64 {
                    em.int(c"Remaining", -(diff as i64))?;
                } else {
                    let s = format!("-{diff}\0");
                    em.text(c"Remaining", s.as_ptr().cast())?;
                }
            }
        }
        if s.loss != 0 {
            if let Some(lbl) = PROG_LOSSES.get(s.loss as usize).copied().flatten() {
                em.text(c"Reason", lbl.as_ptr())?;
            }
        }
        em.close(c"Resource", None, true)
    }
}
fn emit_reading(
    out: &mut ReportCtx,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
    m: &Reading,
) -> Result<(), SiftStatus> {
    unsafe {
        let err = out.err;
        if !out.es.is_null() {
            return explain_reading(out.es, r, m, err);
        }
        let loss = if out.truncated {
            PROGRESS_TRUNCATED
        } else {
            s.loss
        };
        let phases = phases_slice();
        let resources = resources_slice();
        let p = (r.phase as usize != phases.len()).then(|| &phases[r.phase as usize]);
        let d = m.res_idx.map(|ri| &resources[ri]);
        let old = pg::sift_crt_pg_switch_context(out.scratch.cast()) as usize as *mut HostMemCtx;
        let res = (|| -> Result<(), SiftStatus> {
            let mut f = Fields::new();
            let src = if out.local { c"last" } else { c"live" };
            f.init_id(r.handle.epoch, src, err)?;
            f.put(5, r.rel as usize);
            f.put(6, r.heap as usize);
            f.lbl(7, sift_rs_r3_prog_operation(r), err)?;
            if r.handle.generation != 0 {
                f.put(8, r.handle.generation as usize);
            }
            if r.parent != 0 {
                f.put(9, r.parent as usize);
            }
            if let Some(ph) = p {
                f.lbl(10, ph.variant, err)?;
            }
            f.put(11, r.leader as u32 as usize);
            f.put(12, r.leader_start as usize);
            if ordinal >= 0 {
                f.put(13, ordinal as u32 as usize);
                f.put(14, s.pid as u32 as usize);
            }
            let scope = if ordinal < 0 {
                c"aggregate"
            } else {
                c"participant"
            };
            f.lbl(15, scope.as_ptr(), err)?;
            f.put(16, r.planned as u32 as usize);
            if r.launched >= 0 {
                f.put(17, r.launched as u32 as usize);
            }
            f.put(18, out.attached as u32 as usize);
            f.put(19, out.finished as u32 as usize);
            f.lbl(21, p.map_or(r.label.as_ptr(), |ph| ph.id), err)?;
            f.put(22, r.phase_seq as usize);
            if r.pass != 0 {
                f.put(23, r.pass as usize);
            }
            let lbl_str = cstr_or_empty(r.label.as_ptr());
            if p.is_none()
                && r.phase_seq != 0
                && (r.job != SIFT_JOB_NONE || lbl_str == "scan" || r.goal.known)
            {
                f.put(36, datum_num(s.done, err)?);
                if ordinal <= 0 {
                    f.qty(37, r.goal, err)?;
                }
                let unit = if lbl_str == "scan" {
                    c"rows"
                } else {
                    c"segments"
                };
                f.lbl(38, unit.as_ptr(), err)?;
            }
            if s.state == PROGRESS_WAITING {
                let wait_p = if s.wait_event != 0 {
                    super::pg_syms::pgstat_get_wait_event(s.wait_event)
                        .cast_mut()
                        .cast::<c_void>()
                        .cast::<c_char>()
                } else {
                    c"AdvisoryLock".as_ptr()
                };
                f.lbl(44, wait_p, err)?;
                if s.wait_event == 0 {
                    f.lbl(45, c"advisory".as_ptr(), err)?;
                }
                if !wait_p.is_null() && cstr_or_empty(wait_p) == "SiftMaintenancePace" {
                    f.lbl(43, c"maintenance pace".as_ptr(), err)?;
                }
            }
            if s.state == PROGRESS_SPILLING {
                f.lbl(42, c"build staging".as_ptr(), err)?;
            }
            f.put(47, r.started as usize);
            f.put(48, s.updated as usize);
            f.put(49, if ordinal < 0 { r.seq } else { s.seq } as usize);
            f.lbl(24, m.id, err)?;
            f.lbl(25, m.unit, err)?;
            f.lbl(26, d.map_or(c"observed".as_ptr(), |r| r.kind_name), err)?;
            f.lbl(41, m.bound_state, err)?;
            f.qty(if m.gauge { 31 } else { 34 }, m.value, err)?;
            f.qty(32, m.reserved, err)?;
            f.qty(33, m.peak, err)?;
            if let Some(res) = d {
                f.lbl(20, res.site, err)?;
                f.lbl(27, phases[res.phase as usize].source, err)?;
                f.put(28, datum_lim_ids(res, err)?);
                f.qty(29, m.bound, err)?;
                f.lbl(30, res.action, err)?;
                if m.has_rem() {
                    let rhs = if m.reserved.known {
                        f.v[32]
                    } else {
                        datum_num(m.value.value, err)?
                    };
                    let diff_d: u64 = super::ret_val(|result| {
                        pg::sift_crt_pg_numeric_sub(f.v[29] as u64, rhs as u64, result, err)
                    })?;
                    f.put(35, diff_d as usize);
                }
            }
            let st_lbl = if m.exceeded {
                c"exceeded".as_ptr()
            } else {
                PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)].as_ptr()
            };
            f.lbl(39, st_lbl, err)?;
            let ms_lbl = if loss != 0 {
                c"incomplete".as_ptr()
            } else {
                m.state
            };
            f.lbl(40, ms_lbl, err)?;
            let reason_p = if loss != 0 {
                PROG_LOSSES
                    .get(loss as usize)
                    .copied()
                    .flatten()
                    .map_or(ptr::null(), CStr::as_ptr)
            } else {
                m.reason
            };
            f.lbl(46, reason_p, err)?;
            super::crt_put_srf_row(out.rsi.cast(), &f.v, &f.nulls, err).into_result()
        })();
        pg::sift_crt_pg_switch_context(old.cast());
        super::pg_syms::MemoryContextReset(out.scratch);
        res
    }
}
fn emit_sample_rows(
    out: &mut ReportCtx,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
) -> Result<(), SiftStatus> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlSampleRows as i32);
        let phase_count = sift_r3_host_prog_phase_count();
        let resources = resources_slice();
        if r.phase == phase_count {
            let lbl = cstr_or_empty(r.label.as_ptr());
            let build = r.job == SIFT_JOB_NONE;
            let scan = (build || r.job == SIFT_JOB_ROLLUP) && lbl == "scan";
            let mut m = Reading::obs(
                if scan {
                    c"rows.done".as_ptr()
                } else {
                    c"segments.done".as_ptr()
                },
                if scan {
                    c"rows".as_ptr()
                } else {
                    c"segments".as_ptr()
                },
                s.done,
            );
            m.bound_state = c"undeclared".as_ptr();
            if r.phase_seq == 0 || (build && !scan && !r.goal.known) {
                m.id = c"coverage".as_ptr();
                m.unit = c"count".as_ptr();
                m.value = CBoundValue::unknown();
                m.state = c"unavailable".as_ptr();
            }
            emit_reading(out, r, s, ordinal, &m)?;
            if scan && ordinal < 0 && r.job == SIFT_JOB_ROLLUP {
                emit_reading(
                    out,
                    r,
                    s,
                    ordinal,
                    &Reading::obs(c"rows.copied".as_ptr(), c"rows".as_ptr(), r.copied),
                )?;
                emit_reading(
                    out,
                    r,
                    s,
                    ordinal,
                    &Reading::obs(c"rows.carried".as_ptr(), c"rows".as_ptr(), r.carried),
                )?;
                if r.refresh_recorded {
                    let mut rbuf: [c_char; 160] = [0; 160];
                    let mut dbuf: [c_char; 160] = [0; 160];
                    let cand_rows = if r.goal.known { r.goal.value } else { 0 };
                    for &(name, unit, val) in &[
                        (
                            c"granules.candidate",
                            c"granules",
                            u64::from(r.candidate_granules),
                        ),
                        (
                            c"granules.decoded",
                            c"granules",
                            u64::from(r.decoded_granules),
                        ),
                        (c"rows.candidate", c"rows", cand_rows),
                        (c"bytes.candidate", c"bytes", r.candidate_bytes),
                        (c"bytes.decoded", c"bytes", r.decoded_bytes),
                        (c"payload.bytes.written", c"bytes", r.unique_written_bytes),
                    ] {
                        emit_reading(
                            out,
                            r,
                            s,
                            ordinal,
                            &Reading::obs(name.as_ptr(), unit.as_ptr(), val),
                        )?;
                    }
                    let rc = sift_rs_r3_prog_format_reason(
                        r.rebuild_reasons,
                        false,
                        rbuf.as_mut_ptr(),
                        rbuf.len(),
                    );
                    let dc = sift_rs_r3_prog_format_reason(
                        r.defer_reasons,
                        true,
                        dbuf.as_mut_ptr(),
                        dbuf.len(),
                    );
                    let mut mr = Reading::obs(c"refresh.rebuild".as_ptr(), c"count".as_ptr(), rc);
                    mr.reason = rbuf.as_ptr();
                    emit_reading(out, r, s, ordinal, &mr)?;
                    let mut md = Reading::obs(c"refresh.defer".as_ptr(), c"count".as_ptr(), dc);
                    md.reason = dbuf.as_ptr();
                    emit_reading(out, r, s, ordinal, &md)?;
                }
            }
            if ordinal < 0
                && r.job == SIFT_JOB_ROLLUP
                && r.inputs_recorded
                && (lbl == "checkpoint" || lbl == "publish")
            {
                for &(name, val) in &[
                    (c"inputs.published", r.inputs_published),
                    (c"inputs.remaining", r.inputs_remaining),
                ] {
                    emit_reading(
                        out,
                        r,
                        s,
                        ordinal,
                        &Reading::obs(name.as_ptr(), c"inputs".as_ptr(), val),
                    )?;
                }
            }
            emit_reading(
                out,
                r,
                s,
                ordinal,
                &Reading::obs(c"bytes.written".as_ptr(), c"bytes".as_ptr(), s.bytes),
            )?;
        }
        for i in 0..(r.ncells.max(0) as usize) {
            let ri = r.ids[i] as usize;
            let d = &resources[ri];
            let mut m = Reading {
                id: d.id,
                unit: d.unit_name,
                state: c"unavailable".as_ptr(),
                bound_state: if r.bounds[i].known {
                    c"finite".as_ptr()
                } else if d.kind == SIFT_BOUND_OBSERVED {
                    c"observed_only".as_ptr()
                } else if d.kind == SIFT_BOUND_UNBOUNDED {
                    c"unbounded".as_ptr()
                } else {
                    c"pending".as_ptr()
                },
                reason: ptr::null(),
                bound: r.bounds[i],
                value: CBoundValue::unknown(),
                peak: CBoundValue::unknown(),
                reserved: CBoundValue::unknown(),
                gauge: d.reduction == SIFT_REDUCE_GAUGE,
                exceeded: false,
                res_idx: Some(ri),
            };
            if (s.measured & (1u8 << i)) != 0 {
                m.state = c"measured".as_ptr();
                m.value = CBoundValue::known(s.value[i]);
                m.exceeded = m.bound.known && s.peak[i] > m.bound.value;
                if m.gauge {
                    m.peak = CBoundValue::known(s.peak[i]);
                }
                if (s.grants & (1u8 << i)) != 0 {
                    m.reserved = CBoundValue::known(s.reserved[i]);
                }
            }
            emit_reading(out, r, s, ordinal, &m)?;
        }
        for (i, name) in IO_NAMES.iter().enumerate() {
            let unit = if i == IO_WAL_BYTES {
                c"bytes"
            } else if i < IO_WAL_RECORDS || i == IO_PAGES {
                c"pages"
            } else {
                c"count"
            };
            emit_reading(
                out,
                r,
                s,
                ordinal,
                &Reading::obs(name.as_ptr(), unit.as_ptr(), s.io[i]),
            )?;
        }
        for i in 0..IO_COUNT {
            let Some(bname) = io_byte_name(i) else {
                continue;
            };
            let mut m = Reading::obs(bname.as_ptr(), c"bytes".as_ptr(), 0);
            m.value = sift_rs_r3_prog_pages_to_bytes(s.io[i]);
            if !m.value.known {
                m.state = c"incomplete".as_ptr();
            }
            emit_reading(out, r, s, ordinal, &m)?;
        }
        Ok(())
    }
}
unsafe fn row_visible(
    r: &CProgressRow,
    local: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let my_db = sift_r3_host_my_db();
        let uid = super::pg_syms::GetUserId();
        let suid = super::pg_syms::GetSessionUserId();
        let may_stats = q::may_read_stats() != 0;
        if r.db != my_db || (local && r.session != suid) || (r.role != uid && (local || !may_stats))
        {
            return Ok(false);
        }
        let mut ok = false;
        let st = super::return_value(&mut ok, |result| {
            pg::sift_crt_pg_row_visible(u64::from(r.rel), u64::from(r.file), result, err)
        });
        st.into_result()?;
        if !ok {
            return Ok(false);
        }
        let vis_rel = sql_inspect::may_inspect_rel_inner(r.rel, err)?;
        if !vis_rel {
            return Ok(false);
        }
        sql_inspect::may_inspect_inner(r.heap, err)
    }
}
unsafe extern "C" fn report_row_cb(r: *const CProgressRow, arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
    unsafe {
        let out = &mut *arg.cast::<ReportCtx>();
        if out.status != SiftStatus::Ok {
            return;
        }
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlReportRow as i32);
        let row = &*r;
        let mut sum = sift_progress_sum(&*r);
        match row_visible(row, out.local, out.err) {
            Ok(false) => return,
            Err(st) => {
                out.status = st;
                return;
            }
            Ok(true) => {}
        }
        sift_rs_r3_prog_count_workers(
            &*r,
            out.local,
            &mut sum,
            &mut out.attached,
            &mut out.finished,
        );
        out.status = emit_sample_rows(out, row, &sum, -1)
            .err()
            .unwrap_or(SiftStatus::Ok);
        if out.status != SiftStatus::Ok {
            return;
        }
        for i in 0..PROGRESS_PARTICIPANTS {
            if row.participants[i].pid != 0 {
                out.status = emit_sample_rows(out, row, &row.participants[i], i as i32)
                    .err()
                    .unwrap_or(SiftStatus::Ok);
                if out.status != SiftStatus::Ok {
                    return;
                }
            }
        }
    }
})
}
pub(crate) unsafe fn sift_crt_resource_usage(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlResourceUsage as i32);
        let mut rsi = ptr::null_mut();
        st_try!(super::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        }));
        let mut scratch = ptr::null_mut();
        st_try!(super::return_value(&mut scratch, |result| {
            pg::sift_crt_pg_create_allocset(
                ptr::null_mut(),
                c"sift resource row".as_ptr().cast_mut().cast(),
                result,
                err,
            )
        }));
        let mut out = ReportCtx {
            rsi,
            es: ptr::null_mut(),
            scratch,
            local: false,
            truncated: false,
            attached: 0,
            finished: 0,
            err,
            status: SiftStatus::Ok,
        };
        let h = sift_progress_last();
        let mut loss = 0u64;
        let mut epoch = 0i64;
        sift_progress_visit(
            Some(report_row_cb),
            (&raw mut out).cast(),
            &mut loss,
            &mut epoch,
        );
        if out.status == SiftStatus::Ok && (epoch == 0 || q::may_read_stats() != 0) {
            out.status = (|| -> Result<(), SiftStatus> {
                let mut f = Fields::new();
                f.init_id(epoch, c"registry", err)?;
                f.lbl(24, c"lost.checkpoints".as_ptr(), err)?;
                f.lbl(25, c"count".as_ptr(), err)?;
                let (st_s, ms_s) = if epoch == 0 {
                    (c"unavailable", c"unavailable")
                } else if loss != 0 {
                    (c"saturated", c"incomplete")
                } else {
                    (c"available", c"measured")
                };
                f.lbl(39, st_s.as_ptr(), err)?;
                f.lbl(40, ms_s.as_ptr(), err)?;
                if epoch != 0 {
                    f.put(34, datum_num(loss, err)?);
                }
                super::crt_put_srf_row(out.rsi.cast(), &f.v, &f.nulls, err).into_result()
            })()
            .err()
            .unwrap_or(SiftStatus::Ok);
        }
        if out.status == SiftStatus::Ok && !h.is_null() {
            let hist = &*h;
            out.local = true;
            out.truncated = hist.truncated;
            for i in 0..(hist.count.max(0) as usize) {
                report_row_cb(&hist.rows[i], (&raw mut out).cast());
                if out.status != SiftStatus::Ok {
                    break;
                }
            }
        }
        sift_r3_host_mcxt_delete(scratch);
        out.status
    }
}
pub unsafe fn sift_progress_explain(
    es: *mut PgExplainState,
    phase: c_int,
    row: *const CProgressRow,
) {
    unsafe {
        pg_global::call(|eb| {
            (|| -> Result<(), SiftStatus> {
                sift_r3_host_phase_visit(PhaseVisit::ProgressSqlExplain as i32);
                if pg::sift_crt_pg_explain_text_format(es) != 0 {
                    return Ok(());
                }
                let em = ExplainEmitter::new(es, eb);
                em.open(c"Sift Resources", Some(c"Sift Resources"), false)?;
                if !row.is_null() {
                    let r = &*row;
                    let mut out = ReportCtx {
                        rsi: ptr::null_mut(),
                        es,
                        scratch: ptr::null_mut(),
                        local: false,
                        truncated: false,
                        attached: 0,
                        finished: 0,
                        err: eb,
                        status: SiftStatus::Ok,
                    };
                    emit_sample_rows(&mut out, r, &r.participants[0], -1)?;
                } else {
                    for (i, res) in resources_slice().iter().enumerate() {
                        if res.phase == phase {
                            em.open(c"Resource", None, true)?;
                            em.resource(i as i32)?;
                            em.close(c"Resource", None, true)?;
                        }
                    }
                }
                em.close(c"Sift Resources", Some(c"Sift Resources"), false)
            })()
            .err()
            .unwrap_or(SiftStatus::Ok)
        });
    }
}
unsafe fn progress_legacy_inner(
    r: &CProgressRow,
    rsi: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let phase_count = sift_r3_host_prog_phase_count();
    if r.job == SIFT_JOB_NONE && r.phase != phase_count {
        return Ok(());
    }
    if !unsafe { sql_inspect::may_inspect_rel_inner(r.rel, err)? } {
        return Ok(());
    }
    let sum = sift_progress_sum(r);
    let mut v = [0usize; 17];
    let mut nulls = [false; 17];
    let mut rbuf: [c_char; 160] = [0; 160];
    let mut dbuf: [c_char; 160] = [0; 160];
    v[0] = r.leader as u32 as usize;
    v[1] = r.rel as usize;
    let job_s = if r.job != SIFT_JOB_NONE {
        sift_job_name(r.job)
    } else {
        c"build".as_ptr()
    };
    v[2] = unsafe { datum_cstr(job_s, err)? };
    nulls[3] = r.label[0] == 0;
    v[3] = unsafe { datum_cstr(r.label.as_ptr(), err)? };
    v[4] = sum.done as usize;
    v[5] = r.goal.value as usize;
    v[6] = sum.bytes.wrapping_add(r.prior_bytes) as usize;
    v[7] = r.started as usize;
    nulls[8] = sum.mem_budget == 0 && sum.mem_bytes == 0;
    v[8] = sum.mem_bytes as usize;
    nulls[9] = sum.mem_budget == 0;
    v[9] = sum.mem_budget as usize;
    v[10] = r.prior_spills.wrapping_add(sum.spills) as usize;
    v[11] = r
        .prior_temp
        .wrapping_add(sum.io[IO_TEMP_BLKS_WRITTEN])
        .wrapping_mul(8192) as usize;
    nulls[12] = r.subphase[0] == 0;
    if !nulls[12] {
        v[12] = unsafe { datum_cstr(r.subphase.as_ptr(), err)? };
    }
    v[13] = r.copied as usize;
    v[14] = r.carried as usize;
    nulls[15] = !r.refresh_recorded && r.rebuild_reasons == 0;
    if !nulls[15] {
        let _ = unsafe {
            sift_rs_r3_prog_format_reason(r.rebuild_reasons, false, rbuf.as_mut_ptr(), rbuf.len())
        };
        v[15] = unsafe { datum_cstr(rbuf.as_ptr(), err)? };
    }
    nulls[16] = !r.refresh_recorded && r.defer_reasons == 0;
    if !nulls[16] {
        let _ = unsafe {
            sift_rs_r3_prog_format_reason(r.defer_reasons, true, dbuf.as_mut_ptr(), dbuf.len())
        };
        v[16] = unsafe { datum_cstr(dbuf.as_ptr(), err)? };
    }
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            v.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
        .into_result()
    }
}
pub(super) struct LegacyCtx {
    pub(super) rsi: *mut u8,
    pub(super) err: *mut SiftErrBuf,
    pub(super) status: SiftStatus,
}
pub(super) unsafe extern "C" fn legacy_visit_cb(r: *const CProgressRow, arg: *mut c_void) {
    unsafe {
        let ctx = &mut *arg.cast::<LegacyCtx>();
        if ctx.status == SiftStatus::Ok {
            ctx.status = progress_legacy_inner(&*r, ctx.rsi, ctx.err)
                .err()
                .unwrap_or(SiftStatus::Ok);
        }
    }
}
pub(crate) use super::prog_sql_rows::*;
