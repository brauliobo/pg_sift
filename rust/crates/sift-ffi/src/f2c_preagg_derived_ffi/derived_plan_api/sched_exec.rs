//! Direct Rust orchestration replacing claim scheduling, dispatch, and
//! partition-visit loops from `src/host_pg/f2_derived_pg_sched.c`.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_bsort_begin_raw_ord;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_barrier_finish;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_barrier_lead;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_build_gate;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_claim_spool_create;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_phase_visit;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_add_derived_temp;

#[inline]
unsafe fn sift_bsort_begin_raw(
    cx: *mut c_void,
    budget: usize,
    limit: i64,
    dedup: bool,
    in_mem: bool,
    cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        (crate::r3_apc_ffi::bsort_cursor::sift_bsort_begin_raw(
            cx,
            budget as _,
            limit,
            dedup,
            in_mem,
            Some(cmp),
            arg,
        ))
        .cast()
    }
}
#[inline]
unsafe fn sift_bsort_put_raw(bs: *mut c_void, key: u64, data: *const c_void, len: u32) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_put_raw(bs.cast(), key, data, len) }
}
#[inline]
unsafe fn sift_bsort_finish(bs: *mut c_void) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_finish(bs.cast()) }
}
#[inline]
unsafe fn sift_bsort_next_raw(bs: *mut c_void, data: *mut *const u8, len: *mut u32) -> bool {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_next_raw(bs.cast(), data, len) }
}
#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    pid: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), pid) }
}
#[inline]
unsafe fn sift_dv_refresh_desc(rel: *mut c_void, desc: *mut SiftPartDesc) -> u32 {
    unsafe { crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_refresh_desc(rel, desc.cast()) }
}
#[inline]
unsafe fn sift_source_begin(cur: *mut CSourceCursor, entry: *const c_void) {
    unsafe { crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_source_begin(cur.cast(), entry.cast()) }
}
#[inline]
unsafe fn sift_source_next(
    rel: *mut c_void,
    entry: *const c_void,
    cur: *mut CSourceCursor,
    page: *mut CSourcePage,
) -> bool {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_source_next(
            rel,
            entry.cast(),
            cur.cast(),
            page.cast(),
        )
    }
}
#[inline]
unsafe fn sift_source_close(cur: *mut CSourceCursor) {
    unsafe { crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_source_close(cur.cast()) }
}
#[inline]
unsafe fn sift_manifest_walk_partitions(
    walk: *const CManifestWalk,
    cb: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, u64, *mut c_void) -> bool,
    arg: *mut c_void,
) -> bool {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_walk_partitions(
            walk.cast(),
            cb as *const c_void,
            arg,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::r3_apc_ffi::bsort::sift_bsort_bytes_cmp;
use crate::r3_apc_ffi::bsort::sift_bsort_end;
use crate::r3_apc_ffi::bsort::sift_bsort_spilled;
use crate::r3_apc_ffi::bsort::sift_bsort_spilled_bytes;
use crate::r3_core_ffi::memtrack::sift_mem_used;
use crate::r3_core_ffi::progress_ops::sift_progress_build_count;
use crate::r3_core_ffi::progress_ops::sift_progress_build_phase;
use crate::r3_core_ffi::progress_ops::sift_progress_build_rows;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::f2c_preagg_derived_ffi::derived_epochs::SiftDerivedEpoch;
use crate::f2c_preagg_derived_ffi::derived_host_ops::sift_host_derived_progress_part_done;
use crate::f2c_preagg_derived_ffi::derived_ledger_api::retain::{
    derived_epoch_add, derived_epoch_cmp_qsort,
};
use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    CDerivedOutput, record_granule_span, sift_derived_append,
};
use crate::f2c_preagg_derived_ffi::derived_ops::{
    SiftSplitClaimC, sift_rs_derived_claim_worker_cap, sift_rs_derived_least_loaded,
    sift_rs_derived_plan_split_claims,
};
use crate::f2c_preagg_derived_ffi::derived_sched_tail_ffi::{
    SiftScheduleVisitStateC, sift_derived_record_order_cmp, sift_derived_schedule_skip_level0,
    sift_derived_schedule_visit_part,
};
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{CDerivedBase, CPart, CPreaggIndexSpec};
use crate::f2c_preagg_derived_ffi::preagg_api::build_idx::{
    sift_preagg_build_range, sift_preagg_index_part,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

const CLAIM_CAP: usize = 16;
const LEDGER_BYTES: usize = 104 * 1024;
const SIFT_MEM_MIN_SORT_BYTES: usize = 64 * 1024;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub _rest: u64,
}

const _: () = assert!(size_of::<CSpoolRef>() == 24);

#[repr(C)]
#[derive(Copy, Clone)]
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
pub struct CParticipant {
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub base: *const CDerivedBase,
    pub spec: *const CPreaggIndexSpec,
    pub window: *mut CClaimWindow,
    pub arena: *mut c_void,
    pub phase: [u8; 32],
    pub mem: [u8; 112],
    pub cx: *mut c_void,
    pub granules: u64,
    pub who: c_int,
    pub _pad: u32,
}

#[repr(C)]
pub struct CSchedule {
    pub leader: CParticipant,
    pub build: *mut SiftDerivedBuildPrefix,
    pub whole: *mut c_void,
    pub scratch: *mut c_void,
    pub peak: usize,
    pub pages: u64,
    pub reads: u64,
    pub window: u32,
    pub _pad0: u32,
    pub vst: SiftScheduleVisitStateC,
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
struct CManifestWalk {
    rel: *mut c_void,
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

#[repr(C)]
struct CSourcePage {
    _head: u32,
    n: u32,
    parts: [SiftPartDesc; 16],
}

const _: () = assert!(size_of::<CSourcePage>() == 5000);

unsafe extern "C" {
    fn qsort(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );

    fn sift_mem_allocset_exact_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextReset(cx: *mut c_void);
    fn MemoryContextDelete(cx: *mut c_void);
    fn MemoryContextAlloc(cx: *mut c_void, size: usize) -> *mut c_void;
    fn MemoryContextAllocZero(cx: *mut c_void, size: usize) -> *mut c_void;
}

use crate::core_runtime::spool_ffi::{
    sift_spool_arena_init, sift_spool_arena_size, sift_spool_budget, sift_spool_close,
    sift_spool_read, sift_spool_rewind, sift_spool_shared,
};

#[inline]
unsafe fn sift_spool_export(sp: *mut c_void) -> CSpoolRef {
    // SAFETY: `CSiftSpoolRef` and `CSpoolRef` share identical 24-byte `SiftSpoolRef` C layout.
    unsafe {
        let rf = crate::core_runtime::spool_ffi::sift_spool_export(sp);
        crate::f2c_preagg_derived_ffi::pod_cast(rf)
    }
}

#[inline]
unsafe fn sift_host_sched_claim_spool_open(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: CSpoolRef,
) -> *mut c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_claim_spool_open(
            arena,
            files,
            claim_idx,
            crate::f2c_preagg_derived_ffi::pod_cast(rf),
        )
    }
}
#[inline]
unsafe fn sift_host_sched_claim_spool_delete(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: CSpoolRef,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_par::sift_host_sched_claim_spool_delete(
            arena,
            files,
            claim_idx,
            crate::f2c_preagg_derived_ffi::pod_cast(rf),
        )
    }
}

