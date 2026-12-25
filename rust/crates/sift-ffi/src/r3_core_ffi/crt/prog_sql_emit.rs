//! Progress SQL SRF and Explain orchestration (part 2: usage, explain, legacy, test frames).

use super::cache_prog::{
    sift_r3_host_mcxt_delete, sift_r3_host_my_db, sift_r3_host_phase_visit,
    sift_r3_host_prog_phase_count, sift_r3_host_prog_test_off,
};
use super::prog_sql::{
    Fields, IO_NAMES, PROG_LOSSES, PROG_STATES, Reading, ReportCtx, SIFT_BOUND_OBSERVED,
    SIFT_BOUND_UNBOUNDED, SIFT_REDUCE_GAUGE, datum_cstr, datum_lim_ids, datum_num, explain_close,
    explain_int, explain_open, explain_resource_inner, explain_text, explain_uint, io_byte_name,
    phases_slice, resources_slice,
};
use super::{
    ERRCODE_INVALID_PARAM, ERRCODE_OBJECT_NOT_IN_PREREQ, OP_DATUM_NUMERIC_SUB,
    OP_MCXT_CREATE_ALLOCSET, OP_PROG_PHASE_INPUTS, OP_PROG_ROW_VIS_SYS, OP_PROG_TEST_OPEN,
    OP_SRF_INIT, OP_TUPLESTORE_PUT, Q_BOUNDS_DIGEST, Q_BOUNDS_VER, Q_EXPLAIN_IS_TEXT,
    Q_MAY_READ_STATS, Q_MCXT_RESET, Q_MCXT_SWITCH, Q_PROG_CLOSE_REL, Q_PROG_CONSTS, Q_USER_IDS,
    Q_WAIT_EVENT_NAME, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr, crt_ret_u64,
    crt_void, set_pg_err,
};
use crate::r3_core_ffi::progress::{
    CBoundValue, CProgressHandle, CProgressRow, CProgressSample, IO_COUNT, IO_PAGES,
    IO_TEMP_BLKS_WRITTEN, IO_WAL_BYTES, IO_WAL_RECORDS, PROGRESS_HISTORY, PROGRESS_PARTICIPANTS,
    PROGRESS_SPILLING, PROGRESS_TRUNCATED, PROGRESS_WAITING, SIFT_JOB_NONE, SIFT_JOB_ROLLUP,
    sift_progress_last, sift_progress_visit,
};
#[cfg(feature = "testing")]
use crate::r3_core_ffi::progress_ops::sift_progress_test_state;
use crate::r3_core_ffi::progress_ops::{
    sift_progress_attach, sift_progress_build, sift_progress_build_end, sift_progress_build_rows,
    sift_progress_detach, sift_progress_end, sift_progress_enter, sift_progress_inputs,
    sift_progress_page, sift_progress_reservation,
};
use crate::r3_core_ffi::progress_sql::{
    sift_progress_sum, sift_rs_r3_prog_count_workers, sift_rs_r3_prog_format_reason,
    sift_rs_r3_prog_operation, sift_rs_r3_prog_pages_to_bytes,
};
use crate::r3_core_ffi::worker::sift_job_name;
use crate::r3_core_ffi::{R3PhaseVisit, cstr_or_empty, pg_rs_call, st_try};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

