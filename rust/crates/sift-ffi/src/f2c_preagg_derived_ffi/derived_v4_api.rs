//! Direct C-ABI entrypoints replacing:
//! - `src/col/f2/derived/ledger_dir_v4_write.c` (`sift_derived_v4_dir_write`)
//! - `src/col/f2/derived/pg_bridge.c` (`sift_derived_v4_read_root_branches`)
//! - `src/col/f2/derived/am_base_guard.c` (`sift_derived_quarantine_guard`)
//! - `src/col/f2/derived/eval.c` (`sift_derived_predicate_end`)

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_guard_handle_err;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_guard_in_parallel;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_read_root_branches_raw;

#[inline]
unsafe fn sift_derived_guard_run_direct(
    fn_cb: SiftSubxactFn,
    arg: *mut c_void,
    run_cx: *mut c_void,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_guard_run_direct(
            fn_cb, arg, run_cx,
        )
    }
}
#[inline]
unsafe fn sift_derived_guard_run_subxact(
    fn_cb: SiftSubxactFn,
    arg: *mut c_void,
    run_cx: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_guard_run_subxact(
            fn_cb, arg, run_cx,
        )
    }
}
use crate::f2c_preagg_derived_ffi::host_try::{
    sift_derived_bsort_next_try, sift_derived_rec_get_try,
};
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined;
use crate::r3_ajsp_ffi::quar_orch::sift_quarantine_planned;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c_host::{sift_host_colz_available, sift_host_free};
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_gp_ffi::granule_abi::SIFT_CC_ALG_LZ4;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::derived_abi::{DerivedBranchEntry, GRANULE_DIR_LEVELS, SiftDerivedLedger};
use super::derived_io_ffi::{
    SiftDerivedIoHostC, sift_rs_derived_v4_dir_write_cow, sift_rs_derived_v4_dir_write_stream,
};
use super::derived_ledger_api::dir::derived_tree_shape_levels;

const DERIVED_DIR_V4_MAGIC: u32 = 0x5047_4434;
const DERIVED_ROOT_V4_SIZE: usize = 112;
const V4_BRANCH_CAP: c_int = 332;

const SIFT_ON_CORRUPTION_QUARANTINE: c_int = 1;

#[repr(C)]
struct SiftDerivedPgIoCtxC {
    index: *mut c_void,
    guard: *mut c_void,
}

#[repr(C)]
struct DerivedOutputPrefix {
    records: *mut c_void,
    sort: *mut c_void,
}

/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPredicateC {
    pub estate: *mut c_void,
    pub context: *mut c_void,
    pub qual: *mut c_void,
    pub slot: *mut c_void,
    pub attrs: *mut c_void,
}

type SiftSubxactFn = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" {
    static sift_on_corruption: c_int;
    #[cfg(feature = "testing")]
    static mut sift_link_reused: u64;

    fn sift_derived_io_host_make(
        ctx: *mut SiftDerivedPgIoCtxC,
        index: *mut c_void,
        guard: *mut c_void,
    ) -> SiftDerivedIoHostC;

    fn ExecDropSingleTupleTableSlot(slot: *mut c_void);
    fn FreeExecutorState(estate: *mut c_void);
}

use crate::core_runtime::spool_ffi::sift_spool_rewind;

/// Reads Format 2.5 V4 derived directory root branch entries (`sift_derived_v4_read_root_branches`).
///
/// # Safety
/// `index` and `out[..n]` must be valid.
pub(crate) unsafe fn sift_derived_v4_read_root_branches(
    index: *mut c_void,
    root_blk: u32,
    generation: u64,
    out: *mut DerivedBranchEntry,
    n: c_int,
) {
    // SAFETY: zero live `Drop` locals; delegates to raw reader.
    unsafe {
        sift_derived_read_root_branches_raw(
            index,
            root_blk,
            generation,
            DERIVED_DIR_V4_MAGIC,
            DERIVED_ROOT_V4_SIZE,
            out,
            n,
        );
    }
}

