//! PG host of `sift_f1_col::merge_plan` view overlays/chains.

pub mod dispatch;
pub mod driver;
pub mod exec;
pub mod hooks;
pub mod orch;
pub mod out;
pub mod step;
use core::ffi::c_int;

use sift_f1_col::merge_plan::{ViewSegs, key_chain, mark_key_overlap, mark_overlays};

use crate::bm25::SiftSegEntry;
use crate::maint::pick::SbSpansC;
use crate::maint::sift_rs_maint_is_partition;

/// # Safety
/// `imm`, `units`, `spans`, `over` must each hold `n` entries.
pub(crate) unsafe fn sift_rs_col_view_overlays(
    imm: *const SiftSegEntry,
    units: *const u32,
    spans: *const SbSpansC,
    n: c_int,
    over: *mut bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = n.max(0) as usize;
        if n == 0 {
            return;
        }
        let (imm, units, spans, over) = (
            core::slice::from_raw_parts(imm, n),
            core::slice::from_raw_parts(units, n),
            core::slice::from_raw_parts(spans, n),
            core::slice::from_raw_parts_mut(over, n),
        );
        let docs: Vec<u64> = imm.iter().map(|e| e.ndocs).collect();
        let generation: Vec<u64> = imm.iter().map(|e| e.seg_gen).collect();
        let by_tid: Vec<bool> = spans.iter().map(|s| s.by_tid).collect();
        let spans: Vec<Vec<(u32, u32)>> = spans
            .iter()
            .map(|s| {
                let r = crate::guard::opt_slice(s.r, s.n as usize);
                r.iter().map(|s| (s.lo, s.hi)).collect()
            })
            .collect();
        let segs = ViewSegs {
            docs: &docs,
            generation: &generation,
            units,
            spans: &spans,
            by_tid: &by_tid,
        };
        mark_overlays(&segs, over);
    }
}

/// # Safety
/// `lo`, `hi` must each hold `n` entries.
unsafe fn key_ranges(lo: *const i64, hi: *const i64, n: usize) -> Vec<(i64, i64)> {
    // SAFETY: caller contract.
    let (lo, hi) = unsafe {
        (
            crate::guard::opt_slice(lo, n),
            crate::guard::opt_slice(hi, n),
        )
    };
    lo.iter().copied().zip(hi.iter().copied()).collect()
}

/// # Safety
/// `imm`, `lo`, `hi`, `over`, `key_over` must each hold `n` entries.
pub(crate) unsafe fn sift_rs_col_view_key_overlap(
    imm: *const SiftSegEntry,
    lo: *const i64,
    hi: *const i64,
    n: c_int,
    after_build: bool,
    over: *mut bool,
    key_over: *mut bool,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = n.max(0) as usize;
        if n == 0 {
            return 0;
        }
        let (keys, over, key_over) = (
            key_ranges(lo, hi, n),
            core::slice::from_raw_parts_mut(over, n),
            core::slice::from_raw_parts_mut(key_over, n),
        );
        let partition: Vec<bool> = (0..n)
            .map(|i| sift_rs_maint_is_partition(imm.add(i)))
            .collect();
        mark_key_overlap(&keys, &partition, after_build, over, key_over) as c_int
    }
}

/// # Safety
/// `lo`, `hi` must each hold `n` entries and `runs` be valid.
pub(crate) unsafe fn sift_rs_col_key_chain(
    lo: *const i64,
    hi: *const i64,
    n: c_int,
    runs: &mut bool,
) -> bool {
    // SAFETY: `lo` and `hi` hold `n` entries.
    let keys = unsafe { key_ranges(lo, hi, n.max(0) as usize) };
    let (chained, same_key) = key_chain(&keys);
    *runs = same_key;
    chained
}
