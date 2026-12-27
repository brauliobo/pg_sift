//! Rust implementations of non-PG derived host operations, replacing ~1,000 LOC
//! of wrappers and orchestration previously in `src/host_pg/f2_derived_pg_ops{,2}.c`.

use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl::derived_bind::{sift_derived_bind, sift_derived_bound};
use crate::f2::preagg::pdl::derived_run::{
    sift_derived_predicate_begin, sift_host_derived_corrupt,
    sift_host_derived_crash_tail_move_post_p2, sift_host_derived_rel_nblocks,
    sift_host_derived_rel_oid,
};
use crate::f2::preagg::pdl::preagg::{sift_host_preagg_repalloc, sift_preagg_index_granularity};
#[cfg(feature = "testing")]
use crate::host::sift_f2_build_set_derived_parts;
use crate::host::sift_f2_step_budget;
use crate::host::sift_maint_page_write_cost;
use crate::host::sift_maint_step_can_write_est;
use crate::host::sift_maint_step_spent;

pub(crate) mod shims;
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::part::{
    pg_memctx_switch as MemoryContextSwitchTo, tail_blocks_from as sift_tail_blocks_from,
    tail_stream_hi as sift_tail_stream_hi, u64set_add as sift_u64set_add,
    u64set_free as sift_u64set_free, u64set_has as sift_u64set_has,
    u64set_init as sift_u64set_init,
};
use crate::host::sift_colz_cctx_release;
use crate::host::sift_dv_granule;
use crate::host::sift_horizon_read_unguard;
use crate::host::sift_mem_budget_bytes;
use crate::host::sift_mem_trim_os;
use crate::host::sift_mem_used;
use crate::host::sift_worker_paced;
use crate::preagg::derived_run::shims::*;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;

use crate::c::sift_host_free;
use crate::host::host_alloc_bytes;
use crate::host::sift_part_section;
use crate::host::sift_uncommitted_guard_abort_quiet;
use crate::host::sift_uncommitted_guard_disarm;
use crate::host::sift_uncommitted_guard_finish;
use crate::host::sift_uncommitted_guard_init;
use crate::shared::CPreaggGran;
use crate::shared::SiftPartDesc;

use crate::preagg::api::abi::CColMetaPageData;
use crate::preagg::api::abi::CDerivedBase;
use crate::preagg::api::abi::CDerivedOps;
use crate::preagg::api::abi::CDerivedPredicate;
use crate::preagg::api::abi::CPart;
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::api::abi::CPreaggPartInput;
use crate::preagg::api::abi::derived_build_guard_armed;
use crate::preagg::api::abi::derived_build_guard_cx;
use crate::preagg::api::abi::derived_build_guard_ptr;
use crate::preagg::api::abi::derived_build_guard_rel;
use crate::preagg::api::am::sift_preagg_packed_dv;
use crate::preagg::api::build_read::sift_preagg_dv_diff_excluded;
use crate::preagg::api::build_read::sift_preagg_part_dicts;
use crate::preagg::api::build_read::sift_preagg_physical_columns;
use crate::preagg::api::build_read::sift_preagg_want_predicate;
use crate::preagg::api::cd_stamp::sift_preagg_cd_part_dv;
use crate::preagg::api::cd_stamp::sift_preagg_dicts_match;
use crate::preagg::api::engine_v2::sift_preagg_gran_read;
use crate::preagg::api::engine_v2::sift_preagg_part_open;
use crate::preagg::derived::abi::SiftConnStamp;
use crate::preagg::derived::abi::SiftDerivedBuildPrefix;
use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::preagg::derived::abi::SiftDerivedSourcePart;
use crate::preagg::derived::ops::SiftExtentC;
use crate::preagg::derived_maint_api::check::CCheckMetaTotals;
use crate::preagg::derived_maint_api::tail::CPartTailInfo;
use crate::preagg::derived_maint_api::tail::CTailCoarse;
use crate::preagg::distinct::SiftDictEnc;
use crate::preagg::lookup::read_api::sift_derived_list_close;
use crate::preagg::lookup::read_api::sift_derived_list_open;

use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::f2::consts::SIFT_PREAGG_GLOBAL;
use crate::f2::preagg::common::{SIFT_AM_PREAGG, SIFT_DERIVED_BASE_DICT_REF, SIFT_F2_HOST_TABLE};
const SKIP_HELD_SNAPSHOT: c_int = 12;
const SKIP_OLTP_PRESSURE: c_int = sift_pg_base::abi::consts::SIFT_SKIP_PACER_OLTP as c_int;

