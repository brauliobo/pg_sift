//! C-ABI FFI cutover for `src/col/f2/agg/preagg_source_preds.c` (`col/f2/agg/preagg_source.h`):
//! - `sift_preagg_cube_covers_preds`
//! - `sift_preagg_plan_layout_preds_ok` (control-flow-inverted when `cube_ok` is present)

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_f2e_pg_bms_is_member;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use crate::f2e_f2agg_ffi::preagg_elem::preds::sift_agg_preagg_pred_on_dim;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS,
};
use crate::f2e_f2agg_ffi::pred::CSiftPredSet;
use sift_abi::format::SIFT_PCUBE_KIND;

pub use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;

/// C-ABI mirror of `SiftPreaggBindLayout` (`src/col/f2/agg/preagg_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggBindLayout {
    pub ncubes: c_int,
    pub cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
}

/// C-ABI mirror of `SiftPreaggPlanPredQuery` (`src/col/f2/agg/preagg_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPlanPredQuery {
    pub layout: *const CSiftPreaggBindLayout,
    pub offer: *const CSiftF2GranOffer,
    pub schema: *const SiftColSchema,
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub implied: *const c_void,
    pub psets: *mut CSiftPredSet,
    pub want_kind: c_int,
    pub reject_all_uncovered_without_zones: bool,
    pub cube_ok: Option<unsafe extern "C" fn(*const CSiftPreaggCubeDesc, *mut c_void) -> bool>,
    pub cube_arg: *mut c_void,
}

/// Checks whether cube `cd` (plus offer zones/decided flags) covers `preds[0..npred]`
/// (`sift_preagg_cube_covers_preds`).
///
/// # Safety
/// `cd` and either `o` or `schema` must be valid; `preds` holds `npred` entries.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_cube_covers_preds(
    cd: *const CSiftPreaggCubeDesc,
    o: *const CSiftF2GranOffer,
    schema: *const SiftColSchema,
    preds: *const SiftColPred,
    npred: c_int,
    implied: *const c_void,
    psets: *mut CSiftPredSet,
    uncovered_out: *mut c_int,
    decided_ok_out: *mut bool,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    let sc = if !o.is_null() {
        // SAFETY: `o` is non-null.
        unsafe { (*o).schema }
    } else {
        schema
    };
    if sc.is_null() {
        return false;
    }
    // SAFETY: `sc` is non-null.
    let cols = unsafe { (*sc).cols }.cast::<SiftColDef>();
    let ps = if npred <= 0 || preds.is_null() {
        &[][..]
    } else {
        // SAFETY: `preds` holds `npred` entries.
        unsafe { slice::from_raw_parts(preds, npred as usize) }
    };

    let mut uncovered = 0i32;
    let mut decided_ok = true;
    let ndims = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);

    for (k, p) in ps.iter().enumerate() {
        let phys = if !o.is_null() {
            // SAFETY: `o` is non-null.
            unsafe { (*o).offer_leaf(p.col) }
        } else {
            p.col
        };
        // SAFETY: `p.col` indexes `cols`.
        let d = unsafe { cols.add(p.col as usize) };
        // SAFETY: non-throwing bitmapset check.
        let mut in_cube = unsafe { sift_f2e_pg_bms_is_member(k as c_int, implied) };
        for dim in 0..ndims {
            if in_cube {
                break;
            }
            if c_int::from(cdr.dim_leaf[dim]) == phys {
                // SAFETY: `d` and `p` are valid.
                if unsafe { sift_agg_preagg_pred_on_dim(d, p, u32::from(cdr.dim_kind[dim])) } {
                    in_cube = true;
                }
            }
        }
        if in_cube {
            continue;
        }
        uncovered += 1;
        if !o.is_null() {
            // SAFETY: `o` is non-null.
            let or = unsafe { &*o };
            if or.preds == preds && (k as c_int) < or.npreds {
                if !or.decided.is_null() {
                    // SAFETY: `k < or.npreds` within `or.decided`.
                    if unsafe { *or.decided.add(k) } {
                        continue;
                    }
                }
                if !or.gd.is_null() {
                    if !or.zones.is_null() {
                        let zexc = if or.exceptions.is_null() {
                            false
                        } else {
                            // SAFETY: `k < or.npreds` within `or.exceptions`.
                            unsafe { *or.exceptions.add(k) }
                        };
                        let pset = if !psets.is_null() {
                            // SAFETY: `k < npred` within `psets`.
                            unsafe { psets.add(k) }.cast::<c_void>()
                        } else if !or.psets.is_null() {
                            // SAFETY: `k < or.npreds` within `or.psets`.
                            unsafe { or.psets.cast::<CSiftPredSet>().add(k) }.cast::<c_void>()
                        } else {
                            ptr::null_mut()
                        };
                        // SAFETY: `k < or.npreds` within `or.zones`.
                        let z = unsafe { *or.zones.add(k) };
                        if z.is_null() {
                            decided_ok = false;
                        } else {
                            // SAFETY: non-throwing accessor for `or.gd->nrows`.
                            let nrows = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) };
                            // SAFETY: calls Rust `sift_f2_zone_verdict`.
                            let v = unsafe {
                                sift_f2_zone_verdict(
                                    d,
                                    p,
                                    z.cast::<SiftZone>(),
                                    nrows,
                                    zexc,
                                    pset.cast(),
                                )
                            };
                            if v != ZoneVerdict::ZAll {
                                decided_ok = false;
                            }
                        }
                    }
                    continue;
                }
            } else if !or.gd.is_null() {
                continue;
            }
        }
        decided_ok = false;
    }

    if !uncovered_out.is_null() {
        // SAFETY: `uncovered_out` is valid.
        unsafe { *uncovered_out = uncovered };
    }
    if !decided_ok_out.is_null() {
        // SAFETY: `decided_ok_out` is valid.
        unsafe { *decided_ok_out = decided_ok };
    }
    uncovered == 0 || (!o.is_null() && decided_ok)
}