unsafe fn explain_reading(
    es: *mut c_void,
    r: &CProgressRow,
    m: &Reading,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = &r.participants[0];
    // SAFETY: static tables owned by C.
    let phases = unsafe { phases_slice() };
    let resources = unsafe { resources_slice() };
    let phase = &phases[r.phase as usize];
    // SAFETY: emits EXPLAIN group & properties via `SIFT_HOST_TRY`.
    unsafe {
        st_try!(explain_open(es, c"Resource", None, true, err));
        if let Some(ri) = m.res_idx {
            let res = &resources[ri];
            st_try!(explain_resource_inner(es, ri as c_int, err));
            st_try!(explain_text(es, c"Action", res.action, err));
            st_try!(explain_text(es, c"Owner ID", res.site, err));
            st_try!(explain_text(es, c"Bound Source", phase.source, err));
        } else {
            let ver = crt_q(Q_BOUNDS_VER, ptr::null(), ptr::null(), 0) as i64;
            let dig = crt_q_ptr(Q_BOUNDS_DIGEST, ptr::null(), ptr::null(), 0).cast::<c_char>();
            st_try!(explain_int(es, c"Schema Version", ptr::null(), ver, err));
            st_try!(explain_text(es, c"Schema Digest", dig, err));
            st_try!(explain_text(es, c"Operation ID", phase.operation, err));
            st_try!(explain_text(es, c"Phase ID", phase.id, err));
            st_try!(explain_text(es, c"Resource ID", m.id, err));
            st_try!(explain_text(es, c"Unit", m.unit, err));
            st_try!(explain_text(es, c"Kind", c"observed".as_ptr(), err));
        }
        st_try!(explain_text(es, c"Path ID", phase.variant, err));
        if r.handle.generation != 0 {
            st_try!(explain_uint(
                es,
                c"Generation",
                ptr::null(),
                r.handle.generation,
                err
            ));
        }
        st_try!(explain_uint(
            es,
            c"Update Sequence",
            ptr::null(),
            r.seq,
            err
        ));
        st_try!(explain_uint(
            es,
            c"Phase Sequence",
            ptr::null(),
            r.phase_seq,
            err
        ));
        if r.pass != 0 {
            st_try!(explain_uint(es, c"Pass", ptr::null(), r.pass, err));
        }
        st_try!(explain_text(es, c"Scope", c"aggregate".as_ptr(), err));
        let st_lbl = if m.exceeded {
            c"exceeded".as_ptr()
        } else {
            PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)].as_ptr()
        };
        st_try!(explain_text(es, c"Status", st_lbl, err));
        let ms_lbl = if s.loss != 0 {
            c"incomplete".as_ptr()
        } else {
            m.state
        };
        st_try!(explain_text(es, c"Measurement State", ms_lbl, err));
        st_try!(explain_text(es, c"Bound State", m.bound_state, err));
        if m.bound.known {
            st_try!(explain_uint(
                es,
                c"Effective Bound",
                ptr::null(),
                m.bound.value,
                err
            ));
        }
        if m.value.known {
            let k = if m.gauge { c"Current Value" } else { c"Total" };
            st_try!(explain_uint(es, k, ptr::null(), m.value.value, err));
        }
        if m.peak.known {
            st_try!(explain_uint(
                es,
                c"Concurrent Peak",
                ptr::null(),
                m.peak.value,
                err
            ));
        }
        if m.reserved.known {
            st_try!(explain_uint(
                es,
                c"Reserved",
                ptr::null(),
                m.reserved.value,
                err
            ));
        }
        if m.has_rem() {
            let used = if m.reserved.known {
                m.reserved.value
            } else {
                m.value.value
            };
            if used <= m.bound.value {
                st_try!(explain_uint(
                    es,
                    c"Remaining",
                    ptr::null(),
                    m.bound.value - used,
                    err
                ));
            } else {
                let diff = used - m.bound.value;
                if diff <= i64::MAX as u64 {
                    st_try!(explain_int(
                        es,
                        c"Remaining",
                        ptr::null(),
                        -(diff as i64),
                        err
                    ));
                } else {
                    let s = format!("-{diff}\0");
                    st_try!(explain_text(es, c"Remaining", s.as_ptr().cast(), err));
                }
            }
        }
        if s.loss != 0 {
            if let Some(lbl) = PROG_LOSSES.get(s.loss as usize).copied().flatten() {
                st_try!(explain_text(es, c"Reason", lbl.as_ptr(), err));
            }
        }
        explain_close(es, c"Resource", None, true, err)
    }
}

