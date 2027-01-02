//! Checked borrowed accessors for [`CSiftDaymask`], [`CSiftColPrune`],
//! [`CSiftLazyGranule`], and [`CSiftF2PullPrune`].

use super::{CSiftCfiltPred, CSiftColPrune, CSiftDaymask, CSiftF2PullPrune, CSiftLazyGranule};
use crate::f2::storage::abi::base::{CColPred, CGranuleDesc, CSecDirEntry, CVariantExcSummary};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::meta::daymask::{SiftDaymaskC, sift_daymask_overlaps};
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_pg_base::guard::some_slice;
use sift_pg_base::view::{counted_mut, opt_ref, slice_i32};

const _: () = {
    assert!(size_of::<CSiftDaymask>() == 32 && size_of::<CSiftDaymask>() == size_of::<SiftDaymaskC>());
    assert!(offset_of!(CSiftDaymask, is_usec) == offset_of!(SiftDaymaskC, is_usec));
    assert!(size_of::<CSiftColPrune>() == 104 && size_of::<CSiftLazyGranule>() == 104);
    assert!(size_of::<CSiftF2PullPrune>() == 3616 && offset_of!(CSiftF2PullPrune, dm_hi) == 3608);
};

impl CSiftDaymask {
    pub const fn col_idx(&self) -> c_int {
        self.col as c_int
    }
    pub fn overlaps(&self, g: u32, lo_val: i64, hi_val: i64) -> bool {
        unsafe { sift_daymask_overlaps(Some(&*core::ptr::from_ref(self).cast::<SiftDaymaskC>()), g, lo_val, hi_val) }
    }
}

impl CSiftColPrune {
    pub fn preds(&self) -> &[CColPred] {
        unsafe { slice_i32(self.preds, self.npreds) }
    }
    pub fn kids(&self) -> &[CSiftColPrune] {
        unsafe { slice_i32(self.kids, self.nkids) }
    }
    pub const fn has_sip(&self) -> bool {
        !self.sip.is_null()
    }
    pub const fn has_set(&self) -> bool {
        !self.set.is_null()
    }
    pub const fn has_range_head(&self) -> bool {
        self.range_head > 0
    }
    pub fn mark_leaves(&self, leaves: &mut [bool]) {
        if self.has_safe_guard
            && self.safe_col >= 0
            && let Some(s) = leaves.get_mut(self.safe_col as usize)
        {
            *s = true;
        }
        if (self.has_sip() || self.has_set())
            && self.key_col >= 0
            && let Some(s) = leaves.get_mut(self.key_col as usize)
        {
            *s = true;
        }
        if self.range_head > 0 {
            if let Some(s) = leaves.get_mut((self.range_head - 1) as usize) {
                *s = true;
            }
        } else {
            for pred in self.preds() {
                if pred.col >= 0
                    && let Some(s) = leaves.get_mut(pred.col as usize)
                {
                    *s = true;
                }
            }
        }
        for kid in self.kids() {
            kid.mark_leaves(leaves);
        }
    }
}

impl CSiftLazyGranule {
    pub const fn has_chunk(&self, ch: c_int) -> bool {
        ch >= 0 && (ch as u32) < self.nchunks
    }
    pub fn loaded(&self) -> &[bool] {
        unsafe { some_slice(self.loaded, self.nchunks as usize) }.unwrap_or(&[])
    }
    pub fn is_chunk_loaded(&self, ch: usize) -> bool {
        self.loaded().get(ch).copied().unwrap_or(false)
    }
}

impl CSiftF2PullPrune {
    pub fn index(&self) -> Option<&HostRel> {
        unsafe { opt_ref(self.index) }
    }
    pub fn part(&self) -> Option<&CSiftPart> {
        unsafe { opt_ref(self.part) }
    }
    pub fn preds(&self) -> &[CColPred] {
        unsafe { slice_i32(self.pred, self.npred) }
    }
    pub fn elems(&self) -> &[CColPred] {
        unsafe { slice_i32(self.elem, self.nelem) }
    }
    pub fn elem_dict_none(&self) -> &[bool] {
        unsafe { slice_i32(self.elem_dict_none, self.nelem) }
    }
    pub fn zone_tests(&self) -> &[CSiftColPrune] {
        unsafe { slice_i32(self.zone_tests, self.nzone_tests) }
    }
    pub fn exc(&self) -> &[CVariantExcSummary] {
        unsafe { slice_i32(self.exc, self.nexc) }
    }
    pub fn patch(&self) -> &[CVariantExcSummary] {
        unsafe { slice_i32(self.patch, self.npatch) }
    }
    pub fn cf_ok(&self) -> &[bool] {
        unsafe { slice_i32(self.cf_ok, self.npred) }
    }
    pub fn active_cf(&self) -> &[CSiftCfiltPred] {
        let ptr = if !self.part_cf.is_null() { self.part_cf } else { self.cf };
        unsafe { slice_i32(ptr, self.npred) }
    }
    pub fn spans(&self) -> &[[u32; 2]] {
        unsafe { slice_i32(self.spans.items, self.nspans) }
    }
    pub fn spans_mut(&mut self) -> &mut [[u32; 2]] {
        unsafe { counted_mut(self.spans.items, self.nspans) }
    }
    pub fn daymask(&self) -> Option<&CSiftDaymask> {
        unsafe { opt_ref(self.daymask) }
    }
    pub fn router(&self) -> Option<&sift_abi::handles::SiftScopeRouter> {
        unsafe { opt_ref(self.router.cast()) }
    }
    pub fn zones_section(&self) -> Option<&CSecDirEntry> {
        unsafe { opt_ref(self.zs) }
    }
    pub fn granule_desc(&self, g: u32) -> Option<&CGranuleDesc> {
        let ng = self.part()?.hdr().ngranules as usize;
        unsafe { some_slice(self.dir, ng) }?.get(g as usize)
    }
    pub fn zone_for_granule(&self, pred_or_elem_idx: usize, g: u32) -> Option<&CZone> {
        let total = usize::try_from(self.npred).unwrap_or(0) + usize::try_from(self.nelem).unwrap_or(0);
        if pred_or_elem_idx >= total {
            return None;
        }
        let ng = self.part()?.hdr().ngranules as usize;
        unsafe {
            let zk = *some_slice(self.zones, total)?.get(pred_or_elem_idx)?;
            some_slice(zk.cast_const(), ng)?.get(g as usize)
        }
    }
    pub fn has_exc(&self, g: u32, leaf: c_int, is_key_exists: bool) -> bool {
        let slice = if is_key_exists { self.patch() } else { self.exc() };
        !slice.is_empty() && slice.binary_search_by_key(&(g, leaf as u16), |e| (e.granule, e.col)).is_ok()
    }
    pub fn set_range(&mut self, lo: u32, hi: u32) {
        self.span = self.spans().partition_point(|s| s[1] <= lo) as c_int;
        self.next = lo;
        self.end = hi;
    }
}
