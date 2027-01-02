use super::api::abi::CColDeltaGranMap;
use super::overlay::sift_preagg_mask_rows;
use crate::f2::consts::{SIFT_GVIS_HEAP, SIFT_GVIS_PER_ROW};
use crate::f2::preagg::pdl::preagg::{
    sift_preagg_host_pending_mask_visit, sift_preagg_host_pending_rows, sift_preagg_host_unseen_rows,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::delta_rows::{PREAGG_DEAD_MAX, excluded_cap, merge_excluded};
const SIFT_CD_ATT_TID_REMAP_BIT: u64 = 1;
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CF2GranOffer {
    rel: *mut sift_abi::HostRel,
    part: *const c_void,
    _pad0: [u8; 16],
    g: u32,
    _pad1: u32,
    gd: *const CSiftGranuleDesc,
    dead: *const c_void,
    snap: *mut sift_abi::HostSnap,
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
fn offer_info(o: &CF2GranOffer) -> OfferRowInfo {
    unsafe {
        let offer = &*o;
        let gm = if offer.vis == SIFT_GVIS_HEAP { offer.patch } else { ptr::null() };
        OfferRowInfo {
            has_gd: !offer.gd.is_null(),
            has_px: !offer.px.is_null(),
            has_dead: !offer.dead.is_null(),
            pend_hit: offer.pend_hit,
            gran_remaps: !gm.is_null() && ((*gm).attnum_bloom & SIFT_CD_ATT_TID_REMAP_BIT) != 0,
            is_per_row: offer.vis == SIFT_GVIS_PER_ROW,
            nrows: if !offer.gd.is_null() { (*offer.gd).nrows } else { 0 },
        }
    }
}
pub unsafe fn sift_preagg_has_pending_row(o: *const c_void) -> bool {
    unsafe {
        let info = offer_info(&*o.cast());
        if !info.pend_hit && !(info.has_px && info.gran_remaps) {
            return false;
        }
        if !info.has_gd || !info.has_px {
            return true;
        }
        sift_preagg_host_pending_rows(o, ptr::null_mut(), 0) != 0
    }
}
pub unsafe fn sift_preagg_pending_mask(o: *const c_void, dead: *mut u64) -> bool {
    unsafe {
        let mut rows = [0u16; PREAGG_DEAD_MAX];
        let n = sift_preagg_host_pending_rows(o, rows.as_mut_ptr(), PREAGG_DEAD_MAX as u16);
        sift_preagg_host_pending_mask_visit();
        if usize::from(n) > PREAGG_DEAD_MAX {
            return false;
        }
        let rows = &rows[..usize::from(n)];
        let words = rows.iter().max().map_or(0, |&r| usize::from(r) / 64 + 1);
        sift_preagg_mask_rows(rows, sift_pg_base::guard::opt_slice_mut(dead, words));
        true
    }
}
/// Writes the rows of a granule that are not to be read, and returns their number or `None` if there are too many.
///
/// # Safety
/// The offer and what it points to are valid.
pub unsafe fn sift_preagg_dead_rows(o: *const CF2GranOffer, dead: &mut [u16; PREAGG_DEAD_MAX]) -> Option<usize> {
    // SAFETY: the caller upholds the same contract, and each buffer has the size that is passed.
    unsafe {
        let info = offer_info(&*o);
        if !info.has_gd {
            return Some(0);
        }
        let (mut dv, mut pending) = ([0u16; PREAGG_DEAD_MAX], [0u16; PREAGG_DEAD_MAX]);
        let cap = PREAGG_DEAD_MAX as u16;
        let deleted = if info.has_dead {
            crate::host::sift_dv_visible_rows(
                &*(*o).dead.cast(),
                (*o).snap.as_ref(),
                sift_pg_base::guard::opt_slice_mut(dv.as_mut_ptr().cast(), dv.len()),
            )
        } else {
            0
        };
        let deleted = dv.get(..usize::from(deleted))?;
        let pending_len = sift_preagg_host_pending_rows(o.cast(), pending.as_mut_ptr(), cap);
        merge_excluded(deleted, pending.get(..usize::from(pending_len))?, u32::from(info.nrows), dead)
    }
}
/// Like [`sift_preagg_dead_rows`], with the rows that the snapshot does not see yet.
///
/// # Safety
/// As there.
pub unsafe fn sift_preagg_excl_rows(o: *const CF2GranOffer, excluded: &mut [u16; PREAGG_DEAD_MAX]) -> Option<usize> {
    // SAFETY: the caller upholds the same contract, and the buffer has room for `cap` rows.
    unsafe {
        let info = offer_info(&*o);
        if !info.is_per_row {
            return sift_preagg_dead_rows(o, excluded);
        }
        let (mut dead, mut unseen) = ([0u16; PREAGG_DEAD_MAX], [0u16; PREAGG_DEAD_MAX]);
        let ndead = sift_preagg_dead_rows(o, &mut dead)?;
        let nrows = u32::from(info.nrows);
        let nunseen = sift_preagg_host_unseen_rows(o.cast(), unseen.as_mut_ptr(), excluded_cap(nrows) as u16);
        merge_excluded(&dead[..ndead], unseen.get(..usize::try_from(nunseen).ok()?)?, nrows, excluded)
    }
}
