use super::cache_prog::{sift_r3_host_my_db, sift_r3_host_phase_visit, sift_r3_host_prog_phase_count};
use super::pg;
use super::prog_sql::{
    Fields, IO_NAMES, PROG_LOSSES, PROG_STATES, Reading, ReportCtx, SIFT_BOUND_OBSERVED, SIFT_BOUND_UNBOUNDED,
    SIFT_REDUCE_GAUGE, datum_cstr, datum_lim_ids, datum_num, explain_resource, io_byte_name, phases_slice,
    resources_slice,
};
use crate::crt::host::prog_sql::{Sink, bounds_digest};
use crate::crt::host::sql_inspect;
use crate::crt::progress::{
    CBoundValue, CProgressRow, CProgressSample, IO_COUNT, IO_PAGES, IO_TEMP_BLKS_WRITTEN, IO_WAL_BYTES, IO_WAL_RECORDS,
    PROGRESS_SPILLING, PROGRESS_TRUNCATED, PROGRESS_WAITING, ProgressRead, SIFT_JOB_NONE, SIFT_JOB_ROLLUP,
    sift_progress_last, sift_progress_visit,
};
use crate::crt::progress_sql::{
    reason_text, sift_progress_sum, sift_rs_r3_prog_operation, sift_rs_r3_prog_pages_to_bytes,
};
use crate::crt::worker::sift_job_name;
use crate::crt::{PhaseVisit, cstr_or_empty};
use crate::csys::sql_api::opt_cstr;
use crate::csys::sql_status::scratch;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::PgExplainState;
use sift_host::SiftError;
use sift_maint::progress_snapshot::count_workers;
use sift_pg_base::cstr::from_chars;
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::sql_call::SetRows;
fn known(es: &PgExplainState, label: &CStr, value: CBoundValue) -> Result<(), SiftError> {
    Ok(if value.known { es.unsigned(label, value.value) } else { Ok(()) }?)
}
fn explain_reading(es: &PgExplainState, r: &CProgressRow, m: &Reading<'_>) -> Result<(), SiftError> {
    let s = &r.participants[0];
    let phases = phases_slice();
    let resources = resources_slice();
    let phase = &phases[r.phase as usize];
    es.open_group(c"Resource", None, true)?;
    if let Some(ri) = m.res_idx {
        let res = &resources[ri];
        explain_resource(es, ri as i32)?;
        es.text(c"Action", res.action.text())?;
        es.text(c"Owner ID", res.site.text())?;
        es.text(c"Bound Source", phase.source.text())?;
    } else {
        let ver = pg::sift_crt_pg_bounds_version() as i64;
        es.integer(c"Schema Version", ver)?;
        es.text(c"Schema Digest", bounds_digest())?;
        es.text(c"Operation ID", phase.operation.text())?;
        es.text(c"Phase ID", phase.id.text())?;
        es.text(c"Resource ID", m.id)?;
        es.text(c"Unit", m.unit)?;
        es.text(c"Kind", c"observed")?;
    }
    es.text(c"Path ID", phase.variant.text())?;
    if r.handle.generation != 0 {
        es.unsigned(c"Generation", r.handle.generation)?;
    }
    es.unsigned(c"Update Sequence", r.seq)?;
    es.unsigned(c"Phase Sequence", r.phase_seq)?;
    if r.pass != 0 {
        es.unsigned(c"Pass", r.pass)?;
    }
    es.text(c"Scope", c"aggregate")?;
    let st_lbl = if m.exceeded { c"exceeded" } else { PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)] };
    es.text(c"Status", st_lbl)?;
    let ms_lbl = if s.loss != 0 { c"incomplete" } else { m.state };
    es.text(c"Measurement State", ms_lbl)?;
    es.text(c"Bound State", m.bound_state)?;
    known(es, c"Effective Bound", m.bound)?;
    known(es, if m.gauge { c"Current Value" } else { c"Total" }, m.value)?;
    known(es, c"Concurrent Peak", m.peak)?;
    known(es, c"Reserved", m.reserved)?;
    if m.has_rem() {
        let used = if m.reserved.known { m.reserved.value } else { m.value.value };
        if used <= m.bound.value {
            es.unsigned(c"Remaining", m.bound.value - used)?;
        } else {
            let diff = used - m.bound.value;
            if diff <= i64::MAX as u64 {
                es.integer(c"Remaining", -(diff as i64))?;
            } else {
                es.words(c"Remaining", &format!("-{diff}"))?;
            }
        }
    }
    if s.loss != 0 {
        if let Some(lbl) = PROG_LOSSES.get(s.loss as usize).copied().flatten() {
            es.text(c"Reason", lbl)?;
        }
    }
    Ok(es.close_group(c"Resource", None, true)?)
}
fn emit_reading(
    out: &mut ReportCtx<'_, '_>,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
    m: &Reading<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let (rows, scratch) = match &mut out.sink {
            Sink::Explain(es) => return explain_reading(es, r, m),
            Sink::Rows { rows, scratch } => (rows, scratch),
        };
        let loss = if out.truncated { PROGRESS_TRUNCATED } else { s.loss };
        let phases = phases_slice();
        let resources = resources_slice();
        let p = (r.phase as usize != phases.len()).then(|| &phases[r.phase as usize]);
        let d = m.res_idx.map(|ri| &resources[ri]);
        let res = (|| -> Result<(), SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.mcxt().as_ptr().cast());
            let mut f = Fields::new();
            let src = if out.local { c"last" } else { c"live" };
            f.init_id(r.handle.epoch, src)?;
            f.put(5, r.rel as usize);
            f.put(6, r.heap as usize);
            if let Some(operation) = sift_rs_r3_prog_operation(r) {
                f.lbl(7, operation)?;
            }
            if r.handle.generation != 0 {
                f.put(8, r.handle.generation as usize);
            }
            if r.parent != 0 {
                f.put(9, r.parent as usize);
            }
            if let Some(ph) = p {
                f.lbl(10, ph.variant.text())?;
            }
            f.put(11, r.leader as u32 as usize);
            f.put(12, r.leader_start as usize);
            if ordinal >= 0 {
                f.put(13, ordinal as u32 as usize);
                f.put(14, s.pid as u32 as usize);
            }
            let scope = if ordinal < 0 { c"aggregate" } else { c"participant" };
            f.lbl(15, scope)?;
            f.put(16, r.planned as u32 as usize);
            if r.launched >= 0 {
                f.put(17, r.launched as u32 as usize);
            }
            f.put(18, out.attached as u32 as usize);
            f.put(19, out.finished as u32 as usize);
            f.lbl(21, p.map_or(from_chars(&r.label), |ph| ph.id.text()))?;
            f.put(22, r.phase_seq as usize);
            if r.pass != 0 {
                f.put(23, r.pass as usize);
            }
            let lbl_str = cstr_or_empty(r.label.as_ptr());
            if p.is_none() && r.phase_seq != 0 && (r.job != SIFT_JOB_NONE || lbl_str == "scan" || r.goal.known) {
                f.put(36, datum_num(s.done)?);
                if ordinal <= 0 {
                    f.qty(37, r.goal)?;
                }
                let unit = if lbl_str == "scan" { c"rows" } else { c"segments" };
                f.lbl(38, unit)?;
            }
            if s.state == PROGRESS_WAITING {
                let wait = if s.wait_event != 0 {
                    let name = super::pg_syms::pgstat_get_wait_event(s.wait_event).cast_mut().cast::<c_void>();
                    opt_cstr(name.cast::<c_char>())
                } else {
                    Some(c"AdvisoryLock")
                };
                if let Some(wait) = wait {
                    f.lbl(44, wait)?;
                }
                if s.wait_event == 0 {
                    f.lbl(45, c"advisory")?;
                }
                if wait == Some(c"SiftMaintenancePace") {
                    f.lbl(43, c"maintenance pace")?;
                }
            }
            if s.state == PROGRESS_SPILLING {
                f.lbl(42, c"build staging")?;
            }
            f.put(47, r.started as usize);
            f.put(48, s.updated as usize);
            f.put(49, if ordinal < 0 { r.seq } else { s.seq } as usize);
            f.lbl(24, m.id)?;
            f.lbl(25, m.unit)?;
            f.lbl(26, d.map_or(c"observed", |r| r.kind_name.text()))?;
            f.lbl(41, m.bound_state)?;
            f.qty(if m.gauge { 31 } else { 34 }, m.value)?;
            f.qty(32, m.reserved)?;
            f.qty(33, m.peak)?;
            if let Some(res) = d {
                f.lbl(20, res.site.text())?;
                f.lbl(27, phases[res.phase as usize].source.text())?;
                f.put(28, datum_lim_ids(res)?);
                f.qty(29, m.bound)?;
                f.lbl(30, res.action.text())?;
                if m.has_rem() {
                    let rhs = if m.reserved.known { f.v[32] } else { datum_num(m.value.value)? };
                    let diff_d = pg::sift_crt_pg_numeric_sub(f.v[29] as u64, rhs as u64)?;
                    f.put(35, diff_d as usize);
                }
            }
            let st_lbl =
                if m.exceeded { c"exceeded" } else { PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)] };
            f.lbl(39, st_lbl)?;
            let ms_lbl = if loss != 0 { c"incomplete" } else { m.state };
            f.lbl(40, ms_lbl)?;
            let reason = if loss != 0 { PROG_LOSSES.get(loss as usize).copied().flatten() } else { m.reason };
            if let Some(reason) = reason {
                f.lbl(46, reason)?;
            }
            rows.put(&f.v, &f.nulls)
        })();
        scratch.reset()?;
        res
    }
}
fn emit_sample_rows(
    out: &mut ReportCtx<'_, '_>,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlSampleRows as i32);
        let phase_count = sift_r3_host_prog_phase_count();
        let resources = resources_slice();
        if r.phase == phase_count {
            let lbl = cstr_or_empty(r.label.as_ptr());
            let build = r.job == SIFT_JOB_NONE;
            let scan = (build || r.job == SIFT_JOB_ROLLUP) && lbl == "scan";
            let mut m = Reading::obs(
                if scan { c"rows.done" } else { c"segments.done" },
                if scan { c"rows" } else { c"segments" },
                s.done,
            );
            m.bound_state = c"undeclared";
            if r.phase_seq == 0 || (build && !scan && !r.goal.known) {
                m.id = c"coverage";
                m.unit = c"count";
                m.value = CBoundValue::unknown();
                m.state = c"unavailable";
            }
            emit_reading(out, r, s, ordinal, &m)?;
            if scan && ordinal < 0 && r.job == SIFT_JOB_ROLLUP {
                emit_reading(out, r, s, ordinal, &Reading::obs(c"rows.copied", c"rows", r.copied))?;
                emit_reading(out, r, s, ordinal, &Reading::obs(c"rows.carried", c"rows", r.carried))?;
                if r.refresh_recorded {
                    let cand_rows = if r.goal.known { r.goal.value } else { 0 };
                    for &(name, unit, val) in &[
                        (c"granules.candidate", c"granules", u64::from(r.candidate_granules)),
                        (c"granules.decoded", c"granules", u64::from(r.decoded_granules)),
                        (c"rows.candidate", c"rows", cand_rows),
                        (c"bytes.candidate", c"bytes", r.candidate_bytes),
                        (c"bytes.decoded", c"bytes", r.decoded_bytes),
                        (c"payload.bytes.written", c"bytes", r.unique_written_bytes),
                    ] {
                        emit_reading(out, r, s, ordinal, &Reading::obs(name, unit, val))?;
                    }
                    let (rebuild, rc) = reason_text(r.rebuild_reasons, false);
                    let (defer, dc) = reason_text(r.defer_reasons, true);
                    let mut mr = Reading::obs(c"refresh.rebuild", c"count", rc);
                    mr.reason = Some(&rebuild);
                    emit_reading(out, r, s, ordinal, &mr)?;
                    let mut md = Reading::obs(c"refresh.defer", c"count", dc);
                    md.reason = Some(&defer);
                    emit_reading(out, r, s, ordinal, &md)?;
                }
            }
            if ordinal < 0 && r.job == SIFT_JOB_ROLLUP && r.inputs_recorded && (lbl == "checkpoint" || lbl == "publish")
            {
                for &(name, val) in
                    &[(c"inputs.published", r.inputs_published), (c"inputs.remaining", r.inputs_remaining)]
                {
                    emit_reading(out, r, s, ordinal, &Reading::obs(name, c"inputs", val))?;
                }
            }
            emit_reading(out, r, s, ordinal, &Reading::obs(c"bytes.written", c"bytes", s.bytes))?;
        }
        for i in 0..(r.ncells.max(0) as usize) {
            let ri = r.ids[i] as usize;
            let d = &resources[ri];
            let mut m = Reading {
                id: d.id.text(),
                unit: d.unit_name.text(),
                state: c"unavailable",
                bound_state: if r.bounds[i].known {
                    c"finite"
                } else if d.kind == SIFT_BOUND_OBSERVED {
                    c"observed_only"
                } else if d.kind == SIFT_BOUND_UNBOUNDED {
                    c"unbounded"
                } else {
                    c"pending"
                },
                reason: None,
                bound: r.bounds[i],
                value: CBoundValue::unknown(),
                peak: CBoundValue::unknown(),
                reserved: CBoundValue::unknown(),
                gauge: d.reduction == SIFT_REDUCE_GAUGE,
                exceeded: false,
                res_idx: Some(ri),
            };
            if (s.measured & (1u8 << i)) != 0 {
                m.state = c"measured";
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
            emit_reading(out, r, s, ordinal, &Reading::obs(name, unit, s.io[i]))?;
        }
        for i in 0..IO_COUNT {
            let Some(bname) = io_byte_name(i) else {
                continue;
            };
            let mut m = Reading::obs(bname, c"bytes", 0);
            m.value = sift_rs_r3_prog_pages_to_bytes(s.io[i]);
            if !m.value.known {
                m.state = c"incomplete";
            }
            emit_reading(out, r, s, ordinal, &m)?;
        }
        Ok(())
    }
}
fn row_visible(r: &CProgressRow, local: bool) -> Result<bool, SiftError> {
    unsafe {
        let my_db = sift_r3_host_my_db();
        let uid = sift_pg_sys::pg::GetUserId();
        let suid = sift_pg_sys::pg::GetSessionUserId();
        let may_stats = crate::crt::host::sql_inspect::sift_may_read_stats();
        if r.db != my_db || (local && r.session != suid) || (r.role != uid && (local || !may_stats)) {
            return Ok(false);
        }
        let visible = sift_pg_base::pg::guard(|| {
            let tup = sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::RELOID, r.rel as usize);
            let ok = !tup.is_null()
                && (*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_class>(tup)).relfilenode == r.file;
            if !tup.is_null() {
                sift_pg_sys::pg::ReleaseSysCache(tup);
            }
            ok
        })?;
        if !visible {
            return Ok(false);
        }
        if !sql_inspect::may_inspect_rel_inner(r.rel)? {
            return Ok(false);
        }
        sql_inspect::may_inspect_inner(r.heap)
    }
}
fn report_row(row: &CProgressRow, out: &mut ReportCtx<'_, '_>) -> Result<(), SiftError> {
    sift_r3_host_phase_visit(PhaseVisit::ProgressSqlReportRow as i32);
    let mut sum = sift_progress_sum(row);
    if !row_visible(row, out.local)? {
        return Ok(());
    }
    (out.attached, out.finished) = count_workers(row, out.local, &mut sum);
    emit_sample_rows(out, row, &sum, -1)?;
    for (i, sample) in row.participants.iter().enumerate() {
        if sample.pid != 0 {
            emit_sample_rows(out, row, sample, i as i32)?;
        }
    }
    Ok(())
}
pub(crate) fn sift_crt_resource_usage(rows: &mut SetRows<'_>) -> Result<(), SiftError> {
    // SAFETY: the backend reads its own progress records.
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlResourceUsage as i32);
        let sink = Sink::Rows { rows, scratch: scratch(c"sift resource row")? };
        let mut out = ReportCtx { sink, local: false, truncated: false, attached: 0, finished: 0 };
        let h = sift_progress_last();
        (|| {
            let (epoch, loss) = sift_progress_visit(ProgressRead::Registry, |row| report_row(row, &mut out))?;
            if epoch == 0 || crate::crt::host::sql_inspect::sift_may_read_stats() {
                let mut f = Fields::new();
                f.init_id(epoch, c"registry")?;
                f.lbl(24, c"lost.checkpoints")?;
                f.lbl(25, c"count")?;
                let (st_s, ms_s) = if epoch == 0 {
                    (c"unavailable", c"unavailable")
                } else if loss != 0 {
                    (c"saturated", c"incomplete")
                } else {
                    (c"available", c"measured")
                };
                f.lbl(39, st_s)?;
                f.lbl(40, ms_s)?;
                if epoch != 0 {
                    f.put(34, datum_num(loss)?);
                }
                if let Sink::Rows { rows, .. } = &mut out.sink {
                    rows.put(&f.v, &f.nulls)?;
                }
            }
            if let Some(hist) = h.as_ref() {
                out.local = true;
                out.truncated = hist.truncated;
                for row in &hist.rows[..hist.count.max(0) as usize] {
                    report_row(row, &mut out)?;
                }
            }
            Ok(())
        })()
    }
}
pub fn sift_progress_explain(es: &PgExplainState, phase: c_int, row: Option<&CProgressRow>) {
    // SAFETY: the state is that of the running EXPLAIN.
    unsafe {
        pg_global::result(|| {
            sift_r3_host_phase_visit(PhaseVisit::ProgressSqlExplain as i32);
            if es.is_text() {
                return Ok(());
            }
            es.open_group(c"Sift Resources", Some(c"Sift Resources"), false)?;
            if let Some(r) = row {
                let sink = Sink::Explain(es);
                let mut out = ReportCtx { sink, local: false, truncated: false, attached: 0, finished: 0 };
                emit_sample_rows(&mut out, r, &r.participants[0], -1)?;
            } else {
                for (i, res) in resources_slice().iter().enumerate() {
                    if res.phase == phase {
                        es.open_group(c"Resource", None, true)?;
                        explain_resource(es, i as i32)?;
                        es.close_group(c"Resource", None, true)?;
                    }
                }
            }
            Ok(es.close_group(c"Sift Resources", Some(c"Sift Resources"), false)?)
        });
    }
}
pub(super) fn progress_legacy_inner(r: &CProgressRow, rows: &mut SetRows<'_>) -> Result<(), SiftError> {
    let phase_count = sift_r3_host_prog_phase_count();
    if r.job == SIFT_JOB_NONE && r.phase != phase_count {
        return Ok(());
    }
    if !sql_inspect::may_inspect_rel_inner(r.rel)? {
        return Ok(());
    }
    let sum = sift_progress_sum(r);
    let mut v = [0usize; 17];
    let mut nulls = [false; 17];
    v[0] = r.leader as u32 as usize;
    v[1] = r.rel as usize;
    // SAFETY: a job name is null or a string literal.
    let job = if r.job != SIFT_JOB_NONE { unsafe { opt_cstr(sift_job_name(r.job)) } } else { Some(c"build") };
    v[2] = datum_cstr(job.unwrap_or_default())?;
    nulls[3] = r.label[0] == 0;
    v[3] = datum_cstr(from_chars(&r.label))?;
    v[4] = sum.done as usize;
    v[5] = r.goal.value as usize;
    v[6] = sum.bytes.wrapping_add(r.prior_bytes) as usize;
    v[7] = r.started as usize;
    nulls[8] = sum.mem_budget == 0 && sum.mem_bytes == 0;
    v[8] = sum.mem_bytes as usize;
    nulls[9] = sum.mem_budget == 0;
    v[9] = sum.mem_budget as usize;
    v[10] = r.prior_spills.wrapping_add(sum.spills) as usize;
    v[11] = r.prior_temp.wrapping_add(sum.io[IO_TEMP_BLKS_WRITTEN]).wrapping_mul(8192) as usize;
    nulls[12] = r.subphase[0] == 0;
    if !nulls[12] {
        v[12] = datum_cstr(from_chars(&r.subphase))?;
    }
    v[13] = r.copied as usize;
    v[14] = r.carried as usize;
    nulls[15] = !r.refresh_recorded && r.rebuild_reasons == 0;
    if !nulls[15] {
        v[15] = datum_cstr(&reason_text(r.rebuild_reasons, false).0)?;
    }
    nulls[16] = !r.refresh_recorded && r.defer_reasons == 0;
    if !nulls[16] {
        v[16] = datum_cstr(&reason_text(r.defer_reasons, true).0)?;
    }
    // SAFETY: each value was made for its column.
    unsafe { rows.put(&v, &nulls) }
}
