//! Direct Rust orchestration replacing parallel build/range/dirty-range loops
//! from `src/host_pg/f2_derived_pg_par.c`.

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl_pg::derived_par::sift_host_par_collect_links;
use crate::f2::preagg::pdl_pg::derived_par::sift_host_par_read_range_file;
use crate::f2::preagg::pdl_pg::derived_par::sift_host_par_spill_range;
use crate::f2::preagg::pdl_pg::derived_par::sift_host_par_write_links;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_is_parallel_worker;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::lookup_rdep::sift_derived_list_view_pack;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_add_derived_temp;
use crate::maint_pg_ffi::step_drain::sift_maint_step_lock_waiter;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::HostMemCtx;

use crate::f2::preagg::api::abi::{
    CDerivedBase, CPreaggIndexSpec, CPreaggRange, CPreaggRangeSink, derived_build_guard_ptr,
};
use crate::f2::preagg::api::build_idx::{sift_preagg_build_range, sift_preagg_index_part};
use crate::f2::preagg::derived_abi::{
    SiftConnStamp, SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord,
    SiftDerivedSourcePart,
};
use crate::f2::preagg::derived_budget::{
    sift_derived_progress_carried, sift_derived_progress_copied, sift_derived_progress_decoded,
    sift_derived_progress_rows,
};
use crate::f2::preagg::derived_dirty::SiftPreaggDirtyRange;
use crate::f2::preagg::derived_host_ops::{
    sift_host_derived_preagg_verdict, sift_host_derived_progress_part_done,
    sift_host_derived_trim_part_scratch,
};
use crate::f2::preagg::derived_ledger_api::{sift_derived_append, sift_derived_append_carried};
use crate::f2::preagg::derived_par::{
    sift_derived_par_dirty_layout, sift_derived_par_is_prior_payload,
};
use crate::f2::preagg::range_finish_api::sift_preagg_write_ranges;
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;

use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;

/// Shared DSM header + state for parallel derived builds (`DerivedParallel`).
///
/// Prefix (`common`, `files`, `base`, `refresh_heap`, `lookup_view_bytes`,
/// `has_patched`, `link_mode`) matches `DerivedParallelHdr` in `f2_derived_pg_par.c`.
#[repr(C)]
pub struct DerivedParallelC {
    pub common: [u8; 44],
    pub files: [u8; 52],
    pub base: u32,
    pub refresh_heap: u32,
    pub lookup_view_bytes: usize,
    pub has_patched: bool,
    pub link_mode: u8,
    pub has_files: bool,
    pub has_lookup_view: bool,
    pub lookup_certified: bool,
    pub lookup_cert_full: bool,
    pub creating: bool,
    pub report_progress: bool,
    pub n: c_int,
    pub nranges: c_int,
    pub ndirty: c_int,
    pub npriors: c_int,
    pub record_cap: u32,
    pub nrecords: AtomicU32,
    pub next: AtomicU32,
    pub _pad3: u32,
    pub range_bytes: usize,
    pub budget: u64,
    pub certified_lookup: [SiftConnStamp; 2],
    pub range_used: AtomicU64,
    pub rows_rescanned: AtomicU64,
    pub rows_copied: AtomicU64,
    pub rows_carried: AtomicU64,
    pub granules_read: AtomicU64,
    pub bytes_decoded: AtomicU64,
    pub test_summary_reused: AtomicU64,
}

const _: () = assert!(offset_of!(DerivedParallelC, files) == 44);
const _: () = assert!(offset_of!(DerivedParallelC, base) == 96);
const _: () = assert!(offset_of!(DerivedParallelC, refresh_heap) == 100);
const _: () = assert!(offset_of!(DerivedParallelC, lookup_view_bytes) == 104);
const _: () = assert!(offset_of!(DerivedParallelC, has_patched) == 112);
const _: () = assert!(offset_of!(DerivedParallelC, link_mode) == 113);

#[repr(C)]
struct RangeStage {
    shared: *mut DerivedParallelC,
    ranges: *mut CPreaggRange,
    first: u32,
    end: u32,
    at: c_int,
}

