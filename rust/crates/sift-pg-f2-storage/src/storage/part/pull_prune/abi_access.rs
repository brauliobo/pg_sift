//! Layout assertions and checked borrowed accessors for [`CSiftDaymask`],
//! [`CSiftColPrune`], [`CSiftLazyGranule`], and [`CSiftF2PullPrune`].

use super::{CSiftCfiltPred, CSiftColPrune, CSiftDaymask, CSiftF2PullPrune, CSiftLazyGranule};
use crate::f2::storage::abi::base::{CColPred, CGranuleDesc, CSecDirEntry, CVariantExcSummary};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::meta::daymask::{SiftDaymaskC, sift_daymask_overlaps};
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_f2_wire::daymask::SiftDaymaskGran;
use sift_pg_base::guard::some_slice;
use sift_pg_base::view::{counted_mut, opt_ref, slice_i32};

const _: () = {
    assert!(size_of::<CSiftDaymask>() == 32);
    assert!(offset_of!(CSiftDaymask, grans) == 0);
    assert!(offset_of!(CSiftDaymask, payload) == 8);
    assert!(offset_of!(CSiftDaymask, ngranules) == 16);
    assert!(offset_of!(CSiftDaymask, payload_len) == 20);
    assert!(offset_of!(CSiftDaymask, col) == 24);
    assert!(offset_of!(CSiftDaymask, is_usec) == 26);

    assert!(size_of::<CSiftDaymask>() == size_of::<SiftDaymaskC>());
    assert!(offset_of!(CSiftDaymask, grans) == offset_of!(SiftDaymaskC, grans));
    assert!(offset_of!(CSiftDaymask, payload) == offset_of!(SiftDaymaskC, payload));
    assert!(offset_of!(CSiftDaymask, ngranules) == offset_of!(SiftDaymaskC, ngranules));
    assert!(offset_of!(CSiftDaymask, payload_len) == offset_of!(SiftDaymaskC, payload_len));
    assert!(offset_of!(CSiftDaymask, col) == offset_of!(SiftDaymaskC, col));
    assert!(offset_of!(CSiftDaymask, is_usec) == offset_of!(SiftDaymaskC, is_usec));

    assert!(size_of::<CSiftColPrune>() == 104);
    assert!(offset_of!(CSiftColPrune, preds) == 0);
    assert!(offset_of!(CSiftColPrune, npreds) == 8);
    assert!(offset_of!(CSiftColPrune, any) == 12);
    assert!(offset_of!(CSiftColPrune, nkids) == 16);
    assert!(offset_of!(CSiftColPrune, kids) == 24);
    assert!(offset_of!(CSiftColPrune, range_head) == 32);
    assert!(offset_of!(CSiftColPrune, range_type) == 36);
    assert!(offset_of!(CSiftColPrune, sip) == 40);
    assert!(offset_of!(CSiftColPrune, set) == 48);
    assert!(offset_of!(CSiftColPrune, nset) == 56);
    assert!(offset_of!(CSiftColPrune, key_col) == 60);
    assert!(offset_of!(CSiftColPrune, sip_stats) == 64);
    assert!(offset_of!(CSiftColPrune, has_safe_guard) == 72);
    assert!(offset_of!(CSiftColPrune, safe_allow_inf) == 73);
    assert!(offset_of!(CSiftColPrune, safe_type) == 76);
    assert!(offset_of!(CSiftColPrune, safe_col) == 80);
    assert!(offset_of!(CSiftColPrune, safe_lo) == 88);
    assert!(offset_of!(CSiftColPrune, safe_hi) == 96);

    assert!(size_of::<CSiftLazyGranule>() == 104);
    assert!(offset_of!(CSiftLazyGranule, part) == 0);
    assert!(offset_of!(CSiftLazyGranule, gd) == 8);
    assert!(offset_of!(CSiftLazyGranule, rec) == 72);
    assert!(offset_of!(CSiftLazyGranule, loaded) == 80);
    assert!(offset_of!(CSiftLazyGranule, base) == 88);
    assert!(offset_of!(CSiftLazyGranule, prefix_len) == 96);
    assert!(offset_of!(CSiftLazyGranule, nchunks) == 100);

    assert!(size_of::<CSiftF2PullPrune>() == 3616);
    assert!(offset_of!(CSiftF2PullPrune, index) == 0);
    assert!(offset_of!(CSiftF2PullPrune, npred) == 8);
    assert!(offset_of!(CSiftF2PullPrune, pred) == 16);
    assert!(offset_of!(CSiftF2PullPrune, nzone_tests) == 24);
    assert!(offset_of!(CSiftF2PullPrune, zone_tests) == 32);
    assert!(offset_of!(CSiftF2PullPrune, nelem) == 40);
    assert!(offset_of!(CSiftF2PullPrune, elem) == 48);
    assert!(offset_of!(CSiftF2PullPrune, possible) == 56);
    assert!(offset_of!(CSiftF2PullPrune, router) == 64);
    assert!(offset_of!(CSiftF2PullPrune, cf) == 72);
    assert!(offset_of!(CSiftF2PullPrune, cf_ok) == 80);
    assert!(offset_of!(CSiftF2PullPrune, psets) == 88);
    assert!(offset_of!(CSiftF2PullPrune, keys) == 96);
    assert!(offset_of!(CSiftF2PullPrune, plan) == 1912);
    assert!(offset_of!(CSiftF2PullPrune, win) == 3280);
    assert!(offset_of!(CSiftF2PullPrune, part) == 3320);
    assert!(offset_of!(CSiftF2PullPrune, zs) == 3328);
    assert!(offset_of!(CSiftF2PullPrune, dir) == 3336);
    assert!(offset_of!(CSiftF2PullPrune, nspans) == 3344);
    assert!(offset_of!(CSiftF2PullPrune, span) == 3348);
    assert!(offset_of!(CSiftF2PullPrune, next) == 3352);
    assert!(offset_of!(CSiftF2PullPrune, spans) == 3360);
    assert!(offset_of!(CSiftF2PullPrune, end) == 3496);
    assert!(offset_of!(CSiftF2PullPrune, zones) == 3504);
    assert!(offset_of!(CSiftF2PullPrune, zone_by_leaf) == 3512);
    assert!(offset_of!(CSiftF2PullPrune, part_cf) == 3520);
    assert!(offset_of!(CSiftF2PullPrune, skip) == 3528);
    assert!(offset_of!(CSiftF2PullPrune, sq) == 3536);
    assert!(offset_of!(CSiftF2PullPrune, elem_dict_none) == 3544);
    assert!(offset_of!(CSiftF2PullPrune, exc) == 3552);
    assert!(offset_of!(CSiftF2PullPrune, nexc) == 3560);
    assert!(offset_of!(CSiftF2PullPrune, patch) == 3568);
    assert!(offset_of!(CSiftF2PullPrune, npatch) == 3576);
    assert!(offset_of!(CSiftF2PullPrune, daymask) == 3584);
    assert!(offset_of!(CSiftF2PullPrune, dm_use) == 3592);
    assert!(offset_of!(CSiftF2PullPrune, dm_lo) == 3600);
    assert!(offset_of!(CSiftF2PullPrune, dm_hi) == 3608);
};