#[inline]
unsafe fn window_head(w: *mut CClaimWindow) -> *mut c_int {
    // SAFETY: `head[]` is the flexible array member immediately following `CClaimWindow`.
    unsafe { w.add(1).cast::<c_int>() }
}

/// Returns `offsetof(ClaimWindow, head) + (workers + 1) * sizeof(int)`.
pub extern "C" fn sift_rs_derived_sched_window_bytes(workers: c_int) -> usize {
    size_of::<CClaimWindow>() + ((workers + 1) as usize) * size_of::<c_int>()
}

/// Returns `sizeof(CSchedule)` for scratch allocation.
pub extern "C" fn sift_rs_derived_sched_struct_size() -> usize {
    size_of::<CSchedule>()
}

/// Executes all claims assigned to participant `p` (`execute_claims`).
pub unsafe extern "C" fn sift_rs_derived_sched_execute_claims(p: *mut CParticipant) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_sched_phase_visit(0);
        let w = (*p).window;
        let head = window_head(w);
        let mut i = *head.add((*p).who as usize);
        while i >= 0 {
            let claim = &mut (*w).claims[i as usize];
            let src = &raw const claim.source;
            let old = MemoryContextSwitchTo((*p).cx);
            let mut out = MaybeUninit::<CDerivedOutput>::zeroed().assume_init();
            let mut b_storage = [0u64; 240]; // 1920 bytes = sizeof(SiftDerivedBuild)
            let b = b_storage.as_mut_ptr().cast::<SiftDerivedBuildPrefix>();
            (*b).budget = (*w).budget as u64;
            (*b).mem = (*p).mem.as_mut_ptr().cast();
            // SiftDerivedBuild.guard.cx is at offset 520 + 8
            *b.cast::<u8>().add(528).cast::<*mut c_void>() = (*p).cx;
            (*b).no_yield = true;
            (*b).ledger.header.link_mode = (*w).link_mode;
            (*b).ledger.output = (&raw mut out).cast();
            out.records =
                sift_host_sched_claim_spool_create((*p).arena, (*w).files.as_mut_ptr().cast(), i);
            if claim.first == 0 && claim.end == (*src).part.ngranules {
                sift_preagg_index_part(
                    (*p).heap,
                    (*p).index,
                    (*p).base.cast(),
                    (*p).spec.cast(),
                    src,
                    b,
                );
            } else {
                sift_preagg_build_range(
                    (*p).heap,
                    (*p).index,
                    (*p).base.cast(),
                    src,
                    (*p).spec.cast(),
                    claim.first,
                    claim.end,
                    b,
                    ptr::null(),
                );
            }
            claim.rows = (*b).base_rows_rescanned;
            claim.reads = (*b).granules_read;
            claim.records = sift_spool_export(out.records);
            (*p).granules += u64::from(claim.end - claim.first);
            let _ = sift_mem_used((*p).mem.as_mut_ptr().cast());
            MemoryContextSwitchTo(old);
            MemoryContextReset((*p).cx);
            i = claim.next;
        }
    }
}

