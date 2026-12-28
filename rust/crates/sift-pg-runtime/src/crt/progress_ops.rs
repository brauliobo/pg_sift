use super::progress::{
    CBoundValue, CProgressHandle, CProgressRow, Frame, IO_PAGES, IO_REQUESTS, PROG, PROGRESS_CELLS,
    PROGRESS_PAGES, PROGRESS_PARTICIPANTS, PROGRESS_RUNNING, PROGRESS_SPILLING, PROGRESS_TRUNCATED,
    PROGRESS_WAITING, PublishMode, SIFT_JOB_NONE, SIFT_JOB_ROLLUP, SIFT_PROGRESS_UNITS,
    add_usage_on, get_table, pause_active, publish_frame, push_frame, release_frame, resume_active,
    same_operation, sift_r3_host_my_pid, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_resource_count, sift_r3_host_spin_lock, sift_r3_host_spin_unlock,
    start_frame, transition_active,
};
use super::{PhaseVisit, copy_cstr, cstr_or_empty, sift_r3_host_phase_visit};
pub(crate) use crate::crt::host::cache_prog::{
    sift_r3_host_prog_copy_row, sift_r3_host_prog_gate_check_build,
    sift_r3_host_prog_gate_check_maint, sift_r3_host_prog_mutant1,
    sift_r3_host_prog_phase_total_for, sift_r3_host_prog_rel_name_am,
    sift_r3_host_prog_resource_bound, sift_r3_host_prog_resource_phase,
};
use core::ffi::c_char;
pub use sift_pg_f2_scope::preagg::derived_plan_api::CRefreshTelemetry;
pub fn sift_progress_resume() {
    PROG.with(|c| resume_active(&mut c.borrow_mut()));
}
pub fn sift_progress_pause() {
    PROG.with(|c| pause_active(&mut c.borrow_mut()));
}
pub fn sift_progress_checkpoint() {
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else { return };
        pause_active(&mut st);
        publish_frame(&mut st.frames[idx], PublishMode::CheckpointOnly);
        resume_active(&mut st);
    });
}
pub fn sift_progress_inputs(phase: i32, units: u32) {
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        if st.frames[idx].row.phase != phase {
            return false;
        }
        st.frames[idx].units = st.frames[idx].units.wrapping_add(units);
        u64::from(st.frames[idx].units) >= SIFT_PROGRESS_UNITS
    });
    if fire {
        sift_progress_checkpoint();
    }
}
pub extern "C" fn sift_progress_pass(phase: i32) {
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let f = &mut st.frames[idx];
        if f.row.phase != phase {
            return false;
        }
        let mut pass = f.row.pass;
        add_usage_on(&mut f.row.participants[f.ordinal], &mut pass, 1);
        f.row.pass = pass;
        pass.is_multiple_of(SIFT_PROGRESS_UNITS)
    });
    if fire {
        sift_progress_checkpoint();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_page() {
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let Some(f) = st.frames.get_mut(idx) else {
            return false;
        };
        let ord = f.ordinal;
        let Some(samp) = f.row.participants.get_mut(ord) else {
            return false;
        };
        if let Some(pages_slot) = samp.io.get(IO_PAGES).copied() {
            let mut pages = pages_slot;
            add_usage_on(samp, &mut pages, 1);
            if let Some(slot) = samp.io.get_mut(IO_PAGES) {
                *slot = pages;
            }
        }
        f.pending += 1;
        f.pending >= PROGRESS_PAGES
    });
    if fire {
        sift_progress_checkpoint();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_requests(count: u64) {
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else { return };
        let Some(f) = st.frames.get_mut(idx) else {
            return;
        };
        let Some(samp) = f.row.participants.get_mut(f.ordinal) else {
            return;
        };
        if let Some(mut reqs) = samp.io.get(IO_REQUESTS).copied() {
            add_usage_on(samp, &mut reqs, count);
            if let Some(slot) = samp.io.get_mut(IO_REQUESTS) {
                *slot = reqs;
            }
        }
    });
}
pub unsafe extern "C" fn sift_progress_begin(index: *mut sift_abi::HostRel, job: i32) -> bool {
    let pc = sift_r3_host_prog_phase_count();
    let _ = start_frame(index, job, pc);
    true
}
fn set_active_participant_state(flag: bool, active_state: i32) {
    let has = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let f = &mut st.frames[idx];
        f.row.participants[f.ordinal].state = if flag { active_state } else { PROGRESS_RUNNING };
        true
    });
    if has {
        sift_progress_checkpoint();
    }
}
pub(crate) fn sift_rs_r3_progress_set_waiting(waiting: bool) {
    set_active_participant_state(waiting, PROGRESS_WAITING);
}
pub fn sift_progress_wait(event: u32) {
    let has = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let f = &mut st.frames[idx];
        let samp = &mut f.row.participants[f.ordinal];
        samp.state = if event != 0 {
            PROGRESS_WAITING
        } else {
            PROGRESS_RUNNING
        };
        samp.wait_event = event;
        true
    });
    if has {
        sift_progress_checkpoint();
    }
}
pub fn sift_progress_spill(spilling: bool) {
    set_active_participant_state(spilling, PROGRESS_SPILLING);
}
pub unsafe extern "C" fn sift_progress_phase(index: *mut sift_abi::HostRel, phase: *const c_char) {
    let ok = PROG.with(|c| {
        let st = c.borrow();
        st.active_idx()
            .is_some_and(|idx| st.frames[idx].row.job != SIFT_JOB_NONE)
    });
    if !ok {
        return;
    }
    let goal = unsafe { sift_r3_host_prog_phase_total_for(index, phase) };
    transition_active(phase, goal);
    let seq = PROG.with(|c| {
        let st = c.borrow();
        st.active_idx()
            .map(|idx| st.frames[idx].row.phase_seq)
            .unwrap_or(0)
    });
    sift_r3_host_prog_gate_check_maint(seq);
}
pub unsafe fn sift_progress_phase_total(
    _index: *mut sift_abi::HostRel,
    phase: *const c_char,
    total: u64,
) {
    let ok = PROG.with(|c| {
        let st = c.borrow();
        st.active_idx()
            .is_some_and(|idx| st.frames[idx].row.job != SIFT_JOB_NONE)
    });
    if !ok {
        return;
    }
    let goal = if total != 0 {
        CBoundValue::known(total)
    } else {
        CBoundValue::unknown()
    };
    transition_active(phase, goal);
    let seq = PROG.with(|c| {
        let st = c.borrow();
        st.active_idx()
            .map(|idx| st.frames[idx].row.phase_seq)
            .unwrap_or(0)
    });
    sift_r3_host_prog_gate_check_maint(seq);
}
pub fn sift_progress_step(done: i64, bytes: u64) {
    let ok = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let f = &mut st.frames[idx];
        if f.row.job == SIFT_JOB_NONE {
            return false;
        }
        let samp = &mut f.row.participants[f.ordinal];
        let mut d = samp.done;
        add_usage_on(samp, &mut d, done as u64);
        samp.done = d;
        let mut b = samp.bytes;
        add_usage_on(samp, &mut b, bytes);
        samp.bytes = b;
        true
    });
    if ok {
        sift_progress_checkpoint();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_end_more(began: bool, more: bool) {
    if sift_r3_host_prog_mutant1() || !began {
        return;
    }
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(idx) = st.active_idx()
            && let Some(f) = st.frames.get_mut(idx)
            && f.ordinal == 0
        {
            f.row.step_more = more;
        }
    });
    release_frame(true);
}
pub extern "C" fn sift_progress_end(began: bool) {
    sift_progress_end_more(began, false);
}
pub fn sift_progress_in_build() -> bool {
    let pc = sift_r3_host_prog_phase_count();
    PROG.with(|cell| {
        let st = cell.borrow();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let r = &st.frames[idx].row;
        r.phase == pc && (r.job == SIFT_JOB_NONE || r.job == SIFT_JOB_ROLLUP)
    })
}
pub unsafe extern "C" fn sift_progress_build(
    rel: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    phase: *const c_char,
) {
    unsafe {
        let pc = sift_r3_host_prog_phase_count();
        let Some(idx) = start_frame(rel, SIFT_JOB_NONE, pc) else {
            return;
        };
        let mut name: [c_char; 64] = [0; 64];
        let mut am = 0u32;
        sift_r3_host_prog_rel_name_am(index, name.as_mut_ptr(), &mut am);
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            st.frames[idx].name = name;
            st.frames[idx].row.am = am;
        });
        sift_progress_build_phase(phase, 0);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_inputs(published: u64, remaining: u64) {
    if !sift_progress_in_build() {
        return;
    }
    let ok = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let Some(f) = st.frames.get_mut(idx) else {
            return false;
        };
        if f.ordinal != 0 {
            return false;
        }
        f.row.inputs_published = published;
        f.row.inputs_remaining = remaining;
        f.row.inputs_recorded = true;
        true
    });
    if ok {
        sift_progress_checkpoint();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_rows(rows: u32) {
    if rows == 0 || !sift_progress_in_build() {
        return;
    }
    let res = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let idx = st.active_idx()?;
        let f = st.frames.get_mut(idx)?;
        if unsafe { cstr_or_empty(f.row.label.as_ptr()) } != "scan" {
            return None;
        }
        let samp = f.row.participants.get_mut(f.ordinal)?;
        let mut d = samp.done;
        add_usage_on(samp, &mut d, u64::from(rows));
        samp.done = d;
        Some(d == u64::from(rows))
    });
    let Some(first_batch) = res else { return };
    sift_progress_checkpoint();
    if first_batch {
        sift_r3_host_prog_gate_check_build(31);
    }
}
fn with_scan_leader(f: impl FnOnce(&mut Frame)) {
    if !sift_progress_in_build() {
        return;
    }
    let ok = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let frame = &mut st.frames[idx];
        if frame.ordinal != 0 || unsafe { cstr_or_empty(frame.row.label.as_ptr()) } != "scan" {
            return false;
        }
        f(frame);
        true
    });
    if ok {
        sift_progress_checkpoint();
    }
}
fn with_active_build_checkpoint(f: impl FnOnce(&mut Frame) -> bool) {
    if !sift_progress_in_build() {
        return;
    }
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        st.active_idx().is_some_and(|idx| f(&mut st.frames[idx]))
    });
    if fire {
        sift_progress_checkpoint();
    }
}
pub fn sift_progress_build_reused(copied: u64, carried: u64) {
    if copied == 0 && carried == 0 {
        return;
    }
    with_scan_leader(|f| {
        let mut c = f.row.copied;
        add_usage_on(&mut f.row.participants[0], &mut c, copied);
        f.row.copied = c;
        let mut k = f.row.carried;
        add_usage_on(&mut f.row.participants[0], &mut k, carried);
        f.row.carried = k;
    });
}
pub unsafe fn sift_progress_build_refresh(t: *const CRefreshTelemetry) {
    if t.is_null() {
        return;
    }
    let tel = unsafe { *t };
    with_scan_leader(|f| {
        f.row.goal = CBoundValue::known(tel.candidate_rows);
        f.row.candidate_granules = tel.candidate_granules;
        f.row.decoded_granules = tel.decoded_granules;
        f.row.candidate_bytes = tel.candidate_bytes;
        f.row.decoded_bytes = tel.decoded_bytes;
        f.row.unique_written_bytes = tel.unique_written_bytes;
        f.row.rebuild_reasons = tel.rebuild_reasons;
        f.row.defer_reasons = tel.defer_reasons;
        f.row.refresh_recorded = true;
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_pages(pages: u32) {
    with_active_build_checkpoint(|f| {
        let Some(samp) = f.row.participants.get_mut(f.ordinal) else {
            return false;
        };
        let mut b = samp.bytes;
        add_usage_on(samp, &mut b, u64::from(pages) * 8192);
        samp.bytes = b;
        f.pending = f.pending.wrapping_add(pages);
        f.pending >= PROGRESS_PAGES
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_count(done: u64, total: u64) {
    if !sift_progress_in_build() {
        return;
    }
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(idx) = st.active_idx()
            && let Some(f) = st.frames.get_mut(idx)
        {
            f.row.goal = CBoundValue::known(total);
            if let Some(samp) = f.row.participants.get_mut(f.ordinal) {
                samp.done = done;
            }
        }
    });
    sift_progress_checkpoint();
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_unit() {
    sift_r3_host_phase_visit(PhaseVisit::ProgressBuildUnit as i32);
    with_active_build_checkpoint(|f| {
        let goal_v = f.row.goal.value;
        let Some(samp) = f.row.participants.get_mut(f.ordinal) else {
            return false;
        };
        let mut d = samp.done;
        add_usage_on(samp, &mut d, 1);
        samp.done = d;
        f.units += 1;
        f.units >= PROGRESS_PAGES || d == goal_v
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64) {
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let Some(f) = st.frames.get_mut(idx) else {
            return false;
        };
        let Some(samp) = f.row.participants.get_mut(f.ordinal) else {
            return false;
        };
        let bump = spills != samp.spills || (samp.mem_budget == 0 && mem_budget > 0);
        samp.mem_bytes = mem_bytes;
        samp.mem_budget = mem_budget;
        samp.spills = spills;
        f.pending += 1;
        bump || f.pending >= PROGRESS_PAGES
    });
    if fire {
        sift_progress_checkpoint();
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_progress_build_phase(phase: *const c_char, total: u64) {
    unsafe {
        if !sift_progress_in_build() {
            return;
        }
        let phase_str = cstr_or_empty(phase);
        let state = PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            let idx = st.active_idx()?;
            let f = st.frames.get_mut(idx)?;
            if f.ordinal != 0 {
                return None;
            }
            let cur = cstr_or_empty(f.row.label.as_ptr()).to_owned();
            if cur == phase_str {
                if total != 0 {
                    f.row.goal = CBoundValue::known(total);
                    return Some((true, true, cur));
                }
                return Some((true, false, cur));
            }
            Some((false, false, cur))
        });
        let Some((same, do_ckpt, prev_label)) = state else {
            return;
        };
        if same {
            if do_ckpt {
                sift_progress_checkpoint();
            }
            return;
        }
        let gate_key = match prev_label.as_str() {
            "scan" => Some(32),
            "spill_merge" => Some(33),
            "summaries" => Some(34),
            "write" => Some(35),
            _ => None,
        };
        if let Some(k) = gate_key {
            sift_r3_host_prog_gate_check_build(k);
        }
        let goal = if total != 0 {
            CBoundValue::known(total)
        } else {
            CBoundValue::unknown()
        };
        transition_active(phase, goal);
        if phase_str == "scan" {
            sift_r3_host_prog_gate_check_build(30);
        }
    }
}
pub unsafe fn sift_progress_subphase(subphase: *const c_char) {
    unsafe {
        let sub_str = cstr_or_empty(subphase);
        let changed = PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            let Some(idx) = st.active_idx() else {
                return false;
            };
            let f = &mut st.frames[idx];
            if f.ordinal != 0 {
                return false;
            }
            if sub_str.is_empty() {
                if f.row.subphase[0] == 0 {
                    return false;
                }
                f.row.subphase[0] = 0;
                return true;
            }
            if cstr_or_empty(f.row.subphase.as_ptr()) == sub_str {
                return false;
            }
            copy_cstr(&mut f.row.subphase, sub_str);
            true
        });
        if changed {
            sift_progress_checkpoint();
        }
    }
}
pub extern "C" fn sift_progress_build_end() {
    release_frame(true);
}
pub fn sift_progress_plan(workers: i32) -> CProgressHandle {
    if !sift_progress_in_build() {
        return CProgressHandle {
            generation: 0,
            epoch: 0,
            slot: -1,
        };
    }
    let handle = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let idx = st.active_idx().unwrap_or(0);
        st.frames[idx].row.planned = workers;
        st.frames[idx].row.launched = -1;
        st.frames[idx].row.handle
    });
    sift_progress_checkpoint();
    handle
}
pub fn sift_progress_launched(workers: i32) {
    if !sift_progress_in_build() {
        return;
    }
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(idx) = st.active_idx() {
            let f = &mut st.frames[idx];
            f.row.launched = workers;
            if workers as usize >= PROGRESS_PARTICIPANTS {
                f.row.participants[f.ordinal].loss = PROGRESS_TRUNCATED;
            }
        }
    });
    sift_progress_checkpoint();
}
pub fn sift_progress_attach(handle: CProgressHandle, participant: i32) {
    if handle.slot < 0 || (participant as usize) >= PROGRESS_PARTICIPANTS {
        return;
    }
    let shm = get_table();
    if shm.is_null() {
        return;
    }
    let (slot, row, epoch_ok) = unsafe {
        let s = &raw mut (*shm).slots[handle.slot as usize];
        sift_r3_host_spin_lock(&raw mut (*s).data.lock);
        let r = (*s).data.row;
        sift_r3_host_spin_unlock(&raw mut (*s).data.lock);
        (s, r, r.handle.epoch == (*shm).header.data.epoch)
    };
    if !same_operation(&row, handle) || !epoch_ok {
        return;
    }
    let Some(idx) = push_frame(participant as usize) else {
        return;
    };
    let pid = sift_r3_host_my_pid();
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let f = &mut st.frames[idx];
        f.row = row;
        f.slot = slot;
        f.row.participants[participant as usize].pid = pid;
        f.row.participants[participant as usize].state = PROGRESS_RUNNING;
    });
    sift_progress_checkpoint();
}
pub fn sift_progress_detach() {
    let is_worker = PROG.with(|c| {
        let st = c.borrow();
        st.active_idx().is_some_and(|i| st.frames[i].ordinal != 0)
    });
    if is_worker {
        release_frame(true);
    }
}
pub unsafe extern "C" fn sift_progress_enter(
    rel: *mut sift_abi::HostRel,
    phase: i32,
    inputs: *const sift_abi::handles::SiftPhaseInputs,
) {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressEnter as i32);
        let Some(idx) = start_frame(rel, SIFT_JOB_NONE, phase) else {
            return;
        };
        let nres = sift_r3_host_prog_resource_count();
        let mut ids = [0i32; PROGRESS_CELLS];
        let mut bounds = [CBoundValue::unknown(); PROGRESS_CELLS];
        let (mut ncells, mut truncated) = (0usize, false);
        for i in 0..nres {
            if sift_r3_host_prog_resource_phase(i) != phase {
                continue;
            }
            if ncells == PROGRESS_CELLS {
                truncated = true;
                break;
            }
            ids[ncells] = i;
            bounds[ncells] = sift_r3_host_prog_resource_bound(i, inputs.cast());
            ncells += 1;
        }
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            let f = &mut st.frames[idx];
            f.row.phase_seq = 1;
            f.row.ids = ids;
            f.row.bounds = bounds;
            f.row.ncells = ncells as i32;
            if truncated {
                f.row.participants[f.ordinal].loss = PROGRESS_TRUNCATED;
            }
            f.row.participants[f.ordinal].state = PROGRESS_RUNNING;
        });
        sift_progress_checkpoint();
    }
}
fn record_value(id: i32, value: u64, reserved: CBoundValue) {
    let res_phase = {
        sift_r3_host_phase_visit(PhaseVisit::ProgressRecordValue as i32);
        sift_r3_host_prog_resource_phase(id)
    };
    let fire = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(idx) = st.active_idx() else {
            return false;
        };
        let f = &mut st.frames[idx];
        if f.row.phase != res_phase {
            return false;
        }
        let (ncells, ord) = (f.row.ncells as usize, f.ordinal);
        for i in 0..ncells {
            if f.row.ids[i] != id {
                continue;
            }
            let bound = f.row.bounds[i];
            let s = &mut f.row.participants[ord];
            s.measured |= 1u8 << i;
            s.value[i] = value;
            if reserved.known {
                s.grants |= 1u8 << i;
                s.reserved[i] = reserved.value;
            }
            let peak = value.max(reserved.value);
            let breach = bound.known && s.peak[i] <= bound.value && peak > bound.value;
            s.peak[i] = s.peak[i].max(peak);
            return breach || reserved.known;
        }
        false
    });
    if fire {
        sift_progress_checkpoint();
    }
}
pub extern "C" fn sift_progress_value(id: i32, value: u64) {
    record_value(id, value, CBoundValue::unknown());
}
pub fn sift_progress_reservation(id: i32, current: u64, reserved: u64) {
    record_value(id, current, CBoundValue::known(reserved));
}
pub unsafe fn sift_progress_finish(cx: *mut sift_abi::HostMemCtx) -> *mut CProgressRow {
    sift_r3_host_phase_visit(PhaseVisit::ProgressFinish as i32);
    let idx_opt = PROG.with(|c| c.borrow().active_idx());
    release_frame(true);
    let Some(idx) = idx_opt else {
        return core::ptr::null_mut();
    };
    if cx.is_null() {
        return core::ptr::null_mut();
    }
    let row = PROG.with(|c| c.borrow().frames[idx].row);
    unsafe { sift_r3_host_prog_copy_row(cx.cast(), &row) }
}
#[cfg(feature = "testing")]
pub unsafe fn sift_progress_test_state(
    idle: *mut bool,
    handle: *mut CProgressHandle,
    ordinal: *mut i32,
    seq: *mut u64,
) {
    PROG.with(|cell| {
        let st = cell.borrow();
        let active = st.active_idx();
        unsafe {
            sift_pg_base::guard::write_opt(idle, st.depth == 0);
            if !handle.is_null() {
                *handle = active.map(|i| st.frames[i].row.handle).unwrap_or_default();
            }
            if !ordinal.is_null() {
                *ordinal = active.map(|i| st.frames[i].ordinal as i32).unwrap_or(0);
            }
            if !seq.is_null() {
                *seq = active
                    .map(|i| {
                        let f = &st.frames[i];
                        f.row.participants[f.ordinal].seq
                    })
                    .unwrap_or(0);
            }
        }
    });
}