unsafe fn emit_reading(
    out: &mut ReportCtx,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
    m: &Reading,
) -> SiftStatus {
    let err = out.err;
    if !out.es.is_null() {
        // SAFETY: emits EXPLAIN reading.
        return unsafe { explain_reading(out.es, r, m, err) };
    }
    let loss = if out.truncated {
        PROGRESS_TRUNCATED
    } else {
        s.loss
    };
    // SAFETY: static phase/resource tables.
    let phases = unsafe { phases_slice() };
    let resources = unsafe { resources_slice() };
    let p = (r.phase as usize != phases.len()).then(|| &phases[r.phase as usize]);
    let d = m.res_idx.map(|ri| &resources[ri]);
    let old = unsafe { crt_q_ptr(Q_MCXT_SWITCH, out.scratch, ptr::null(), 0) };

    let st = (|| -> SiftStatus {
        let mut f = Fields::new();
        let src = if out.local { c"last" } else { c"live" };
        st_try!(unsafe { f.init_id(r.handle.epoch, src, err) });
        f.put(5, r.rel as usize);
        f.put(6, r.heap as usize);
        let op = unsafe { sift_rs_r3_prog_operation(r) };
        st_try!(unsafe { f.lbl(7, op, err) });
        if r.handle.generation != 0 {
            f.put(8, r.handle.generation as usize);
        }
        if r.parent != 0 {
            f.put(9, r.parent as usize);
        }
        if let Some(ph) = p {
            st_try!(unsafe { f.lbl(10, ph.variant, err) });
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
        st_try!(unsafe { f.lbl(15, scope.as_ptr(), err) });
        f.put(16, r.planned as u32 as usize);
        if r.launched >= 0 {
            f.put(17, r.launched as u32 as usize);
        }
        f.put(18, out.attached as u32 as usize);
        f.put(19, out.finished as u32 as usize);
        st_try!(unsafe { f.lbl(21, p.map_or(r.label.as_ptr(), |ph| ph.id), err) });
        f.put(22, r.phase_seq as usize);
        if r.pass != 0 {
            f.put(23, r.pass as usize);
        }
        let lbl_str = unsafe { cstr_or_empty(r.label.as_ptr()) };
        if p.is_none()
            && r.phase_seq != 0
            && (r.job != SIFT_JOB_NONE || lbl_str == "scan" || r.goal.known)
        {
            let dn = match unsafe { datum_num(s.done, err) } {
                Ok(d) => d,
                Err(st) => return st,
            };
            f.put(36, dn);
            if ordinal <= 0 {
                st_try!(unsafe { f.qty(37, r.goal, err) });
            }
            let unit = if lbl_str == "scan" {
                c"rows"
            } else {
                c"segments"
            };
            st_try!(unsafe { f.lbl(38, unit.as_ptr(), err) });
        }
        if s.state == PROGRESS_WAITING {
            let wait_p = if s.wait_event != 0 {
                unsafe {
                    crt_q_ptr(
                        Q_WAIT_EVENT_NAME,
                        ptr::null(),
                        ptr::null(),
                        i64::from(s.wait_event),
                    )
                    .cast::<c_char>()
                }
            } else {
                c"AdvisoryLock".as_ptr()
            };
            st_try!(unsafe { f.lbl(44, wait_p, err) });
            if s.wait_event == 0 {
                st_try!(unsafe { f.lbl(45, c"advisory".as_ptr(), err) });
            }
            if !wait_p.is_null() && unsafe { cstr_or_empty(wait_p) } == "SiftMaintenancePace" {
                st_try!(unsafe { f.lbl(43, c"maintenance pace".as_ptr(), err) });
            }
        }
        if s.state == PROGRESS_SPILLING {
            st_try!(unsafe { f.lbl(42, c"build staging".as_ptr(), err) });
        }
        f.put(47, r.started as usize);
        f.put(48, s.updated as usize);
        f.put(49, if ordinal < 0 { r.seq } else { s.seq } as usize);
        st_try!(unsafe { f.lbl(24, m.id, err) });
        st_try!(unsafe { f.lbl(25, m.unit, err) });
        st_try!(unsafe { f.lbl(26, d.map_or(c"observed".as_ptr(), |r| r.kind_name), err) });
        st_try!(unsafe { f.lbl(41, m.bound_state, err) });
        st_try!(unsafe { f.qty(if m.gauge { 31 } else { 34 }, m.value, err) });
        st_try!(unsafe { f.qty(32, m.reserved, err) });
        st_try!(unsafe { f.qty(33, m.peak, err) });
        if let Some(res) = d {
            st_try!(unsafe { f.lbl(20, res.site, err) });
            st_try!(unsafe { f.lbl(27, phases[res.phase as usize].source, err) });
            let lim = match unsafe { datum_lim_ids(res, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            f.put(28, lim);
            st_try!(unsafe { f.qty(29, m.bound, err) });
            st_try!(unsafe { f.lbl(30, res.action, err) });
            if unsafe { m.has_rem() } {
                let rhs = if m.reserved.known {
                    f.v[32]
                } else {
                    match unsafe { datum_num(m.value.value, err) } {
                        Ok(v) => v,
                        Err(st) => return st,
                    }
                };
                let mut diff_d = 0u64;
                st_try!(unsafe {
                    crt_ret_u64(
                        OP_DATUM_NUMERIC_SUB,
                        &[],
                        &[f.v[29] as u64, rhs as u64],
                        &[],
                        &mut diff_d,
                        err,
                    )
                });
                f.put(35, diff_d as usize);
            }
        }
        let st_lbl = if m.exceeded {
            c"exceeded".as_ptr()
        } else {
            PROG_STATES[(s.state as usize).min(PROG_STATES.len() - 1)].as_ptr()
        };
        st_try!(unsafe { f.lbl(39, st_lbl, err) });
        let ms_lbl = if loss != 0 {
            c"incomplete".as_ptr()
        } else {
            m.state
        };
        st_try!(unsafe { f.lbl(40, ms_lbl, err) });
        let reason_p = if loss != 0 {
            PROG_LOSSES
                .get(loss as usize)
                .copied()
                .flatten()
                .map_or(ptr::null(), CStr::as_ptr)
        } else {
            m.reason
        };
        st_try!(unsafe { f.lbl(46, reason_p, err) });
        unsafe { super::crt_put_srf_row(out.rsi, &f.v, &f.nulls, err) }
    })();

    // SAFETY: restores memory context and resets scratch.
    unsafe {
        crt_q(Q_MCXT_SWITCH, old, ptr::null(), 0);
        crt_q(Q_MCXT_RESET, out.scratch, ptr::null(), 0);
    }
    st
}

unsafe fn emit_sample_rows(
    out: &mut ReportCtx,
    r: &CProgressRow,
    s: &CProgressSample,
    ordinal: c_int,
) -> SiftStatus {
    // SAFETY: phase visit + static tables.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlSampleRows as i32) };
    let phase_count = unsafe { sift_r3_host_prog_phase_count() };
    let resources = unsafe { resources_slice() };

    if r.phase == phase_count {
        let lbl = unsafe { cstr_or_empty(r.label.as_ptr()) };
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
        st_try!(unsafe { emit_reading(out, r, s, ordinal, &m) });
        if scan && ordinal < 0 && r.job == SIFT_JOB_ROLLUP {
            st_try!(unsafe {
                emit_reading(
                    out,
                    r,
                    s,
                    ordinal,
                    &Reading::obs(c"rows.copied".as_ptr(), c"rows".as_ptr(), r.copied),
                )
            });
            st_try!(unsafe {
                emit_reading(
                    out,
                    r,
                    s,
                    ordinal,
                    &Reading::obs(c"rows.carried".as_ptr(), c"rows".as_ptr(), r.carried),
                )
            });
            if r.refresh_recorded {
                let mut rbuf = [0 as c_char; 160];
                let mut dbuf = [0 as c_char; 160];
                st_try!(unsafe {
                    emit_reading(
                        out,
                        r,
                        s,
                        ordinal,
                        &Reading::obs(
                            c"granules.candidate".as_ptr(),
                            c"granules".as_ptr(),
                            u64::from(r.candidate_granules),
                        ),
                    )
                });
                st_try!(unsafe {
                    emit_reading(
                        out,
                        r,
                        s,
                        ordinal,
                        &Reading::obs(
                            c"granules.decoded".as_ptr(),
                            c"granules".as_ptr(),
                            u64::from(r.decoded_granules),
                        ),
                    )
                });
                let cand_rows = if r.goal.known { r.goal.value } else { 0 };
                let obs_list = [
                    (c"rows.candidate", c"rows", cand_rows),
                    (c"bytes.candidate", c"bytes", r.candidate_bytes),
                    (c"bytes.decoded", c"bytes", r.decoded_bytes),
                    (c"payload.bytes.written", c"bytes", r.unique_written_bytes),
                ];
                for &(name, unit, val) in &obs_list {
                    st_try!(unsafe {
                        emit_reading(
                            out,
                            r,
                            s,
                            ordinal,
                            &Reading::obs(name.as_ptr(), unit.as_ptr(), val),
                        )
                    });
                }
                let rc = unsafe {
                    sift_rs_r3_prog_format_reason(
                        r.rebuild_reasons,
                        false,
                        rbuf.as_mut_ptr(),
                        rbuf.len(),
                    )
                };
                let dc = unsafe {
                    sift_rs_r3_prog_format_reason(
                        r.defer_reasons,
                        true,
                        dbuf.as_mut_ptr(),
                        dbuf.len(),
                    )
                };
                let mut mr = Reading::obs(c"refresh.rebuild".as_ptr(), c"count".as_ptr(), rc);
                mr.reason = rbuf.as_ptr();
                st_try!(unsafe { emit_reading(out, r, s, ordinal, &mr) });
                let mut md = Reading::obs(c"refresh.defer".as_ptr(), c"count".as_ptr(), dc);
                md.reason = dbuf.as_ptr();
                st_try!(unsafe { emit_reading(out, r, s, ordinal, &md) });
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
                st_try!(unsafe {
                    emit_reading(
                        out,
                        r,
                        s,
                        ordinal,
                        &Reading::obs(name.as_ptr(), c"inputs".as_ptr(), val),
                    )
                });
            }
        }
        st_try!(unsafe {
            emit_reading(
                out,
                r,
                s,
                ordinal,
                &Reading::obs(c"bytes.written".as_ptr(), c"bytes".as_ptr(), s.bytes),
            )
        });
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
        st_try!(unsafe { emit_reading(out, r, s, ordinal, &m) });
    }

    for (i, name) in IO_NAMES.iter().enumerate() {
        let unit = if i == IO_WAL_BYTES {
            c"bytes"
        } else if i < IO_WAL_RECORDS || i == IO_PAGES {
            c"pages"
        } else {
            c"count"
        };
        st_try!(unsafe {
            emit_reading(
                out,
                r,
                s,
                ordinal,
                &Reading::obs(name.as_ptr(), unit.as_ptr(), s.io[i]),
            )
        });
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
        st_try!(unsafe { emit_reading(out, r, s, ordinal, &m) });
    }
    SiftStatus::Ok
}

unsafe fn row_visible(
    r: &CProgressRow,
    local: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: reads PG database/user/session IDs.
    let my_db = unsafe { sift_r3_host_my_db() };
    let uid = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 0) as u32 };
    let suid = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 1) as u32 };
    let may_stats = unsafe { crt_q_bool(Q_MAY_READ_STATS, ptr::null(), ptr::null(), 0) };
    if r.db != my_db || (local && r.session != suid) || (r.role != uid && (local || !may_stats)) {
        return Ok(false);
    }
    let mut ok = false;
    // SAFETY: checks `RELOID` syscache `relfilenode == r.file`.
    let st = unsafe {
        crt_ret_bool(
            OP_PROG_ROW_VIS_SYS,
            &[],
            &[u64::from(r.rel), u64::from(r.file)],
            &[],
            &mut ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !ok {
        return Ok(false);
    }
    // SAFETY: checks ACL visibility on relation and heap.
    let vis_rel = unsafe { super::sql_misc::may_inspect_rel_inner(r.rel, err)? };
    if !vis_rel {
        return Ok(false);
    }
    unsafe { super::sql_misc::may_inspect_inner(r.heap, err) }
}

unsafe extern "C" fn report_row_cb(r: *const CProgressRow, arg: *mut c_void) {
    // SAFETY: `arg` points to `ReportCtx`, `r` is valid `CProgressRow`.
    let out = unsafe { &mut *arg.cast::<ReportCtx>() };
    if out.status != SiftStatus::Ok {
        return;
    }
    // SAFETY: phase visit + sum + visibility check.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlReportRow as i32) };
    let row = unsafe { &*r };
    let mut sum = unsafe { sift_progress_sum(r) };
    match unsafe { row_visible(row, out.local, out.err) } {
        Ok(false) => return,
        Err(st) => {
            out.status = st;
            return;
        }
        Ok(true) => {}
    }
    unsafe {
        sift_rs_r3_prog_count_workers(r, out.local, &mut sum, &mut out.attached, &mut out.finished);
    }
    out.status = unsafe { emit_sample_rows(out, row, &sum, -1) };
    if out.status != SiftStatus::Ok {
        return;
    }
    for i in 0..PROGRESS_PARTICIPANTS {
        if row.participants[i].pid != 0 {
            out.status = unsafe { emit_sample_rows(out, row, &row.participants[i], i as c_int) };
            if out.status != SiftStatus::Ok {
                return;
            }
        }
    }
}

pub(crate) unsafe extern "C" fn sift_crt_resource_usage(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: phase visit + SRF init + scratch context.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlResourceUsage as i32) };
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut scratch: *mut c_void = ptr::null_mut();
    st_try!(unsafe {
        crt_ret_ptr(
            OP_MCXT_CREATE_ALLOCSET,
            &[
                ptr::null_mut(),
                c"sift resource row".as_ptr().cast_mut().cast(),
            ],
            &[],
            &[],
            &mut scratch,
            err,
        )
    });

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
    let h = unsafe { sift_progress_last() };
    let mut loss = 0u64;
    let mut epoch = 0i64;
    unsafe {
        sift_progress_visit(
            Some(report_row_cb),
            (&raw mut out).cast(),
            &mut loss,
            &mut epoch,
        )
    };

    if out.status == SiftStatus::Ok
        && (epoch == 0 || unsafe { crt_q_bool(Q_MAY_READ_STATS, ptr::null(), ptr::null(), 0) })
    {
        out.status = (|| -> SiftStatus {
            let mut f = Fields::new();
            st_try!(unsafe { f.init_id(epoch, c"registry", err) });
            st_try!(unsafe { f.lbl(24, c"lost.checkpoints".as_ptr(), err) });
            st_try!(unsafe { f.lbl(25, c"count".as_ptr(), err) });
            let st_s = if epoch == 0 {
                c"unavailable"
            } else if loss != 0 {
                c"saturated"
            } else {
                c"available"
            };
            let ms_s = if epoch == 0 {
                c"unavailable"
            } else if loss != 0 {
                c"incomplete"
            } else {
                c"measured"
            };
            st_try!(unsafe { f.lbl(39, st_s.as_ptr(), err) });
            st_try!(unsafe { f.lbl(40, ms_s.as_ptr(), err) });
            if epoch != 0 {
                let d = match unsafe { datum_num(loss, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                f.put(34, d);
            }
            unsafe { super::crt_put_srf_row(out.rsi, &f.v, &f.nulls, err) }
        })();
    }

    if out.status == SiftStatus::Ok && !h.is_null() {
        // SAFETY: `h` points to local `CProgressHistory`.
        let hist = unsafe { &*h };
        out.local = true;
        out.truncated = hist.truncated;
        for i in 0..(hist.count.max(0) as usize) {
            unsafe { report_row_cb(&hist.rows[i], (&raw mut out).cast()) };
            if out.status != SiftStatus::Ok {
                break;
            }
        }
    }

    // SAFETY: deletes scratch memory context.
    unsafe { sift_r3_host_mcxt_delete(scratch) };
    out.status
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_progress_explain(
    es: *mut c_void,
    phase: c_int,
    row: *const CProgressRow,
) {
    // SAFETY: pushes/pops `SiftFfiFrame` and emits EXPLAIN resource groups.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlExplain as i32);
            if crt_q_bool(Q_EXPLAIN_IS_TEXT, es, ptr::null(), 0) {
                return SiftStatus::Ok;
            }
            st_try!(explain_open(
                es,
                c"Sift Resources",
                Some(c"Sift Resources"),
                false,
                eb
            ));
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
                st_try!(emit_sample_rows(&mut out, r, &r.participants[0], -1));
            } else {
                for (i, res) in resources_slice().iter().enumerate() {
                    if res.phase == phase {
                        st_try!(explain_open(es, c"Resource", None, true, eb));
                        st_try!(explain_resource_inner(es, i as c_int, eb));
                        st_try!(explain_close(es, c"Resource", None, true, eb));
                    }
                }
            }
            explain_close(es, c"Sift Resources", Some(c"Sift Resources"), false, eb)
        });
    }
}