unsafe fn part_done(s: *mut CSchedule, rows: u64) {
    // SAFETY: `s` is valid.
    unsafe {
        (*s).completed += 1;
        if (*s).progress {
            sift_host_derived_progress_part_done((*s).leader.index, rows);
        } else {
            sift_progress_build_rows(rows as u32);
        }
    }
}

unsafe fn flush_claims(s: *mut CSchedule) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_sched_phase_visit(1);
        let p = &raw mut (*s).leader;
        let w = (*p).window;
        let joined = *(*p).phase.as_ptr().add(16).cast::<bool>();
        if joined {
            sift_host_sched_barrier_lead((*p).phase.as_mut_ptr().cast());
        }
        sift_rs_derived_sched_execute_claims(p);
        if joined {
            sift_host_sched_barrier_lead((*p).phase.as_mut_ptr().cast());
        }
        for i in 0..((*w).n as usize) {
            let c = &(*w).claims[i];
            let records = sift_host_sched_claim_spool_open(
                (*p).arena,
                (*w).files.as_mut_ptr().cast(),
                i as c_int,
                c.records,
            );
            let mut off = 0u64;
            let rsz = size_of::<SiftDerivedRecord>() as u64;
            let mut next = c.first;
            while off < c.records.len {
                let mut r = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
                sift_spool_read(records, (&raw mut r).cast(), size_of::<SiftDerivedRecord>());
                next += record_granule_span(&r);
                sift_derived_append((*s).build.cast(), &r);
                off += rsz;
            }
            (*(*s).build).base_rows_rescanned += c.rows;
            (*(*s).build).granules_read += c.reads;
            let _ = next;
            sift_spool_close(records);
            sift_host_sched_claim_spool_delete(
                (*p).arena,
                (*w).files.as_mut_ptr().cast(),
                i as c_int,
                c.records,
            );
            #[cfg(feature = "testing")]
            if c.records.len > c.records.mem {
                sift_f2_build_add_derived_temp(c.records.len - c.records.mem);
            }
            if c.end == c.source.part.ngranules {
                part_done(s, c.source.part.nrows);
            }
        }
        if (*s).progress && (*s).completed == CLAIM_CAP as u64 {
            sift_host_sched_build_gate((*s).completed);
        }
        (*w).n = 0;
        let head = window_head(w);
        for i in 0..((*s).participants as usize) {
            *head.add(i) = -1;
        }
    }
}