#[repr(C)]
struct RangeRead {
    shared: *mut DerivedParallelC,
    ranges: *const CPreaggRange,
}

#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::pg::externs::sift_test_phase_wait;

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;
#[allow(dead_code)]
#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut c_void,
    part: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    pid: u32,
) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid) }
}

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[inline]
const fn maxalign(len: usize) -> usize {
    (len + 7) & !7
}

#[inline]
unsafe fn share_records(
    sh: *mut DerivedParallelC,
    records: *mut SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: `sh` and `records` point to valid DSM memory.
    unsafe {
        let n = (*build).ledger.n as u32;
        let at = (*sh).nrecords.fetch_add(n, Ordering::SeqCst);
        if n > 0 && at <= (*sh).record_cap && n <= (*sh).record_cap - at {
            ptr::copy_nonoverlapping(
                (*build).ledger.records,
                records.add(at as usize),
                n as usize,
            );
        }
        (*build).ledger.n = 0;
    }
}

#[inline]
unsafe fn range_headers(
    sh: *const DerivedParallelC,
    part: *const SiftDerivedSourcePart,
) -> *mut CPreaggRange {
    // SAFETY: follows `[part; 1]` and `[SiftDerivedRecord; record_cap]` in DSM.
    unsafe {
        part.add(1)
            .cast::<SiftDerivedRecord>()
            .add((*sh).record_cap as usize)
            .cast_mut()
            .cast::<CPreaggRange>()
    }
}

#[inline]
unsafe fn range_buffer(sh: *const DerivedParallelC, ranges: *const CPreaggRange) -> *mut u8 {
    // SAFETY: follows `[CPreaggRange; nranges]` in DSM.
    unsafe { ranges.add((*sh).nranges as usize).cast_mut().cast::<u8>() }
}

unsafe fn reserve_range(sh: *mut DerivedParallelC, len: usize) -> u64 {
    let bytes = maxalign(len) as u64;
    // SAFETY: `sh` points to shared DSM.
    unsafe {
        let mut off = (*sh).range_used.load(Ordering::SeqCst);
        loop {
            if bytes > ((*sh).range_bytes as u64) - off {
                return u64::MAX;
            }
            match (*sh).range_used.compare_exchange_weak(
                off,
                off + bytes,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return off,
                Err(cur) => off = cur,
            }
        }
    }
}

unsafe extern "C" fn stage_range_cb(
    arg: *mut c_void,
    data: *const c_void,
    mut range: CPreaggRange,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let stage = &*arg.cast::<RangeStage>();
        let sh = stage.shared;
        let by_granule = (*sh).record_cap > 0;
        if by_granule
            && (range.len == 0
                || range.first != stage.first
                || range.ngranules != stage.end - stage.first)
        {
            return false;
        }
        if range.len > 0 {
            // SiftPreaggSecHdr.flags is u16 at offset 6
            range.format_flags = u32::from(data.cast::<u8>().add(6).cast::<u16>().read());
            range.buffer_offset = reserve_range(sh, range.len as usize);
            if range.buffer_offset != u64::MAX {
                ptr::copy_nonoverlapping(
                    data.cast::<u8>(),
                    range_buffer(sh, stage.ranges).add(range.buffer_offset as usize),
                    range.len as usize,
                );
            } else if by_granule {
                return false;
            } else {
                sift_host_par_spill_range(
                    (*sh).files.as_mut_ptr().cast(),
                    stage.at,
                    data,
                    range.len as usize,
                );
            }
        }
        *stage.ranges.add(stage.at as usize) = range;
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_range_one(
    sh: *mut DerivedParallelC,
    at: c_int,
    part: *const SiftDerivedSourcePart,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ng = u64::from((*part).part.ngranules);
        let nr = (*sh).nranges as u64;
        let first = ((at as u64) * ng / nr) as u32;
        let end = (((at as u64) + 1) * ng / nr) as u32;
        let mut stage = RangeStage {
            shared: sh,
            ranges: range_headers(sh, part),
            first,
            end,
            at,
        };
        let sink = CPreaggRangeSink {
            stage: Some(stage_range_cb),
            arg: (&raw mut stage).cast(),
        };
        (*build).budget = (*sh).budget;
        sift_preagg_build_range(
            heap,
            index,
            base.cast(),
            part,
            spec.cast(),
            first,
            end,
            build,
            (&raw const sink).cast(),
        );
    }
}