#[derive(Copy, Clone)]
struct CDerivedTailPart {
    stream: *const SiftExtentC,
    nstream: u32,
    _pad: [u8; 4],
}

use crate::shared::CPartMove;

const _: () = assert!(size_of::<CPartMove>() == 40);
const _: () = assert!(offset_of!(CPartMove, freed) == 24);
const _: () = assert!(offset_of!(CPartMove, nfreed) == 32);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CF2Free {
    reusable_blocks: u64,
    _mid0: u64,
    quarantine_blocks: u64,
    struct_pending_blocks: u64,
    _tail: [u8; 32],
}

const _: () = assert!(size_of::<CF2Free>() == 64);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CTailShrinkResult {
    blocks_truncated: u64,
    lock_skipped: bool,
    standby_skipped: bool,
    _pad: [u8; 6],
}

const _: () = assert!(size_of::<CTailShrinkResult>() == 16);

#[repr(C)]
#[derive(Copy, Clone)]
struct CPartEntry {
    part_id: u64,
    _rest: [u8; 184],
}

const _: () = assert!(size_of::<CPartEntry>() == 192);

#[repr(C)]
pub(crate) struct DvPredState {
    predicate: CDerivedPredicate,
    input: CPreaggPartInput,
    want: *mut bool,
    phys: *mut bool,
    gran_cx: *mut sift_abi::HostMemCtx,
}

#[repr(C)]
struct CollectBaseCtx {
    gens: *const u64,
    ngens: c_int,
    found: *mut bool,
    descs: *mut SiftPartDesc,
    pids: *mut u32,
}

use crate::pg::externs::{ReadNextFullTransactionId, bms_free};

#[inline]
unsafe fn sift_part_dicts_verify(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    unsafe { crate::host::sift_part_dicts_verify(rel.cast(), part.cast_const()) };
}

use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::common::{MemoryContextDelete, bms_is_member, bms_next_member};
#[inline]
unsafe fn sift_manifest_read_parts(
    base: *mut c_void,
    entry: *const CPartEntry,
    np: *mut c_int,
) -> *mut SiftPartDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_manifest_read_parts(base, entry.cast(), np) }.cast()
}

use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;

#[inline]
unsafe fn sift_f2_progress_part_done(index: *mut sift_abi::HostRel, nrows: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_f2_progress_part_done(index, nrows) }
}

#[inline]
pub(crate) unsafe fn sift_col_meta_read(rel: *mut sift_abi::HostRel) -> CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::preagg::common::pod_cast(crate::host::sift_col_meta_read(rel)) }
}

use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;

use sift_pg_core::sys::runtime::spool::sift_spool_len;
use sift_pg_core::sys::runtime::spool::sift_spool_read;
use sift_pg_core::sys::runtime::spool::sift_spool_rewind;

