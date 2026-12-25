//! Rust cutover of `src/core/progress.c` (shared-memory ring, seqlock snapshot, frame stack, lifecycle).

pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_r3_host_my_db, sift_r3_host_my_pid, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_read_io, sift_r3_host_prog_register_hooks, sift_r3_host_prog_rel_start_info,
    sift_r3_host_prog_resource_count, sift_r3_host_prog_slots_limit, sift_r3_host_prog_table_find,
    sift_r3_host_prog_table_try, sift_r3_host_prog_test_off, sift_r3_host_spin_lock,
    sift_r3_host_spin_unlock,
};
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_r3_host_current_subxid;
use crate::r3_core_ffi::progress_sql::sift_progress_notice;
use crate::r3_core_ffi::progress_sql::sift_progress_sum;
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicU64, Ordering, fence};

use super::{
    R3PhaseVisit, copy_cstr, sift_r3_host_now_us, sift_r3_host_phase_visit, sift_r3_host_xact_touch,
};

pub const PROGRESS_PARTICIPANTS: usize = 5;
pub const PROGRESS_CELLS: usize = 5;
pub const PROGRESS_HISTORY: usize = 31;
pub const PROGRESS_SLOTS: usize = 256;
pub const PROGRESS_DEPTH: usize = 8;
pub const PROGRESS_ATTEMPTS: usize = 3;
pub const PROGRESS_PAGES: u32 = 64;
pub const SIFT_PROGRESS_UNITS: u64 = 4096;
pub const IO_COUNT: usize = 16;
pub const IO_TEMP_BLKS_WRITTEN: usize = 9;
pub const IO_WAL_RECORDS: usize = 10;
pub const IO_WAL_BYTES: usize = 12;
pub const IO_REQUESTS: usize = 13;
pub const IO_PAGES: usize = 14;
pub const IO_CACHE: usize = 15;

pub const PROGRESS_STARTING: i32 = 0;
pub const PROGRESS_RUNNING: i32 = 1;
pub const PROGRESS_WAITING: i32 = 2;
pub const PROGRESS_SPILLING: i32 = 3;
pub const PROGRESS_COMPLETE: i32 = 4;
pub const PROGRESS_FAILED: i32 = 5;

pub const PROGRESS_OK: i32 = 0;
pub const PROGRESS_SATURATED: i32 = 1;
pub const PROGRESS_UNAVAILABLE: i32 = 2;
pub const PROGRESS_TRUNCATED: i32 = 3;
pub const PROGRESS_OVERFLOW: i32 = 4;
pub const PROGRESS_MISSING: i32 = 5;
pub const PROGRESS_PARTIAL: i32 = 6;