unsafe extern "C" fn read_range_cb(arg: *const c_void, at: c_int) -> *const c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let input = &*arg.cast::<RangeRead>();
        let sh = input.shared;
        let range = &*input.ranges.add(at as usize);
        if range.buffer_offset != u64::MAX {
            return range_buffer(sh, input.ranges)
                .add(range.buffer_offset as usize)
                .cast();
        }
        sift_host_par_read_range_file((*sh).files.as_mut_ptr().cast(), at, range.len as usize)
    }
}

/// Returns `sizeof(DerivedParallelC)` for C DSM allocation.
pub extern "C" fn sift_rs_derived_par_sh_size() -> usize {
    size_of::<DerivedParallelC>()
}

/// Initializes `DerivedParallelC` in DSM (`derived_par_init_shared`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_init_shared(
    sh: *mut DerivedParallelC,
    base_oid: u32,
    n: c_int,
    nranges: c_int,
    ndirty: c_int,
    npriors: c_int,
    range_bytes: usize,
    budget: u64,
    record_cap: u32,
    has_patched: bool,
    creating: bool,
    previous: *const SiftDerivedLedger,
    build: *const SiftDerivedBuildPrefix,
    lookup_view: *const c_void,
    view_bytes: usize,
) {
    // SAFETY: `sh` points to allocated DSM memory; `common` is initialized by caller.
    unsafe {
        (*sh).base = base_oid;
        (*sh).n = n;
        (*sh).nranges = nranges;
        (*sh).ndirty = ndirty;
        (*sh).npriors = npriors;
        (*sh).range_bytes = range_bytes;
        (*sh).budget = budget;
        (*sh).record_cap = record_cap;
        (*sh).has_lookup_view = !lookup_view.is_null();
        (*sh).has_patched = has_patched;
        (*sh).lookup_certified = !previous.is_null() && (*previous).lookup_certified;
        (*sh).lookup_cert_full =
            (*sh).lookup_certified && (*previous).header.synced_base_manifest_version != 0;
        if (*sh).lookup_certified {
            (*sh).certified_lookup = (*previous).certified_lookup;
        }
        (*sh).creating = creating;
        (*sh).report_progress = (*build).report_progress;
        (*sh).link_mode = (*build).ledger.header.link_mode;
        (*sh).lookup_view_bytes = view_bytes;
        if view_bytes > 0 {
            sift_derived_list_view_pack(lookup_view, sh.add(1).cast());
        }
        (*sh).next.store(0, Ordering::SeqCst);
        (*sh).nrecords.store(0, Ordering::SeqCst);
        (*sh).range_used.store(0, Ordering::SeqCst);
        (*sh).rows_rescanned.store(0, Ordering::SeqCst);
        (*sh).rows_copied.store(0, Ordering::SeqCst);
        (*sh).rows_carried.store(0, Ordering::SeqCst);
        (*sh).granules_read.store(0, Ordering::SeqCst);
        (*sh).bytes_decoded.store(0, Ordering::SeqCst);
        (*sh).test_summary_reused.store(0, Ordering::SeqCst);
    }
}

/// Zeroes the range headers region in DSM when `nranges > 0`.
pub unsafe extern "C" fn sift_rs_derived_par_zero_ranges(
    sh: *const DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
) {
    // SAFETY: `parts` is the shared DSM parts buffer.
    unsafe {
        if (*sh).nranges > 0 {
            ptr::write_bytes(range_headers(sh, parts), 0, (*sh).nranges as usize);
        }
    }
}

unsafe fn par_claim_next(sh: *mut DerivedParallelC, limit: u32) -> Option<u32> {
    // SAFETY: atomic claim on shared parallel work counter.
    unsafe {
        if sift_maint_step_lock_waiter() {
            (*sh).next.store(limit, Ordering::SeqCst);
            return None;
        }
        let at = (*sh).next.fetch_add(1, Ordering::SeqCst);
        if at >= limit { None } else { Some(at) }
    }
}

