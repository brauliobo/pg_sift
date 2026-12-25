//! Direct C-ABI entrypoints for pre-aggregate excluded/pending/dead/unseen row sets
//! (replaces `src/col/f2/preagg/delta_rows.c`).

use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_host_pending_mask_visit;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_host_pending_rows;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_host_unseen_rows;
#[inline]
unsafe fn sift_dv_visible_rows(
    g: *const c_void,
    snap: *mut c_void,
    out: *mut u16,
    max: u16,
) -> u16 {
    unsafe { crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_visible_rows(g.cast(), snap, out, max) }
}
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::delta_rows::PREAGG_DEAD_MAX;

use super::preagg_api::abi::CColDeltaGranMap;
use super::preagg_overlay_ffi::{
    sift_preagg_excluded_cap, sift_preagg_mask_rows, sift_preagg_merge_excluded,
};

const SIFT_GVIS_HEAP: i32 = 0;
const SIFT_GVIS_PER_ROW: i32 = 2;
const SIFT_CD_ATT_TID_REMAP_BIT: u64 = 1;

#[repr(C)]
struct CF2GranOffer {
    rel: *mut c_void,
    part: *const c_void,
    _pad0: [u8; 16],
    g: u32,
    _pad1: u32,
    gd: *const CSiftGranuleDesc,
    dead: *const c_void,
    snap: *mut c_void,
    _pad2: [u8; 48],
    pend_hit: bool,
    _pad3: [u8; 7],
    patch: *const CColDeltaGranMap,
    _pad4: [u8; 8],
    px: *const c_void,
    vis: i32,
    _pad5: [u8; 20],
}
const _: () = assert!(size_of::<CF2GranOffer>() == 168);
const _: () = assert!(offset_of!(CF2GranOffer, g) == 32);
const _: () = assert!(offset_of!(CF2GranOffer, gd) == 40);
const _: () = assert!(offset_of!(CF2GranOffer, dead) == 48);
const _: () = assert!(offset_of!(CF2GranOffer, snap) == 56);
const _: () = assert!(offset_of!(CF2GranOffer, pend_hit) == 112);
const _: () = assert!(offset_of!(CF2GranOffer, patch) == 120);
const _: () = assert!(offset_of!(CF2GranOffer, px) == 136);
const _: () = assert!(offset_of!(CF2GranOffer, vis) == 144);

#[derive(Copy, Clone, Default)]
struct OfferRowInfo {
    has_gd: bool,
    has_px: bool,
    has_dead: bool,
    pend_hit: bool,
    gran_remaps: bool,
    is_per_row: bool,
    nrows: u16,
}

#[inline]
unsafe fn offer_info(o: *const c_void) -> OfferRowInfo {
    // SAFETY: `o` is a valid `SiftF2GranOffer`.
    unsafe {
        let offer = &*o.cast::<CF2GranOffer>();
        let gm = if offer.vis == SIFT_GVIS_HEAP {
            offer.patch
        } else {
            ptr::null()
        };
        OfferRowInfo {
            has_gd: !offer.gd.is_null(),
            has_px: !offer.px.is_null(),
            has_dead: !offer.dead.is_null(),
            pend_hit: offer.pend_hit,
            gran_remaps: !gm.is_null() && ((*gm).attnum_bloom & SIFT_CD_ATT_TID_REMAP_BIT) != 0,
            is_per_row: offer.vis == SIFT_GVIS_PER_ROW,
            nrows: if !offer.gd.is_null() {
                (*offer.gd).nrows
            } else {
                0
            },
        }
    }
}

/// Returns whether the offered granule has any pending delete row (`sift_preagg_has_pending_row`).
///
/// # Safety
/// `o` must be a valid `SiftF2GranOffer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_has_pending_row(o: *const c_void) -> bool {
    // SAFETY: `o` is valid.
    let info = unsafe { offer_info(o) };
    if !info.pend_hit && !(info.has_px && info.gran_remaps) {
        return false;
    }
    if !info.has_gd || !info.has_px {
        return true;
    }
    // SAFETY: `o` is valid; zero live `Drop` locals.
    unsafe { sift_preagg_host_pending_rows(o, ptr::null_mut(), 0) != 0 }
}

