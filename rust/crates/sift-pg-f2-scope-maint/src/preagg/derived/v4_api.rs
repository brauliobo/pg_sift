use crate::f2::preagg::pdl::derived_run::{read_or_skip, sift_derived_read_root_branches_raw};
use crate::host::{UncommittedGuard, host_alloc_bytes};
use crate::preagg::derived::abi::{DerivedBranchEntry, RecordSort, SiftDerivedLedger};
use crate::preagg::derived::io::{sift_rs_derived_v4_dir_write_cow, sift_rs_derived_v4_dir_write_stream};
use crate::preagg::derived::pages::DirPages;
use crate::preagg::derived_ledger_api::dir::dir_levels;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::colz;
const DERIVED_DIR_V4_MAGIC: u32 = 0x5047_4434;
const DERIVED_ROOT_V4_SIZE: usize = 112;
use crate::f2::consts::V4_BRANCH_CAP;
/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPredicateC {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::PgExprContext,
    pub qual: *mut sift_pg_sys::pg::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub attrs: *mut sift_abi::PgBitmapset,
}
type SiftSubxactFn = unsafe extern "C" fn(*mut c_void);
use crate::pg::server::ExecDropSingleTupleTableSlot;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_link_reused: u64;
}
use crate::pg::externs::FreeExecutorState;
pub(crate) unsafe fn sift_derived_v4_read_root_branches(
    index: Option<&sift_abi::HostRel>,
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
pub(crate) unsafe fn sift_derived_v4_dir_write(
    index: *mut sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    generation: u64,
    guard: &mut UncommittedGuard,
    blocks: &mut *mut u32,
    nblocks: &mut c_int,
    below: u32,
) -> u32 {
    unsafe {
        let mut pages = DirPages::writing(&*index, guard);
        let allow_lz4 = colz::available(SIFT_CC_ALG_LZ4);
        let (mut root, mut reused) = (INVALID_BLOCK_NUMBER, 0u64);
        if let Some(sort) = ledger.output.sort.filter(|_| ledger.n > 0).map(RecordSort::raw) {
            crate::pg_result(index, || {
                sift_rs_derived_v4_dir_write_stream(
                    &mut pages, ledger, sort, generation, allow_lz4, blocks, nblocks, &mut root,
                )
            });
            return root;
        }
        let prev_old = previous.filter(|prev| prev.v4 && !prev.leaf_ends.is_empty());
        let validate = below == INVALID_BLOCK_NUMBER
            && ledger.input.is_some()
            && prev_old.is_some_and(|prev| ledger.input == prev.input);
        let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
        let mut nroot: c_int = 0;
        if let Some(previous_ref) = prev_old.filter(|_| validate) {
            let (count, _, levels, _) = dir_levels(V4_BRANCH_CAP as i32, previous_ref.leaf_ends.count());
            if levels > 1 {
                nroot = count[(levels - 2) as usize];
                root_branches = host_alloc_bytes((nroot.max(1) as usize) * size_of::<DerivedBranchEntry>(), false)
                    .cast::<DerivedBranchEntry>();
                sift_derived_v4_read_root_branches(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    previous_ref.root_blk,
                    0,
                    root_branches,
                    nroot,
                );
            }
        }
        crate::pg_result(index, || {
            sift_rs_derived_v4_dir_write_cow(
                &mut pages,
                ledger,
                previous,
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
            )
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
        let what = sift_pg_base::guard::cstr_or_empty(what);
        let body = || {
            let _cx = sift_pg_base::pg::PgMcxtGuard::switch(run_cx);
            sift_pg_base::pg::pg_try_call(|| fn_cb(arg))
        };
        crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || read_or_skip(&*index, what, body))
    }
}
pub unsafe extern "C" fn sift_derived_predicate_end(p: *mut SiftDerivedPredicateC) {
    unsafe {
        let p = &*p;
        if !p.estate.is_null() {
            ExecDropSingleTupleTableSlot(p.slot.cast());
            FreeExecutorState(p.estate);
        }
    }
}