unsafe fn par_init_build(sh: *mut DerivedParallelC, build: *mut SiftDerivedBuildPrefix) -> bool {
    // SAFETY: initializes per-worker build budget and progress flags.
    unsafe {
        let is_worker = sift_host_preagg_is_parallel_worker();
        (*build).budget = (*sh).budget;
        (*build).report_progress = (*sh).report_progress && !is_worker;
        (*build).no_yield = true;
        is_worker
    }
}

/// Parallel whole-part build loop (`build_parts`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_build_parts(
    sh: *mut DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
    records: *mut SiftDerivedRecord,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let build_part = (*ops).build_part.unwrap_unchecked();
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift derived parallel part".as_ptr(),
        );
        let saved_no_yield = (*build).no_yield;
        let is_worker = par_init_build(sh, build);
        while let Some(at) = par_claim_next(sh, (*sh).n as u32) {
            let before_rescanned = (*build).base_rows_rescanned;
            let before_progress = (*build).progress_rows;
            let old = MemoryContextSwitchTo(cx);
            build_part(heap, index, base, spec, parts.add(at as usize), build);
            if !records.is_null() {
                share_records(sh, records, build);
            }
            MemoryContextSwitchTo(old);
            MemoryContextReset(cx);
            sift_host_derived_trim_part_scratch();
            if (*sh).creating {
                sift_host_derived_progress_part_done(index, (*parts.add(at as usize)).part.nrows);
            } else if (*sh).report_progress && !is_worker {
                sift_derived_progress_decoded(build, before_rescanned, before_progress);
            }
        }
        (*build).no_yield = saved_no_yield;
        MemoryContextDelete(cx);
    }
}

/// Parallel dirty-range build loop (`build_dirty_ranges`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_build_dirty_ranges(
    sh: *mut DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
    dirty: *const SiftPreaggDirtyRange,
    priors: *const SiftDerivedRecord,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
    records: *mut SiftDerivedRecord,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift derived dirty range".as_ptr(),
        );
        let saved_prev = (*build).previous;
        let saved_no_yield = (*build).no_yield;
        let by_granule =
            (*spec).granularity == SIFT_PREAGG_GRANULE || !(*spec).lookup.decl.is_null();
        let verdict = if (*sh).has_lookup_view {
            sift_host_derived_preagg_verdict(index)
        } else {
            ptr::null_mut()
        };
        let is_worker = par_init_build(sh, build);
        while let Some(at) = par_claim_next(sh, (*sh).ndirty as u32) {
            let r = &*dirty.add(at as usize);
            let part = parts.add(r.part_idx as usize);
            let before_rescanned = (*build).base_rows_rescanned;
            let before_progress = (*build).progress_rows;
            let mut prior_ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
            if r.prior_idx >= 0 {
                prior_ledger.header.link_mode = (*build).ledger.header.link_mode;
                prior_ledger.records = priors.add(r.prior_idx as usize).cast_mut();
                prior_ledger.n = 1;
                prior_ledger.lookup_certified = (*sh).lookup_certified;
                prior_ledger.header.synced_base_manifest_version =
                    u64::from((*sh).lookup_cert_full);
                prior_ledger.certified_lookup = (*sh).certified_lookup;
                prior_ledger.verdict = verdict;
                (*build).previous = &prior_ledger;
            } else {
                (*build).previous = ptr::null();
            }
            let old = MemoryContextSwitchTo(cx);
            if by_granule {
                sift_preagg_build_range(
                    heap,
                    index,
                    base.cast(),
                    part,
                    spec.cast(),
                    r.first,
                    r.end,
                    build,
                    ptr::null(),
                );
            } else {
                sift_preagg_index_part(heap, index, base.cast(), spec.cast(), part, build);
            }
            if !records.is_null() {
                share_records(sh, records, build);
            }
            MemoryContextSwitchTo(old);
            MemoryContextReset(cx);
            sift_host_derived_trim_part_scratch();
            (*build).previous = ptr::null();
            #[cfg(feature = "testing")]
            if is_worker {
                sift_test_phase_wait(6); // SIFT_TEST_PHASE_DERIVED_RANGE_DONE
            }
            if (*sh).report_progress && !is_worker {
                sift_derived_progress_decoded(build, before_rescanned, before_progress);
            }
        }
        (*build).previous = saved_prev;
        (*build).no_yield = saved_no_yield;
        MemoryContextDelete(cx);
    }
}

