//! Rust implementations of non-PG derived host operations, replacing ~1,000 LOC
//! of wrappers and orchestration previously in `src/host_pg/f2_derived_pg_ops{,2}.c`.

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_bind;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_bound;
use crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_begin;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_corrupt;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_crash_tail_move_post_p2;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_nblocks;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_oid;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_repalloc;
use crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_index_granularity;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_parts;
use crate::maint_pg_ffi::pace_crash::{sift_f2_pace_pay, sift_f2_step_budget};
use crate::maint_pg_ffi::runtime_loops::{
    sift_maint_page_write_cost, sift_maint_step_can_write_est, sift_maint_step_spent,
};

mod shims;
use self::shims::*;
use crate::f2::preagg::derived_v4_api::sift_derived_predicate_end;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::inline_compat::tail_blocks_from as sift_tail_blocks_from;
use crate::f2::preagg::inline_compat::tail_stream_hi as sift_tail_stream_hi;
use crate::f2::preagg::inline_compat::u64set_add as sift_u64set_add;
use crate::f2::preagg::inline_compat::u64set_free as sift_u64set_free;
use crate::f2::preagg::inline_compat::u64set_has as sift_u64set_has;
use crate::f2::preagg::inline_compat::u64set_init as sift_u64set_init;
use crate::r3_apc_ffi::bsort::sift_bsort_bytes_cmp;
use crate::r3_col_ffi::compress::sift_colz_cctx_release;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_core_ffi::memtrack::sift_mem_trim_os;
use crate::r3_core_ffi::memtrack::sift_mem_used;
use crate::r3_core_ffi::progress_ops::sift_progress_subphase;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;

use crate::c_host::sift_host_free;
use crate::f2::manifest::fsm_release_guard::{
    sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_disarm,
    sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran;

use super::api::abi::{
    CColMetaPageData, CDerivedBase, CDerivedOps, CDerivedPredicate, CPart, CPreaggIndexSpec,
    CPreaggPartInput, derived_build_guard_armed, derived_build_guard_cx, derived_build_guard_ptr,
    derived_build_guard_rel,
};
use super::api::am_bridge::sift_preagg_packed_dv;
use super::api::build_read::{
    sift_preagg_dv_diff_excluded, sift_preagg_part_dicts, sift_preagg_physical_columns,
    sift_preagg_want_predicate,
};
use super::api::cd_stamp::{sift_preagg_cd_part_dv, sift_preagg_dicts_match};
use super::api::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::derived_abi::{
    SiftConnStamp, SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedLinkHeader,
    SiftDerivedRecord, SiftDerivedSourcePart,
};
#[cfg(feature = "testing")]
use super::derived_ledger_api::CDerivedOutput;
use super::derived_maint_api::check::CCheckMetaTotals;
use super::derived_maint_api::tail::{CPartTailInfo, CTailCoarse};
use super::derived_ops::SiftExtentC;
use super::distinct::SiftDictEnc;
use super::lookup_read_api::{sift_derived_list_close, sift_derived_list_open};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_GLOBAL;
use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_F2_HOST_TABLE;
const SIFT_SKIP_SNAPSHOT_HELD: c_int = 12;
const SIFT_SKIP_PACER_OLTP: c_int = 2;

#[repr(C)]
#[derive(Copy, Clone)]
struct CTailPart {
    stream: *const SiftExtentC,
    nstream: u32,
    _pad: [u8; 4],
}

#[allow(unused_imports)]
use crate::f2::storage::part::base::format_abi::CPartMove;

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
struct DvPredState {
    predicate: CDerivedPredicate,
    input: CPreaggPartInput,
    want: *mut bool,
    phys: *mut bool,
    gran_cx: *mut c_void,
}

#[repr(C)]
struct CollectBaseCtx {
    gens: *const u64,
    ngens: c_int,
    found: *mut bool,
    descs: *mut SiftPartDesc,
    pids: *mut u32,
}

unsafe extern "C" {

    fn pstrdup(s: *const c_char) -> *mut c_char;

}
#[allow(unused_imports)]
use crate::pg::externs::ReadNextFullTransactionId;
#[allow(unused_imports)]
use crate::pg::externs::bms_free;

#[inline]
unsafe fn sift_part_dicts_verify(rel: *mut c_void, part: *mut c_void) {
    unsafe { crate::col::gran::tramps_b::sift_part_dicts_verify(rel, part.cast_const()) };
}

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::bms_next_member;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_manifest_read_parts(
    base: *mut c_void,
    entry: *const CPartEntry,
    np: *mut c_int,
) -> *mut SiftPartDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_manifest_read_parts(base, entry.cast(), np) }.cast()
}

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[inline]
unsafe fn sift_f2_progress_part_done(index: *mut c_void, nrows: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_progress_part_done(index, nrows) }
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

