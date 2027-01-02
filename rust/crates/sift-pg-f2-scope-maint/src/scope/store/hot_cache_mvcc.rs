use super::CRelFileLocator;
use super::delta::rt::CacheCopy;
use super::hot_cache::{
    DvSlot, ExactSlot, HOT_SUB_SLOTS, HotCacheHit, HotHead, HotSlotClaim, HotState, HotVis, LiveCubeSlot,
    PinnedHotValue, SlabSlot, SlotKey, build_hot_vis, ensure_hot_registered, hit_touched, hot_claim_adopted,
    mvcc_matches, need_covers, settled_visible, sift_cache_adopt, sift_f2b_hook_dv_delta_copy_in,
    sift_f2b_hook_dv_entry_nselected, sift_f2b_hook_live_cube_copy_in, sift_f2b_hook_slab_entry_copy_in, slot_live,
    slot_matches, sub_drop, with_hot,
};
use super::structs::{CScopeDvDeltaEntry, CScopeSlabCacheEntry};
use crate::f2::cube::abi::SiftScopeCubeAccC;
use crate::host::sift_pin_cache_drop_if;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use crate::shared::SiftPinCache;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostSnap};

#[inline]
fn dv_key_base_eq(a: &CSiftDvDeltaKey, b: &CSiftDvDeltaKey) -> bool {
    a.locator == b.locator
        && a.part_gen == b.part_gen
        && a.dv_gen == b.dv_gen
        && a.summary == b.summary
        && a.ord == b.ord
        && a.meta_gen == b.meta_gen
        && a.excl_key == b.excl_key
}
#[inline]
fn dv_stamp_eq(a: &CSiftDvDeltaKey, b: &CSiftDvDeltaKey) -> bool {
    a.dv_lsn == b.dv_lsn && a.dv_count == b.dv_count && a.dv_pages == b.dv_pages
}

struct DvProbe<'a> {
    key: &'a CSiftDvDeltaKey,
    settled: bool,
}
impl SlotKey<DvProbe<'_>> for DvSlot {
    fn matches(&self, key: &DvProbe<'_>) -> bool {
        dv_key_base_eq(&self.key, key.key)
            && ((dv_stamp_eq(&self.key, key.key) && (!self.mv.settled || key.settled))
                || (self.mv.settled
                    && key.settled
                    && self.key.dv_pages < key.key.dv_pages
                    && need_covers(&key.key.need, &self.key.need)))
    }
}

pub(crate) fn sift_scope_dv_delta_get(
    key: &CSiftDvDeltaKey,
    snap: Option<&HostSnap>,
    snap_xmin: u64,
) -> Result<(Option<PinnedHotValue<CScopeDvDeltaEntry>>, bool), sift_host::SiftError> {
    unsafe {
        let (hit, exact) = with_hot(|st| {
            let mut pick: Option<usize> = None;
            let mut prefix: Option<usize> = None;
            for (idx, e) in st.dv_slots.iter().enumerate() {
                if !slot_live(&e.h.slot) || !dv_key_base_eq(&e.key, key) || !need_covers(&e.key.need, &key.need) {
                    continue;
                }
                if dv_stamp_eq(&e.key, key) && { mvcc_matches(&e.mv, snap, snap_xmin) } {
                    pick = Some(idx);
                    break;
                }
                let nsel = if e.val.is_null() { 0 } else { sift_f2b_hook_dv_entry_nselected({ &*e.val.cast() }) };
                if nsel > 0
                    && e.key.dv_pages < key.dv_pages
                    && settled_visible(&e.mv, snap_xmin)
                    && prefix.is_none_or(|p| st.dv_slots[p].key.dv_pages < e.key.dv_pages)
                {
                    prefix = Some(idx);
                }
            }
            let chosen = pick.or(prefix).map(|idx| &mut st.dv_slots[idx]);
            let (val_ptr, exact_stamp) = chosen
                .as_ref()
                .map_or((ptr::null(), false), |c| (c.val.cast::<CScopeDvDeltaEntry>(), dv_stamp_eq(&c.key, key)));
            let hit =
                { HotCacheHit::lookup(&mut st.counts, &mut st.dv_cache, chosen.map(|c| &mut c.h), val_ptr.as_ref()) };
            let is_exact = hit.is_some() && exact_stamp;
            if xs_on() {
                let xs = { &mut *sift_scope_xs.as_ptr() };
                if is_exact {
                    xs.dv_delta.hit += 1;
                } else {
                    xs.dv_delta.miss += 1;
                }
            }
            (hit, is_exact)
        });
        Ok((hit.map(HotCacheHit::pin).transpose()?, exact))
    }
}

