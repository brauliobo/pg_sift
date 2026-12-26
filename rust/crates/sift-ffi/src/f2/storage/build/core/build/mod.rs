//! Live C-ABI cutover replacing `src/col/f2/build/build.c`.

#[path = "../build_exports.rs"]
pub mod build_exports;
mod run;
pub(crate) use self::run::build_sample_plan;
use self::run::{build_ranges, flush_stage_work, serial_end, write_run};
pub use self::run::{sift_r3_build_cb, sift_r3_build_sample_row};
#[allow(unused_imports)]
pub use build_exports::*;

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{CColIn, CPartDesc, CPendDelRec};
use crate::r3_f2_gp_ffi::build_ffi::commit::{
    sift_r3_f2_build_abort_ranged, sift_r3_f2_build_commit_ranged, sift_r3_f2_build_drop,
    sift_r3_f2_build_fuse_begin, sift_r3_f2_build_fuse_decide, sift_r3_f2_build_fuse_end,
    sift_r3_f2_build_refresh_budget, sift_r3_f2_build_stage_begin, sift_r3_f2_build_stage_end,
    sift_r3_f2_build_stage_merge, sift_r3_f2_build_stage_p1_summary,
    sift_r3_f2_build_stage_set_shared_codecs,
};
use crate::r3_f2_gp_ffi::build_ffi::stage::{
    sift_r3_f2_stage_flush_work, sift_r3_f2_stage_scan_done, sift_r3_f2_stage_work_full,
    stage_direct_spill_impl, stage_pool_cap_impl,
};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::{
    BLCKSZ, SIFT_EPOCH_NONE, sift_r3_st_epoch_cut_splits, sift_r3_st_epoch_part_flag,
    sift_r3_st_mem_maint_kb, sift_r3_st_rel_cut, sift_r3_st_rowbuf_add_try,
    sift_r3_st_rowbuf_at_cap, sift_r3_st_temp_file_limit, spec_int_keys,
};
use crate::r3_f2_gp_ffi::build_ffi::stream_write::build_rowbuf_reset_impl;
use crate::r3_f2_gp_ffi::build_ffi::{
    CBuildPtr, CBuildRange, CManifestEdit, SIFT_MAX_PART_LEVEL, SIFT_PACKED_SLOT_MAX_BYTES,
    SIFT_TIER_COLD_L2, f2rel_spec, sift_r3_bs_allocset_create_try, sift_r3_bs_del_route_try,
    sift_r3_bs_granule_rows, sift_r3_bs_rowbuf_free, sift_r3_bs_rowbuf_new_try,
    sift_r3_bs_rowbuf_rows_try, sift_r3_bs_shred_reset_keys_try,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::SIFT_PART_FLAG_BUILT;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CF2Rel, sift_r3_p1_build_shared_codecs, sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CCell, CPartSpec, CRowBuf, CRows, FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS,
    sift_r3_rb_ctx_delete, sift_r3_rb_ctx_reset,
};
use crate::r3_f2_gp_ffi::stage_slice_ffi::exports::sift_r3_stage_measure_slice;
use crate::r3_f2_gp_ffi::{
    MAX_ALLOC_SIZE, corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb,
};

pub const SIFT_PARTLIST_CAP: usize = 25;
pub const SIFT_BUILD_MAX_PARTS: usize = 65536;
pub use crate::f2::storage::abi::consts::SIFT_BUILD_SAMPLE_RANGES;
pub use crate::f2::storage::abi::consts::SIFT_BUILD_SAMPLE_ROWS;
pub const SIFT_BUILD_TARGET_PART_BYTES: f64 = (128u32 << 20) as f64;
pub const SIFT_BUILD_PART_FLOOR_BYTES: f64 = (1u32 << 20) as f64;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_JOURNAL_DEFER;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_JOURNAL_EMPTY;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_JOURNAL_PLAIN;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_AM_COL;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_F2_PHASE_SCAN;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_F2_PHASE_WRITE;
pub use crate::f2::storage::abi::consts::SIFT_COMPAT_TRACK_DELETES;
pub use crate::f2::storage::abi::consts::SIFT_F2_PHASE_SAMPLE;
pub use crate::f2::storage::abi::consts::SIFT_META_FLAG_AUTO_PENDING;
pub use crate::f2::storage::abi::consts::SIFT_META_FLAG_UNKEYED;
pub const SIFT_F2_PHASE_TRACK: c_int = 14;
pub(crate) use crate::abi::SIFT_BUDGET_MAINT_MEM;
pub use crate::f2::storage::abi::consts::SIFT_BASE_COMPRESSED;
pub use crate::f2::storage::abi::consts::SIFT_BASE_REBUILT;

