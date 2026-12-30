pub(crate) use crate::leaf::ops::sift_f2e_pg_unit_zones_run;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
pub use sift_pg_agg_exec::shared::f2::scan_unit_zones::CSiftUnitZone;
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_f2_storage::consts::SIFT_CDCOL_KEY_ABSENT;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
pub(crate) unsafe fn sift_rs_unit_zone_from_granule(
    z: *const SiftZone,
    rows: u32,
    exc: bool,
) -> CSiftUnitZone {
    unit_zone(unsafe { z.as_ref() }, rows, exc)
}
fn unit_zone(zone: Option<&SiftZone>, rows: u32, exc: bool) -> CSiftUnitZone {
    let nnull = zone.map_or(0, |z| z.nnull.min(rows));
    let exact = !exc
        && zone.is_some_and(|z| z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT) == 0 || nnull == rows);
    let values = zone.filter(|_| exact && nnull < rows);
    CSiftUnitZone {
        min: values.map_or(0, |z| z.min_bits as i64),
        max: values.map_or(0, |z| z.max_bits as i64),
        rows,
        nnull,
        loose: 0,
        lmin: 0,
        lmax: 0,
        exact,
        vals: values.is_some(),
    }
}
pub(crate) unsafe fn sift_rs_unit_zone_apply_patch(u: *mut CSiftUnitZone, flags: u8, val_i: i64) {
    if let Some(zone) = unsafe { u.as_mut() } {
        apply_patch(zone, flags, val_i);
    }
}
fn apply_patch(ur: &mut CSiftUnitZone, flags: u8, val_i: i64) {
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
pub unsafe extern "C" fn sift_agg_scan_zones(
    s: *mut sift_abi::handles::SiftAggScan,
    plan: *const sift_pg_agg_exec::abi::par::CSiftParPlan,
    attno: i16,
    out: *mut sift_pg_agg_exec::shared::f2::scan_unit_zones::CSiftUnitZone,
) -> bool {
    if s.is_null() || plan.is_null() || out.is_null() {
        return false;
    }
    unsafe {
        sift_pg_base::pg::frame::global::result_out(false, |valid| {
            *valid = sift_f2e_pg_unit_zones_run(s.cast(), plan.cast(), attno, out)?;
            Ok(())
        })
    }
}
