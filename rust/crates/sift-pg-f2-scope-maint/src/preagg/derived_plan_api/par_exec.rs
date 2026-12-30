use crate::f2::preagg::api::abi::{
    CDerivedBase, CPreaggIndexSpec, CPreaggRange, CPreaggRangeSink, derived_build_guard_ptr,
};
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::build_idx::{sift_preagg_build_range, sift_preagg_index_part};
use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;
use crate::f2::preagg::derived::abi::{
    SiftConnStamp, SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord,
    SiftDerivedSourcePart,
};
use crate::f2::preagg::derived::budget::{
    sift_derived_progress_carried, sift_derived_progress_copied, sift_derived_progress_decoded,
    sift_derived_progress_rows,
};
use crate::f2::preagg::derived::dirty::SiftPreaggDirtyRange;
use crate::f2::preagg::derived::par::{
    sift_derived_par_dirty_layout, sift_derived_par_is_prior_payload,
};
use crate::f2::preagg::derived_ledger_api::{sift_derived_append, sift_derived_append_carried};
use crate::f2::preagg::derived_run::{
    sift_host_derived_preagg_verdict, sift_host_derived_progress_part_done,
    sift_host_derived_trim_part_scratch,
};
use crate::f2::preagg::lookup::rdep::sift_derived_list_view_pack;
use crate::f2::preagg::pdl::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl::derived_par::{
    sift_host_par_collect_links, sift_host_par_read_range_file, sift_host_par_spill_range,
    sift_host_par_write_links,
};
use crate::f2::preagg::pdl::preagg::sift_host_preagg_is_parallel_worker;
use crate::f2::preagg::range_finish_api::sift_preagg_write_ranges;
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;
#[cfg(feature = "testing")]
use crate::host::sift_f2_build_add_derived_temp;
use crate::host::sift_maint_step_lock_waiter;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
/// Shared DSM header + state for parallel derived builds (`DerivedParallel`).
///
/// Prefix (`common`, `files`, `base`, `refresh_heap`, `lookup_view_bytes`,
/// `has_patched`, `link_mode`) matches `DerivedParallelHdr` in `f2_derived_pg_par.c`.
#[repr(C)]
#[derive(Debug)]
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
use crate::f2::preagg::api::contrib_tree::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
#[cfg(feature = "testing")]
use crate::pg::externs::sift_test_phase_wait;
#[inline]
const fn maxalign(len: usize) -> usize {
    (len + 7) & !7
}
#[inline]
unsafe fn share_records(
    sh: &DerivedParallelC,
    records: *mut SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let build = &mut *build;
        let n = build.ledger.n as u32;
        let at = sh.nrecords.fetch_add(n, Ordering::SeqCst);
        if n > 0 && at <= sh.record_cap && n <= sh.record_cap - at {
            sift_pg_base::guard::copy_opt(
                build.ledger.records,
                records.add(at as usize),
                n as usize,
            );
        }
        build.ledger.n = 0;
    }
}
#[inline]
unsafe fn range_headers(
    sh: &DerivedParallelC,
    part: *const SiftDerivedSourcePart,
) -> *mut CPreaggRange {
    unsafe {
        part.add(1)
            .cast::<SiftDerivedRecord>()
            .add(sh.record_cap as usize)
            .cast_mut()
            .cast::<CPreaggRange>()
    }
}
#[inline]
unsafe fn range_buffer(sh: &DerivedParallelC, ranges: *const CPreaggRange) -> *mut u8 {
    unsafe { ranges.add(sh.nranges as usize).cast_mut().cast::<u8>() }
}
fn reserve_range(sh: &mut DerivedParallelC, len: usize) -> u64 {
    let bytes = maxalign(len) as u64;

    let mut off = sh.range_used.load(Ordering::SeqCst);
    loop {
        if bytes > (sh.range_bytes as u64) - off {
            return u64::MAX;
        }
        match sh.range_used.compare_exchange_weak(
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
#[repr(C)]
struct RangeSecHdr {
    _head: [u8; 6],
    flags: u16,
}
const _: () = assert!(core::mem::offset_of!(RangeSecHdr, flags) == 6);

unsafe extern "C" fn stage_range_cb(
    arg: *mut c_void,
    data: *const c_void,
    mut range: CPreaggRange,
) -> bool {
    unsafe {
        let stage = &*arg.cast::<RangeStage>();
        let sh = &mut *stage.shared;
        let by_granule = sh.record_cap > 0;
        if by_granule
            && (range.len == 0
                || range.first != stage.first
                || range.ngranules != stage.end - stage.first)
        {
            return false;
        }
        if range.len > 0 {
            range.format_flags = u32::from(core::ptr::read_unaligned(
                &raw const (*data.cast::<RangeSecHdr>()).flags,
            ));
            range.buffer_offset = reserve_range(sh, range.len as usize);
            if range.buffer_offset != u64::MAX {
                sift_pg_base::guard::copy_opt(
                    data.cast::<u8>(),
                    range_buffer(sh, stage.ranges).add(range.buffer_offset as usize),
                    range.len as usize,
                );
            } else if by_granule {
                return false;
            } else {
                sift_host_par_spill_range(
                    sh.files.as_mut_ptr().cast(),
                    stage.at,
                    data.cast(),
                    range.len as usize,
                );
            }
        }
        *stage.ranges.add(stage.at as usize) = range;
        true
    }
}
unsafe fn build_range_one(
    sh: *mut DerivedParallelC,
    at: c_int,
    part: *const SiftDerivedSourcePart,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let ng = u64::from((*part).part.ngranules);
        let nr = (*sh).nranges as u64;
        let first = ((at as u64) * ng / nr) as u32;
        let end = (((at as u64) + 1) * ng / nr) as u32;
        let mut stage = RangeStage {
            shared: sh,
            ranges: range_headers(&*(sh), part),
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
    unsafe {
        let input = &*arg.cast::<RangeRead>();
        let sh = input.shared;
        let range = &*input.ranges.add(at as usize);
        if range.buffer_offset != u64::MAX {
            return range_buffer(&*(sh), input.ranges)
                .add(range.buffer_offset as usize)
                .cast();
        }
        sift_host_par_read_range_file((*sh).files.as_mut_ptr().cast(), at, range.len as usize)
    }
}
pub fn sift_rs_derived_par_sh_size() -> usize {
    size_of::<DerivedParallelC>()
}
pub unsafe fn sift_rs_derived_par_init_shared(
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
    unsafe {
        let build = &*build;
        let shared = &mut *sh;
        let previous = previous.as_ref();
        shared.base = base_oid;
        shared.n = n;
        shared.nranges = nranges;
        shared.ndirty = ndirty;
        shared.npriors = npriors;
        shared.range_bytes = range_bytes;
        shared.budget = budget;
        shared.record_cap = record_cap;
        shared.has_lookup_view = !lookup_view.is_null();
        shared.has_patched = has_patched;
        shared.lookup_certified = previous.is_some_and(|ledger| ledger.lookup_certified);
        shared.lookup_cert_full = previous.is_some_and(|ledger| {
            ledger.lookup_certified && ledger.header.synced_base_manifest_version != 0
        });
        if let Some(previous) = previous.filter(|ledger| ledger.lookup_certified) {
            shared.certified_lookup = previous.certified_lookup;
        }
        shared.creating = creating;
        shared.report_progress = build.report_progress;
        shared.link_mode = build.ledger.header.link_mode;
        shared.lookup_view_bytes = view_bytes;
        if view_bytes > 0 {
            sift_derived_list_view_pack(lookup_view, sh.add(1).cast());
        }
        shared.next.store(0, Ordering::SeqCst);
        shared.nrecords.store(0, Ordering::SeqCst);
        shared.range_used.store(0, Ordering::SeqCst);
        shared.rows_rescanned.store(0, Ordering::SeqCst);
        shared.rows_copied.store(0, Ordering::SeqCst);
        shared.rows_carried.store(0, Ordering::SeqCst);
        shared.granules_read.store(0, Ordering::SeqCst);
        shared.bytes_decoded.store(0, Ordering::SeqCst);
        shared.test_summary_reused.store(0, Ordering::SeqCst);
    }
}
pub unsafe fn sift_rs_derived_par_zero_ranges(
    sh: *const DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
) {
    unsafe {
        let sh = &*sh;
        if sh.nranges > 0 {
            sift_pg_base::guard::opt_slice_mut(
                range_headers(sh, parts),
                sh.nranges.max(0) as usize,
            )
            .fill_with(sift_pg_base::zero::FromZeros::new_zeroed);
        }
    }
}
fn par_claim_next(sh: &DerivedParallelC, limit: u32) -> Option<u32> {
    if sift_maint_step_lock_waiter() {
        sh.next.store(limit, Ordering::SeqCst);
        return None;
    }
    let at = sh.next.fetch_add(1, Ordering::SeqCst);
    if at >= limit { None } else { Some(at) }
}
fn par_init_build(sh: &DerivedParallelC, build: &mut SiftDerivedBuildPrefix) -> bool {
    let is_worker = sift_host_preagg_is_parallel_worker();
    build.budget = sh.budget;
    build.report_progress = sh.report_progress && !is_worker;
    build.no_yield = true;
    is_worker
}
pub unsafe fn sift_rs_derived_par_build_parts(
    sh: *mut DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
    records: *mut SiftDerivedRecord,
) {
    unsafe {
        let sh = &*sh;
        let ops = &*sift_derived_ops(index);
        let build_part = ops.build_part.unwrap_unchecked();
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived parallel part".as_ptr(),
        );
        let parts = sift_pg_base::guard::opt_slice(parts, sh.n as usize);
        let saved_no_yield = (*build).no_yield;
        let is_worker = par_init_build(sh, &mut *build);
        while let Some(at) = par_claim_next(sh, sh.n as u32) {
            let state = &*build;
            let before_rescanned = state.base_rows_rescanned;
            let before_progress = state.progress_rows;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            build_part(
                heap.cast(),
                index.cast(),
                base,
                spec,
                &parts[at as usize],
                build,
            );
            if !records.is_null() {
                share_records(sh, records, build);
            }
            drop(_mcxt);
            MemoryContextReset(cx.cast());
            sift_host_derived_trim_part_scratch();
            if sh.creating {
                sift_host_derived_progress_part_done(index, parts[at as usize].part.nrows);
            } else if sh.report_progress && !is_worker {
                sift_derived_progress_decoded(build, before_rescanned, before_progress);
            }
        }
        (*build).no_yield = saved_no_yield;
        MemoryContextDelete(cx.cast());
    }
}
pub unsafe fn sift_rs_derived_par_build_dirty_ranges(
    sh: *mut DerivedParallelC,
    parts: *const SiftDerivedSourcePart,
    dirty: *const SiftPreaggDirtyRange,
    priors: *const SiftDerivedRecord,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
    records: *mut SiftDerivedRecord,
) {
    unsafe {
        let sh = &*sh;
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived dirty range".as_ptr(),
        );
        let state = &*build;
        let (saved_prev, saved_no_yield) = (state.previous, state.no_yield);
        let dirty = sift_pg_base::guard::opt_slice(dirty, sh.ndirty as usize);
        let spec_ref = &*spec;
        let by_granule =
            spec_ref.granularity == SIFT_PREAGG_GRANULE as i32 || !spec_ref.lookup.decl.is_null();
        let verdict = if sh.has_lookup_view {
            sift_host_derived_preagg_verdict(index)
        } else {
            ptr::null_mut()
        };
        let is_worker = par_init_build(sh, &mut *build);
        while let Some(at) = par_claim_next(sh, sh.ndirty as u32) {
            let r = &dirty[at as usize];
            let part = parts.add(r.part_idx as usize);
            let state = &mut *build;
            let before_rescanned = state.base_rows_rescanned;
            let before_progress = state.progress_rows;
            let mut prior_ledger = SiftDerivedLedger::default();
            if r.prior_idx >= 0 {
                prior_ledger.header.link_mode = state.ledger.header.link_mode;
                prior_ledger.records = priors.add(r.prior_idx as usize).cast_mut();
                prior_ledger.n = 1;
                prior_ledger.lookup_certified = sh.lookup_certified;
                prior_ledger.header.synced_base_manifest_version = u64::from(sh.lookup_cert_full);
                prior_ledger.certified_lookup = sh.certified_lookup;
                prior_ledger.verdict = verdict;
                state.previous = &prior_ledger;
            } else {
                state.previous = ptr::null();
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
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
            drop(_mcxt);
            MemoryContextReset(cx.cast());
            sift_host_derived_trim_part_scratch();
            (*build).previous = ptr::null();
            #[cfg(feature = "testing")]
            if is_worker {
                sift_test_phase_wait(117); // SIFT_TEST_PHASE_DERIVED_RANGE_DONE
            }
            if sh.report_progress && !is_worker {
                sift_derived_progress_decoded(build, before_rescanned, before_progress);
            }
        }
        let state = &mut *build;
        state.previous = saved_prev;
        state.no_yield = saved_no_yield;
        MemoryContextDelete(cx.cast());
    }
}
pub unsafe fn sift_rs_derived_par_worker_exec(
    sh: *mut DerivedParallelC,
    parts: *mut SiftDerivedSourcePart,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: &CDerivedBase,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let shared = &*sh;
        let ops = &*sift_derived_ops(index);
        let prepare = ops.prepare.unwrap_unchecked();
        let at = sift_derived_par_dirty_layout(
            shared.n as u32,
            shared.record_cap,
            shared.ndirty as u32,
            shared.npriors as u32,
        );
        let records = if shared.ndirty > 0 {
            parts
                .byte_add(at.records_off as usize)
                .cast::<SiftDerivedRecord>()
        } else if shared.record_cap > 0 {
            parts
                .cast::<SiftDerivedSourcePart>()
                .add(shared.n as usize)
                .cast::<SiftDerivedRecord>()
        } else {
            ptr::null_mut()
        };
        if shared.ndirty > 0 {
            let spec = prepare(heap.cast(), index.cast(), base, false);
            let dirty = parts
                .byte_add(at.ranges_off as usize)
                .cast::<SiftPreaggDirtyRange>();
            let priors = parts
                .byte_add(at.priors_off as usize)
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
        } else if shared.nranges > 0 {
            let spec = prepare(heap.cast(), index.cast(), base, true);
            let cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx(),
                c"sift derived granule range".as_ptr(),
            );
            let limit = (shared.nranges - 1) as u32;
            loop {
                let idx = (*sh).next.fetch_add(1, Ordering::SeqCst);
                if idx >= limit {
                    break;
                }
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                build_range_one(sh, idx as i32, parts.cast(), heap, index, base, spec, build);
                if !records.is_null() {
                    share_records(&*sh, records, build);
                }
                drop(_mcxt);
                MemoryContextReset(cx.cast());
                sift_host_derived_trim_part_scratch();
            }
            MemoryContextDelete(cx.cast());
        } else {
            let spec = prepare(heap.cast(), index.cast(), base, false);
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
pub unsafe fn sift_rs_derived_par_worker_finish(
    sh: *mut DerivedParallelC,
    build: *const SiftDerivedBuildPrefix,
) {
    unsafe {
        let build_ref = &*build;
        let sh = &mut *sh;
        if sh.ndirty > 0 || sh.record_cap > 0 || sh.nranges > 0 {
            (*sh)
                .rows_rescanned
                .fetch_add(build_ref.base_rows_rescanned, Ordering::SeqCst);
            (*sh)
                .rows_copied
                .fetch_add(build_ref.copied_rows, Ordering::SeqCst);
            (*sh)
                .rows_carried
                .fetch_add(build_ref.carried_rows, Ordering::SeqCst);
            (*sh)
                .granules_read
                .fetch_add(build_ref.granules_read, Ordering::SeqCst);
            (*sh)
                .bytes_decoded
                .fetch_add(build_ref.scanned_bytes, Ordering::SeqCst);
            #[cfg(feature = "testing")]
            {
                sh.test_summary_reused.fetch_add(
                    sift_preagg_refresh_stats.summary_granules_reused as u64,
                    Ordering::SeqCst,
                );
            }
        } else {
            sift_host_par_write_links(sh.files.as_mut_ptr().cast(), build);
        }
    }
}
pub unsafe fn sift_rs_derived_par_leader_range(
    sh: *mut DerivedParallelC,
    shared_part: *const SiftDerivedSourcePart,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived leader range".as_ptr(),
        );
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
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
        drop(_mcxt);
        MemoryContextDelete(cx.cast());
    }
}
pub unsafe fn sift_rs_derived_par_collect_shared(
    sh: *mut DerivedParallelC,
    records: *const SiftDerivedRecord,
    priors: *const SiftDerivedRecord,
    npriors: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
    with_dirty_stats: bool,
) {
    unsafe {
        let sh = &*sh;
        let n = sh.nrecords.load(Ordering::SeqCst);
        let rescanned = sh.rows_rescanned.load(Ordering::SeqCst);
        if !with_dirty_stats {
            (*build).base_rows_rescanned += rescanned;
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.summary_granules_reused +=
                sh.test_summary_reused.load(Ordering::SeqCst) as i64;
        }
        let guard = derived_build_guard_ptr(build);
        for rec in sift_pg_base::guard::opt_slice(records, n as usize) {
            if sift_derived_par_is_prior_payload(rec.link.derived_gen, priors, npriors) {
                sift_derived_append_carried(build.cast(), rec);
            } else {
                sift_derived_append(build.cast(), rec);
                if rec.link.derived_gen != 0 {
                    sift_uncommitted_guard_track_part(guard, &rec.part, part_id);
                }
            }
        }
        if with_dirty_stats {
            let state = &mut *build;
            state.base_rows_rescanned += rescanned;
            state.granules_read += sh.granules_read.load(Ordering::SeqCst);
            state.scanned_bytes += sh.bytes_decoded.load(Ordering::SeqCst);
            sift_derived_progress_copied(build, sh.rows_copied.load(Ordering::SeqCst));
            sift_derived_progress_carried(build, sh.rows_carried.load(Ordering::SeqCst));
            sift_derived_progress_rows(build, rescanned);
        }
    }
}
pub unsafe fn sift_rs_derived_par_collect_ranges(
    sh: *mut DerivedParallelC,
    part: *const SiftDerivedSourcePart,
    index: *mut sift_abi::HostRel,
    spec: *const CPreaggIndexSpec,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let records = part.add(1).cast::<SiftDerivedRecord>();
        if (*sh).record_cap > 0 {
            sift_rs_derived_par_collect_shared(sh, records, ptr::null(), 0, part_id, build, false);
        } else {
            (*build).base_rows_rescanned += (*sh).rows_rescanned.load(Ordering::SeqCst);
        }
        let ranges = range_headers(&*(sh), part);
        #[cfg(feature = "testing")]
        for r in sift_pg_base::guard::opt_slice(ranges, (*sh).nranges as usize) {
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
pub unsafe fn sift_rs_derived_par_collect_parts(
    sh: *mut DerivedParallelC,
    records: *const SiftDerivedRecord,
    nworkers: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        if (*sh).record_cap > 0 {
            sift_rs_derived_par_collect_shared(sh, records, ptr::null(), 0, part_id, build, false);
        } else {
            sift_host_par_collect_links((*sh).files.as_mut_ptr().cast(), nworkers, part_id, build);
        }
    }
}