unsafe fn progress_legacy_inner(
    r: &CProgressRow,
    rsi: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let phase_count = unsafe { sift_r3_host_prog_phase_count() };
    if r.job == SIFT_JOB_NONE && r.phase != phase_count {
        return SiftStatus::Ok;
    }
    let vis = match unsafe { super::sql_misc::may_inspect_rel_inner(r.rel, err) } {
        Ok(b) => b,
        Err(st) => return st,
    };
    if !vis {
        return SiftStatus::Ok;
    }
    let mut sum = unsafe { sift_progress_sum(r) };
    let mut v = [0usize; 17];
    let mut nulls = [false; 17];
    let mut rbuf = [0 as c_char; 160];
    let mut dbuf = [0 as c_char; 160];
    v[0] = r.leader as u32 as usize;
    v[1] = r.rel as usize;
    let job_s = if r.job != SIFT_JOB_NONE {
        unsafe { sift_job_name(r.job) }
    } else {
        c"build".as_ptr()
    };
    v[2] = match unsafe { datum_cstr(job_s, err) } {
        Ok(d) => d,
        Err(st) => return st,
    };
    nulls[3] = r.label[0] == 0;
    v[3] = match unsafe { datum_cstr(r.label.as_ptr(), err) } {
        Ok(d) => d,
        Err(st) => return st,
    };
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
        v[12] = match unsafe { datum_cstr(r.subphase.as_ptr(), err) } {
            Ok(d) => d,
            Err(st) => return st,
        };
    }
    v[13] = r.copied as usize;
    v[14] = r.carried as usize;
    nulls[15] = !r.refresh_recorded && r.rebuild_reasons == 0;
    if !nulls[15] {
        let _ = unsafe {
            sift_rs_r3_prog_format_reason(r.rebuild_reasons, false, rbuf.as_mut_ptr(), rbuf.len())
        };
        v[15] = match unsafe { datum_cstr(rbuf.as_ptr(), err) } {
            Ok(d) => d,
            Err(st) => return st,
        };
    }
    nulls[16] = !r.refresh_recorded && r.defer_reasons == 0;
    if !nulls[16] {
        let _ = unsafe {
            sift_rs_r3_prog_format_reason(r.defer_reasons, true, dbuf.as_mut_ptr(), dbuf.len())
        };
        v[16] = match unsafe { datum_cstr(dbuf.as_ptr(), err) } {
            Ok(d) => d,
            Err(st) => return st,
        };
    }
    unsafe {
        crt_void(
            OP_TUPLESTORE_PUT,
            &[
                rsi,
                v.as_ptr().cast_mut().cast(),
                nulls.as_ptr().cast_mut().cast(),
            ],
            &[],
            &[],
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_progress_legacy(r: *const CProgressRow, arg: *mut c_void) {
    // SAFETY: emits legacy progress row into `ReturnSetInfo`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| progress_legacy_inner(&*r, arg, eb)) };
}

pub(super) struct LegacyCtx {
    pub(super) rsi: *mut c_void,
    pub(super) err: *mut SiftErrBuf,
    pub(super) status: SiftStatus,
}

pub(super) unsafe extern "C" fn legacy_visit_cb(r: *const CProgressRow, arg: *mut c_void) {
    // SAFETY: `arg` points to `LegacyCtx`.
    let ctx = unsafe { &mut *arg.cast::<LegacyCtx>() };
    if ctx.status == SiftStatus::Ok {
        ctx.status = unsafe { progress_legacy_inner(&*r, ctx.rsi, ctx.err) };
    }
}

pub(crate) use super::prog_sql_rows::*;