/// Writes a Format 2.5 V4 derived directory (`sift_derived_v4_dir_write`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_v4_dir_write(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    generation: u64,
    guard: *mut c_void,
    blocks: *mut *mut u32,
    nblocks: *mut c_int,
    below: u32,
) -> u32 {
    let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
    // SAFETY: initializes stack `SiftDerivedPgIoCtxC` and host callback table.
    let host = unsafe { sift_derived_io_host_make(io.as_mut_ptr(), index, guard) };
    // SAFETY: queries runtime LZ4 codec availability.
    let allow_lz4 = unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) };
    let mut root = INVALID_BLOCK_NUMBER;
    let mut reused = 0u64;

    // SAFETY: `ledger` is valid per caller contract.
    let led = unsafe { &*ledger };
    let out_p = led.output.cast::<DerivedOutputPrefix>();
    // SAFETY: when `out_p` is non-null it points to `SiftDerivedOutput`.
    if !out_p.is_null() && unsafe { (*out_p).records.is_null() } && led.n > 0 {
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        let sort_ctx = unsafe { (*out_p).sort };
        // SAFETY: invokes streaming V4 writer via `pg_rs_call`.
        unsafe {
            pg_rs_call(index, |eb| {
                sift_rs_derived_v4_dir_write_stream(
                    &host,
                    ledger,
                    sort_ctx,
                    sift_derived_bsort_next_try,
                    generation,
                    allow_lz4,
                    blocks,
                    nblocks,
                    &mut root,
                    eb,
                )
            });
        }
        return root;
    }

    // SAFETY: `previous` is null or valid `SiftDerivedLedger`.
    let has_old = !previous.is_null() && unsafe { (*previous).v4 && (*previous).nleaves > 0 };
    let validate = below == INVALID_BLOCK_NUMBER
        && has_old
        && !led.input.is_null()
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        && led.input == unsafe { (*previous).input };
    let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
    let mut nroot: c_int = 0;

    if !out_p.is_null() {
        // SAFETY: `out_p` is valid; zero live `Drop` locals.
        let recs = unsafe { (*out_p).records };
        if !recs.is_null() {
            // SAFETY: rewinds spool before CoW scan.
            unsafe { sift_spool_rewind(recs) };
        }
    }
    if validate {
        let mut count = [0i32; GRANULE_DIR_LEVELS];
        let mut offset = [0i32; GRANULE_DIR_LEVELS];
        let mut levels: c_int = 0;
        let mut npages: c_int = 0;
        // SAFETY: `previous` is non-null when `validate` is true; zero live `Drop` locals.
        unsafe {
            derived_tree_shape_levels(
                V4_BRANCH_CAP,
                GRANULE_DIR_LEVELS as c_int,
                (*previous).nleaves,
                count.as_mut_ptr(),
                offset.as_mut_ptr(),
                &mut levels,
                &mut npages,
            );
            if levels > 1 {
                nroot = count[(levels - 2) as usize];
                root_branches = host_alloc_bytes(
                    (nroot.max(1) as usize) * size_of::<DerivedBranchEntry>(),
                    false,
                )
                .cast::<DerivedBranchEntry>();
                sift_derived_v4_read_root_branches(
                    index,
                    (*previous).root_blk,
                    0,
                    root_branches,
                    nroot,
                );
            }
        }
    }

    // SAFETY: invokes CoW V4 writer via `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_derived_v4_dir_write_cow(
                &host,
                ledger,
                previous,
                ledger.cast_mut().cast::<c_void>(),
                sift_derived_rec_get_try,
                previous.cast_mut().cast::<c_void>(),
                if previous.is_null() {
                    None
                } else {
                    Some(sift_derived_rec_get_try)
                },
                validate,
                root_branches,
                nroot,
                generation,
                below,
                allow_lz4,
                blocks,
                nblocks,
                &mut reused,
                &mut root,
                eb,
            )
        });
        if !root_branches.is_null() {
            sift_host_free(root_branches.cast::<c_void>());
        }
        #[cfg(feature = "testing")]
        {
            sift_link_reused += reused;
        }
    }
    root
}

/// Runs a derived-index candidate callback under corruption quarantine guard (`sift_derived_quarantine_guard`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_quarantine_guard(
    index: *mut c_void,
    fn_cb: SiftSubxactFn,
    arg: *mut c_void,
    run_cx: *mut c_void,
    what: *const c_char,
) -> bool {
    // SAFETY: zero live `Drop` locals; delegates to PG quarantine/subxact helpers.
    unsafe {
        if sift_index_quarantined(index) {
            sift_quarantine_planned(index);
            return false;
        }
        if sift_on_corruption != SIFT_ON_CORRUPTION_QUARANTINE || sift_derived_guard_in_parallel() {
            sift_derived_guard_run_direct(fn_cb, arg, run_cx);
            return true;
        }
        let e = sift_derived_guard_run_subxact(fn_cb, arg, run_cx);
        if !e.is_null() {
            sift_derived_guard_handle_err(index, e, what);
            return false;
        }
        true
    }
}

/// Releases executor state held by a `SiftDerivedPredicate` (`sift_derived_predicate_end`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_predicate_end(p: *mut SiftDerivedPredicateC) {
    // SAFETY: `p` is valid; zero live `Drop` locals.
    unsafe {
        if !(*p).estate.is_null() {
            ExecDropSingleTupleTableSlot((*p).slot);
            FreeExecutorState((*p).estate);
        }
    }
}