trait MvccPutSlot: Sized {
    type Key: Copy;
    type Source<'a>;
    fn copy_in(src: Self::Source<'_>) -> Result<Option<CacheCopy>, sift_host::SiftError>;
    fn pool(st: &mut HotState) -> &mut SiftPinCache;
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool);
    fn head(&mut self) -> &mut HotHead;
    fn fill(&mut self, key: Self::Key, mv: HotVis, val: *mut c_void);
    fn claim<'a>(
        st: &'a mut HotState,
        key: &Self::Key,
        settled: bool,
        cx: &HostMemCtx,
    ) -> Option<(&'a mut SiftPinCache, &'a mut Self)>;
}

impl MvccPutSlot for DvSlot {
    type Key = CSiftDvDeltaKey;
    type Source<'a> = &'a CScopeDvDeltaEntry;
    fn copy_in(src: Self::Source<'_>) -> Result<Option<CacheCopy>, sift_host::SiftError> {
        sift_f2b_hook_dv_delta_copy_in(src)
    }
    fn pool(st: &mut HotState) -> &mut SiftPinCache {
        &mut st.dv_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head(&mut self) -> &mut HotHead {
        &mut self.h
    }
    fn fill(&mut self, key: Self::Key, mv: HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.val = val;
    }
    fn claim<'a>(
        st: &'a mut HotState,
        key: &Self::Key,
        settled: bool,
        cx: &HostMemCtx,
    ) -> Option<(&'a mut SiftPinCache, &'a mut Self)> {
        hot_claim_adopted(st, Self::pool, &DvProbe { key, settled }, Some(cx))
    }
}

impl SlotKey<CSiftSlabCacheKey> for SlabSlot {
    fn matches(&self, key: &CSiftSlabCacheKey) -> bool {
        slab_key_eq(&self.key, key)
    }
}
impl MvccPutSlot for SlabSlot {
    type Key = CSiftSlabCacheKey;
    type Source<'a> = &'a CScopeSlabCacheEntry;
    fn copy_in(src: Self::Source<'_>) -> Result<Option<CacheCopy>, sift_host::SiftError> {
        sift_f2b_hook_slab_entry_copy_in(src)
    }
    fn pool(st: &mut HotState) -> &mut SiftPinCache {
        &mut st.slab_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head(&mut self) -> &mut HotHead {
        &mut self.h
    }
    fn fill(&mut self, key: Self::Key, mv: HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.val = val;
    }
    fn claim<'a>(
        st: &'a mut HotState,
        key: &Self::Key,
        _settled: bool,
        cx: &HostMemCtx,
    ) -> Option<(&'a mut SiftPinCache, &'a mut Self)> {
        hot_claim_adopted(st, Self::pool, key, Some(cx))
    }
}

impl SlotKey<CSiftLiveCubeKey> for LiveCubeSlot {
    fn matches(&self, key: &CSiftLiveCubeKey) -> bool {
        live_key_base_eq(&self.key, key)
    }
}
impl MvccPutSlot for LiveCubeSlot {
    type Key = CSiftLiveCubeKey;
    type Source<'a> = Option<&'a SiftScopeCubeAccC>;
    fn copy_in(src: Self::Source<'_>) -> Result<Option<CacheCopy>, sift_host::SiftError> {
        sift_f2b_hook_live_cube_copy_in(src)
    }
    fn pool(st: &mut HotState) -> &mut SiftPinCache {
        &mut st.live_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head(&mut self) -> &mut HotHead {
        &mut self.h
    }
    fn fill(&mut self, key: Self::Key, mv: HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.cube = val;
    }
    fn claim<'a>(
        st: &'a mut HotState,
        key: &Self::Key,
        _settled: bool,
        cx: &HostMemCtx,
    ) -> Option<(&'a mut SiftPinCache, &'a mut Self)> {
        hot_claim_adopted(st, Self::pool, key, Some(cx))
    }
}

fn copy_in_with_vis<T: MvccPutSlot>(
    src: T::Source<'_>,
    snap: Option<&HostSnap>,
    settled: bool,
    settled_after: u64,
) -> Result<Option<(CacheCopy, HotVis)>, sift_host::SiftError> {
    let Some(copy) = T::copy_in(src)? else {
        return Ok(None);
    };
    let mv = match build_hot_vis(copy.context(), snap, settled, settled_after) {
        Ok(v) => v,
        Err(e) => {
            copy.discard();
            return Err(e);
        }
    };
    Ok(Some((copy, mv)))
}

