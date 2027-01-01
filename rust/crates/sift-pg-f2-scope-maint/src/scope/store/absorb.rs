use super::host_palloc;
use super::slot_abi::SiftScopeRowsFullC;
use crate::abi::consts::SIFT_CDCOL_IS_NULL;
use crate::f2::consts::{SIFT_SMETA_CODED_MEM, SIFT_SMETA_DUAL_EXCL};
use crate::f2::scope::common::SIFT_F2S_VIEW_TAKEN;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::structs::CScopeSlot;
use core::mem::size_of;
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_absorb_live_row: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub use sift_f2_scope_store::store_absorb_wire_types::{CSiftScopeAbsorbedCell, CSiftScopeRowHit};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRowHits {
    pub v: *mut CSiftScopeRowHit,
    pub n: u32,
    pub cap: u32,
}
const _: () = assert!(size_of::<CSiftScopeRowHits>() == 16);
use super::absorb_delta_rt::{sift_f2b_hook_patch_counted_info, sift_f2b_hook_patch_counted_meas_ptrs};
use super::absorb_rt::{absorbed_rows, sift_f2b_hook_view_counts_cells};
/* ---- 1. absorb.c ---- */
pub(crate) fn sift_f2s_absorbs(smeta_flags: u32) -> bool {
    (smeta_flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_CODED_MEM)) == 0
}
pub(crate) use super::absorb_rt::sift_f2b_hook_absorb_run as sift_rs_f2b_absorb;
pub(crate) use super::absorb_rt::sift_f2b_hook_moved_run as sift_rs_f2b_moved;
pub(crate) unsafe fn sift_f2s_view_counts_cells(p: &crate::scope::store::structs::CScopeParts, s: &CScopeSlot) -> bool {
    unsafe { sift_f2b_hook_view_counts_cells(p, s) }
}
pub(crate) unsafe fn sift_f2s_without_absorbed(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    rows: &mut [u16],
) -> u32 {
    unsafe {
        super::Phase::WithoutAbsorbed.visit();
        let mut w = 0;
        let mut a_rest = absorbed_rows(p, s, g);
        for i in 0..rows.len() {
            let r = rows[i];
            let skip = a_rest.iter().take_while(|&&v| v < r).count();
            a_rest = &a_rest[skip..];
            if a_rest.first() != Some(&r) {
                rows[w] = r;
                w += 1;
            }
        }
        w as u32
    }
}
#[inline]
fn has_u16(rows: &[u16], target: u32) -> bool {
    u16::try_from(target).is_ok_and(|row| rows.binary_search(&row).is_ok())
}
pub(crate) unsafe fn sift_rs_f2b_exclude_absorbed(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    at: Option<&[u16]>,
    n: u32,
    r: &mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::Phase::ExcludeAbsorbed.visit();
        let a = absorbed_rows(p, s, g);
        let taken = p.view.get() == SIFT_F2S_VIEW_TAKEN;
        if a.is_empty() && !taken {
            return Ok(());
        }
        let read = |source| {
            let mut count = 0;
            let rows = crate::f2::cube::absorbed::sift_scope_absorbed_rows(source, s.part_gen, g, &mut count);
            opt_slice(rows, count as usize)
        };
        let (t, m) = if taken { (read(p.absorbed.cast()), read(p.moved.get().cast())) } else { (&[][..], &[][..]) };
        if r.excluded.is_null() {
            r.excluded = host_palloc((n as usize).max(1), true)?;
        }
        let ex = r.excluded.cast_mut();
        let at = at.unwrap_or_default();
        for (i, excluded) in opt_slice_mut(ex, n as usize).iter_mut().enumerate() {
            let row = at.get(i).copied().map_or(i as u32, u32::from);
            if has_u16(a, row) || (taken && !has_u16(t, row) && !has_u16(m, row)) {
                *excluded = 1;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_absorbed_count(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
) -> u32 {
    unsafe { absorbed_rows(p, s, g).len() as u32 }
}
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_absorbed_verify_run as sift_rs_f2b_absorbed_verify;
/* ---- 2. absorb_delta.c ---- */
pub(crate) unsafe fn sift_f2s_patch_counted(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    at: Option<&[u16]>,
    n: u32,
    meas_mask: CSiftMeasMask,
    r: &mut SiftScopeRowsFullC,
) {
    unsafe {
        let mut base_meas = 0i32;
        let mut nc = 0u32;
        let mut cells_ptr = ptr::null();
        sift_f2b_hook_patch_counted_info(p, s, g, &mut base_meas, &mut nc, &mut cells_ptr);
        if nc == 0 {
            return;
        }
        let cells = opt_slice(cells_ptr, nc as usize);
        for m in 0..base_meas {
            if !meas_mask.test(m as u32) {
                continue;
            }
            let mut att = 0i16;
            let mut meas_ptr = ptr::null_mut();
            let mut null_ptr = ptr::null_mut();
            sift_f2b_hook_patch_counted_meas_ptrs(p, r, m, &mut att, &mut meas_ptr, &mut null_ptr);
            if meas_ptr.is_null() {
                continue;
            }

            let nulls = opt_slice_mut(null_ptr, n as usize);
            let measures = opt_slice_mut(meas_ptr, n as usize);
            let mut i = 0u32;
            for c in cells {
                if c.attnum != att {
                    continue;
                }
                if let Some(sl) = at {
                    let skip = sl[i as usize..].iter().take_while(|&&v| v < c.row).count();
                    i += skip as u32;
                } else {
                    i = u32::from(c.row);
                }
                if i >= n {
                    continue;
                }
                if at.is_some_and(|rows| rows[i as usize] != c.row) {
                    continue;
                }
                nulls[i as usize] = u8::from((c.flags & SIFT_CDCOL_IS_NULL) != 0);
                measures[i as usize] = c.val;
            }
        }
    }
}
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_absorb_deltas_run as sift_rs_f2b_absorb_deltas;
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_plan_deltas_unread_run as sift_rs_f2b_plan_deltas_unread;
