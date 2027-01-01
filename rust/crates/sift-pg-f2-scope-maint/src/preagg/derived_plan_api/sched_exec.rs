use crate::f2::preagg::api::abi::{CDerivedBase, CPart, CPreaggIndexSpec};
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::build_cube::{CubeJob, build_cubes};
use crate::f2::preagg::api::build_idx::index_source;
use crate::f2::preagg::common::{
    sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_next_raw, sift_bsort_put_raw, sift_part_open_desc,
};
use crate::f2::preagg::derived::abi::{
    BuildMem, RecordSort, SiftDerivedBuild, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::f2::preagg::derived_ledger_api::retain::{derived_epoch_add, sort_epochs};
use crate::f2::preagg::derived_run::sift_host_derived_progress_part_done;
use crate::f2::preagg::pdl::derived_par::{
    sift_host_sched_barrier_finish, sift_host_sched_barrier_lead, sift_host_sched_build_gate,
    sift_host_sched_claim_spool_create, sift_host_sched_claim_spool_delete, sift_host_sched_claim_spool_open,
    sift_host_sched_phase_visit,
};
use crate::host::UncommittedGuard;
#[cfg(feature = "testing")]
use crate::host::sift_f2_build_add_derived_temp;
use crate::host::{host_alloc_bytes, sift_bsort_end};
#[cfg(feature = "testing")]
use crate::host::{sift_bsort_spilled, sift_bsort_spilled_bytes};
use crate::host::{sift_mem_used, sift_progress_build_count, sift_progress_build_phase, sift_progress_build_rows};
use crate::shared::SiftPartDesc;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::ptr::NonNull;
use sift_f2_derived::dir_codec::{claim_worker_cap, least_loaded_worker, plan_split_claims};
use sift_f2_derived::schedule_exec::{
    ScheduleVisitAction, ScheduleVisitState, schedule_skip_level0, schedule_visit_part,
};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::host::SiftDerivedOutput;
const CLAIM_CAP: usize = 16;
const LEDGER_BYTES: usize = 104 * 1024;
const SIFT_MEM_MIN_SORT_BYTES: usize = 64 * 1024;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub _rest: u64,
}
const _: () = assert!(size_of::<CSpoolRef>() == 24);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CClaim {
    pub source: SiftDerivedSourcePart,
    pub first: u32,
    pub end: u32,
    pub rows: u64,
    pub reads: u64,
    pub next: c_int,
    pub _pad0: u32,
    pub records: CSpoolRef,
}
#[repr(C)]
#[derive(Debug)]
pub struct CClaimWindow {
    pub common: [u8; 44],
    pub base: u32,
    pub refresh_heap: u32,
    pub barrier: [u8; 56],
    pub files: [u8; 52],
    pub budget: usize,
    pub link_mode: u8,
    pub _pad2: [u8; 3],
    pub n: c_int,
    pub claims: [CClaim; CLAIM_CAP],
}
const _: () = assert!(offset_of!(CClaimWindow, base) == 44);
const _: () = assert!(offset_of!(CClaimWindow, refresh_heap) == 48);
const _: () = assert!(offset_of!(CClaimWindow, barrier) == 52);
const _: () = assert!(offset_of!(CClaimWindow, files) == 108);
const _: () = assert!(offset_of!(CClaimWindow, budget) == 160);
const _: () = assert!(offset_of!(CClaimWindow, link_mode) == 168);
const _: () = assert!(offset_of!(CClaimWindow, n) == 172);
const _: () = assert!(offset_of!(CClaimWindow, claims) == 176);
#[repr(C)]
#[derive(Debug)]
pub struct CParticipant {
    pub heap: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub base: *const CDerivedBase,
    pub spec: *const CPreaggIndexSpec,
    pub window: *mut CClaimWindow,
    pub arena: *mut c_void,
    pub phase: [u8; 32],
    pub mem: [u8; 112],
    pub cx: *mut sift_abi::HostMemCtx,
    pub granules: u64,
    pub who: c_int,
    pub _pad: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSchedule {
    pub leader: CParticipant,
    pub build: *mut SiftDerivedBuild<'static>,
    pub whole: *mut c_void,
    pub scratch: *mut sift_abi::HostMemCtx,
    pub peak: usize,
    pub pages: u64,
    pub reads: u64,
    pub window: u32,
    pub _pad0: u32,
    pub vst: ScheduleVisitState,
    pub claimed: u64,
    pub completed: u64,
    pub loads: *mut u64,
    pub cap: u64,
    pub tail: *mut c_int,
    pub participants: c_int,
    pub progress: bool,
    pub _pad1: [u8; 3],
}
#[repr(C)]
pub(crate) struct CManifestWalk {
    rel: *mut sift_abi::HostRel,
    _mid: [u8; 24],
    version: u64,
    _tail: [u8; 8],
}
const _: () = assert!(size_of::<CManifestWalk>() == 48);
#[repr(C)]
struct CSourceCursor {
    _head: [u8; 56],
    reads: u64,
    peak: u64,
    _tail: [u8; 2752],
}
const _: () = assert!(size_of::<CSourceCursor>() == 2824);
use crate::f2::scope::store::types::CSourcePage;
const _: () = assert!(size_of::<CSourcePage>() == 5000);
use crate::f2::preagg::common::{MemoryContextAllocZero, MemoryContextDelete, MemoryContextReset};
#[inline]
unsafe fn sift_mem_allocset_exact_create(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
) -> *mut sift_abi::HostMemCtx {
    unsafe { crate::host::sift_mem_allocset_exact_create(parent, name).cast() }
}
use sift_pg_core::sys::runtime::spool::{RecordSpool, sift_spool_arena_init, sift_spool_arena_size, sift_spool_shared};
#[inline]
unsafe fn sift_spool_export(sp: *mut sift_abi::handles::SiftSpool) -> CSpoolRef {
    unsafe {
        let rf = sift_pg_core::sys::runtime::spool::SpoolOwner::from_raw(sp).export();
        crate::f2::preagg::common::pod_cast(rf)
    }
}
#[inline]
unsafe fn window_head(w: *mut CClaimWindow) -> *mut c_int {
    unsafe { w.add(1).cast::<c_int>() }
}
pub fn sift_rs_derived_sched_window_bytes(workers: c_int) -> usize {
    size_of::<CClaimWindow>() + ((workers + 1) as usize) * size_of::<c_int>()
}
pub unsafe fn sift_rs_derived_sched_execute_claims(p: *mut CParticipant) {
    unsafe {
        let p = &mut *p;
        sift_host_sched_phase_visit(0);
        let w = p.window;
        let head = window_head(w);
        let mut i = *head.add(p.who as usize);
        while i >= 0 {
            let claim = &mut (*w).claims[i as usize];
            let src = &claim.source;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            let mut storage: SiftDerivedBuild<'_> = sift_pg_base::zero::FromZeros::new_zeroed();
            storage.guard = UncommittedGuard::unarmed();
            let b = &raw mut storage;
            let build = &mut *b;
            build.budget = (*w).budget as u64;
            build.mem = BuildMem::new(p.mem.as_mut_ptr().cast());
            build.no_yield = true;
            build.ledger.header.link_mode = (*w).link_mode;
            let records = sift_host_sched_claim_spool_create(p.arena.cast(), (*w).files.as_mut_ptr().cast(), i);
            let records = RecordSpool::from_raw(records.cast());
            build.ledger.output = SiftDerivedOutput { records: Some(records), open: true, ..Default::default() };
            crate::pg_result(p.index, || {
                let job = CubeJob::new(p.heap, &*p.index, &*p.base.cast(), &*p.spec.cast(), &*src);
                if claim.first == 0 && claim.end == src.part.ngranules {
                    index_source(&job, src.patched, &mut *b)
                } else {
                    build_cubes(&job.only(claim.first..claim.end), &mut *b)
                }
            });
            let build = &*b;
            claim.rows = build.base_rows_rescanned;
            claim.reads = build.granules_read;
            claim.records = sift_spool_export(records.as_ptr().cast());
            p.granules += u64::from(claim.end - claim.first);
            let _ = sift_mem_used(p.mem.as_mut_ptr().cast());
            drop(_mcxt);
            MemoryContextReset(p.cx);
            i = claim.next;
        }
    }
}
fn part_done(s: &mut CSchedule, rows: u64) {
    unsafe {
        s.completed += 1;
        if s.progress {
            sift_host_derived_progress_part_done(s.leader.index, rows);
        } else {
            sift_progress_build_rows(rows as u32);
        }
    }
}
unsafe fn flush_claims(s: &mut CSchedule) {
    unsafe {
        sift_host_sched_phase_visit(1);
        let p = &mut s.leader;
        let w = p.window;
        let joined = *p.phase.as_ptr().add(16).cast::<bool>();
        if joined {
            sift_host_sched_barrier_lead(p.phase.as_mut_ptr().cast());
        }
        sift_rs_derived_sched_execute_claims(p);
        if joined {
            sift_host_sched_barrier_lead(p.phase.as_mut_ptr().cast());
        }
        let w_ref = &mut *w;
        for i in 0..(w_ref.n as usize) {
            let c = &w_ref.claims[i];
            let records = sift_host_sched_claim_spool_open(
                s.leader.arena.cast(),
                w_ref.files.as_mut_ptr().cast(),
                i as c_int,
                &c.records,
            );
            let records: RecordSpool<SiftDerivedRecord> = RecordSpool::from_raw(records.cast());
            for _ in 0..c.records.len as usize / size_of::<SiftDerivedRecord>() {
                let record =
                    crate::pg_result_val(s.leader.index.cast::<sift_abi::HostRel>().as_ref(), || records.read());
                pg_global::result(|| (*s.build).append(&record, false));
            }
            (*s.build).base_rows_rescanned += c.rows;
            (*s.build).granules_read += c.reads;
            records.close();
            sift_host_sched_claim_spool_delete(
                s.leader.arena.cast(),
                w_ref.files.as_mut_ptr().cast(),
                i as c_int,
                &c.records,
            );
            #[cfg(feature = "testing")]
            if c.records.len > c.records.mem {
                sift_f2_build_add_derived_temp(c.records.len - c.records.mem);
            }
            if c.end == c.source.part.ngranules {
                part_done(s, c.source.part.nrows);
            }
        }
        if s.progress && s.completed == CLAIM_CAP as u64 {
            sift_host_sched_build_gate(s.completed);
        }
        w_ref.n = 0;
        let head = window_head(w);
        opt_slice_mut(head, s.participants as usize).fill(-1);
    }
}
unsafe fn assign_claim(s: &mut CSchedule, src: &SiftDerivedSourcePart, owner: usize, first: u32, end: u32) {
    unsafe {
        if s.participants == 1 {
            let p = &mut s.leader;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            (*s.build).mem = BuildMem::new(p.mem.as_mut_ptr().cast());
            crate::pg_result(p.index, || {
                let job = CubeJob::new(p.heap, &*p.index, &*p.base.cast(), &*p.spec.cast(), src);
                index_source(&job, src.patched, &mut *s.build)
            });
            (*s.build).mem = BuildMem::default();
            s.claimed += u64::from(end);
            p.granules += u64::from(end);
            drop(_mcxt);
            MemoryContextReset(p.cx);
            part_done(s, src.part.nrows);
            return;
        }
        let head = opt_slice_mut(window_head(s.leader.window), s.participants as usize);
        let tail = opt_slice_mut(s.tail, s.participants as usize);
        let w = &mut *s.leader.window;
        let i = w.n;
        w.n += 1;
        w.claims[i as usize] =
            CClaim { source: *src, first, end, rows: 0, reads: 0, next: -1, _pad0: 0, records: CSpoolRef::default() };
        if head[owner] < 0 {
            head[owner] = i;
        } else {
            let tail_i = tail[owner] as usize;
            w.claims[tail_i].next = i;
        }
        tail[owner] = i;
        s.claimed += u64::from(end - first);
        if w.n == CLAIM_CAP as c_int {
            flush_claims(s);
        }
    }
}
unsafe extern "C" fn record_order_cb(
    a: *const u8,
    _alen: u32,
    ak: u64,
    b: *const u8,
    _blen: u32,
    bk: u64,
    _arg: *mut c_void,
) -> c_int {
    unsafe {
        let (mut x, mut y) = (0u32, 0u32);
        sift_pg_base::guard::copy_opt(a.add(344), (&raw mut x).cast::<u8>(), 4);
        sift_pg_base::guard::copy_opt(b.add(344), (&raw mut y).cast::<u8>(), 4);
        sift_f2_derived::schedule_exec::record_order_cmp(ak, x, bk, y)
    }
}
fn least_loaded(s: &CSchedule) -> usize {
    sift_host_sched_phase_visit(2);
    least_loaded_worker(unsafe { opt_slice_mut(s.loads, s.participants.max(0) as usize) })
}
unsafe fn assign_split(s: &mut CSchedule, src: &SiftDerivedSourcePart) {
    unsafe {
        sift_host_sched_phase_visit(3);
        let ng = src.part.ngranules;
        let loads = opt_slice_mut(s.loads, s.participants.max(0) as usize);
        for claim in plan_split_claims(ng, loads, s.cap, s.vst.split) {
            assign_claim(s, src, claim.owner, claim.first, claim.end);
        }
        s.vst.split -= u64::from(ng);
    }
}
pub unsafe extern "C" fn sift_rs_derived_sched_visit_parts(
    rel: *mut sift_abi::HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    _tail: *const sift_pg_table::types::CSiftPartTailView,
    _version: u64,
    arg: *mut c_void,
) -> bool {
    unsafe {
        sift_host_sched_phase_visit(4);
        let s = &mut *arg.cast::<CSchedule>();
        let mut cursor: CSourceCursor = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut page: CSourcePage = sift_pg_base::zero::FromZeros::new_zeroed();
        let part_id = (*entry).part_id as u32;
        crate::host::sift_source_begin(&mut *(&raw mut cursor).cast(), &*entry.cast());
        while crate::host::sift_source_next(rel, entry.cast(), (&raw mut cursor).cast(), (&raw mut page).cast()) {
            let pk = (cursor.peak as usize) + size_of::<CSourceCursor>() + size_of::<CSourcePage>();
            if pk > s.peak {
                s.peak = pk;
            }
            s.pages += 1;
            if page.n > s.window {
                s.window = page.n;
            }
            for i in 0..(page.n as usize) {
                let d = &page.parts[i];
                if schedule_skip_level0(d.level, d.nrows, u32::from(d.flags)) {
                    continue;
                }
                if s.vst.consumed >= s.vst.limit {
                    s.reads += cursor.reads;
                    crate::host::sift_source_close(&mut *(&raw mut cursor).cast());
                    return true;
                }
                let mut src = SiftDerivedSourcePart {
                    part: *(d as *const _ as *const SiftPartDesc),
                    part_id,
                    patched: false,
                    reuse: false,
                    unchanged: false,
                };
                if d.ngranules == 0 {
                    let header = sift_mem_allocset_exact_create(s.scratch, c"sift preagg part header".as_ptr());
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(header.cast());
                    let p = sift_part_open_desc(
                        rel,
                        (d as *const sift_pg_base::abi::sift_types::CSiftPartDesc).cast(),
                        part_id,
                    )
                    .cast::<CPart>();
                    src.part.ngranules = (*p).hdr().ngranules;
                    drop(_mcxt);
                    MemoryContextDelete(header.cast());
                }
                let ng = src.part.ngranules;
                let visit = schedule_visit_part(&mut s.vst, d.part_gen, d.nrows, d.nbytes, ng, d.dv_blk);
                if visit.action == ScheduleVisitAction::CountWhole {
                    if s.whole.is_null() {
                        s.whole = sift_bsort_begin_raw(
                            sift_f2c_current_mem_ctx().cast(),
                            SIFT_MEM_MIN_SORT_BYTES,
                            -1,
                            false,
                            false,
                            crate::host::sift_bsort_bytes_cmp,
                            ptr::null_mut(),
                        );
                    }
                    sift_bsort_put_raw(
                        s.whole.cast(),
                        visit.sort_key,
                        (&raw const src).cast(),
                        size_of::<SiftDerivedSourcePart>() as u32,
                    );
                } else if visit.action == ScheduleVisitAction::DispatchSplit {
                    add_epoch(&mut *s.build, &src);
                    assign_split(s, &src);
                }
            }
        }
        s.reads += cursor.reads;
        false
    }
}
/// The leader may be in a scratch context here, and the ledger lives as long as its guard.
unsafe fn add_epoch(build: &mut SiftDerivedBuild<'_>, source: &SiftDerivedSourcePart) {
    // SAFETY: the context of the guard outlives the build, and only the leader has its ledger.
    unsafe {
        pg_global::result(|| {
            let cx = McxtRef::from_raw(build.guard.context());
            derived_epoch_add(&mut build.ledger, cx, source.part_id, &source.part)
        });
    }
}
pub(crate) unsafe fn sift_rs_derived_sched_dispatch(s: *mut CSchedule, walk: *const CManifestWalk, use_sort: bool) {
    unsafe {
        sift_host_sched_phase_visit(5);
        let schedule = &mut *s;
        let w = schedule.leader.window;
        let n = schedule.participants as usize;
        let ledger = &mut (*schedule.build).ledger;
        let mw = &*walk;
        ledger.validated.version = mw.version;
        ledger.output = SiftDerivedOutput {
            pending: Some(crate::pg_result_val(None, || RecordSpool::begin(8192))),
            open: true,
            ..Default::default()
        };
        schedule.loads = MemoryContextAllocZero(schedule.scratch, n * size_of::<u64>()).cast();
        schedule.cap = claim_worker_cap(schedule.vst.total, n);
        schedule.tail = MemoryContextAllocZero(schedule.scratch, n * size_of::<c_int>()).cast();
        let head = window_head(w);
        opt_slice_mut(head, n).fill(-1);
        if use_sort {
            ledger.output.sort = NonNull::new(
                sift_bsort_begin_raw(
                    sift_f2c_current_mem_ctx().cast(),
                    SIFT_MEM_MIN_SORT_BYTES,
                    -1,
                    false,
                    false,
                    record_order_cb,
                    ptr::null_mut(),
                )
                .cast(),
            )
            .map(|sort| RecordSort::new(sort));
        } else {
            let arena = host_alloc_bytes(sift_spool_arena_size(LEDGER_BYTES), false).cast();
            sift_spool_arena_init(arena, LEDGER_BYTES);
            ledger.output.records =
                Some(RecordSpool::from_raw(sift_spool_shared(arena, ptr::null_mut(), ptr::null()).cast()));
        }
        if !schedule.whole.is_null() {
            let mut data = ptr::null();
            let mut len = 0u32;
            sift_bsort_finish(schedule.whole.cast());
            while sift_bsort_next_raw(schedule.whole.cast(), &mut data, &mut len) {
                let mut src = SiftDerivedSourcePart {
                    part: sift_pg_base::zero::FromZeros::new_zeroed(),
                    part_id: 0,
                    patched: false,
                    reuse: false,
                    unchanged: false,
                };
                sift_pg_base::guard::copy_opt(data, (&raw mut src).cast::<u8>(), size_of::<SiftDerivedSourcePart>());
                let at = least_loaded(schedule);
                let _ = crate::host::sift_dv_refresh_desc(&*mw.rel, (&raw mut src.part).cast());
                add_epoch(&mut *schedule.build, &src);
                opt_slice_mut(schedule.loads, n)[at] += u64::from(src.part.ngranules.max(1));
                assign_claim(schedule, &src, at, 0, src.part.ngranules);
            }
            #[cfg(feature = "testing")]
            if sift_bsort_spilled(schedule.whole.cast()) {
                sift_f2_build_add_derived_temp(sift_bsort_spilled_bytes(schedule.whole.cast()));
            }
            sift_bsort_end(schedule.whole.cast());
            schedule.whole = ptr::null_mut();
        }
        schedule.vst.dispatch = true;
        schedule.vst.consumed = 0;
        if schedule.vst.split > 0 {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(schedule.scratch);
            let _ =
                crate::host::sift_manifest_walk_partitions(walk.cast(), sift_rs_derived_sched_visit_parts, s.cast());
            drop(_mcxt);
        }
        let s = &mut *s;
        if (*w).n > 0 {
            flush_claims(s);
        }
        let p = &mut s.leader;
        let joined = *p.phase.as_ptr().add(16).cast::<bool>();
        if joined {
            sift_host_sched_barrier_lead(p.phase.as_mut_ptr().cast());
            sift_host_sched_barrier_finish(p.phase.as_mut_ptr().cast());
        }
        sift_progress_build_phase(c"summaries".as_ptr(), s.vst.nparts as u64);
        if let Some(sort) = (*s.build).ledger.output.sort {
            sift_bsort_finish(sort.raw().as_ptr());
        }
        sift_progress_build_count(s.completed, s.vst.nparts as u64);
        sort_epochs(&mut (*s.build).ledger);
    }
}

sift_pg_base::from_zeros!(CSourceCursor);