/// C-ABI mirror of `SiftF2BuildGens` (24 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CBuildGens {
    pub next: AtomicU64,
    pub end: u64,
    pub first: u64,
}

/// C-ABI mirror of `SiftF2BuildHand` (7808 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildHand {
    pub n: u32,
    pub tiny: bool,
    pub _pad: [u8; 3],
    pub parts: [CPartDesc; SIFT_PARTLIST_CAP],
}

/// C-ABI mirror of `SiftColSample` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColSample {
    pub pages: u32,
    pub page_budget: u32,
    pub tuples: f64,
    pub capacity: c_int,
    pub nranges: c_int,
    pub _pad: u64,
    pub rows: *mut c_void,
}

/// C-ABI mirror of `IndexBuildResult` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CIndexBuildResult {
    pub heap_tuples: f64,
    pub index_tuples: f64,
}

/// C-ABI mirror of `SiftEpochSinkSlot` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEpochSinkSlot {
    pub epoch_id: i64,
    pub rb: *mut CRowBuf,
    pub _rest: [u8; 88],
}

/// C-ABI mirror of `SiftEpochSink` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEpochSink {
    pub items: *mut CEpochSinkSlot,
    pub nbuckets: c_int,
    pub _rest: [u8; 36],
}

const _: () = assert!(core::mem::size_of::<CBuildGens>() == 24);
const _: () = assert!(core::mem::size_of::<CBuildHand>() == 7808);
const _: () = assert!(core::mem::size_of::<CColSample>() == 40);
const _: () = assert!(core::mem::size_of::<CIndexBuildResult>() == 16);
const _: () = assert!(core::mem::size_of::<CEpochSinkSlot>() == 104);
const _: () = assert!(core::mem::size_of::<CEpochSink>() == 48);

/// Internal state passed across `sift_col_sample_visit` callback.
#[repr(C)]
#[derive(Debug)]
pub struct CBuildSample {
    pub bs: *mut u8,
    pub split_keys: *mut [u8; SIFT_BOUND_BYTES],
    pub rb: *mut CRowBuf,
    pub rb_cap: usize,
    pub n: c_int,
    pub cur_range: c_int,
    pub nranges: c_int,
    pub last_range: c_int,
    pub inversions: c_int,
    pub boundary_inversion: bool,
    pub last: [u8; SIFT_BOUND_BYTES],
}

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

/* Additional field accessors on CBuildPtr (offsets verified in probe_w11) */
#[inline]
unsafe fn b_rb(b: CBuildPtr) -> *mut *mut CRowBuf {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(304) }
}
#[inline]
unsafe fn b_cells(b: CBuildPtr) -> *mut *mut CCell {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(312) }
}
#[inline]
unsafe fn b_elem(b: CBuildPtr) -> *mut *mut *mut CCell {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(320) }
}
#[inline]
unsafe fn b_runcx(b: CBuildPtr) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(336) }
}
#[inline]
unsafe fn b_rowcxt(b: CBuildPtr) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(344) }
}
#[inline]
unsafe fn b_ended(b: CBuildPtr) -> *mut *mut CPendDelRec {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(352) }
}
#[inline]
unsafe fn b_nended(b: CBuildPtr) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(360) }
}
#[inline]
unsafe fn b_capended(b: CBuildPtr) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(364) }
}
#[inline]
unsafe fn b_written(b: CBuildPtr) -> *mut CPartDesc {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(368) }
}
#[inline]
unsafe fn b_nwritten(b: CBuildPtr) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8168) }
}
#[inline]
unsafe fn b_rows(b: CBuildPtr) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8184) }
}
#[inline]
unsafe fn b_tick(b: CBuildPtr) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8192) }
}
#[inline]
unsafe fn b_unique(b: CBuildPtr) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8200) }
}
#[inline]
unsafe fn b_hand(b: CBuildPtr) -> *mut *mut CBuildHand {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8208) }
}
#[inline]
unsafe fn b_gens(b: CBuildPtr) -> *mut *mut CBuildGens {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8216) }
}
#[inline]
unsafe fn b_commit_lock(b: CBuildPtr) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8224) }
}
#[inline]
unsafe fn b_range_gen_taken(b: CBuildPtr) -> *mut *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8232) }
}
#[inline]
unsafe fn b_range(b: CBuildPtr) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8244) }
}
#[inline]
unsafe fn b_est_comp_bytes(b: CBuildPtr) -> *mut f64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8256) }
}
#[inline]
unsafe fn b_presorted(b: CBuildPtr) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8288) }
}
#[inline]
unsafe fn b_keys_cover_order(b: CBuildPtr) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8289) }
}
#[inline]
unsafe fn b_tiny(b: CBuildPtr) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8290) }
}
#[inline]
unsafe fn b_stage_stats(b: CBuildPtr) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { b.field(8312) }
}