impl CSiftDaymask {
    #[inline]
    pub const fn col_idx(&self) -> c_int {
        self.col as c_int
    }

    #[inline]
    pub const fn col_usize(&self) -> usize {
        self.col as usize
    }

    #[inline]
    pub const fn ngranules(&self) -> usize {
        self.ngranules as usize
    }

    #[inline]
    pub fn grans(&self) -> &[SiftDaymaskGran] {
        // SAFETY: `grans` is null or points to `ngranules` initialized `SiftDaymaskGran` entries for `&self`.
        unsafe { some_slice(self.grans.cast::<SiftDaymaskGran>(), self.ngranules as usize) }.unwrap_or(&[])
    }

    #[inline]
    pub fn granule(&self, g: u32) -> Option<&SiftDaymaskGran> {
        self.grans().get(g as usize)
    }

    #[inline]
    pub fn payload(&self) -> &[u8] {
        // SAFETY: `payload` is null or points to `payload_len` initialized bytes for `&self`.
        unsafe { some_slice(self.payload, self.payload_len as usize) }.unwrap_or(&[])
    }

    /// Reinterprets this `SiftDaymask` view as [`SiftDaymaskC`], which shares the identical C-ABI layout.
    #[inline]
    pub const fn as_daymask_c(&self) -> &SiftDaymaskC {
        // SAFETY: compile-time assertions above prove identical size and field offsets with `SiftDaymaskC`.
        unsafe { &*core::ptr::from_ref(self).cast::<SiftDaymaskC>() }
    }

    #[inline]
    pub fn overlaps(&self, g: u32, lo_val: i64, hi_val: i64) -> bool {
        // SAFETY: `as_daymask_c` borrows a valid `SiftDaymask` for `&self`.
        unsafe { sift_daymask_overlaps(Some(self.as_daymask_c()), g, lo_val, hi_val) }
    }
}

impl CSiftColPrune {
    #[inline]
    pub fn preds(&self) -> &[CColPred] {
        // SAFETY: `preds` is null or points to `npreds` initialized `CColPred` entries for `&self`.
        unsafe { slice_i32(self.preds, self.npreds) }
    }

