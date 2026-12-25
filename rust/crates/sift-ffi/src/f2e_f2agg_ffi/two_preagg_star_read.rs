//! C-ABI FFI cutover for `src/col/f2/agg/two_preagg_star_read.c` (`col/f2/agg/two_preagg_int.h`):
//! - `two_preagg_star_read_spec`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_two_star_in_values, sift_f2e_pg_two_star_read_view,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::c_host::sift_host_hash_bytes_ext;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValue};
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_INT64, SIFT_PREAGG_MAX_DIMS,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_soa::sift_agg_preagg_apply_pred_bound;
use sift_abi::SiftErrBuf;
use sift_abi::col::SIFT_COLOP_IN;

/// C-ABI mirror of `SiftPreaggDimBound` (`src/col/f2/preagg/v2_soa.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDimBound {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub require_nonnull: bool,
    pub require_null: bool,
    pub nspans: u16,
    pub span_lo: *const i64,
    pub span_hi: *const i64,
}

/// C-ABI mirror of `SiftPreaggReadSpec` (`src/col/f2/preagg/v2_soa.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggReadSpec {
    pub dim_mask: u16,
    pub meas_mask: u16,
    pub dist_mask: u64,
    pub sketch_mask: u16,
    pub need_bins: bool,
    pub need_fact: bool,
    pub soa_only: bool,
    pub bound_mask: u16,
    pub dim_bound: [CSiftPreaggDimBound; SIFT_PREAGG_MAX_DIMS],
    pub max_stored_work: f64,
    pub cell_work: f64,
    pub budget_exceeded: *mut bool,
    pub slice_wlen: *mut u64,
    pub budget_work: *mut f64,
    pub budget_all_blocks: *mut bool,
}

/// Extracted view of the `TwoPreaggCtx` fields needed by `two_preagg_star_read_spec`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoStarReadView {
    pub pred: *const SiftColPred,
    pub npred: c_int,
    pub pred_dim: *const c_int,
    pub dict: *const CSiftKeyDict,
}

const _: () = {
    assert!(size_of::<CSiftPreaggDimBound>() == 48);
};

unsafe fn spec_key(cd: &CSiftPreaggCubeDesc, spec: &CSiftPreaggReadSpec) -> u64 {
    let mut h = u64::from(spec.bound_mask);
    for d in 0..usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if (spec.bound_mask & (1u16 << d)) == 0 {
            continue;
        }
        let b = &spec.dim_bound[d];
        let head: [i64; 7] = [
            i64::from(b.has_lo),
            b.lo,
            i64::from(b.has_hi),
            b.hi,
            i64::from(b.require_nonnull),
            i64::from(b.require_null),
            i64::from(b.nspans),
        ];
        // SAFETY: `head` is 56 readable bytes.
        h = unsafe {
            sift_host_hash_bytes_ext(head.as_ptr().cast::<u8>(), size_of::<[i64; 7]>(), h)
        };
        if b.nspans > 0 && !b.span_lo.is_null() {
            // SAFETY: `b.span_lo` holds `b.nspans` `i64`s.
            h = unsafe {
                sift_host_hash_bytes_ext(
                    b.span_lo.cast::<u8>(),
                    usize::from(b.nspans) * size_of::<i64>(),
                    h,
                )
            };
        }
    }
    h | 1
}

/// Builds a bounded `SiftPreaggReadSpec` from star fact predicates (`two_preagg_star_read_spec`).
///
/// # Safety
/// `ctx`, `o`, `cd`, `spec`, and `key` must be valid pointers.
pub(crate) unsafe fn two_preagg_star_read_spec(
    ctx: *mut c_void,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    spec: *mut CSiftPreaggReadSpec,
    key: *mut u64,
) -> *const CSiftPreaggReadSpec {
    // SAFETY: `key` is valid.
    unsafe { *key = 0 };
    if ctx.is_null() || o.is_null() || cd.is_null() || spec.is_null() {
        return ptr::null();
    }
    // SAFETY: `o` is non-null.
    if unsafe { (*o).rows_pass } {
        return ptr::null();
    }
    let mut sv = CTwoStarReadView {
        pred: ptr::null(),
        npred: 0,
        pred_dim: ptr::null(),
        dict: ptr::null(),
    };
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_two_star_read_view(ctx, &mut sv) };
    // SAFETY: zeroes `spec`.
    unsafe { ptr::write_bytes(spec, 0, 1) };
    // SAFETY: `cd` and `spec` are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `spec` is valid.
    let spr = unsafe { &mut *spec };

    if sv.npred > 0 && !sv.pred.is_null() && !sv.pred_dim.is_null() {
        // SAFETY: `sv.pred` holds `sv.npred` entries.
        let preds = unsafe { slice::from_raw_parts(sv.pred, sv.npred as usize) };
        for (k, p) in preds.iter().enumerate() {
            // SAFETY: `k < sv.npred` within `sv.pred_dim`.
            let d = unsafe { *sv.pred_dim.add(k) };
            if d < 0 {
                continue;
            }
            // SAFETY: applies predicate bound to `spec`.
            unsafe { sift_agg_preagg_apply_pred_bound(cd, sv.dict, d, p, spec) };
            let du = d as usize;
            let b = &mut spr.dim_bound[du];
            if p.op == SIFT_COLOP_IN
                && cdr.dim_kind[du] == SIFT_PDIM_INT64
                && b.nspans == 0
                && p.nvals > 1
                && p.nvals <= c_int::from(u16::MAX)
            {
                let mut nsp = 0u16;
                // SAFETY: PG_TRY-guarded C helper caches sorted unique IN values in `ctx->validation_mem`.
                let vals = unsafe {
                    sift_f2e_pg_two_star_in_values(
                        ctx,
                        k as c_int,
                        p.vals,
                        p.nvals,
                        &mut nsp,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                };
                if !vals.is_null() {
                    b.nspans = nsp;
                    b.span_lo = vals;
                    b.span_hi = vals;
                }
            }
        }
    }
    if spr.bound_mask == 0 {
        return ptr::null();
    }
    spr.dim_mask = u16::MAX;
    spr.meas_mask = u16::MAX;
    spr.sketch_mask = u16::MAX;
    spr.dist_mask = u64::MAX;
    spr.need_bins = true;
    spr.need_fact = true;
    // SAFETY: hashes `spec` bounds.
    unsafe { *key = spec_key(cdr, spr) };
    spec
}