/// Worker execution body invoked inside `PG_TRY` of `sift_derived_build_worker`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_worker_exec(
    sh: *mut DerivedParallelC,
    parts: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let prepare = (*ops).prepare.unwrap_unchecked();
        let at = sift_derived_par_dirty_layout(
            (*sh).n as u32,
            (*sh).record_cap,
            (*sh).ndirty as u32,
            (*sh).npriors as u32,
        );
        let records = if (*sh).ndirty > 0 {
            parts
                .cast::<u8>()
                .add(at.records_off as usize)
                .cast::<SiftDerivedRecord>()
        } else if (*sh).record_cap > 0 {
            parts
                .cast::<SiftDerivedSourcePart>()
                .add((*sh).n as usize)
                .cast::<SiftDerivedRecord>()
        } else {
            ptr::null_mut()
        };
        if (*sh).ndirty > 0 {
            let spec = prepare(heap, index, base, false).cast::<CPreaggIndexSpec>();
            let dirty = parts
                .cast::<u8>()
                .add(at.ranges_off as usize)
                .cast::<SiftPreaggDirtyRange>();
            let priors = parts
                .cast::<u8>()
                .add(at.priors_off as usize)
                .cast::<SiftDerivedRecord>();
            sift_rs_derived_par_build_dirty_ranges(
                sh,
                parts.cast(),
                dirty,
                priors,
                heap,
                index,
                base,
                spec,
                build,
                records,
            );
        } else if (*sh).nranges > 0 {
            let spec = prepare(heap, index, base, true).cast::<CPreaggIndexSpec>();
            let cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift derived granule range".as_ptr(),
            );
            loop {
                let idx = (*sh).next.fetch_add(1, Ordering::SeqCst);
                if idx >= ((*sh).nranges - 1) as u32 {
                    break;
                }
                let old = MemoryContextSwitchTo(cx);
                build_range_one(
                    sh,
                    idx as c_int,
                    parts.cast(),
                    heap,
                    index,
                    base,
                    spec,
                    build,
                );
                if !records.is_null() {
                    share_records(sh, records, build);
                }
                MemoryContextSwitchTo(old);
                MemoryContextReset(cx);
                sift_host_derived_trim_part_scratch();
            }
            MemoryContextDelete(cx);
        } else {
            let spec = prepare(heap, index, base, false);
            sift_rs_derived_par_build_parts(
                sh,
                parts.cast(),
                heap,
                index,
                base,
                spec,
                build,
                records,
            );
        }
    }
}

/// Worker epilogue: flushes atomic stats or writes `links-%d` BufFile.
pub unsafe extern "C" fn sift_rs_derived_par_worker_finish(
    sh: *mut DerivedParallelC,
    build: *const SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if (*sh).ndirty > 0 || (*sh).record_cap > 0 || (*sh).nranges > 0 {
            (*sh)
                .rows_rescanned
                .fetch_add((*build).base_rows_rescanned, Ordering::SeqCst);
            (*sh)
                .rows_copied
                .fetch_add((*build).copied_rows, Ordering::SeqCst);
            (*sh)
                .rows_carried
                .fetch_add((*build).carried_rows, Ordering::SeqCst);
            (*sh)
                .granules_read
                .fetch_add((*build).granules_read, Ordering::SeqCst);
            (*sh)
                .bytes_decoded
                .fetch_add((*build).scanned_bytes, Ordering::SeqCst);
            #[cfg(feature = "testing")]
            {
                (*sh).test_summary_reused.fetch_add(
                    sift_preagg_refresh_stats.summary_granules_reused as u64,
                    Ordering::SeqCst,
                );
            }
        } else {
            sift_host_par_write_links((*sh).files.as_mut_ptr().cast(), build);
        }
    }
}

