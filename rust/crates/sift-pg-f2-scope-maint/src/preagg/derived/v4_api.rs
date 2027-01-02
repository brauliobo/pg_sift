use crate::f2::preagg::pdl::derived_run::read_or_skip;
use crate::host::UncommittedGuard;
use crate::preagg::derived::abi::{RecordSort, SiftDerivedLedger};
use crate::preagg::derived::io::{sift_rs_derived_v4_dir_write_cow, sift_rs_derived_v4_dir_write_stream};
use crate::preagg::derived::pages::DirPages;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::colz;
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
pub(crate) fn sift_derived_v4_dir_write(
    index: &sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    generation: u64,
    guard: &mut UncommittedGuard,
    blocks: &mut *mut u32,
    nblocks: &mut c_int,
    below: u32,
) -> u32 {
    unsafe {
        let mut pages = DirPages::writing(index, guard);
        let allow_lz4 = colz::available(SIFT_CC_ALG_LZ4);
        let (mut root, mut reused) = (INVALID_BLOCK_NUMBER, 0u64);
        if let Some(sort) = ledger.output.sort.filter(|_| ledger.n > 0).map(RecordSort::raw) {
            crate::pg_result(index.as_ptr(), || {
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
        crate::pg_result(index.as_ptr(), || {
            sift_rs_derived_v4_dir_write_cow(
                &mut pages,
                ledger,
                previous,
                validate,
                generation,
                below,
                allow_lz4,
                blocks,
                nblocks,
                &mut reused,
                &mut root,
            )
        });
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