fn put_mvcc_slot<T: MvccPutSlot>(
    key: T::Key,
    snap: Option<&HostSnap>,
    settled: bool,
    settled_after: u64,
    src: T::Source<'_>,
) -> Result<(), sift_host::SiftError> {
    let Some((copy, mv)) = copy_in_with_vis::<T>(src, snap, settled, settled_after)? else {
        return Ok(());
    };
    let (loc, rh, hrh) = T::key_meta(&key);
    ensure_hot_registered();
    let cx = copy.context();
    unsafe { sift_cache_adopt(cx.as_ptr()) }?;
    let val = copy.value();
    let claimed = with_hot(|st| {
        let (pool, slot) = T::claim(st, &key, settled, cx)?;
        slot.fill(key, mv, val);
        let h = slot.head();
        h.locator = loc;
        h.relhash = rh;
        h.has_relhash = hrh;
        Some(HotSlotClaim::of(pool, h))
    });
    match claimed {
        Some(claim) => claim.commit(Some(cx))?,
        None => copy.discard(),
    }
    Ok(())
}

pub(crate) fn sift_scope_dv_delta_put(
    key: &CSiftDvDeltaKey,
    snap: &HostSnap,
    settled: bool,
    settled_after: u64,
    val: &CScopeDvDeltaEntry,
) -> Result<(), sift_host::SiftError> {
    put_mvcc_slot::<DvSlot>(*key, Some(snap), settled, settled_after, val)
}

fn slab_key_eq(a: &CSiftSlabCacheKey, b: &CSiftSlabCacheKey) -> bool {
    a.locator == b.locator
        && a.part_id == b.part_id
        && a.slab_blk == b.slab_blk
        && a.slab_lsn == b.slab_lsn
        && a.slab_count == b.slab_count
        && a.slab_pages == b.slab_pages
        && a.pend_del_blk == b.pend_del_blk
        && a.pd_lsn == b.pd_lsn
        && a.pd_count == b.pd_count
        && a.pd_pages == b.pd_pages
        && a.summary == b.summary
        && a.ord == b.ord
        && a.meta_gen == b.meta_gen
        && a.excl_leaf == b.excl_leaf
        && a.part_gen == b.part_gen
        && a.dv_gen == b.dv_gen
        && a.dv_lsn == b.dv_lsn
        && a.dv_count == b.dv_count
        && a.dv_pages == b.dv_pages
        && a.keyed == b.keyed
        && (!a.keyed || a.scope_key == b.scope_key)
        && need_covers(&a.need, &b.need)
        && need_covers(&b.need, &a.need)
}

pub(crate) fn sift_scope_slab_cache_get(
    key: &CSiftSlabCacheKey,
    snap: Option<&HostSnap>,
    snap_xmin: u64,
) -> Result<Option<PinnedHotValue<CScopeSlabCacheEntry>>, sift_host::SiftError> {
    unsafe {
        with_hot(|st| {
            let hit = st
                .slab_slots
                .iter_mut()
                .find(|e| slot_live(&e.h.slot) && slab_key_eq(&e.key, key) && mvcc_matches(&e.mv, snap, snap_xmin));
            if xs_on() {
                let xs = { &mut *sift_scope_xs.as_ptr() };
                if hit.is_some() {
                    xs.slab.hit += 1;
                } else {
                    xs.slab.miss += 1;
                }
            }
            let val_ptr = hit.as_ref().map_or(ptr::null(), |e| e.val.cast::<CScopeSlabCacheEntry>());
            HotCacheHit::lookup(&mut st.counts, &mut st.slab_cache, hit.map(|e| &mut e.h), val_ptr.as_ref())
        })
        .map(HotCacheHit::pin)
        .transpose()
    }
}

pub(crate) fn sift_scope_slab_cache_put(
    key: &CSiftSlabCacheKey,
    snap: &HostSnap,
    settled: bool,
    settled_after: u64,
    val: &CScopeSlabCacheEntry,
) -> Result<(), sift_host::SiftError> {
    put_mvcc_slot::<SlabSlot>(*key, Some(snap), settled, settled_after, val)
}

fn live_key_base_eq(a: &CSiftLiveCubeKey, b: &CSiftLiveCubeKey) -> bool {
    a.locator == b.locator
        && a.summary == b.summary
        && a.meta_gen == b.meta_gen
        && a.dv_sig == b.dv_sig
        && a.ord == b.ord
        && a.excl_leaf == b.excl_leaf
        && a.unfiltered_excl == b.unfiltered_excl
        && a.distinct == b.distinct
        && a.scope_key == b.scope_key
        && a.month_id == b.month_id
}