#[inline]
pub unsafe fn sift_r3_bld_small_allocset_try(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_pg_mcxt_create_small(parent, name, out, err) }
}
#[inline]
pub unsafe fn sift_r3_bld_lwlock_acquire(lock: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_acq(lock, true) };
}
#[inline]
pub unsafe fn sift_r3_bld_lwlock_release(lock: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_rel(lock) };
}
#[inline]
pub unsafe fn sift_r3_bld_rowbuf_cluster_try(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut moved = false;
    unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rowbuf_cluster_ex(
            rb,
            spec,
            tier,
            ptr::null_mut(),
            ptr::null(),
            false,
            ptr::null_mut(),
            &mut moved,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_bld_rowbuf_sort_try(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort(rb.cast(), spec.cast()) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_bld_progress_build_phase(name: *const core::ffi::c_char, total: c_int) {
    unsafe { crate::r3_core_ffi::progress_ops::sift_progress_build_phase(name, total as u64) };
}
#[inline]
pub unsafe fn sift_r3_bld_progress_build_count(done: c_int, total: c_int) {
    crate::r3_core_ffi::progress_ops::sift_progress_build_count(done as u64, total as u64);
}
#[inline]
pub unsafe fn sift_r3_bld_row_key_prefix(
    spec: *const CPartSpec,
    cells: *const CCell,
    out: *mut u8,
) {
    unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_row_key_prefix(spec, cells, out) };
}
#[inline]
pub unsafe fn sift_r3_bld_unique_add_try(
    u: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_r3_f2_unique_build_add(
            u,
            values.cast(),
            isnull,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_bld_unique_begin_try(
    heap: *mut c_void,
    index: *mut c_void,
    np: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_r3_f2_unique_build_begin(
            heap, index, np, sort, out, err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_bld_unique_end_try(
    u: *mut c_void,
    worker: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_r3_f2_unique_build_end(u, worker, err) }
}
#[inline]
pub unsafe fn sift_r3_bld_concurrent_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    scan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::validate::sift_r3_f2_concurrent_build_scan(
            heap, index, scan, out, err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_bld_par_run_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    leader: *mut c_void,
    res: *mut CIndexBuildResult,
    ran_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::par::sift_r3_f2_build_par(
            heap, index, info, leader, res, ran_out, err,
        )
    }
}

pub use crate::r3_f2_gp_ffi::build_ffi::pg_build::{
    sift_r3_bld_ambuild_after_ranges_try, sift_r3_bld_ambuild_epilogue_try,
    sift_r3_bld_ambuild_prelude_try, sift_r3_bld_ambuild_setup_try, sift_r3_bld_ambuildempty_try,
    sift_r3_bld_derived_view_end, sift_r3_bld_epoch_split_try, sift_r3_bld_f2_key_of_try,
    sift_r3_bld_f2_progress_heap, sift_r3_bld_f2_progress_phase, sift_r3_bld_f2_progress_row,
    sift_r3_bld_f2_progress_rows_flush, sift_r3_bld_f2_rel_try, sift_r3_bld_f2_row_try,
    sift_r3_bld_forget_file_try, sift_r3_bld_gate_scan_try, sift_r3_bld_gate_write_try,
    sift_r3_bld_info_flags, sift_r3_bld_manifest_commit_try, sift_r3_bld_manifest_new_gen_try,
    sift_r3_bld_manifest_split_empty_try, sift_r3_bld_part_write_rows_try,
    sift_r3_bld_read_ended_try, sift_r3_bld_sample_plan_try, sift_r3_bld_sample_visit_try,
    sift_r3_bld_set_col_building, sift_r3_bld_stage_check_unique_try, sift_r3_bld_stats_monotonic,
    sift_r3_bld_stats_on_error, sift_r3_bld_stats_set, sift_r3_bld_table_index_scan_try,
};

unsafe extern "C" {

    pub fn sift_r3_bld_ambuild_serial_post_try(
        bs: *mut c_void,
        info: *mut c_void,
        res: *mut CIndexBuildResult,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
unsafe fn sift_host_pg_mcxt_create_small(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg::externs::sift_host_pg_mcxt_create_small(
            parent.cast(),
            name.cast(),
            out.cast(),
            err,
        )
    }
}

unsafe fn run_full(b: CBuildPtr) -> bool {
    // SAFETY: `b` and `b.rb` are valid.
    unsafe {
        let rb = &**b_rb(b);
        let grows = sift_r3_bs_granule_rows();
        sift_r3_st_rowbuf_at_cap(rb, 0)
            || rb.mem_bytes >= *b.budget()
            || (rb.n > 0
                && rb.n % grows == 0
                && (rb.mem_bytes as f64) * ((rb.n + grows) as f64) / (rb.n as f64)
                    > (*b.budget() as f64))
    }
}

unsafe fn write_ended(b: CBuildPtr) -> Result<(), SiftError> {
    // SAFETY: `b` is valid.
    unsafe {
        if *b_nended(b) > 0 {
            let sp = &*(*b.splits()).add(*b_range(b) as usize);
            let mut eb = SiftErrBuf::zeroed();
            check_host(
                sift_r3_bs_del_route_try(
                    b.index(),
                    sp.id,
                    sp.lo.as_ptr(),
                    *b_ended(b),
                    *b_nended(b),
                    f2rel_spec(b.f()),
                    &mut eb,
                ),
                &eb,
            )?;
        }
        *b_nended(b) = 0;
        Ok(())
    }
}

unsafe fn commit_parts(b: CBuildPtr, parts: *const CPartDesc, n: c_int) -> Result<(), SiftError> {
    // SAFETY: `b` and `parts` (len `n`) are valid.
    unsafe {
        if n <= 0 {
            return Ok(());
        }
        let sp = &*(*b.splits()).add(*b_range(b) as usize);
        let mut e: CManifestEdit = core::mem::zeroed();
        e.part_id = sp.id;
        e.key_lo = sp.lo.as_ptr();
        e.add_parts = parts;
        e.nadd = n;
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bld_manifest_commit_try(b.index(), &e, &mut eb), &eb)
    }
}

unsafe fn commit_written(b: CBuildPtr, ended: bool) -> Result<(), SiftError> {
    // SAFETY: `b` is valid.
    unsafe {
        let lock = *b_commit_lock(b);
        if !lock.is_null() {
            sift_r3_bld_lwlock_acquire(lock);
        }
        let res = (|| -> Result<(), SiftError> {
            let nw = *b_nwritten(b);
            commit_parts(b, b_written(b), nw)?;
            *b_nwritten(b) = 0;
            if ended {
                write_ended(b)?;
            }
            Ok(())
        })();
        if !lock.is_null() {
            sift_r3_bld_lwlock_release(lock);
        }
        res
    }
}

unsafe fn hand_over(b: CBuildPtr) {
    // SAFETY: `b.hand` is non-null.
    unsafe {
        let nw = *b_nwritten(b) as usize;
        let h = &mut **b_hand(b);
        if nw > 0 {
            ptr::copy_nonoverlapping(b_written(b), h.parts.as_mut_ptr(), nw);
        }
        h.n = nw as u32;
        h.tiny = *b_tiny(b);
        *b_nwritten(b) = 0;
    }
}

unsafe fn next_gen(b: CBuildPtr) -> Result<u64, SiftError> {
    // SAFETY: `b` is valid.
    unsafe {
        let gens = *b_gens(b);
        if !gens.is_null() {
            let g = (*gens).next.fetch_add(1, Ordering::SeqCst);
            if g < (*gens).end {
                return Ok(g);
            }
        }
        let mut eb = SiftErrBuf::zeroed();
        let mut g = 0u64;
        check_host(
            sift_r3_bld_manifest_new_gen_try(b.index(), 1, &mut g, &mut eb),
            &eb,
        )?;
        Ok(g)
    }
}

unsafe fn reset_rowbuf(b: CBuildPtr) -> Result<(), SiftError> {
    // SAFETY: `b` and `b.rb` are valid.
    unsafe {
        let freed = (**b_rb(b)).mem_bytes as usize;
        sift_r3_bs_rowbuf_free(*b_rb(b));
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bs_shred_reset_keys_try(b.index(), &mut eb), &eb)?;
        sift_r3_p1_mem_release_os(freed);
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(b.cx());
        let mut rb = ptr::null_mut();
        let st = sift_r3_bs_rowbuf_new_try(f2rel_spec(b.f()), &mut rb, &mut eb);
        sift_r3_mcxt_switch(old);
        check_host(st, &eb)?;
        *b_rb(b) = rb;
        Ok(())
    }
}