/// Populates bitmask `dead` with pending-delete rows (`sift_preagg_pending_mask`).
///
/// # Safety
/// `o` and `dead` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_pending_mask(o: *const c_void, dead: *mut u64) -> bool {
    let mut rows = [0u16; PREAGG_DEAD_MAX];
    // SAFETY: `o` is valid; zero live `Drop` locals.
    let n = unsafe { sift_preagg_host_pending_rows(o, rows.as_mut_ptr(), PREAGG_DEAD_MAX as u16) };
    // SAFETY: telemetry visit counter.
    unsafe { sift_preagg_host_pending_mask_visit() };
    if usize::from(n) > PREAGG_DEAD_MAX {
        return false;
    }
    // SAFETY: `rows[..n]` and `dead` are valid.
    unsafe { sift_preagg_mask_rows(rows.as_ptr(), c_int::from(n), dead) };
    true
}

/// Collects ascending dead rows (DV + pending deletes) into `dead` (`sift_preagg_dead_rows`).
///
/// # Safety
/// `o` and `dead[..PREAGG_DEAD_MAX]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dead_rows(o: *const c_void, dead: *mut u16) -> c_int {
    // SAFETY: `o` is valid.
    let info = unsafe { offer_info(o) };
    if !info.has_gd {
        return 0;
    }
    let mut dv = [0u16; PREAGG_DEAD_MAX];
    let mut pend = [0u16; PREAGG_DEAD_MAX];
    let ndv = if info.has_dead {
        // SAFETY: `o` is valid; zero live `Drop` locals.
        unsafe {
            let offer = &*o.cast::<CF2GranOffer>();
            sift_dv_visible_rows(
                offer.dead,
                offer.snap,
                dv.as_mut_ptr(),
                PREAGG_DEAD_MAX as u16,
            )
        }
    } else {
        0
    };
    let npend = if usize::from(ndv) > PREAGG_DEAD_MAX {
        0
    } else {
        // SAFETY: `o` is valid; zero live `Drop` locals.
        unsafe { sift_preagg_host_pending_rows(o, pend.as_mut_ptr(), PREAGG_DEAD_MAX as u16) }
    };
    if usize::from(ndv) > PREAGG_DEAD_MAX || usize::from(npend) > PREAGG_DEAD_MAX {
        return -1;
    }
    // SAFETY: `dv[..ndv]`, `pend[..npend]`, and `dead` are valid.
    unsafe {
        sift_preagg_merge_excluded(
            dv.as_ptr(),
            c_int::from(ndv),
            pend.as_ptr(),
            c_int::from(npend),
            u32::from(info.nrows),
            dead,
        )
    }
}

/// Collects ascending excluded rows (dead + unseen) into `excl` (`sift_preagg_excl_rows`).
///
/// # Safety
/// `o` and `excl[..PREAGG_DEAD_MAX]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_excl_rows(o: *const c_void, excl: *mut u16) -> c_int {
    let mut dead = [0u16; PREAGG_DEAD_MAX];
    let mut unseen = [0u16; PREAGG_DEAD_MAX];
    // SAFETY: `o` is valid; zero live `Drop` locals.
    let ndead = unsafe { sift_preagg_dead_rows(o, dead.as_mut_ptr()) };
    if ndead < 0 {
        return -1;
    }
    // SAFETY: `o` is valid.
    let info = unsafe { offer_info(o) };
    if !info.is_per_row {
        if ndead > 0 {
            // SAFETY: `excl` holds at least `PREAGG_DEAD_MAX` u16s.
            unsafe { ptr::copy_nonoverlapping(dead.as_ptr(), excl, ndead as usize) };
        }
        return ndead;
    }
    let cap = sift_preagg_excluded_cap(u32::from(info.nrows));
    // SAFETY: `o` is valid; zero live `Drop` locals.
    let nunseen = unsafe { sift_preagg_host_unseen_rows(o, unseen.as_mut_ptr(), cap) };
    if nunseen < 0 {
        return -1;
    }
    // SAFETY: `dead[..ndead]`, `unseen[..nunseen]`, and `excl` are valid.
    unsafe {
        sift_preagg_merge_excluded(
            dead.as_ptr(),
            ndead,
            unseen.as_ptr(),
            nunseen,
            u32::from(info.nrows),
            excl,
        )
    }
}