pub(crate) fn sift_scope_live_cube_get(
    key: &CSiftLiveCubeKey,
    snap: Option<&HostSnap>,
    snap_xmin: u64,
    out: &mut SiftScopeCubeAccC,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        let cube_opt: Option<Option<HotCacheHit<SiftScopeCubeAccC>>> = with_hot(|st| {
            let hit = st.live_slots.iter_mut().find(|e| {
                slot_live(&e.h.slot) && live_key_base_eq(&e.key, key) && need_covers(&e.key.need, &key.need) && {
                    mvcc_matches(&e.mv, snap, snap_xmin)
                }
            });
            if xs_on() {
                let xs = { &mut *sift_scope_xs.as_ptr() };
                if hit.is_some() {
                    xs.live_cube.hit += 1;
                } else {
                    xs.live_cube.miss += 1;
                }
            }
            let Some(hit) = hit else {
                hit_touched(&mut st.counts, &mut st.live_cache, None);
                return None;
            };
            let cube_ptr = hit.cube.cast::<SiftScopeCubeAccC>();
            if cube_ptr.is_null() {
                hit_touched(&mut st.counts, &mut st.live_cache, Some(&mut hit.h));
                return Some(None);
            }
            Some({ HotCacheHit::lookup(&mut st.counts, &mut st.live_cache, Some(&mut hit.h), cube_ptr.as_ref()) })
        });
        match cube_opt {
            None => Ok(None),
            Some(None) => Ok(Some(false)),
            Some(Some(hit)) => {
                let cube = hit.pin()?;
                *out = crate::cube::cube::sift_scube_copy(&cube)?;
                Ok(Some(true))
            }
        }
    }
}

pub(crate) fn sift_scope_live_cube_put(
    key: &CSiftLiveCubeKey,
    snap: &HostSnap,
    settled: bool,
    settled_after: u64,
    cube: Option<&SiftScopeCubeAccC>,
) -> Result<(), sift_host::SiftError> {
    put_mvcc_slot::<LiveCubeSlot>(*key, Some(snap), settled, settled_after, cube)
}

impl SlotKey<CRelFileLocator> for HotHead {
    fn matches(&self, locator: &CRelFileLocator) -> bool {
        self.locator == *locator
    }
}

pub(crate) fn hot_cache_forget(loc: &CRelFileLocator) {
    with_hot(|st| {
        for i in 0..HOT_SUB_SLOTS {
            if st.sub_slots[i].in_use && st.sub_slots[i].key.locator == *loc {
                sub_drop(st, i as i16);
            }
        }
        for pool in st.pools_mut() {
            unsafe {
                sift_pin_cache_drop_if(pool, slot_matches::<HotHead, CRelFileLocator>, ptr::from_ref(loc).cast())
            };
        }
    });
}

pub unsafe extern "C" fn sift_scope_hot_cache_forget(locator: *const CRelFileLocator) {
    let Some(loc) = (unsafe { locator.as_ref() }) else {
        return;
    };
    hot_cache_forget(loc);
}

impl SlotKey<(CRelFileLocator, u64)> for ExactSlot {
    fn matches(&self, key: &(CRelFileLocator, u64)) -> bool {
        self.h.locator == key.0 && self.part_gen == key.1
    }
}

pub(crate) fn sift_scope_exact_cache_get(locator: &CRelFileLocator, part_gen: u64) -> Option<u64> {
    let loc = *locator;
    with_hot(|st| {
        let found = st
            .exact_slots
            .iter_mut()
            .find(|slot| slot_live(&slot.h.slot) && slot.h.locator == loc && slot.part_gen == part_gen);
        let mask = found.as_ref().map(|slot| slot.exact_mask);
        if !hit_touched(&mut st.counts, &mut st.exact_cache, found.map(|s| &mut s.h)) {
            return None;
        }
        mask
    })
}

pub(crate) fn sift_scope_exact_cache_put(locator: &CRelFileLocator, part_gen: u64, mask: u64) {
    let loc = *locator;
    ensure_hot_registered();
    with_hot(|st| {
        let Some((_, slot)) = hot_claim_adopted::<ExactSlot, _>(st, |st| &mut st.exact_cache, &(loc, part_gen), None)
        else {
            return;
        };
        slot.part_gen = part_gen;
        slot.exact_mask = mask;
        slot.h.locator = loc;
        slot.h.relhash = 0;
        slot.h.has_relhash = false;
    });
}

use super::hot_cache::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
