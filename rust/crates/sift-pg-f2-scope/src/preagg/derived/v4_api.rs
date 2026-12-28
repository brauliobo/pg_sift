use crate::c::sift_host_colz_available;
use crate::f2::preagg::pdl::derived_run::sift_derived_guard_run_direct;
use crate::f2::preagg::pdl::derived_run::sift_derived_guard_run_subxact;
use crate::f2::preagg::pdl::derived_run::{
    sift_derived_guard_handle_err, sift_derived_guard_in_parallel,
    sift_derived_read_root_branches_raw,
};
use crate::f2::preagg::trampoline::{sift_derived_bsort_next_try, sift_derived_rec_get_try};
use crate::host::{host_alloc_bytes, sift_index_quarantined, sift_quarantine_planned};
use crate::preagg::derived::abi::{DerivedBranchEntry, GRANULE_DIR_LEVELS, SiftDerivedLedger};
use crate::preagg::derived::io::{
    SiftRsDerivedV4DirWriteCowArgs, SiftRsDerivedV4DirWriteStreamArgs,
    sift_rs_derived_v4_dir_write_cow, sift_rs_derived_v4_dir_write_stream,
};
use crate::preagg::derived_ledger_api::dir::derived_tree_shape_levels;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
const DERIVED_DIR_V4_MAGIC: u32 = 0x5047_4434;
const DERIVED_ROOT_V4_SIZE: usize = 112;
use crate::f2::consts::V4_BRANCH_CAP;
const SIFT_ON_CORRUPTION_QUARANTINE: c_int = 1;
use crate::f2::preagg::common::SiftDerivedPgIoCtxC;
pub use sift_pg_f2_storage::host::DerivedOutputPrefix;
/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPredicateC {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::PgExprContext,
    pub qual: *mut sift_abi::handles::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub attrs: *mut sift_abi::PgBitmapset,
}
type SiftSubxactFn = unsafe extern "C" fn(*mut c_void);
use crate::pg::server::ExecDropSingleTupleTableSlot;
unsafe extern "C" {
    static sift_on_corruption: c_int;
    #[cfg(feature = "testing")]
    static mut sift_link_reused: u64;
}
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_io_host_make;
use crate::pg::externs::FreeExecutorState;
use sift_pg_core::sys::runtime::spool::sift_spool_rewind;
pub(crate) unsafe fn sift_derived_v4_read_root_branches(
    index: *mut sift_abi::HostRel,
    root_blk: u32,
    generation: u64,
    out: *mut DerivedBranchEntry,
    n: c_int,
) {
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
pub(crate) struct SiftDerivedV4DirWriteArgs<'a0, 'a1> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) ledger: *const SiftDerivedLedger,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) generation: u64,
    pub(crate) guard: *mut c_void,
    pub(crate) blocks: &'a0 mut *mut u32,
    pub(crate) nblocks: &'a1 mut c_int,
    pub(crate) below: u32,
}
pub(crate) unsafe fn sift_derived_v4_dir_write(
    SiftDerivedV4DirWriteArgs {
        index,
        ledger,
        previous,
        generation,
        guard,
        blocks,
        nblocks,
        below,
    }: SiftDerivedV4DirWriteArgs<'_, '_>,
) -> u32 {
    unsafe {
        let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, guard.cast());
        let allow_lz4 = sift_host_colz_available(SIFT_CC_ALG_LZ4);
        let (mut root, mut reused) = (INVALID_BLOCK_NUMBER, 0u64);
        let led = &*ledger;
        let out_p = led.output.cast::<DerivedOutputPrefix>();
        if !out_p.is_null() && (*out_p).records.is_null() && led.n > 0 {
            let sort_ctx = (*out_p).sort;
            crate::pg_result(index, || {
                sift_rs_derived_v4_dir_write_stream(SiftRsDerivedV4DirWriteStreamArgs {
                    host: &host,
                    ledger,
                    stream_ctx: sort_ctx,
                    stream_next: sift_derived_bsort_next_try,
                    generation,
                    allow_lz4,
                    blocks_out: blocks,
                    nblocks_out: nblocks,
                    root_out: &mut root,
                })
            });
            return root;
        }
        let has_old = !previous.is_null() && (*previous).v4 && (*previous).nleaves > 0;
        let validate = below == INVALID_BLOCK_NUMBER
            && has_old
            && !led.input.is_null()
            && led.input == (*previous).input;
        let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
        let mut nroot: c_int = 0;
        if !out_p.is_null() {
            let recs = (*out_p).records;
            if !recs.is_null() {
                sift_spool_rewind(recs.cast());
            }
        }
        if validate {
            let mut count = [0i32; GRANULE_DIR_LEVELS];
            let mut offset = [0i32; GRANULE_DIR_LEVELS];
            let mut levels: c_int = 0;
            let mut npages: c_int = 0;
            derived_tree_shape_levels(
                V4_BRANCH_CAP as i32,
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
        crate::pg_result(index, || {
            sift_rs_derived_v4_dir_write_cow(SiftRsDerivedV4DirWriteCowArgs {
                host: &host,
                ledger: &*ledger,
                previous: previous,
                cur_ctx: ledger.cast_mut().cast(),
                cur_get: sift_derived_rec_get_try,
                prev_ctx: previous.cast_mut().cast(),
                prev_get: if previous.is_null() {
                    None
                } else {
                    Some(sift_derived_rec_get_try)
                },
                validate_only: validate,
                root_branches: root_branches,
                nroot_branches: nroot,
                generation: generation,
                below: below,
                allow_lz4: allow_lz4,
                blocks_out: blocks,
                nblocks_out: nblocks,
                reused_out: &mut reused,
                root_out: &mut root,
            })
        });
        sift_pg_base::guard::free_opt(root_branches);
        #[cfg(feature = "testing")]
        {
            sift_link_reused += reused;
        }
        root
    }
}
pub unsafe extern "C" fn sift_derived_quarantine_guard(
    index: *mut sift_abi::HostRel,
    fn_cb: SiftSubxactFn,
    arg: *mut c_void,
    run_cx: *mut sift_abi::HostMemCtx,
    what: *const c_char,
) -> bool {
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
pub unsafe extern "C" fn sift_derived_predicate_end(p: *mut SiftDerivedPredicateC) {
    unsafe {
        if !(*p).estate.is_null() {
            ExecDropSingleTupleTableSlot((*p).slot.cast());
            FreeExecutorState((*p).estate);
        }
    }
}