unsafe fn assign_claim(
    s: *mut CSchedule,
    src: *const SiftDerivedSourcePart,
    owner: c_int,
    first: u32,
    end: u32,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let w = (*s).leader.window;
        if (*s).participants == 1 {
            let p = &raw mut (*s).leader;
            let old = MemoryContextSwitchTo((*p).cx);
            (*(*s).build).mem = (*p).mem.as_mut_ptr().cast();
            sift_preagg_index_part(
                (*p).heap,
                (*p).index,
                (*p).base.cast(),
                (*p).spec.cast(),
                src,
                (*s).build,
            );
            (*(*s).build).mem = ptr::null_mut();
            (*s).claimed += u64::from(end);
            (*p).granules += u64::from(end);
            MemoryContextSwitchTo(old);
            MemoryContextReset((*p).cx);
            part_done(s, (*src).part.nrows);
            return;
        }
        let i = (*w).n;
        (*w).n += 1;
        (*w).claims[i as usize] = CClaim {
            source: *src,
            first,
            end,
            rows: 0,
            reads: 0,
            next: -1,
            _pad0: 0,
            records: CSpoolRef::default(),
        };
        let head = window_head(w);
        let ou = owner as usize;
        if *head.add(ou) < 0 {
            *head.add(ou) = i;
        } else {
            let tail_i = *(*s).tail.add(ou) as usize;
            (*w).claims[tail_i].next = i;
        }
        *(*s).tail.add(ou) = i;
        (*s).claimed += u64::from(end - first);
        if (*w).n == CLAIM_CAP as c_int {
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
    // SAFETY: `granule` is u32 at offset 344 of `SiftDerivedRecord`.
    unsafe {
        let mut x = 0u32;
        let mut y = 0u32;
        ptr::copy_nonoverlapping(a.add(344), (&raw mut x).cast::<u8>(), 4);
        ptr::copy_nonoverlapping(b.add(344), (&raw mut y).cast::<u8>(), 4);
        sift_derived_record_order_cmp(ak, x, bk, y)
    }
}

unsafe fn least_loaded(s: *const CSchedule) -> c_int {
    let mut at: c_int = 0;
    // SAFETY: calls Rust scheduler helper.
    unsafe {
        sift_host_sched_phase_visit(2);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_least_loaded((*s).loads, (*s).participants, &mut at, eb)
        });
    }
    at
}

unsafe fn assign_split(s: *mut CSchedule, src: *const SiftDerivedSourcePart) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_sched_phase_visit(3);
        let ng = (*src).part.ngranules;
        let cap_n = (*s).participants.max(1) as usize;
        let claims =
            host_alloc_bytes(cap_n * size_of::<SiftSplitClaimC>(), false).cast::<SiftSplitClaimC>();
        let mut nclaims: c_int = 0;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_plan_split_claims(
                ng,
                (*s).loads,
                (*s).participants,
                (*s).cap,
                (*s).vst.split,
                claims,
                &mut nclaims,
                eb,
            )
        });
        for i in 0..(nclaims as usize) {
            let cl = &*claims.add(i);
            assign_claim(s, src, cl.owner, cl.first, cl.end);
        }
        sift_host_free(claims.cast());
        (*s).vst.split -= u64::from(ng);
    }
}