/// Leader range-build helper for single-part parallel range builds.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_leader_range(
    sh: *mut DerivedParallelC,
    shared_part: *const SiftDerivedSourcePart,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift derived leader range".as_ptr(),
        );
        let old = MemoryContextSwitchTo(cx);
        let saved_budget = (*build).budget;
        build_range_one(
            sh,
            (*sh).nranges - 1,
            shared_part,
            heap,
            index,
            base,
            spec,
            build,
        );
        (*build).budget = saved_budget;
        MemoryContextSwitchTo(old);
        MemoryContextDelete(cx);
    }
}

/// Collects shared DSM records (`collect_shared_records`) and optional dirty-range telemetry.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_collect_shared(
    sh: *mut DerivedParallelC,
    records: *const SiftDerivedRecord,
    priors: *const SiftDerivedRecord,
    npriors: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
    with_dirty_stats: bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let n = (*sh).nrecords.load(Ordering::SeqCst);
        let rescanned = (*sh).rows_rescanned.load(Ordering::SeqCst);
        if !with_dirty_stats {
            (*build).base_rows_rescanned += rescanned;
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.summary_granules_reused +=
                (*sh).test_summary_reused.load(Ordering::SeqCst) as i64;
        }
        let guard = derived_build_guard_ptr(build);
        for i in 0..(n as usize) {
            let rec = records.add(i);
            if sift_derived_par_is_prior_payload((*rec).link.derived_gen, priors, npriors) {
                sift_derived_append_carried(build.cast(), rec);
            } else {
                sift_derived_append(build.cast(), rec);
                if (*rec).link.derived_gen != 0 {
                    sift_uncommitted_guard_track_part(guard, &(*rec).part, part_id);
                }
            }
        }
        if with_dirty_stats {
            (*build).base_rows_rescanned += rescanned;
            (*build).granules_read += (*sh).granules_read.load(Ordering::SeqCst);
            (*build).scanned_bytes += (*sh).bytes_decoded.load(Ordering::SeqCst);
            sift_derived_progress_copied(build, (*sh).rows_copied.load(Ordering::SeqCst));
            sift_derived_progress_carried(build, (*sh).rows_carried.load(Ordering::SeqCst));
            sift_derived_progress_rows(build, rescanned);
        }
    }
}

/// Collects parallel range results (`collect_ranges`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_par_collect_ranges(
    sh: *mut DerivedParallelC,
    part: *const SiftDerivedSourcePart,
    index: *mut c_void,
    spec: *const CPreaggIndexSpec,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let records = part.add(1).cast::<SiftDerivedRecord>();
        if (*sh).record_cap > 0 {
            sift_rs_derived_par_collect_shared(sh, records, ptr::null(), 0, part_id, build, false);
        } else {
            (*build).base_rows_rescanned += (*sh).rows_rescanned.load(Ordering::SeqCst);
        }
        let ranges = range_headers(sh, part);
        #[cfg(feature = "testing")]
        for i in 0..((*sh).nranges as usize) {
            let r = &*ranges.add(i);
            if r.buffer_offset == u64::MAX {
                sift_f2_build_add_derived_temp(r.len);
            }
        }
        let input = RangeRead { shared: sh, ranges };
        sift_preagg_write_ranges(
            index,
            part,
            spec.cast(),
            ranges.cast(),
            (*sh).nranges,
            read_range_cb,
            (&raw const input).cast(),
            build,
        );
        sift_host_derived_progress_part_done(index, (*part).part.nrows);
    }
}

/// Collects whole-part parallel results (shared records or worker BufFiles).
pub unsafe extern "C" fn sift_rs_derived_par_collect_parts(
    sh: *mut DerivedParallelC,
    records: *const SiftDerivedRecord,
    nworkers: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: delegates to shared collector or BufFile leaf.
    unsafe {
        if (*sh).record_cap > 0 {
            sift_rs_derived_par_collect_shared(sh, records, ptr::null(), 0, part_id, build, false);
        } else {
            sift_host_par_collect_links((*sh).files.as_mut_ptr().cast(), nworkers, part_id, build);
        }
    }
}