    #[inline]
    pub fn kids(&self) -> &[CSiftColPrune] {
        // SAFETY: `kids` is null or points to `nkids` initialized `CSiftColPrune` entries for `&self`.
        unsafe { slice_i32(self.kids, self.nkids) }
    }

    #[inline]
    pub fn set_keys(&self) -> &[i64] {
        // SAFETY: `set` is null or points to `nset` initialized `i64` keys for `&self`.
        unsafe { some_slice(self.set, self.nset as usize) }.unwrap_or(&[])
    }

    #[inline]
    pub const fn has_sip(&self) -> bool {
        !self.sip.is_null()
    }

    #[inline]
    pub const fn has_set(&self) -> bool {
        !self.set.is_null()
    }

    #[inline]
    pub const fn has_range_head(&self) -> bool {
        self.range_head > 0
    }

    /// Marks every leaf column referenced by this prune tree in `leaves`.
    pub fn mark_leaves(&self, leaves: &mut [bool]) {
        if self.has_safe_guard
            && self.safe_col >= 0
            && let Some(slot) = leaves.get_mut(self.safe_col as usize)
        {
            *slot = true;
        }
        if (self.has_sip() || self.has_set())
            && self.key_col >= 0
            && let Some(slot) = leaves.get_mut(self.key_col as usize)
        {
            *slot = true;
        }
        if self.range_head > 0 {
            if let Some(slot) = leaves.get_mut((self.range_head - 1) as usize) {
                *slot = true;
            }
        } else {
            for pred in self.preds() {
                if pred.col >= 0
                    && let Some(slot) = leaves.get_mut(pred.col as usize)
                {
                    *slot = true;
                }
            }
        }
        for kid in self.kids() {
            kid.mark_leaves(leaves);
        }
    }
}

impl CSiftLazyGranule {
    #[inline]
    pub fn part(&self) -> Option<&CSiftPart> {
        // SAFETY: `part` is null or points to a valid `CSiftPart` for `&self`.
        unsafe { opt_ref(self.part) }
    }

    #[inline]
    pub const fn nchunks(&self) -> usize {
        self.nchunks as usize
    }

    #[inline]
    pub const fn has_chunk(&self, ch: c_int) -> bool {
        ch >= 0 && (ch as u32) < self.nchunks
    }

    #[inline]
    pub fn loaded(&self) -> &[bool] {
        // SAFETY: `loaded` is null or points to `nchunks` initialized booleans for `&self`.
        unsafe { some_slice(self.loaded, self.nchunks as usize) }.unwrap_or(&[])
    }

    #[inline]
    pub fn loaded_mut(&mut self) -> &mut [bool] {
        // SAFETY: `loaded` is null or points to `nchunks` exclusively writable booleans for `&mut self`.
        unsafe { counted_mut(self.loaded, self.nchunks) }
    }

    #[inline]
    pub fn is_chunk_loaded(&self, ch: usize) -> bool {
        self.loaded().get(ch).copied().unwrap_or(false)
    }

    #[inline]
    pub fn rec_bytes(&self) -> Option<&[u8]> {
        // SAFETY: `rec` is null or points to `gd.data_len` initialized bytes for `&self`.
        unsafe { some_slice(self.rec.cast::<u8>(), self.gd.data_len as usize) }
    }
}

impl CSiftF2PullPrune {
    #[inline]
    pub fn index(&self) -> Option<&HostRel> {
        // SAFETY: `index` is null or points to an open `HostRel` for `&self`.
        unsafe { opt_ref(self.index) }
    }

    #[inline]
    pub fn part(&self) -> Option<&CSiftPart> {
        // SAFETY: `part` is null or points to an open `CSiftPart` for `&self`.
        unsafe { opt_ref(self.part) }
    }

    #[inline]
    pub fn preds(&self) -> &[CColPred] {
        // SAFETY: `pred` is null or points to `npred` initialized `CColPred` entries for `&self`.
        unsafe { slice_i32(self.pred, self.npred) }
    }

    #[inline]
    pub fn elems(&self) -> &[CColPred] {
        // SAFETY: `elem` is null or points to `nelem` initialized `CColPred` entries for `&self`.
        unsafe { slice_i32(self.elem, self.nelem) }
    }

    #[inline]
    pub fn elem_dict_none(&self) -> &[bool] {
        // SAFETY: `elem_dict_none` is null or points to `nelem` initialized booleans for `&self`.
        unsafe { slice_i32(self.elem_dict_none, self.nelem) }
    }

