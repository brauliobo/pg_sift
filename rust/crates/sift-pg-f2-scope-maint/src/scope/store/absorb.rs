use super::host_palloc;
use crate::abi::consts::SIFT_CDCOL_IS_NULL;
use crate::f2::consts::{SIFT_SMETA_CODED_MEM, SIFT_SMETA_DUAL_EXCL};
use crate::f2::scope::common::{SIFT_F2S_VIEW_NEW, SIFT_F2S_VIEW_TAKEN};
use crate::scope::store::over::core::CSiftMeasMask;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_absorb_live_row: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
pub use sift_f2_scope_store::store_absorb_wire_types::{CSiftScopeAbsorbedCell, CSiftScopeRowHit};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRowHits {
    pub v: *mut CSiftScopeRowHit,
    pub n: u32,
    pub cap: u32,
}
const _: () = assert!(size_of::<CSiftScopeRowHits>() == 16);
use super::absorb_delta_rt::{
    sift_f2b_hook_patch_counted_info, sift_f2b_hook_patch_counted_meas_ptrs,
};
use super::absorb_rt::{
    sift_f2b_hook_absorbed_rows_get, sift_f2b_hook_exclude_absorbed_info,
    sift_f2b_hook_rows_set_excluded, sift_f2b_hook_view_counts_cells,
    sift_f2b_hook_view_source_init,
};
/* ---- 1. absorb.c ---- */
pub(crate) fn sift_f2s_absorbs(smeta_flags: u32) -> bool {
    (smeta_flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_CODED_MEM)) == 0
}
pub(crate) use super::absorb_rt::sift_f2b_hook_absorb_run as sift_rs_f2b_absorb;
pub(crate) use super::absorb_rt::sift_f2b_hook_moved_run as sift_rs_f2b_moved;
pub(crate) use super::absorb_rt::sift_f2b_hook_parts_meta_run as sift_rs_f2b_parts_meta;
pub(crate) unsafe fn sift_f2s_view_counts_cells(p: *const c_void, s: *const c_void) -> bool {
    unsafe { sift_f2b_hook_view_counts_cells(p, s.cast()) }
}
pub(crate) unsafe fn sift_rs_f2b_without_absorbed(
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
    rows: *mut u16,
    n: u32,
) -> u32 {
    unsafe {
        let mut na = 0u32;
        let a = sift_f2b_hook_absorbed_rows_get(&*p, s.cast(), g, &mut na);
        let a_sl = opt_slice(a, na as usize);
        let (mut w, mut a_rest) = (0usize, a_sl);
        let rows = opt_slice_mut(rows, n as usize);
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
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
    at: *const u16,
    n: u32,
    r: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut view = SIFT_F2S_VIEW_NEW;
        let (mut a, mut t, mut m) = (ptr::null(), ptr::null(), ptr::null());
        let (mut na, mut nt, mut nm) = (0u32, 0u32, 0u32);
        let mut ex = ptr::null_mut();
        sift_f2b_hook_exclude_absorbed_info(
            p,
            s,
            g,
            r.cast(),
            &mut view,
            &mut a,
            &mut na,
            &mut t,
            &mut nt,
            &mut m,
            &mut nm,
            &mut ex,
        );
        if na == 0 && view != SIFT_F2S_VIEW_TAKEN {
            return Ok(());
        }
        if ex.is_null() {
            ex = host_palloc((n as usize).max(1), true)? as *mut u8;
            sift_f2b_hook_rows_set_excluded(r.cast(), ex);
        }
        let at = opt_slice(at, n as usize);
        let a = opt_slice(a, na as usize);
        let t = opt_slice(t, nt as usize);
        let m = opt_slice(m, nm as usize);
        for (i, excluded) in opt_slice_mut(ex, n as usize).iter_mut().enumerate() {
            let row = at.get(i).copied().map_or(i as u32, u32::from);
            if has_u16(a, row)
                || (view == SIFT_F2S_VIEW_TAKEN && !has_u16(t, row) && !has_u16(m, row))
            {
                *excluded = 1;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_view_source(
    p: *mut crate::scope::store::structs::CScopeParts,
    view: i32,
    out: *mut c_void,
) {
    unsafe { sift_f2b_hook_view_source_init(p, view, out.cast()) };
}
pub(crate) unsafe fn sift_f2s_absorbed_count(
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
) -> u32 {
    let mut n = 0u32;
    unsafe {
        let _ = sift_f2b_hook_absorbed_rows_get(&*p, s.cast(), g, &mut n);
    }
    n
}
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_absorbed_verify_run as sift_rs_f2b_absorbed_verify;
/* ---- 2. absorb_delta.c ---- */
pub(crate) unsafe fn sift_rs_f2b_patch_counted(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    at: *const u16,
    n: u32,
    meas_mask: CSiftMeasMask,
    r: *mut c_void,
) {
    unsafe {
        let mut base_meas = 0i32;
        let mut nc = 0u32;
        let mut cells_ptr = ptr::null();
        sift_f2b_hook_patch_counted_info(
            p.cast(),
            s.cast(),
            g,
            &mut base_meas,
            &mut nc,
            &mut cells_ptr,
        );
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
            sift_f2b_hook_patch_counted_meas_ptrs(
                p.cast(),
                r.cast(),
                m,
                &mut att,
                &mut meas_ptr,
                &mut null_ptr,
            );
            if meas_ptr.is_null() {
                continue;
            }
            let at_sl = (!at.is_null()).then(|| opt_slice(at, n as usize));
            let nulls = opt_slice_mut(null_ptr, n as usize);
            let measures = opt_slice_mut(meas_ptr, n as usize);
            let mut i = 0u32;
            for c in cells {
                if c.attnum != att {
                    continue;
                }
                if let Some(sl) = at_sl {
                    let skip = sl[i as usize..].iter().take_while(|&&v| v < c.row).count();
                    i += skip as u32;
                } else {
                    i = u32::from(c.row);
                }
                if i >= n {
                    continue;
                }
                if at_sl.is_some_and(|rows| rows[i as usize] != c.row) {
                    continue;
                }
                nulls[i as usize] = u8::from((c.flags & SIFT_CDCOL_IS_NULL) != 0);
                measures[i as usize] = c.val;
            }
        }
    }
}
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_absorb_deltas_run as sift_rs_f2b_absorb_deltas;
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_diff_deltas_run as sift_rs_f2b_diff_deltas;
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_gran_counted_run as sift_rs_f2b_gran_counted;
pub(crate) use super::absorb_delta_rt::sift_f2b_hook_plan_deltas_unread_run as sift_rs_f2b_plan_deltas_unread;