use crate::core_runtime::spool_ffi::{sift_spool_len, sift_spool_read, sift_spool_rewind};

/* ---- 1. DerivedOps & build guard direct struct accessors ---- */

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_kind(ops: *const c_void) -> c_int {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).kind }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_check_source(ops: *const c_void) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).check_source.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_merge(ops: *const c_void) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).merge_part.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_finish(ops: *const c_void) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).finish.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_has_build(ops: *const c_void) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).build.is_some() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_parallel_ok(
    ops: *const c_void,
    spec: *const c_void,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        let o = &*ops.cast::<CDerivedOps>();
        o.parallel && o.allow_parallel.is_none_or(|f| f(spec))
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_prepare(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
) -> *mut c_void {
    // SAFETY: `ops.prepare` is non-null when called.
    unsafe {
        let f = (*ops.cast::<CDerivedOps>()).prepare.unwrap_unchecked();
        f(heap, index, base.cast(), false)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_finish(
    ops: *const c_void,
    index: *mut c_void,
    spec: *const c_void,
    prev: *const SiftDerivedLedger,
    build: *mut c_void,
) {
    // SAFETY: `ops.finish` is non-null when called.
    unsafe {
        let f = (*ops.cast::<CDerivedOps>()).finish.unwrap_unchecked();
        f(index, spec, prev, build.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_part(
    ops: *const c_void,
    index: *mut c_void,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
) -> bool {
    // SAFETY: `ops.reuse_part` is non-null.
    unsafe {
        let f = (*ops.cast::<CDerivedOps>()).reuse_part.unwrap_unchecked();
        f(index, s, r)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_check_source(
    ops: *const c_void,
    index: *mut c_void,
    base: *const c_void,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        match (*ops.cast::<CDerivedOps>()).check_source {
            Some(f) => f(index, base.cast(), r, v),
            None => true,
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_check(
    ops: *const c_void,
    index: *mut c_void,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    // SAFETY: delegates to `reuse_part` and `check_source`.
    unsafe {
        sift_host_derived_ops_reuse_part(ops, index, s, r)
            && sift_host_derived_ops_check_source(ops, index, ptr::null(), r, v)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_ops_refresh_needed(
    ops: *const c_void,
    base_rel: *mut c_void,
    index: *mut c_void,
    prev: *const SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    // SAFETY: `ops.refresh_needed` matches C signature.
    unsafe {
        match (*ops.cast::<CDerivedOps>()).refresh_needed {
            Some(f) => f(base_rel, index, prev, for_refresh),
            None => false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_call_build(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    old: *const SiftDerivedLedger,
    plan: *const c_void,
    build: *mut c_void,
    info: *const c_void,
    cap: u64,
) -> c_int {
    // SAFETY: `ops.build` is non-null when called.
    unsafe {
        let f = (*ops.cast::<CDerivedOps>()).build.unwrap_unchecked();
        f(heap, index, base, old, plan, build, info, cap)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_merge_or_build(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut c_void,
) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe {
        let o = &*ops.cast::<CDerivedOps>();
        let merged = match o.merge_part {
            Some(m) => m(heap, index, base.cast(), spec, s, previous, build.cast()),
            None => false,
        };
        if !merged {
            let b = o.build_part.unwrap_unchecked();
            b(heap, index, base.cast(), spec, s, build.cast());
        }
        merged
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_build_or_merge_one(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut c_void,
    dirty_bits: *const u64,
    building: bool,
) -> bool {
    // SAFETY: `ops` and `build` are valid.
    unsafe {
        let bp = build.cast::<SiftDerivedBuildPrefix>();
        (*bp).plan_dirty_bits = dirty_bits;
        let o = &*ops.cast::<CDerivedOps>();
        let merged = if !building {
            match o.merge_part {
                Some(m) => m(heap, index, base.cast(), spec, s, previous, bp),
                None => false,
            }
        } else {
            false
        };
        if !merged {
            let b = o.build_part.unwrap_unchecked();
            b(heap, index, base.cast(), spec, s, bp);
        }
        (*bp).plan_dirty_bits = ptr::null();
        merged
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_alloc_build() -> *mut SiftDerivedBuildPrefix {
    // SAFETY: `SiftDerivedBuild` is 1920 bytes, zero-initialized in current PG context.
    unsafe { host_alloc_bytes(1920, true).cast() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_ptr(build: *mut c_void) -> *mut c_void {
    // SAFETY: `guard` sits at offset 520 of `SiftDerivedBuild`.
    unsafe { derived_build_guard_ptr(build.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_cx(build: *const c_void) -> *mut c_void {
    // SAFETY: `guard.cx` sits at offset 528.
    unsafe { derived_build_guard_cx(build.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_output_guard_armed(
    build: *const c_void,
    rel_out: *mut *mut c_void,
) -> bool {
    // SAFETY: reads `guard.rel` and `guard.armed`.
    unsafe {
        *rel_out = derived_build_guard_rel(build.cast());
        derived_build_guard_armed(build.cast())
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_build_guard_init(build: *mut c_void, index: *mut c_void) {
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
pub(crate) unsafe fn sift_host_derived_build_guard_catch_finish(build: *mut c_void) {
    // SAFETY: switches to `guard.cx` and finishes guard.
    unsafe {
        let bp = build.cast::<SiftDerivedBuildPrefix>();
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

#[inline]
pub(crate) unsafe fn sift_host_derived_pstrdup(s: *const c_char) -> *const c_char {
    // SAFETY: PG `pstrdup`.
    unsafe { pstrdup(s) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_base_rel(base: *const c_void) -> *mut c_void {
    if base.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `base` points to `CDerivedBase`.
    unsafe { (*base.cast::<CDerivedBase>()).rel }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_base_has_rel(base: *const c_void) -> bool {
    // SAFETY: checks `base != null && base->rel != null`.
    unsafe { !sift_host_derived_base_rel(base).is_null() }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_identity(
    base: *const c_void,
    index: *mut c_void,
    out: *mut SiftDerivedLinkHeader,
) {
    // SAFETY: direct call.
    unsafe { *out = sift_derived_identity(base, index) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bound(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    out_buf: *mut c_void,
) {
    // SAFETY: writes `CDerivedBase` into `out_buf`.
    unsafe { *out_buf.cast::<CDerivedBase>() = sift_derived_bound(heap, index, base) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bind_open(
    heap: *mut c_void,
    index: *mut c_void,
    base_buf: *mut c_void,
) -> *mut c_void {
    // SAFETY: writes `CDerivedBase` into `base_buf`.
    unsafe {
        let b = sift_derived_bind(heap, index);
        *base_buf.cast::<CDerivedBase>() = b;
        b.rel
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bind_cleanup(heap: *mut c_void, base_buf: *mut c_void) {
    // SAFETY: closes base and frees `leaf`/`required`.
    unsafe {
        sift_derived_base_close(base_buf, heap);
        let b = &*base_buf.cast::<CDerivedBase>();
        if !b.leaf.is_null() {
            sift_host_free(b.leaf.cast());
        }
        bms_free(b.required);
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_preagg_verdict(index: *mut c_void) -> *mut c_void {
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
pub(crate) unsafe fn sift_host_derived_maint_budget_div(div: c_int) -> usize {
    // SAFETY: direct call.
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / (div as usize)
}

#[inline]
pub(crate) unsafe fn sift_host_derived_bsort_begin(budget: usize) -> *mut c_void {
    // SAFETY: direct call.
    unsafe {
        shims::sift_bsort_begin_raw(
            sift_f2c_current_mem_ctx().cast(),
            budget,
            -1,
            false,
            false,
            sift_bsort_bytes_cmp,
            ptr::null_mut(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_step_budget_spent() -> bool {
    sift_maint_step_spent(sift_f2_step_budget())
}

#[inline]
pub(crate) unsafe fn sift_host_derived_maint_can_write_pages(
    index: *mut c_void,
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
    index: *mut c_void,
    cd_base: *const c_void,
) -> bool {
    // SAFETY: `cd_base` may be null.
    unsafe {
        let b = cd_base.cast::<CDerivedBase>();
        !b.is_null()
            && !(*b).store.is_null()
            && (*(*(*b).store).host).host_kind == SIFT_F2_HOST_TABLE
            && sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_spec_is_global(
    ops: *const c_void,
    spec: *const c_void,
) -> bool {
    // SAFETY: `ops` and `spec` are valid.
    unsafe {
        (*ops.cast::<CDerivedOps>()).kind == SIFT_AM_PREAGG
            && (*spec.cast::<CPreaggIndexSpec>()).granularity == SIFT_PREAGG_GLOBAL
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_maint_skip_snapshot() {
    // SAFETY: direct call.
    unsafe { sift_maint_skip(SIFT_SKIP_SNAPSHOT_HELD) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_vac_pace_pay() {
    sift_f2_pace_pay()
}

#[inline]
pub(crate) unsafe fn sift_host_derived_trim_part_scratch() {
    sift_colz_cctx_release();
    sift_mem_trim_os();
}

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_subphase(name: *const c_char) {
    // SAFETY: direct call.
    unsafe { sift_progress_subphase(name) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_part_done(index: *mut c_void, nrows: u64) {
    // SAFETY: direct call.
    unsafe { sift_f2_progress_part_done(index, nrows) }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) unsafe fn sift_host_derived_set_build_parts_test(n: c_int, build: *const c_void) {
    #[cfg(feature = "testing")]
    // SAFETY: reads output written count.
    unsafe {
        let bp = build.cast::<SiftDerivedBuildPrefix>();
        let out = (*bp).ledger.output.cast::<CDerivedOutput>();
        let written = if !out.is_null() {
            (*out).written
        } else {
            (*bp).ledger.n
        };
        sift_f2_build_set_derived_parts(n, written);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (n, build);
}

pub(crate) unsafe fn sift_host_derived_u64set_add_seen(
    slot: *mut *mut c_void,
    cx: *mut c_void,
    gen_val: u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let old = MemoryContextSwitchTo(cx);
        if (*slot).is_null() {
            let s = host_alloc_bytes(1080, false).cast();
            sift_u64set_init(s, 16);
            *slot = s;
        }
        let added = sift_u64set_add(*slot, gen_val);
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
        sift_u64set_init(retain, 0);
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
                sift_f2c_current_mem_ctx().cast(),
                c"sift retain lineage".as_ptr(),
            );
            let old = MemoryContextSwitchTo(tmp);
            let part = sift_part_open_desc(base_rel, &source.part, source.part_id);
            sift_compact_lineage_source_gens(base_rel, part, retain);
            MemoryContextSwitchTo(old);
            MemoryContextDelete(tmp);
            d += step;
        }
        // SiftU64Set.n is u64 at offset 24
        if retain.cast::<u8>().add(24).cast::<u64>().read() == 0 {
            sift_u64set_free(retain);
            sift_host_free(retain);
            return ptr::null_mut();
        }
        retain
    }
}

pub(crate) unsafe fn sift_host_derived_u64set_build_from_parts(
    parts: *const *const c_void,
    nparts: c_int,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let set = host_alloc_bytes(1080, false).cast::<c_void>();
        sift_u64set_init(set, (nparts.max(1)) as u64);
        for i in 0..(nparts as usize) {
            let p = (*parts.add(i)).cast::<CPart>();
            let _ = sift_u64set_add(set, (*p).hdr.part_gen);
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
        sift_u64set_init(set, u64::from(nkept.max(1)));
        for i in 0..(nkept as usize) {
            let _ = sift_u64set_add(set, *kept.add(i));
        }
        set
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_u64set_has(set: *const c_void, k: u64) -> bool {
    // SAFETY: direct call.
    unsafe { sift_u64set_has(set, k) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_u64set_free(set: *mut c_void) {
    if !set.is_null() {
        // SAFETY: frees set internals and struct.
        unsafe {
            sift_u64set_free(set);
            sift_host_free(set);
        }
    }
}

mod check_tail;
pub(crate) use check_tail::*;