    #[inline]
    pub fn zone_tests(&self) -> &[CSiftColPrune] {
        // SAFETY: `zone_tests` is null or points to `nzone_tests` initialized `CSiftColPrune` entries for `&self`.
        unsafe { slice_i32(self.zone_tests, self.nzone_tests) }
    }

    #[inline]
    pub fn exc(&self) -> &[CVariantExcSummary] {
        // SAFETY: `exc` is null or points to `nexc` initialized `CVariantExcSummary` entries for `&self`.
        unsafe { slice_i32(self.exc, self.nexc) }
    }

    #[inline]
    pub fn patch(&self) -> &[CVariantExcSummary] {
        // SAFETY: `patch` is null or points to `npatch` initialized `CVariantExcSummary` entries for `&self`.
        unsafe { slice_i32(self.patch, self.npatch) }
    }

    #[inline]
    pub fn cf_ok(&self) -> &[bool] {
        // SAFETY: `cf_ok` is null or points to `npred` initialized booleans for `&self`.
        unsafe { slice_i32(self.cf_ok, self.npred) }
    }

    #[inline]
    pub fn active_cf(&self) -> &[CSiftCfiltPred] {
        let ptr = if !self.part_cf.is_null() { self.part_cf } else { self.cf };
        // SAFETY: `part_cf`/`cf` is null or points to `npred` initialized `CSiftCfiltPred` entries for `&self`.
        unsafe { slice_i32(ptr, self.npred) }
    }

    #[inline]
    pub fn spans(&self) -> &[[u32; 2]] {
        // SAFETY: `spans.items` is null or points to `nspans` initialized `[u32; 2]` spans for `&self`.
        unsafe { slice_i32(self.spans.items, self.nspans) }
    }

    #[inline]
    pub fn spans_mut(&mut self) -> &mut [[u32; 2]] {
        // SAFETY: `spans.items` is null or points to `nspans` exclusively writable `[u32; 2]` spans for `&mut self`.
        unsafe { counted_mut(self.spans.items, self.nspans) }
    }

    #[inline]
    pub fn daymask(&self) -> Option<&CSiftDaymask> {
        // SAFETY: `daymask` is null or points to a valid `CSiftDaymask` for `&self`.
        unsafe { opt_ref(self.daymask) }
    }

    #[inline]
    pub fn router(&self) -> Option<&sift_abi::handles::SiftScopeRouter> {
        // SAFETY: `router` is null or points to a valid `SiftScopeRouter` for `&self`.
        unsafe { opt_ref(self.router.cast()) }
    }

    #[inline]
    pub fn zones_section(&self) -> Option<&CSecDirEntry> {
        // SAFETY: `zs` is null or points to a valid `CSecDirEntry` for `&self`.
        unsafe { opt_ref(self.zs) }
    }

    #[inline]
    pub fn granule_dir(&self) -> &[CGranuleDesc] {
        let Some(part) = self.part() else {
            return &[];
        };
        // SAFETY: `dir` is null or points to `part.hdr().ngranules` initialized `CGranuleDesc` entries for `&self`.
        unsafe { some_slice(self.dir, part.hdr().ngranules as usize) }.unwrap_or(&[])
    }

    #[inline]
    pub fn granule_desc(&self, g: u32) -> Option<&CGranuleDesc> {
        self.granule_dir().get(g as usize)
    }

    #[inline]
    pub fn zone_for_granule(&self, pred_or_elem_idx: usize, g: u32) -> Option<&CZone> {
        let total = usize::try_from(self.npred).unwrap_or(0) + usize::try_from(self.nelem).unwrap_or(0);
        if pred_or_elem_idx >= total {
            return None;
        }
        let ng = self.part()?.hdr().ngranules as usize;
        // SAFETY: `zones` is null or points to `npred + nelem` zone-array pointers for `&self`.
        let slots = unsafe { some_slice(self.zones, total) }?;
        let zk = *slots.get(pred_or_elem_idx)?;
        // SAFETY: each non-null `zones[k]` points to `ng` initialized `CZone` entries for `&self`.
        unsafe { some_slice(zk.cast_const(), ng) }?.get(g as usize)
    }

    #[inline]
    pub fn has_exc(&self, g: u32, leaf: c_int, is_key_exists: bool) -> bool {
        let slice = if is_key_exists { self.patch() } else { self.exc() };
        !slice.is_empty() && slice.binary_search_by_key(&(g, leaf as u16), |e| (e.granule, e.col)).is_ok()
    }

    /// Restricts iteration to granules in `[lo, hi)`.
    #[inline]
    pub fn set_range(&mut self, lo: u32, hi: u32) {
        self.span = self.spans().partition_point(|s| s[1] <= lo) as c_int;
        self.next = lo;
        self.end = hi;
    }
}