/// Partition-visit callback for `sift_manifest_walk_partitions` (`visit_parts`).
pub unsafe extern "C" fn sift_rs_derived_sched_visit_parts(
    rel: *mut c_void,
    entry: *const c_void,
    _tail: *const c_void,
    _version: u64,
    arg: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_sched_phase_visit(4);
        let s = arg.cast::<CSchedule>();
        let mut cursor = MaybeUninit::<CSourceCursor>::zeroed().assume_init();
        let mut page = MaybeUninit::<CSourcePage>::zeroed().assume_init();
        // SiftPartitionEntry.part_id is u64 at offset 0
        let part_id = entry.cast::<u64>().read() as u32;
        sift_source_begin(&mut cursor, entry);
        while sift_source_next(rel, entry, &mut cursor, &mut page) {
            let pk = (cursor.peak as usize) + size_of::<CSourceCursor>() + size_of::<CSourcePage>();
            if pk > (*s).peak {
                (*s).peak = pk;
            }
            (*s).pages += 1;
            if page.n > (*s).window {
                (*s).window = page.n;
            }
            for i in 0..(page.n as usize) {
                let d = &page.parts[i];
                if sift_derived_schedule_skip_level0(d.level, d.nrows, u32::from(d.flags)) {
                    continue;
                }
                if (*s).vst.consumed >= (*s).vst.limit {
                    (*s).reads += cursor.reads;
                    sift_source_close(&mut cursor);
                    return true;
                }
                let mut src = SiftDerivedSourcePart {
                    part: *d,
                    part_id,
                    patched: false,
                    reuse: false,
                    unchanged: false,
                };
                if d.ngranules == 0 {
                    let header = sift_mem_allocset_exact_create(
                        (*s).scratch,
                        c"sift preagg part header".as_ptr(),
                    );
                    let old = MemoryContextSwitchTo(header);
                    let p = sift_part_open_desc(rel, d, part_id).cast::<CPart>();
                    src.part.ngranules = (*p).hdr.ngranules;
                    MemoryContextSwitchTo(old);
                    MemoryContextDelete(header);
                }
                let mut sort_key = 0u64;
                let act = sift_derived_schedule_visit_part(
                    &mut (*s).vst,
                    d.part_gen,
                    d.nrows,
                    d.nbytes,
                    src.part.ngranules,
                    d.dv_blk,
                    &mut sort_key,
                );
                if act == 3 {
                    if (*s).whole.is_null() {
                        (*s).whole = sift_bsort_begin_raw(
                            sift_f2c_current_mem_ctx().cast(),
                            SIFT_MEM_MIN_SORT_BYTES,
                            -1,
                            false,
                            false,
                            sift_bsort_bytes_cmp,
                            ptr::null_mut(),
                        );
                    }
                    sift_bsort_put_raw(
                        (*s).whole,
                        sort_key,
                        (&raw const src).cast(),
                        size_of::<SiftDerivedSourcePart>() as u32,
                    );
                } else if act == 4 {
                    derived_epoch_add(&mut (*(*s).build).ledger, src.part_id, &src.part);
                    assign_split(s, &src);
                }
            }
        }
        (*s).reads += cursor.reads;
        false
    }
}