/* ---- 1. DerivedOps & build guard direct struct accessors ---- */

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_kind(ops: *const CDerivedOps) -> c_int {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops).kind }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_check_source(ops: *const CDerivedOps) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops).check_source.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_merge(ops: *const CDerivedOps) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops).merge_part.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_finish(ops: *const CDerivedOps) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops).finish.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_build(ops: *const CDerivedOps) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops).build.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_parallel_ok(
    ops: *const CDerivedOps,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        let o = &*ops;
        o.parallel && o.allow_parallel.is_none_or(|f| f(spec))
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_prepare(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const c_void,
) -> *mut crate::preagg::api::abi::CPreaggIndexSpec {
    // SAFETY: `ops.prepare` is non-null when called.
    unsafe {
        let f = (*ops).prepare.unwrap_unchecked();
        f(heap.cast(), index.cast(), base.cast(), false)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_finish(
    ops: *const CDerivedOps,
    index: *mut sift_abi::HostRel,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    prev: *const SiftDerivedLedger,
    build: *mut c_void,
) {
    // SAFETY: `ops.finish` is non-null when called.
    unsafe {
        let f = (*ops).finish.unwrap_unchecked();
        f(index.cast(), spec, prev, build.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_part(
    ops: *const CDerivedOps,
    index: *mut sift_abi::HostRel,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
) -> bool {
    // SAFETY: `ops.reuse_part` is non-null.
    unsafe {
        let f = (*ops).reuse_part.unwrap_unchecked();
        f(index.cast(), s, r)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_check_source(
    ops: *const CDerivedOps,
    index: *mut sift_abi::HostRel,
    base: *const c_void,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        match (*ops).check_source {
            Some(f) => f(index.cast(), base.cast(), r, v),
            None => true,
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_check(
    ops: *const c_void,
    index: *mut sift_abi::HostRel,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    // SAFETY: delegates to `reuse_part` and `check_source`.
    unsafe {
        sift_host_derived_ops_reuse_part(ops.cast(), index, s, r)
            && sift_host_derived_ops_check_source(ops.cast(), index, ptr::null(), r, v)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_refresh_needed(
    ops: *const CDerivedOps,
    base_rel: *mut c_void,
    index: *mut sift_abi::HostRel,
    prev: *const SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    // SAFETY: `ops.refresh_needed` matches C signature.
    unsafe {
        match (*ops).refresh_needed {
            Some(f) => f(base_rel, index.cast(), prev, for_refresh),
            None => false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_call_build(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const c_void,
    old: *const SiftDerivedLedger,
    plan: *const c_void,
    build: *mut c_void,
    info: *const c_void,
    cap: u64,
) -> c_int {
    // SAFETY: `ops.build` is non-null when called.
    unsafe {
        let f = (*ops).build.unwrap_unchecked();
        f(heap.cast(), index.cast(), base, old, plan, build, info, cap)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_merge_or_build(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const c_void,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut c_void,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        let o = &*ops;
        let merged = match o.merge_part {
            Some(m) => m(
                heap.cast(),
                index.cast(),
                base.cast(),
                spec,
                s,
                previous,
                build.cast(),
            ),
            None => false,
        };
        if !merged {
            let b = o.build_part.unwrap_unchecked();
            b(
                heap.cast(),
                index.cast(),
                base.cast(),
                spec,
                s,
                build.cast(),
            );
        }
        merged
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_build_or_merge_one(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const c_void,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    dirty_bits: *const u64,
    building: bool,
) -> bool {
    // SAFETY: `ops` and `build` are valid.
    unsafe {
        let bp = build;
        (*bp).plan_dirty_bits = dirty_bits;
        let o = &*ops;
        let merged = if !building {
            match o.merge_part {
                Some(m) => m(
                    heap.cast(),
                    index.cast(),
                    base.cast(),
                    spec,
                    s,
                    previous,
                    bp,
                ),
                None => false,
            }
        } else {
            false
        };
        if !merged {
            let b = o.build_part.unwrap_unchecked();
            b(heap.cast(), index.cast(), base.cast(), spec, s, bp);
        }
        (*bp).plan_dirty_bits = ptr::null();
        merged
    }
}

#[inline]
pub(crate) fn sift_host_derived_alloc_build() -> *mut SiftDerivedBuildPrefix {
    // SAFETY: `SiftDerivedBuild` is 1920 bytes, zero-initialized in current PG context.
    unsafe { host_alloc_bytes(1920, true).cast() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_ptr(
    build: *mut c_void,
) -> *mut sift_abi::HostBuildGuard {
    // SAFETY: `guard` sits at offset 520 of `SiftDerivedBuild`.
    unsafe { derived_build_guard_ptr(build.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_cx(
    build: *const c_void,
) -> *mut sift_abi::HostMemCtx {
    // SAFETY: `guard.cx` sits at offset 528.
    unsafe { derived_build_guard_cx(build.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_output_guard_armed(
    build: *const c_void,
    rel_out: &mut *mut sift_abi::HostRel,
) -> bool {
    // SAFETY: reads `guard.rel` and `guard.armed`.
    unsafe {
        *rel_out = derived_build_guard_rel(build.cast()).cast();
        derived_build_guard_armed(build.cast())
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_init(
    build: *mut c_void,
    index: *mut sift_abi::HostRel,
) {
    // SAFETY: initializes embedded guard.
    unsafe { sift_uncommitted_guard_init(derived_build_guard_ptr(build.cast()).cast(), index) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_disarm(build: *mut c_void) {
    // SAFETY: disarms embedded guard.
    unsafe { sift_uncommitted_guard_disarm(derived_build_guard_ptr(build.cast()).cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_abort_quiet(build: *mut c_void) {
    // SAFETY: aborts embedded guard.
    unsafe { sift_uncommitted_guard_abort_quiet(derived_build_guard_ptr(build.cast()).cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_catch_finish(
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: switches to `guard.cx` and finishes guard.
    unsafe {
        let bp = build;
        MemoryContextSwitchTo(derived_build_guard_cx(bp));
        sift_uncommitted_guard_finish(
            derived_build_guard_ptr(bp).cast(),
            !derived_build_guard_armed(bp),
        );
    }
}

/* ---- 2. Misc direct wrappers & U64Set helpers ---- */

#[inline]
pub(crate) unsafe fn sift_host_derived_mem_used(mem: *mut c_void) {
    // SAFETY: direct call.
    unsafe {
        let _ = sift_mem_used(mem.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_repalloc_records(
    old: *mut SiftDerivedRecord,
    cap: c_int,
) -> *mut SiftDerivedRecord {
    // SAFETY: PG repalloc/palloc.
    unsafe {
        sift_host_preagg_repalloc(old.cast(), (cap as usize) * size_of::<SiftDerivedRecord>())
            .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_repalloc_sources(
    old: *mut SiftDerivedSourcePart,
    cap: c_int,
) -> *mut SiftDerivedSourcePart {
    // SAFETY: PG repalloc/palloc.
    unsafe {
        sift_host_preagg_repalloc(
            old.cast(),
            (cap as usize) * size_of::<SiftDerivedSourcePart>(),
        )
        .cast()
    }
}

pub(crate) use sift_pg_agg_exec::abi::pg_sys::pstrdup as sift_host_derived_pstrdup;

#[inline]
pub(crate) unsafe fn sift_host_derived_base_rel(base: *const CDerivedBase) -> *mut c_void {
    if base.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `base` points to `CDerivedBase`.
    unsafe { (*base).rel.cast() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_base_has_rel(base: *const c_void) -> bool {
    // SAFETY: checks `base != null && base->rel != null`.
    unsafe { !sift_host_derived_base_rel(base.cast()).is_null() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_identity(
    base: *const c_void,
    index: *mut sift_abi::HostRel,
    out: &mut SiftDerivedLinkHeader,
) {
    // SAFETY: direct call.
    unsafe { *out = sift_derived_identity(base, index) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bound(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *mut c_void,
    out_buf: *mut CDerivedBase,
) {
    // SAFETY: writes `CDerivedBase` into `out_buf`.
    unsafe { *out_buf = sift_derived_bound(heap, index, base.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bind_open(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_buf: *mut CDerivedBase,
) -> *mut c_void {
    // SAFETY: writes `CDerivedBase` into `base_buf`.
    unsafe {
        let b = sift_derived_bind(heap, index);
        *base_buf = b;
        b.rel.cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bind_cleanup(
    heap: *mut sift_abi::HostRel,
    base_buf: *mut c_void,
) {
    // SAFETY: closes base and frees `leaf`/`required`.
    unsafe {
        sift_derived_base_close(base_buf, heap);
        let b = &*base_buf.cast::<CDerivedBase>();
        if !b.leaf.is_null() {
            sift_host_free(b.leaf);
        }
        bms_free(b.required.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_preagg_verdict(
    index: *mut sift_abi::HostRel,
) -> *mut c_void {
    // SAFETY: direct call.
    unsafe { sift_preagg_verdict(index) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_preagg_verdict_certify(
    v: *mut c_void,
    cert: bool,
    stamps: *const SiftConnStamp,
) {
    // SAFETY: direct call.
    unsafe { sift_preagg_verdict_certify(v, cert, stamps) }
}

#[inline]
pub(crate) fn sift_host_derived_maint_budget_div(div: c_int) -> usize {
    // SAFETY: direct call.
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / (div as usize)
}

#[inline]
pub(crate) fn sift_host_derived_bsort_begin(budget: usize) -> *mut c_void {
    // SAFETY: direct call.
    unsafe {
        crate::preagg::derived_run::shims::sift_bsort_begin_raw(
            sift_f2c_current_mem_ctx().cast(),
            budget,
            -1,
            false,
            false,
            crate::host::sift_bsort_bytes_cmp,
            ptr::null_mut(),
        )
    }
}

#[inline]
pub(crate) fn sift_host_derived_step_budget_spent() -> bool {
    sift_maint_step_spent(sift_f2_step_budget())
}

#[inline]
pub(crate) unsafe fn sift_host_derived_maint_can_write_pages(
    index: *mut sift_abi::HostRel,
    pages: u64,
) -> bool {
    // SAFETY: direct call.
    unsafe {
        sift_maint_step_can_write_est(
            sift_f2_step_budget(),
            sift_maint_page_write_cost(index, pages),
            false,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_base_is_table_global(
    index: *mut sift_abi::HostRel,
    cd_base: *const CDerivedBase,
) -> bool {
    // SAFETY: `cd_base` may be null.
    unsafe {
        let b = cd_base;
        !b.is_null()
            && !(*b).store.is_null()
            && (*(*(*b).store).host).host_kind == SIFT_F2_HOST_TABLE
            && sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_spec_is_global(
    ops: *const CDerivedOps,
    spec: *const CPreaggIndexSpec,
) -> bool {
    // SAFETY: `ops` and `spec` are valid.
    unsafe { (*ops).kind == SIFT_AM_PREAGG && (*spec).granularity == SIFT_PREAGG_GLOBAL }
}

#[inline]
pub(crate) fn sift_host_derived_maint_skip_snapshot() {
    sift_maint_skip(SKIP_HELD_SNAPSHOT)
}

pub(crate) use crate::host::sift_f2_pace_pay as sift_host_derived_vac_pace_pay;

#[inline]
pub(crate) fn sift_host_derived_trim_part_scratch() {
    sift_colz_cctx_release();
    sift_mem_trim_os();
}

pub(crate) use crate::host::sift_progress_subphase as sift_host_derived_progress_subphase;

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_part_done(
    index: *mut sift_abi::HostRel,
    nrows: u64,
) {
    // SAFETY: direct call.
    unsafe { sift_f2_progress_part_done(index, nrows) }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) unsafe fn sift_host_derived_set_build_parts_test(n: c_int, build: *const c_void) {
    #[cfg(feature = "testing")]
    unsafe {
        let guard = derived_build_guard_ptr(build.cast_mut().cast())
            .cast::<crate::host::CSiftUncommittedGuard>();
        sift_f2_build_set_derived_parts(n, (*guard).nparts);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (n, build);
}

pub(crate) unsafe fn sift_host_derived_u64set_add_seen(
    slot: *mut *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    gen_val: u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let old = MemoryContextSwitchTo(cx);
        if (*slot).is_null() {
            let s = host_alloc_bytes(1080, false).cast();
            sift_u64set_init(s, 16);
            *slot = s.cast();
        }
        let added = sift_u64set_add((*slot).cast(), gen_val);
        MemoryContextSwitchTo(old);
        added
    }
}

pub(crate) unsafe fn sift_host_derived_u64set_new_retain(
    base_rel: *mut c_void,
    pending: *mut c_void,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let retain = host_alloc_bytes(1080, false).cast::<c_void>();
        sift_u64set_init(retain.cast(), 0);
        sift_spool_rewind(pending);
        let len = sift_spool_len(pending);
        let mut d = 0u64;
        let step = size_of::<SiftDerivedSourcePart>() as u64;
        while d < len {
            let mut source = MaybeUninit::<SiftDerivedSourcePart>::zeroed().assume_init();
            sift_spool_read(
                pending,
                (&raw mut source).cast(),
                size_of::<SiftDerivedSourcePart>(),
            );
            let tmp = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx(),
                c"sift retain lineage".as_ptr(),
            );
            let old = MemoryContextSwitchTo(tmp.cast());
            let part = sift_part_open_desc(base_rel.cast(), &source.part, source.part_id);
            sift_compact_lineage_source_gens(base_rel.cast(), part, retain);
            MemoryContextSwitchTo(old);
            MemoryContextDelete(tmp.cast());
            d += step;
        }
        // SiftU64Set.n is u64 at offset 24
        if retain.byte_add(24).cast::<u64>().read() == 0 {
            sift_u64set_free(retain.cast());
            sift_host_free(retain);
            return ptr::null_mut();
        }
        retain
    }
}

pub(crate) unsafe fn sift_host_derived_u64set_build_from_parts(
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    nparts: c_int,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let set = host_alloc_bytes(1080, false).cast::<c_void>();
        sift_u64set_init(set.cast(), (nparts.max(1)) as u64);
        for i in 0..(nparts as usize) {
            let p = (*parts.add(i)).cast::<CPart>();
            let _ = sift_u64set_add(set.cast(), (*p).hdr.part_gen);
        }
        set
    }
}

pub(crate) unsafe fn sift_host_derived_u64set_from_array(
    kept: *const u64,
    nkept: u32,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let set = host_alloc_bytes(1080, false).cast::<c_void>();
        sift_u64set_init(set.cast(), u64::from(nkept.max(1)));
        for i in 0..(nkept as usize) {
            let _ = sift_u64set_add(set.cast(), *kept.add(i));
        }
        set
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_u64set_has(set: *const c_void, k: u64) -> bool {
    // SAFETY: direct call.
    unsafe { sift_u64set_has(set.cast(), k) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_u64set_free(set: *mut c_void) {
    if !set.is_null() {
        // SAFETY: frees set internals and struct.
        unsafe {
            sift_u64set_free(set.cast());
            sift_host_free(set);
        }
    }
}

mod check_tail;
pub(crate) use crate::preagg::derived_run::check_tail::*;
