use super::{PhaseVisit, copy_cstr, sift_r3_host_now_us, sift_r3_host_phase_visit};
pub use crate::abi::consts::{SIFT_JOB_NONE, SIFT_JOB_ROLLUP};
use crate::crt::dispatch::sift_xact_touch;
pub(crate) use crate::crt::host::cache_prog::{
    sift_r3_host_my_db, sift_r3_host_my_pid, sift_r3_host_prog_mutant1, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_read_io, sift_r3_host_prog_register_hooks, sift_r3_host_prog_rel_start_info,
    sift_r3_host_prog_resource_count, sift_r3_host_prog_slots_limit, sift_r3_host_prog_table_find,
    sift_r3_host_prog_table_try, sift_r3_host_prog_test_off,
};
use crate::crt::progress_sql::{sift_progress_notice, sift_progress_sum};
use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering, fence};
use sift_host::SiftError;
pub use sift_maint::progress_abi_types::{
    CBoundValue, CProgressHandle, CProgressHeaderData, CProgressHistory, CProgressRow, CProgressSample,
    CProgressSlotData, CRelStartInfo, PublishMode, SlockT, same_operation,
};
pub use sift_maint::progress_consts::*;
use sift_maint::progress_snapshot::snapshot_slot;
use sift_pg_base::pg::xact::current_subxact;
use sift_pg_base::zero::FromZeros;
#[repr(C, align(8))]
pub(crate) union CProgressSlot {
    pub data: CProgressSlotData,
    pub bytes: [u8; 2048],
}
#[repr(C, align(8))]
pub(crate) union CProgressHeader {
    pub data: CProgressHeaderData,
    pub bytes: [u8; 4096],
}
#[repr(C)]
pub(crate) struct CProgressShm {
    pub header: CProgressHeader,
    pub slots: [CProgressSlot; PROGRESS_SLOTS],
}
/// The slot that a job took in shared memory. Dropping it gives the slot back.
#[repr(transparent)]
#[derive(Default)]
pub(crate) struct ClaimedSlot(Option<NonNull<CProgressSlot>>);
impl Drop for ClaimedSlot {
    fn drop(&mut self) {
        let Some(slot) = self.0.filter(|_| !sift_r3_host_prog_mutant1()) else { return };
        // SAFETY: the table stays mapped, and no other process takes or changes the operation of a slot in use.
        unsafe {
            let data = &raw mut (*slot.as_ptr()).data;
            crate::pg::externs::sift_shm_host_spin_lock(&raw mut (*data).lock);
            let version = AtomicU64::from_ptr(&raw mut (*data).version);
            write_begin(version);
            (*data).row.handle.generation = 0;
            write_end(version);
            crate::pg::externs::sift_shm_host_spin_unlock(&raw mut (*data).lock);
        }
    }
}
pub(crate) struct Frame {
    pub sub: u32,
    pub claimed: ClaimedSlot,
    pub slot: *mut CProgressSlot,
    pub row: CProgressRow,
    pub io_base: [u64; 13],
    pub pending: u32,
    pub units: u32,
    pub ordinal: usize,
    pub history_start: i32,
    pub since: i64,
    pub name: [c_char; 64],
    pub xlog_pages: u64,
    pub published: CProgressSample,
}
sift_pg_base::from_zeros!(Frame);
impl Default for Frame {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
pub(crate) struct ProgressLocal {
    pub shared: *mut CProgressShm,
    pub frames: Box<[Frame; PROGRESS_DEPTH]>,
    pub depth: usize,
    pub omitted: usize,
    pub overflow_sub: u32,
    pub last: Box<CProgressHistory>,
    pub hooked: bool,
}
impl ProgressLocal {
    fn new() -> Self {
        let frames: Box<[Frame; PROGRESS_DEPTH]> = sift_pg_base::guard::boxed_array(Frame::default);
        Self {
            shared: core::ptr::null_mut(),
            frames,
            depth: 0,
            omitted: 0,
            overflow_sub: 0,
            last: Box::new(CProgressHistory::default()),
            hooked: false,
        }
    }
    #[inline]
    pub fn active_idx(&self) -> Option<usize> {
        if self.omitted > 0 || self.depth == 0 { None } else { Some(self.depth - 1) }
    }
}
sift_pg_base::pg_backend_local! {
    pub(crate) static PROG: RefCell<ProgressLocal> = RefCell::new(ProgressLocal::new());
}
fn write_begin(version: &AtomicU64) {
    version.fetch_add(1, Ordering::Relaxed);
    fence(Ordering::Release);
}
fn write_end(version: &AtomicU64) {
    fence(Ordering::Release);
    version.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn get_table() -> *mut CProgressShm {
    let cur = PROG.with(|c| c.borrow().shared);
    if !cur.is_null() {
        return cur;
    }
    let ptr = sift_r3_host_prog_table_try();
    if !ptr.is_null() {
        PROG.with(|c| c.borrow_mut().shared = ptr);
    }
    ptr
}
fn claim_slot(p: Option<&mut CProgressShm>, f: &mut Frame) {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressClaim as i32);
        let n = (sift_r3_host_prog_slots_limit() as usize).clamp(1, PROGRESS_SLOTS);
        f.row.handle.slot = -1;
        let Some(p) = p else {
            f.row.participants[f.ordinal].loss = PROGRESS_UNAVAILABLE;
            return;
        };
        let p = core::ptr::from_mut(p);
        f.row.handle.epoch = (*p).header.data.epoch;
        crate::pg::externs::sift_shm_host_spin_lock(&raw mut (*p).header.data.lock);
        if (*p).header.data.generation < i64::MAX as u64 {
            (*p).header.data.generation += 1;
            f.row.handle.generation = (*p).header.data.generation;
        }
        crate::pg::externs::sift_shm_host_spin_unlock(&raw mut (*p).header.data.lock);
        if f.row.handle.generation == 0 {
            f.row.participants[f.ordinal].loss = PROGRESS_OVERFLOW;
            return;
        }
        let pid = sift_r3_host_my_pid() as usize;
        for k in 0..n {
            let i = (pid + k) % n;
            let s_ptr = &raw mut (*p).slots[i];
            crate::pg::externs::sift_shm_host_spin_lock(&raw mut (*s_ptr).data.lock);
            if (*s_ptr).data.row.handle.generation == 0 {
                f.row.handle.slot = i as i32;
                f.slot = s_ptr;
                f.claimed = ClaimedSlot(NonNull::new(s_ptr));
                let version = AtomicU64::from_ptr(&raw mut (*s_ptr).data.version);
                write_begin(version);
                (*s_ptr).data.row = f.row;
                write_end(version);
            }
            crate::pg::externs::sift_shm_host_spin_unlock(&raw mut (*s_ptr).data.lock);
            if !f.slot.is_null() {
                return;
            }
        }
        AtomicU64::from_ptr(&raw mut (*p).header.data.loss).fetch_add(1, Ordering::Relaxed);
        f.row.participants[f.ordinal].loss = PROGRESS_SATURATED;
    }
}
#[derive(Clone, Copy)]
pub(crate) enum ProgressRead {
    Existing,
    Registry,
}
pub(crate) fn sift_progress_visit(
    mode: ProgressRead,
    mut visit: impl FnMut(&CProgressRow) -> Result<(), SiftError>,
) -> Result<(i64, u64), SiftError> {
    sift_r3_host_phase_visit(PhaseVisit::ProgressVisit as i32);
    let p = match mode {
        ProgressRead::Registry => get_table(),
        ProgressRead::Existing => {
            let mut size = 0;
            let p = sift_r3_host_prog_table_find(&mut size);
            if size != core::mem::size_of::<CProgressShm>() {
                return Ok((0, 0));
            }
            p
        }
    };
    if p.is_null() {
        return Ok((0, 0));
    }
    let my_db = sift_r3_host_my_db();
    unsafe {
        let epoch = (*p).header.data.epoch;
        let loss = AtomicU64::from_ptr(&raw mut (*p).header.data.loss);
        for i in 0..PROGRESS_SLOTS {
            sift_r3_host_phase_visit(PhaseVisit::ProgressSnapshot as i32);
            let slot = &raw mut (*p).slots[i].data;
            let version = AtomicU64::from_ptr(&raw mut (*slot).version);
            let row = snapshot_slot(version, loss, epoch, || ((*slot).row.handle.generation != 0).then(|| (*slot).row));
            if let Some(row) = row
                && row.db == my_db
            {
                visit(&row)?;
            }
        }
        Ok((epoch, loss.load(Ordering::Relaxed)))
    }
}
pub(crate) fn publish_frame(f: &mut Frame, mode: PublishMode) {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressPublish as i32);
        f.row.participants[f.ordinal].updated = sift_r3_host_now_us();
        f.row.participants[f.ordinal].seq += 1;
        f.pending = 0;
        f.units = 0;
        let s = f.slot;
        if s.is_null() {
            f.row.seq += 1;
            return;
        }
        let mut phase_io = [0u64; IO_COUNT];
        if f.ordinal != 0 {
            for (i, slot) in phase_io.iter_mut().enumerate() {
                *slot = f.row.participants[f.ordinal].io[i].wrapping_sub(f.published.io[i]);
            }
        }
        crate::pg::externs::sift_shm_host_spin_lock(&raw mut (*s).data.lock);
        let r = &mut (*s).data.row;
        if f.ordinal != 0 && r.phase_seq != f.row.phase_seq && same_operation(r, f.row.handle) {
            f.row.phase_seq = r.phase_seq;
            f.row.label = r.label;
            let samp = &mut f.row.participants[f.ordinal];
            samp.done = samp.done.wrapping_sub(f.published.done);
            samp.bytes = samp.bytes.wrapping_sub(f.published.bytes);
            samp.io = phase_io;
            samp.spills = 0;
        }
        if same_operation(r, f.row.handle) && r.participants[f.ordinal].seq < f.row.participants[f.ordinal].seq {
            let version = AtomicU64::from_ptr(&raw mut (*s).data.version);
            write_begin(version);
            if f.ordinal == 0 {
                f.row.seq = r.seq + 1;
                if r.phase_seq != f.row.phase_seq {
                    r.participants = [CProgressSample::default(); PROGRESS_PARTICIPANTS];
                }
                let header_bytes = core::mem::offset_of!(CProgressRow, participants);
                sift_pg_base::guard::copy_opt(
                    (&raw const f.row).cast::<u8>(),
                    (r as *mut CProgressRow).cast::<u8>(),
                    header_bytes,
                );
            } else {
                f.published = f.row.participants[f.ordinal];
                r.seq += 1;
            }
            r.participants[f.ordinal] = f.row.participants[f.ordinal];
            if mode != PublishMode::CheckpointOnly {
                f.row = *r;
            }
            write_end(version);
        }
        crate::pg::externs::sift_shm_host_spin_unlock(&raw mut (*s).data.lock);
    }
}
#[inline]
pub(crate) fn add_usage_on(sample: &mut CProgressSample, target: &mut u64, delta: u64) {
    if delta > u64::MAX - *target {
        sample.loss = PROGRESS_OVERFLOW;
    } else {
        *target += delta;
    }
}
pub(crate) fn pause_active(st: &mut ProgressLocal) {
    let Some(idx) = st.active_idx() else { return };
    let mut io13 = [0u64; 13];
    let mut xlog_pages = 0u64;
    sift_r3_host_prog_read_io(&mut io13, &mut xlog_pages);
    let phase_count = sift_r3_host_prog_phase_count();
    let f = &mut st.frames[idx];
    let in_build = f.row.phase == phase_count && (f.row.job == SIFT_JOB_NONE || f.row.job == SIFT_JOB_ROLLUP);
    let ord = f.ordinal;
    if in_build {
        let delta = xlog_pages.wrapping_sub(f.xlog_pages).wrapping_mul(8192);
        let samp = &mut f.row.participants[ord];
        let mut bytes = samp.bytes;
        add_usage_on(samp, &mut bytes, delta);
        samp.bytes = bytes;
    }
    let samp = &mut f.row.participants[ord];
    for (i, &io_val) in io13.iter().enumerate() {
        let delta = io_val.wrapping_sub(f.io_base[i]);
        let mut cur = samp.io[i];
        add_usage_on(samp, &mut cur, delta);
        samp.io[i] = cur;
    }
}
pub(crate) fn resume_active(st: &mut ProgressLocal) {
    let Some(idx) = st.active_idx() else { return };
    let f = &mut st.frames[idx];
    sift_r3_host_prog_read_io(&mut f.io_base, &mut f.xlog_pages);
}
pub(crate) fn remember_frame(st: &mut ProgressLocal, row: CProgressRow) {
    if (st.last.count as usize) < PROGRESS_HISTORY {
        let c = st.last.count as usize;
        st.last.rows[c] = row;
        st.last.count += 1;
    } else {
        st.last.truncated = true;
        if st.depth == 1 {
            st.last.rows[PROGRESS_HISTORY - 1] = row;
        }
    }
}
pub(crate) fn release_frame(success: bool) {
    let notice_info = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.omitted > 0 {
            st.omitted -= 1;
            if st.omitted == 0 {
                resume_active(&mut st);
            }
            return None;
        }
        let idx = st.active_idx()?;
        pause_active(&mut st);
        let phase_count = sift_r3_host_prog_phase_count();
        let (row_copy, name_copy, since, should_notice) = {
            let f = &mut st.frames[idx];
            f.row.participants[f.ordinal].state = if success { PROGRESS_COMPLETE } else { PROGRESS_FAILED };
            let mode = if f.ordinal != 0 { PublishMode::CheckpointOnly } else { PublishMode::WholeRow };
            publish_frame(f, mode);
            f.claimed = ClaimedSlot::default();
            let want_notice = success && f.ordinal == 0 && f.row.label[0] != 0 && f.row.phase == phase_count;
            (f.row, f.name, f.since, want_notice)
        };
        let ord = st.frames[idx].ordinal;
        let hstart = st.frames[idx].history_start;
        if !success {
            st.last.count = hstart;
        } else if ord == 0 {
            remember_frame(&mut st, row_copy);
        }
        st.depth -= 1;
        resume_active(&mut st);
        if should_notice { Some((row_copy, name_copy, since)) } else { None }
    });
    if let Some((row, name, since)) = notice_info {
        sift_progress_notice(&row, sift_pg_base::cstr::from_chars(&name), since, None);
    }
}
pub(crate) fn push_frame(ordinal: usize) -> Option<usize> {
    let need_hook = PROG.with(|c| !core::mem::replace(&mut c.borrow_mut().hooked, true));
    if need_hook {
        sift_r3_host_prog_register_hooks();
    }
    sift_xact_touch();
    super::progress_ops::sift_progress_checkpoint();
    let sub = current_subxact();
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.depth == PROGRESS_DEPTH {
            if st.omitted == 0 {
                st.overflow_sub = sub;
            }
            st.omitted += 1;
            st.last.truncated = true;
            return None;
        }
        let parent_gen = st.active_idx().map(|i| st.frames[i].row.handle.generation).unwrap_or(0);
        let had_active = st.active_idx().is_some();
        let idx = st.depth;
        st.depth += 1;
        st.frames[idx] = Frame::default();
        st.frames[idx].sub = sub;
        if !had_active {
            st.last.count = 0;
            st.last.truncated = false;
            st.last.sub = sub;
        } else {
            st.frames[idx].row.parent = parent_gen;
        }
        st.frames[idx].history_start = st.last.count;
        st.frames[idx].ordinal = ordinal;
        resume_active(&mut st);
        Some(idx)
    })
}
pub(crate) fn start_frame(rel: Option<&sift_abi::HostRel>, job: i32, phase: i32) -> Option<usize> {
    unsafe {
        let depth0 = PROG.with(|c| c.borrow().depth == 0);
        if depth0 && sift_r3_host_prog_test_off() {
            return None;
        }
        let idx = push_frame(0)?;
        let mut info = CRelStartInfo {
            db: 0,
            role: 0,
            session: 0,
            rel: 0,
            heap: 0,
            file: 0,
            leader: 0,
            proc_num: 0,
            leader_start: 0,
            name: [0; 64],
            am: 0,
        };
        sift_r3_host_prog_rel_start_info(rel, &mut info);
        let now = sift_r3_host_now_us();
        let shm = get_table();
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            let f = &mut st.frames[idx];
            f.row.db = info.db;
            f.row.role = info.role;
            f.row.session = info.session;
            f.row.rel = info.rel;
            f.row.heap = info.heap;
            f.row.file = info.file;
            f.row.leader = info.leader;
            f.row.proc_num = info.proc_num;
            f.row.leader_start = info.leader_start;
            f.since = now;
            f.row.started = now;
            f.name = info.name;
            f.row.job = job;
            f.row.phase = phase;
            f.row.participants[0].pid = info.leader;
            f.row.participants[0].updated = now;
            claim_slot(shm.as_mut(), f);
            resume_active(&mut st);
        });
        Some(idx)
    }
}
pub(crate) fn transition_active(phase: Option<&CStr>, goal: CBoundValue) {
    let phase_cstr = phase.map_or(core::ptr::null(), CStr::as_ptr);
    let phase_str = phase.and_then(|s| s.to_str().ok()).unwrap_or("");
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressTransition as i32);
        let notice_info = PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            let idx = st.active_idx()?;
            let has_seq = st.frames[idx].row.phase_seq != 0;
            if has_seq {
                pause_active(&mut st);
                let row_copy = {
                    let f = &mut st.frames[idx];
                    publish_frame(f, PublishMode::WholeRow);
                    f.row.participants[f.ordinal].state = PROGRESS_COMPLETE;
                    f.row
                };
                remember_frame(&mut st, row_copy);
            }
            let f = &st.frames[idx];
            Some((f.row, f.name, f.since, idx))
        });
        let Some((row_before, name_before, since_before, idx)) = notice_info else {
            return;
        };
        let next = crate::csys::sql_api::opt_cstr(phase_cstr);
        sift_progress_notice(&row_before, sift_pg_base::cstr::from_chars(&name_before), since_before, next);
        let now = sift_r3_host_now_us();
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            if idx >= st.depth {
                return;
            }
            let f = &mut st.frames[idx];
            if f.row.phase_seq != 0 {
                let sum = sift_progress_sum(&f.row);
                let works = |worker: &CProgressSample| worker.pid != 0 && worker.state != PROGRESS_COMPLETE;
                let workers_active = f.row.participants[1..].iter().any(works);
                f.row.prior_bytes += sum.bytes;
                f.row.prior_temp += sum.io[IO_TEMP_BLKS_WRITTEN];
                f.row.prior_spills += sum.spills;
                f.row.participants[1..].fill(CProgressSample::default());
                let ord = f.ordinal;
                let samp = &mut f.row.participants[ord];
                samp.io = [0; IO_COUNT];
                samp.done = 0;
                samp.bytes = 0;
                samp.spills = 0;
                samp.mem_bytes = 0;
                samp.mem_budget = 0;
                f.row.copied = 0;
                f.row.carried = 0;
                if !workers_active {
                    f.row.planned = 0;
                    f.row.launched = 0;
                }
            }
            f.since = now;
            let ord = f.ordinal;
            f.row.participants[ord].state = PROGRESS_RUNNING;
            f.row.goal = goal;
            f.row.phase_seq += 1;
            copy_cstr(&mut f.row.label, phase_str);
            f.row.subphase[0] = 0;
            publish_frame(f, PublishMode::CheckpointOnly);
            resume_active(&mut st);
        });
    }
}
pub(crate) fn sift_rs_r3_progress_exit() {
    sift_r3_host_phase_visit(PhaseVisit::ProgressExit as i32);
    while PROG.with(|c| c.borrow().depth > 0) {
        release_frame(false);
    }
}
pub(crate) fn sift_rs_r3_progress_xact_end(is_abort: bool) {
    sift_rs_r3_progress_exit();
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.last.sub != 0 && is_abort {
            st.last.count = 0;
        }
        st.last.sub = 0;
    });
}
pub(crate) fn sift_rs_r3_progress_subxact(is_abort: bool, sub: u32, parent: u32) {
    sift_r3_host_phase_visit(PhaseVisit::ProgressSubxact as i32);
    if is_abort {
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.omitted > 0 && st.overflow_sub == sub {
                st.omitted = 0;
                resume_active(&mut st);
            }
        });
        while PROG.with(|c| {
            let st = c.borrow();
            st.depth > 0 && st.frames[st.depth - 1].sub == sub
        }) {
            release_frame(false);
        }
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.last.sub == sub {
                st.last.count = 0;
            }
        });
    } else {
        PROG.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.omitted > 0 && st.overflow_sub == sub {
                st.overflow_sub = parent;
            }
            for i in (0..st.depth).rev() {
                if st.frames[i].sub != sub {
                    break;
                }
                st.frames[i].sub = parent;
            }
            if st.last.sub == sub {
                st.last.sub = parent;
            }
        });
    }
}
pub fn sift_progress_last() -> *const CProgressHistory {
    PROG.with(|cell| {
        let st = cell.borrow();
        if st.depth == 0 { &*st.last as *const CProgressHistory } else { core::ptr::null() }
    })
}