/// Evaluates whether cube `c` of `q.layout` satisfies `q` (called by C trampoline
/// `sift_preagg_plan_layout_preds_ok` which invokes optional `q.cube_ok` in C first so no C
/// callback ever runs across Rust frames).
///
/// # Safety
/// `q` must be valid with `0 <= c < q.layout.ncubes`.
pub(crate) unsafe fn sift_rs_preagg_layout_cube_preds_ok(
    q: *const CSiftPreaggPlanPredQuery,
    c: c_int,
) -> bool {
    if q.is_null() || c < 0 {
        return false;
    }
    // SAFETY: `q` is non-null.
    let qr = unsafe { &*q };
    if qr.layout.is_null() {
        return false;
    }
    // SAFETY: `qr.layout` is valid.
    let layout = unsafe { &*qr.layout };
    if c >= layout.ncubes || (c as usize) >= SIFT_PREAGG_MAX_CUBES {
        return false;
    }
    let cd = &layout.cube[c as usize];
    if qr.want_kind >= 0 && (cd.flags & SIFT_PCUBE_KIND) != (qr.want_kind as u8) {
        return false;
    }
    let o = qr.offer;
    let all_pass = if qr.npred == 0 {
        true
    } else if !o.is_null() {
        // SAFETY: `o` is non-null.
        unsafe { (*o).rows_pass }
    } else {
        false
    };
    if all_pass {
        return true;
    }
    let have_decided = if o.is_null() {
        false
    } else {
        // SAFETY: `o` is non-null.
        unsafe { !(*o).decided.is_null() && (*o).npreds == qr.npred }
    };
    let have_zones = if o.is_null() || have_decided {
        false
    } else {
        // SAFETY: `o` is non-null.
        unsafe {
            !(*o).zones.is_null()
                && (*o).preds == qr.preds
                && (*o).npreds == qr.npred
                && !(*o).gd.is_null()
        }
    };
    let mut uncovered = 0i32;
    let mut decided_ok = true;
    // SAFETY: delegates to `sift_preagg_cube_covers_preds`.
    if unsafe {
        sift_preagg_cube_covers_preds(
            cd,
            o,
            qr.schema,
            qr.preds,
            qr.npred,
            qr.implied,
            qr.psets,
            &mut uncovered,
            &mut decided_ok,
        )
    } {
        if qr.reject_all_uncovered_without_zones
            && !have_decided
            && !have_zones
            && uncovered == qr.npred
        {
            return false;
        }
        return true;
    }
    false
}