pub const SIFT_JOB_NONE: i32 = 0;
pub const SIFT_JOB_ROLLUP: i32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CProgressHandle {
    pub generation: u64,
    pub epoch: i64,
    pub slot: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CBoundValue {
    pub value: u64,
    pub known: bool,
}

impl CBoundValue {
    #[inline]
    pub const fn known(v: u64) -> Self {
        Self {
            value: v,
            known: true,
        }
    }
    #[inline]
    pub const fn unknown() -> Self {
        Self {
            value: 0,
            known: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CProgressSample {
    pub pid: i32,
    pub state: i32,
    pub seq: u64,
    pub updated: i64,
    pub done: u64,
    pub bytes: u64,
    pub mem_bytes: u64,
    pub mem_budget: u64,
    pub spills: u64,
    pub io: [u64; IO_COUNT],
    pub value: [u64; PROGRESS_CELLS],
    pub peak: [u64; PROGRESS_CELLS],
    pub reserved: [u64; PROGRESS_CELLS],
    pub measured: u8,
    pub grants: u8,
    pub loss: i32,
    pub wait_event: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressRow {
    pub handle: CProgressHandle,
    pub parent: u64,
    pub seq: u64,
    pub phase_seq: u64,
    pub pass: u64,
    pub prior_bytes: u64,
    pub db: u32,
    pub role: u32,
    pub session: u32,
    pub rel: u32,
    pub heap: u32,
    pub file: u32,
    pub leader: i32,
    pub proc_num: i32,
    pub leader_start: i64,
    pub started: i64,
    pub planned: i32,
    pub launched: i32,
    pub job: i32,
    pub phase: i32,
    pub label: [c_char; 16],
    pub subphase: [c_char; 20],
    pub refresh_recorded: bool,
    pub inputs_recorded: bool,
    pub step_more: bool,
    pub goal: CBoundValue,
    pub ids: [i32; PROGRESS_CELLS],
    pub ncells: i32,
    pub bounds: [CBoundValue; PROGRESS_CELLS],
    pub prior_temp: u64,
    pub prior_spills: u64,
    pub copied: u64,
    pub carried: u64,
    pub inputs_published: u64,
    pub inputs_remaining: u64,
    pub candidate_granules: u32,
    pub decoded_granules: u32,
    pub candidate_bytes: u64,
    pub decoded_bytes: u64,
    pub unique_written_bytes: u64,
    pub am: u32,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub participants: [CProgressSample; PROGRESS_PARTICIPANTS],
}

impl Default for CProgressRow {
    fn default() -> Self {
        // SAFETY: all fields are POD integers/booleans/arrays valid when zero-initialized.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressHistory {
    pub sub: u32,
    pub count: i32,
    pub truncated: bool,
    pub rows: [CProgressRow; PROGRESS_HISTORY],
}

impl Default for CProgressHistory {
    fn default() -> Self {
        // SAFETY: all fields are POD valid when zero-initialized.
        unsafe { core::mem::zeroed() }
    }
}

#[cfg(target_arch = "x86_64")]
pub type SlockT = u8;
#[cfg(not(target_arch = "x86_64"))]
pub type SlockT = core::ffi::c_int;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressSlotData {
    pub lock: SlockT,
    pub version: u64,
    pub row: CProgressRow,
}

#[repr(C, align(8))]
pub(crate) union CProgressSlot {
    pub data: CProgressSlotData,
    pub bytes: [u8; 2048],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressHeaderData {
    pub epoch: i64,
    pub lock: SlockT,
    pub generation: u64,
    pub loss: u64,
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

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub sub: u32,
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

impl Default for Frame {
    fn default() -> Self {
        // SAFETY: POD zero-init.
        unsafe { core::mem::zeroed() }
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
        let frames_vec: Vec<Frame> = (0..PROGRESS_DEPTH).map(|_| Frame::default()).collect();
        let frames: Box<[Frame; PROGRESS_DEPTH]> = frames_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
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
        if self.omitted > 0 || self.depth == 0 {
            None
        } else {
            Some(self.depth - 1)
        }
    }
}

thread_local! {
    pub(crate) static PROG: RefCell<ProgressLocal> = RefCell::new(ProgressLocal::new());
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CRelStartInfo {
    pub db: u32,
    pub role: u32,
    pub session: u32,
    pub rel: u32,
    pub heap: u32,
    pub file: u32,
    pub leader: i32,
    pub proc_num: i32,
    pub leader_start: i64,
    pub name: [c_char; 64],
    pub am: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishMode {
    CheckpointOnly,
    FreezePhase,
    RetireOperation,
}

#[inline]
pub(crate) fn same_operation(r: &CProgressRow, key: CProgressHandle) -> bool {
    r.handle.generation == key.generation && r.handle.epoch == key.epoch
}

#[inline]
pub(crate) fn slot_version(s: *mut CProgressSlot) -> &'static AtomicU64 {
    // SAFETY: `version` is 8-byte aligned inside `CProgressSlotData`.
    unsafe { &*(&raw const (*s).data.version).cast::<AtomicU64>() }
}

#[inline]
pub(crate) fn header_loss(p: *mut CProgressShm) -> &'static AtomicU64 {
    // SAFETY: `loss` is 8-byte aligned inside `CProgressHeaderData`.
    unsafe { &*(&raw const (*p).header.data.loss).cast::<AtomicU64>() }
}

fn write_begin(s: *mut CProgressSlot) {
    slot_version(s).fetch_add(1, Ordering::Relaxed);
    fence(Ordering::Release);
}

fn write_end(s: *mut CProgressSlot) {
    fence(Ordering::Release);
    slot_version(s).fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn get_table() -> *mut CProgressShm {
    let cur = PROG.with(|c| c.borrow().shared);
    if !cur.is_null() {
        return cur;
    }
    // SAFETY: joins/creates DSM progress segment.
    let ptr = unsafe { sift_r3_host_prog_table_try() };
    if !ptr.is_null() {
        PROG.with(|c| c.borrow_mut().shared = ptr);
    }
    ptr
}

pub(crate) fn claim_slot(p: *mut CProgressShm, f: &mut Frame) {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressClaim as i32) };
    // SAFETY: reads configured limit.
    let n = (unsafe { sift_r3_host_prog_slots_limit() } as usize).clamp(1, PROGRESS_SLOTS);
    f.row.handle.slot = -1;
    if p.is_null() {
        f.row.participants[f.ordinal].loss = PROGRESS_UNAVAILABLE;
        return;
    }
    // SAFETY: `p` is valid DSM `CProgressShm`.
    unsafe {
        f.row.handle.epoch = (*p).header.data.epoch;
        sift_r3_host_spin_lock(&raw mut (*p).header.data.lock);
        if (*p).header.data.generation < i64::MAX as u64 {
            (*p).header.data.generation += 1;
            f.row.handle.generation = (*p).header.data.generation;
        }
        sift_r3_host_spin_unlock(&raw mut (*p).header.data.lock);
    }
    if f.row.handle.generation == 0 {
        f.row.participants[f.ordinal].loss = PROGRESS_OVERFLOW;
        return;
    }
    // SAFETY: reads `MyProcPid`.
    let pid = unsafe { sift_r3_host_my_pid() } as usize;
    for k in 0..n {
        let i = (pid + k) % n;
        // SAFETY: `i < PROGRESS_SLOTS`.
        let s = unsafe { &raw mut (*p).slots[i] };
        // SAFETY: acquires slot spinlock, claims if empty.
        unsafe {
            sift_r3_host_spin_lock(&raw mut (*s).data.lock);
            if (*s).data.row.handle.generation == 0 {
                f.row.handle.slot = i as i32;
                f.slot = s;
                write_begin(s);
                (*s).data.row = f.row;
                write_end(s);
            }
            sift_r3_host_spin_unlock(&raw mut (*s).data.lock);
        }
        if !f.slot.is_null() {
            return;
        }
    }
    header_loss(p).fetch_add(1, Ordering::Relaxed);
    f.row.participants[f.ordinal].loss = PROGRESS_SATURATED;
}

fn snapshot_slot(p: *mut CProgressShm, s: *mut CProgressSlot, row: &mut CProgressRow) -> bool {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSnapshot as i32) };
    for _ in 0..PROGRESS_ATTEMPTS {
        let version = slot_version(s).load(Ordering::Relaxed);
        if (version & 1) != 0 {
            continue;
        }
        fence(Ordering::Acquire);
        // SAFETY: seqlock read validated before returning.
        let occupied = unsafe { (*s).data.row.handle.generation != 0 };
        if occupied {
            // SAFETY: seqlock copy validated by version check below.
            *row = unsafe { (*s).data.row };
        }
        fence(Ordering::Acquire);
        if version == slot_version(s).load(Ordering::Relaxed) {
            // SAFETY: reads stable `epoch`.
            return occupied && row.handle.epoch == unsafe { (*p).header.data.epoch };
        }
    }
    header_loss(p).fetch_add(1, Ordering::Relaxed);
    false
}

/// Replaces `sift_progress_visit` from `src/core/progress.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_progress_visit(
    visit: Option<unsafe extern "C" fn(*const CProgressRow, *mut c_void)>,
    arg: *mut c_void,
    loss: *mut u64,
    epoch: *mut i64,
) {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressVisit as i32) };
    let mut size = 0usize;
    let p = if !epoch.is_null() {
        get_table()
    } else {
        // SAFETY: probes DSM without creating.
        unsafe { sift_r3_host_prog_table_find(&mut size) }
    };
    if p.is_null() || (epoch.is_null() && size != core::mem::size_of::<CProgressShm>()) {
        return;
    }
    // SAFETY: reads `MyDatabaseId`.
    let my_db = unsafe { sift_r3_host_my_db() };
    let mut row = CProgressRow::default();
    if let Some(vfn) = visit {
        for i in 0..PROGRESS_SLOTS {
            // SAFETY: `i < PROGRESS_SLOTS`.
            let s = unsafe { &raw mut (*p).slots[i] };
            if snapshot_slot(p, s, &mut row) && row.db == my_db {
                // SAFETY: invokes caller visitor.
                unsafe { vfn(&row, arg) };
            }
        }
    }
    if !epoch.is_null() {
        // SAFETY: `epoch` and `loss` are writable when `epoch` is non-null.
        unsafe {
            *epoch = (*p).header.data.epoch;
            *loss = header_loss(p).load(Ordering::Relaxed);
        }
    }
}

pub(crate) fn publish_frame(f: &mut Frame, mode: PublishMode) {
    // SAFETY: phase visit + `GetCurrentTimestamp`.
    unsafe {
        sift_r3_host_phase_visit(R3PhaseVisit::ProgressPublish as i32);
        f.row.participants[f.ordinal].updated = sift_r3_host_now_us();
    }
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
    // SAFETY: acquires slot spinlock and publishes frame atomically under seqlock.
    unsafe {
        sift_r3_host_spin_lock(&raw mut (*s).data.lock);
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
        if same_operation(r, f.row.handle)
            && r.participants[f.ordinal].seq < f.row.participants[f.ordinal].seq
        {
            write_begin(s);
            if f.ordinal == 0 {
                f.row.seq = r.seq + 1;
                if r.phase_seq != f.row.phase_seq {
                    r.participants = [CProgressSample::default(); PROGRESS_PARTICIPANTS];
                }
                let header_bytes = core::mem::offset_of!(CProgressRow, participants);
                core::ptr::copy_nonoverlapping(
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
            if mode == PublishMode::RetireOperation {
                r.handle.generation = 0;
            }
            write_end(s);
        }
        sift_r3_host_spin_unlock(&raw mut (*s).data.lock);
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
    // SAFETY: reads `pgBufferUsage`, `pgWalUsage`, `sift_xlog_pages_written`.
    let mut io13 = [0u64; 13];
    let mut xlog_pages = 0u64;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_host_prog_read_io(io13.as_mut_ptr(), &mut xlog_pages) };
    // SAFETY: reads `SIFT_PHASE_COUNT`.
    let phase_count = unsafe { sift_r3_host_prog_phase_count() };
    let f = &mut st.frames[idx];
    let in_build =
        f.row.phase == phase_count && (f.row.job == SIFT_JOB_NONE || f.row.job == SIFT_JOB_ROLLUP);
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
    // SAFETY: snapshots `pgBufferUsage`, `pgWalUsage`, `sift_xlog_pages_written`.
    unsafe { sift_r3_host_prog_read_io(f.io_base.as_mut_ptr(), &mut f.xlog_pages) };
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
        // SAFETY: reads `SIFT_PHASE_COUNT`.
        let phase_count = unsafe { sift_r3_host_prog_phase_count() };
        let (row_copy, name_copy, since, should_notice) = {
            let f = &mut st.frames[idx];
            f.row.participants[f.ordinal].state = if success {
                PROGRESS_COMPLETE
            } else {
                PROGRESS_FAILED
            };
            let mode = if f.ordinal != 0 {
                PublishMode::CheckpointOnly
            } else {
                PublishMode::RetireOperation
            };
            publish_frame(f, mode);
            let want_notice =
                success && f.ordinal == 0 && f.row.label[0] != 0 && f.row.phase == phase_count;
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
        if should_notice {
            Some((row_copy, name_copy, since))
        } else {
            None
        }
    });
    if let Some((row, name, since)) = notice_info {
        // SAFETY: calls notice outside `PROG` borrow.
        unsafe { sift_progress_notice(&row, name.as_ptr(), since, core::ptr::null()) };
    }
}

pub(crate) fn push_frame(ordinal: usize) -> Option<usize> {
    let need_hook = PROG.with(|c| !core::mem::replace(&mut c.borrow_mut().hooked, true));
    if need_hook {
        // SAFETY: registers exit, xact, subxact callbacks.
        unsafe { sift_r3_host_prog_register_hooks() };
    }
    // SAFETY: `sift_xact_touch` is infallible.
    unsafe { sift_r3_host_xact_touch() };
    super::progress_ops::sift_progress_checkpoint();
    // SAFETY: reads `GetCurrentSubTransactionId`.
    let sub = unsafe { sift_r3_host_current_subxid() };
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
        let parent_gen = st
            .active_idx()
            .map(|i| st.frames[i].row.handle.generation)
            .unwrap_or(0);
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

pub(crate) fn start_frame(rel: *mut c_void, job: i32, phase: i32) -> Option<usize> {
    let depth0 = PROG.with(|c| c.borrow().depth == 0);
    // SAFETY: reads `sift_test_progress_off`.
    if depth0 && unsafe { sift_r3_host_prog_test_off() } {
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
    // SAFETY: populates `CRelStartInfo` from `Relation` + PG globals.
    unsafe { sift_r3_host_prog_rel_start_info(rel, &mut info) };
    // SAFETY: reads `GetCurrentTimestamp` and joins DSM progress table outside `PROG` borrow.
    let now = unsafe { sift_r3_host_now_us() };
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
        claim_slot(shm, f);
        resume_active(&mut st);
    });
    Some(idx)
}

pub(crate) fn transition_active(phase_cstr: *const c_char, goal: CBoundValue) {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressTransition as i32) };
    let notice_info = PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        let idx = st.active_idx()?;
        let has_seq = st.frames[idx].row.phase_seq != 0;
        if has_seq {
            pause_active(&mut st);
            let row_copy = {
                let f = &mut st.frames[idx];
                publish_frame(f, PublishMode::FreezePhase);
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
    // SAFETY: emits notice outside `PROG` borrow.
    unsafe { sift_progress_notice(&row_before, name_before.as_ptr(), since_before, phase_cstr) };

    // SAFETY: `GetCurrentTimestamp` and `sift_progress_sum`.
    let now = unsafe { sift_r3_host_now_us() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let phase_str = unsafe { super::cstr_or_empty(phase_cstr) };
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if idx >= st.depth {
            return;
        }
        let f = &mut st.frames[idx];
        if f.row.phase_seq != 0 {
            // SAFETY: computes sum across participants.
            let sum = unsafe { sift_progress_sum(&f.row) };
            let mut workers_active = false;
            for i in 1..PROGRESS_PARTICIPANTS {
                if f.row.participants[i].pid != 0
                    && f.row.participants[i].state != PROGRESS_COMPLETE
                {
                    workers_active = true;
                }
            }
            f.row.prior_bytes += sum.bytes;
            f.row.prior_temp += sum.io[IO_TEMP_BLKS_WRITTEN];
            f.row.prior_spills += sum.spills;
            for i in 1..PROGRESS_PARTICIPANTS {
                f.row.participants[i] = CProgressSample::default();
            }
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

/// Called from C before_shmem_exit hook.
pub(crate) extern "C" fn sift_rs_r3_progress_exit() {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressExit as i32) };
    while PROG.with(|c| c.borrow().depth > 0) {
        release_frame(false);
    }
}

/// Called from C xact end hook.
pub(crate) extern "C" fn sift_rs_r3_progress_xact_end(is_abort: bool) {
    sift_rs_r3_progress_exit();
    PROG.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.last.sub != 0 && is_abort {
            st.last.count = 0;
        }
        st.last.sub = 0;
    });
}

/// Called from C subxact hook.
pub(crate) extern "C" fn sift_rs_r3_progress_subxact(is_abort: bool, sub: u32, parent: u32) {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSubxact as i32) };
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

/// Replaces `sift_progress_last` from `src/core/progress.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_progress_last() -> *const CProgressHistory {
    PROG.with(|cell| {
        let st = cell.borrow();
        if st.depth == 0 {
            &*st.last as *const CProgressHistory
        } else {
            core::ptr::null()
        }
    })
}