/// Dispatches whole + split parts across participants (`dispatch`).
pub unsafe extern "C" fn sift_rs_derived_sched_dispatch(
    s: *mut CSchedule,
    walk: *const c_void,
    use_sort: bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_sched_phase_visit(5);
        let p = &raw mut (*s).leader;
        let w = (*p).window;
        let n = (*s).participants as usize;
        let out = host_alloc_bytes(size_of::<CDerivedOutput>(), true).cast::<CDerivedOutput>();
        let ledger = &raw mut (*(*s).build).ledger;
        let mw = walk.cast::<CManifestWalk>();
        (*ledger).epochs = host_alloc_bytes(
            ((*s).vst.nparts.max(1) as usize) * size_of::<SiftDerivedEpoch>(),
            false,
        )
        .cast::<SiftDerivedEpoch>();
        (*ledger).validated.part_gen = (*mw).version;
        (*out).pending = sift_spool_budget(8192);
        (*ledger).output = out.cast();
        (*s).loads = MemoryContextAllocZero((*s).scratch, n * size_of::<u64>()).cast();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_claim_worker_cap((*s).vst.total, (*s).participants, &mut (*s).cap, eb)
        });
        (*s).tail = MemoryContextAlloc((*s).scratch, n * size_of::<c_int>()).cast();
        let head = window_head(w);
        for i in 0..n {
            *head.add(i) = -1;
        }
        if use_sort {
            (*out).sort = sift_bsort_begin_raw_ord(
                sift_f2c_current_mem_ctx().cast(),
                SIFT_MEM_MIN_SORT_BYTES,
                -1,
                false,
                false,
                record_order_cb,
                ptr::null_mut(),
            );
        } else {
            let arena = host_alloc_bytes(sift_spool_arena_size(LEDGER_BYTES), false).cast();
            sift_spool_arena_init(arena, LEDGER_BYTES);
            (*out).records = sift_spool_shared(arena, ptr::null_mut(), ptr::null());
        }
        if !(*s).whole.is_null() {
            let mut data: *const u8 = ptr::null();
            let mut len = 0u32;
            sift_bsort_finish((*s).whole);
            while sift_bsort_next_raw((*s).whole, &mut data, &mut len) {
                let mut src = MaybeUninit::<SiftDerivedSourcePart>::zeroed().assume_init();
                ptr::copy_nonoverlapping(
                    data,
                    (&raw mut src).cast::<u8>(),
                    size_of::<SiftDerivedSourcePart>(),
                );
                let at = least_loaded(s);
                let _ = sift_dv_refresh_desc((*mw).rel, &mut src.part);
                derived_epoch_add(ledger, src.part_id, &src.part);
                *(*s).loads.add(at as usize) += u64::from(src.part.ngranules.max(1));
                assign_claim(s, &src, at, 0, src.part.ngranules);
            }
            #[cfg(feature = "testing")]
            if sift_bsort_spilled((*s).whole.cast()) {
                sift_f2_build_add_derived_temp(sift_bsort_spilled_bytes((*s).whole.cast()));
            }
            sift_bsort_end((*s).whole.cast());
            (*s).whole = ptr::null_mut();
        }
        (*s).vst.dispatch = true;
        (*s).vst.consumed = 0;
        if (*s).vst.split > 0 {
            let old = MemoryContextSwitchTo((*s).scratch);
            let _ = sift_manifest_walk_partitions(mw, sift_rs_derived_sched_visit_parts, s.cast());
            MemoryContextSwitchTo(old);
        }
        if (*w).n > 0 {
            flush_claims(s);
        }
        let joined = *(*p).phase.as_ptr().add(16).cast::<bool>();
        if joined {
            sift_host_sched_barrier_lead((*p).phase.as_mut_ptr().cast());
            sift_host_sched_barrier_finish((*p).phase.as_mut_ptr().cast());
        }
        sift_progress_build_phase(c"summaries".as_ptr(), (*s).vst.nparts as u64);
        if !(*out).sort.is_null() {
            sift_bsort_finish((*out).sort);
        } else {
            sift_spool_rewind((*out).records);
        }
        sift_progress_build_count((*s).completed, (*s).vst.nparts as u64);
        qsort(
            (*ledger).epochs.cast(),
            (*ledger).validated.count as usize,
            size_of::<SiftDerivedEpoch>(),
            derived_epoch_cmp_qsort,
        );
    }
}
