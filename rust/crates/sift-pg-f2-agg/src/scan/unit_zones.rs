//! C-ABI FFI cutover for `src/col/f2/agg/unit_zones.c` (`col/f2/agg/scan_int.h`):
//! - `sift_agg_scan_zones` (per-unit zone computation with col_delta patch widening)

pub(crate) use crate::leaf::ops::sift_f2e_pg_unit_zones_run;
use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::f2::scan_unit_zones::CSiftUnitZone;

use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

use sift_abi::SiftErrBuf;
use sift_abi::agg::SIFT_CELL_INT;
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_f2_storage::consts::SIFT_CDCOL_KEY_ABSENT;

/// Builds a `SiftUnitZone` from a granule's `SiftZone` (`sift_rs_unit_zone_from_granule`).
///
/// # Safety
/// `z` may be null or a valid `SiftZone`.
pub(crate) unsafe fn sift_rs_unit_zone_from_granule(
    z: *const SiftZone,
    rows: u32,
    exc: bool,
) -> CSiftUnitZone {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nnull = if z.is_null() { 0 } else { (*z).nnull.min(rows) };
        let has_int_range = if z.is_null() {
            false
        } else {
            ((*z).flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
        };
        let exact = !z.is_null() && !exc && (has_int_range || nnull == rows);
        let vals = exact && nnull < rows;
        let (min, max) = if vals {
            ((*z).min_bits as i64, (*z).max_bits as i64)
        } else {
            (0, 0)
        };
        CSiftUnitZone {
            min,
            max,
            rows,
            nnull,
            loose: 0,
            lmin: 0,
            lmax: 0,
            exact,
            vals,
        }
    }
}

/// Widens a `SiftUnitZone` by one col_delta patch (`sift_rs_unit_zone_apply_patch`).
///
/// # Safety
/// `u` must be a valid writable `CSiftUnitZone` pointer.
pub(crate) unsafe fn sift_rs_unit_zone_apply_patch(u: *mut CSiftUnitZone, flags: u8, val_i: i64) {
    if u.is_null() {
        return;
    }
    // SAFETY: `u` is non-null.
    let ur = unsafe { &mut *u };
    if !ur.exact {
        return;
    }
    if (flags & SIFT_CDCOL_IS_NULL) != 0 {
        ur.nnull = (ur.nnull + 1).min(ur.rows.saturating_sub(ur.loose));
        return;
    }
    let kind = (flags >> 1) & 0x07;
    ur.exact = u32::from(kind) == SIFT_CELL_INT && (flags & SIFT_CDCOL_KEY_ABSENT) == 0;
    ur.lmin = if ur.loose > 0 {
        ur.lmin.min(val_i)
    } else {
        val_i
    };
    ur.lmax = if ur.loose > 0 {
        ur.lmax.max(val_i)
    } else {
        val_i
    };
    ur.loose = (ur.loose + 1).min(ur.rows);
    ur.nnull = ur.nnull.min(ur.rows.saturating_sub(ur.loose));
}

/// Computes `SiftUnitZone` per unit of a parallel plan (`sift_agg_scan_zones`).
///
/// # Safety
/// `s`, `plan`, and `out` must be valid pointers.
pub unsafe extern "C" fn sift_agg_scan_zones(
    s: *mut c_void,
    plan: *const sift_pg_agg_exec::abi::par::CSiftParPlan,
    attno: i16,
    out: *mut c_void,
) -> bool {
    if s.is_null() || plan.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: PG_TRY-guarded C driver pins parts and invokes `sift_rs_unit_zone_*`.
    unsafe {
        sift_f2e_pg_unit_zones_run(
            s,
            plan.cast(),
            attno,
            out.cast(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}
