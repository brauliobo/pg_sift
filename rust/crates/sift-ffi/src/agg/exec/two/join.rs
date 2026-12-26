//! Thin FFI bridges for `src/agg/two/exec_join.c` backed by `#![forbid(unsafe_code)]`
//! `sift_agg_two::cohort`.

use core::ffi::{c_char, c_int, c_void};
use core::slice;

use sift_agg_two::cohort::{
    ExplainRouteKey, build_pair_elem_map, dedup_explain_routes, format_two_io_memory,
    pair_elem_mask_equal, partition_arm_cohorts,
};

use crate::agg::exec::common::opt_slice;

/// C-ABI route key passed by `sift_two_explain_routes`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExplainRouteKey {
    pub eff_oid: u32,
    pub ord: u32,
    pub once: bool,
    pub has_router: bool,
    pub kept: u64,
    pub total: u64,
}

impl From<CExplainRouteKey> for ExplainRouteKey {
    #[inline]
    fn from(k: CExplainRouteKey) -> Self {
        Self {
            eff_oid: k.eff_oid,
            ord: k.ord,
            once: k.once,
            has_router: k.has_router,
            kept: k.kept,
            total: k.total,
        }
    }
}

/// Deduplicates scope routes and writes selected indices into `out_idx[..max_out]`.
///
/// # Safety
/// `keys[..n]` and `out_idx[..max_out]` must be valid.
pub(crate) unsafe fn sift_rs_two_dedup_routes(
    keys: *const CExplainRouteKey,
    n: c_int,
    analyze: bool,
    max_out: c_int,
    out_idx: *mut c_int,
) -> c_int {
    let nu = n.max(0) as usize;
    let mu = max_out.max(0) as usize;
    // SAFETY: caller guarantees `keys` covers `nu` elements.
    let rkeys: Vec<ExplainRouteKey> = unsafe { opt_slice(keys, nu) }
        .iter()
        .copied()
        .map(ExplainRouteKey::from)
        .collect();
    let sel = dedup_explain_routes(&rkeys, analyze, mu);
    if !out_idx.is_null() {
        // SAFETY: `out_idx` has room for `sel.len() <= mu` elements.
        let dst = unsafe { slice::from_raw_parts_mut(out_idx, sel.len()) };
        for (d, &idx) in dst.iter_mut().zip(&sel) {
            *d = idx as c_int;
        }
    }
    sel.len() as c_int
}

/// Formats `"I/O and Memory"` text into NUL-terminated `buf[..buf_len]`.
///
/// # Safety
/// `buf` must have `buf_len` writable bytes.
pub(crate) unsafe fn sift_rs_two_fmt_io_mem(
    peak_mem_bytes: u64,
    budget_mem_bytes: u64,
    spill_count: u64,
    spill_bytes: u64,
    spill_partitions: u64,
    buf: *mut c_char,
    buf_len: usize,
) {
    if buf.is_null() || buf_len == 0 {
        return;
    }
    let s = format_two_io_memory(
        peak_mem_bytes,
        budget_mem_bytes,
        spill_count,
        spill_bytes,
        spill_partitions,
    );
    let b = s.as_bytes();
    let n = b.len().min(buf_len - 1);
    // SAFETY: `buf` covers `buf_len` writable bytes.
    let dst = unsafe { slice::from_raw_parts_mut(buf, buf_len) };
    for (d, &ch) in dst.iter_mut().take(n).zip(b) {
        *d = ch as c_char;
    }
    dst[n] = 0;
}

type ArmsCompatFn = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool;

/// Partitions eligible arms into scan-compatible cohorts (`sift_two_partition_cohorts`).
///
/// # Safety
/// `order[..nord]`, `eligible[..narms]`, `cohort_of[..narms]`, `cohort_sz[..narms]` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_partition_arm_cohorts(
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const bool,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: *mut c_int,
    cohort_sz: *mut c_int,
    cb_ctx: *mut c_void,
    compat_fn: ArmsCompatFn,
) -> c_int {
    let no = nord.max(0) as usize;
    let na = narms.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (ord_s, elig_s, cof, csz) = unsafe {
        (
            opt_slice(order, no),
            opt_slice(eligible, na),
            slice::from_raw_parts_mut(cohort_of, na),
            slice::from_raw_parts_mut(cohort_sz, na),
        )
    };
    partition_arm_cohorts(
        ord_s,
        na,
        elig_s,
        has_pair,
        pair_a0,
        pair_a1,
        cof,
        csz,
        |rep, arm| {
            // SAFETY: invokes C `arms_scan_compatible` predicate.
            unsafe { compat_fn(cb_ctx, rep, arm) }
        },
    ) as c_int
}

/// Builds element-column leaf map `(map_out[..n0])` and checks all 5 pair masks (`pair_elem_mask_equal`).
///
/// # Safety
/// `leaves0[..n0]`, `leaves1[..n1]`, `map_out[..n0]`, `m0[..nmasks]`, `m1[..nmasks]` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_pair_elem_check(
    leaves0: *const c_int,
    n0: c_int,
    leaves1: *const c_int,
    n1: c_int,
    map_out: *mut c_int,
    identity_out: *mut bool,
    m0: *const u64,
    m1: *const u64,
    nmasks: c_int,
) -> bool {
    let n0u = n0.max(0) as usize;
    let n1u = n1.max(0) as usize;
    let nmu = nmasks.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (l0, l1, map, a, b) = unsafe {
        (
            opt_slice(leaves0, n0u),
            opt_slice(leaves1, n1u),
            slice::from_raw_parts_mut(map_out, n0u),
            opt_slice(m0, nmu),
            opt_slice(m1, nmu),
        )
    };
    let id = build_pair_elem_map(l0, l1, map);
    if !identity_out.is_null() {
        // SAFETY: `identity_out` is writable.
        unsafe { *identity_out = id };
    }
    for i in 0..nmu {
        if !pair_elem_mask_equal(a[i], b[i], map) {
            return false;
        }
    }
    true
}
