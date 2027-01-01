use super::CRelFileLocator;
use crate::host::{
    sift_pin_cache_bytes, sift_pin_cache_drop, sift_pin_cache_drop_all, sift_pin_cache_drop_if, sift_pin_cache_fill,
    sift_pin_cache_pin, sift_pin_cache_replace, sift_pin_cache_touch, sift_pin_cache_unpin, sift_pin_cache_victim,
    sift_snap_vis_bytes, sift_snap_vis_copy, sift_snap_vis_equal,
};
use crate::scope::store::chunk::cow::CScopeHotSubKey;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use crate::shared::{SiftCachePin, SiftCacheSlot, SiftPinCache};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostSnap};
use sift_pg_base::abi::engine::SiftSnapVisKey;
use sift_pg_base::pg::alloc_typed_in;
use sift_pg_base::zero::FromZeros;
use std::cell::RefCell;
use std::ptr::NonNull;
pub(crate) const HOT_SUB_SLOTS: usize = 1024;
const HOT_SUB_BUCKETS: usize = 2048;
const HOT_SUB_NONE: i16 = -1;
const HOT_STREAM_SLOTS: usize = 32;
const HOT_DV_SLOTS: usize = 64;
const HOT_SLAB_SLOTS: usize = 64;
const HOT_LIVE_SLOTS: usize = 64;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopeNeedMask {
    pub meas_mask: [u64; 2],
    pub dim_mask: u32,
    pub pad0: u32,
    pub map_mask: [u64; 2],
    pub rollup_mask: u16,
    pub dset_mask: u8,
    pub distinct: bool,
    pub dim_bins: bool,
    pub pad1: [u8; 3],
}
sift_pg_base::from_zeros!(CSiftScopeNeedMask);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDvDeltaKey {
    pub locator: CRelFileLocator,
    pub summary: CRelFileLocator,
    pub relhash: u32,
    pub has_relhash: bool,
    pub pad0: [u8; 3],
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_lsn: u64,
    pub dv_count: u64,
    pub dv_pages: u32,
    pub ord: i32,
    pub meta_gen: u64,
    pub excl_key: i32,
    pub pad1: u32,
    pub need: CSiftScopeNeedMask,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSlabCacheKey {
    pub locator: CRelFileLocator,
    pub summary: CRelFileLocator,
    pub relhash: u32,
    pub has_relhash: bool,
    pub pad0: [u8; 3],
    pub part_id: u64,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_lsn: u64,
    pub dv_count: u64,
    pub dv_pages: u32,
    pub pad1: u32,
    pub scope_key: i64,
    pub keyed: bool,
    pub pad2: [u8; 7],
    pub need: CSiftScopeNeedMask,
    pub slab_blk: u32,
    pub pad3: u32,
    pub slab_lsn: u64,
    pub slab_count: u64,
    pub slab_pages: u32,
    pub pend_del_blk: u32,
    pub pd_lsn: u64,
    pub pd_count: u64,
    pub pd_pages: u32,
    pub ord: i32,
    pub meta_gen: u64,
    pub excl_leaf: i32,
    pub pad4: u32,
}
sift_pg_base::from_zeros!(CSiftSlabCacheKey);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLiveCubeKey {
    pub locator: CRelFileLocator,
    pub summary: CRelFileLocator,
    pub relhash: u32,
    pub has_relhash: bool,
    pub pad0: [u8; 3],
    pub meta_gen: u64,
    pub dv_sig: u64,
    pub ord: i32,
    pub excl_leaf: i32,
    pub unfiltered_excl: bool,
    pub distinct: bool,
    pub pad1: [u8; 6],
    pub scope_key: i64,
    pub month_id: i32,
    pub pad2: u32,
    pub need: CSiftScopeNeedMask,
}
const _: () = {
    assert!(size_of::<CSiftScopeNeedMask>() == 48);
    assert!(size_of::<CSiftDvDeltaKey>() == 136);
    assert!(size_of::<CSiftSlabCacheKey>() == 216);
    assert!(size_of::<CSiftLiveCubeKey>() == 128);
};
#[repr(C)]
pub(crate) struct HotHead {
    pub(crate) slot: SiftCacheSlot,
    pub(crate) locator: CRelFileLocator,
    pub(crate) relhash: u32,
    pub(crate) has_relhash: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct HotVis {
    pub(crate) settled: bool,
    pub(crate) settled_after: u64,
    pub(crate) vis: SiftSnapVisKey,
}
#[repr(C)]
pub(crate) struct ExactSlot {
    pub(crate) h: HotHead,
    pub(crate) part_gen: u64,
    pub(crate) exact_mask: u64,
}
sift_pg_base::from_zeros!(ExactSlot);
#[derive(Copy, Clone)]
pub(crate) struct SubChunkSlot {
    pub(crate) in_use: bool,
    pub(crate) key: CScopeHotSubKey,
    pub(crate) relhash: u32,
    len: u32,
    used: u64,
    cx: *mut HostMemCtx,
    bytes: *mut u8,
    hash_next: i16,
    hash_prev: i16,
    lru_prev: i16,
    lru_next: i16,
}
sift_pg_base::from_zeros!(SubChunkSlot);
#[repr(C)]
pub(crate) struct DvSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftDvDeltaKey,
    pub(crate) val: *mut c_void,
}
sift_pg_base::from_zeros!(DvSlot);
#[repr(C)]
pub(crate) struct SlabSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftSlabCacheKey,
    pub(crate) val: *mut c_void,
}
sift_pg_base::from_zeros!(SlabSlot);
#[repr(C)]
pub(crate) struct LiveCubeSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftLiveCubeKey,
    pub(crate) cube: *mut c_void,
}
sift_pg_base::from_zeros!(LiveCubeSlot);
use super::caches::CacheCounts as SiftCacheCounts;
pub(crate) use super::caches::{
    sift_cache_adopt, sift_cache_commit, sift_cache_cx_bytes, sift_cache_room, sift_cache_tick,
};
use super::pg_leaf::sift_host_current_mcxt as sift_f2b_hook_current_mcxt;
use crate::pg::externs::sift_f2_invalidator_register;
use crate::scope::store::delta::rt::sift_pg_cache_create_cx as sift_f2b_hook_cache_create_cx_in_current;
pub(crate) use crate::scope::store::delta::rt::{
    sift_f2b_hook_dv_delta_copy_in, sift_f2b_hook_dv_entry_nselected, sift_f2b_hook_live_cube_copy_in,
    sift_f2b_hook_slab_entry_copy_in,
};
pub(crate) struct HotState {
    registered: bool,
    pub(crate) counts: SiftCacheCounts,
    pub(crate) exact_slots: Box<[ExactSlot; HOT_STREAM_SLOTS]>,
    pub(crate) dv_slots: Box<[DvSlot; HOT_DV_SLOTS]>,
    pub(crate) slab_slots: Box<[SlabSlot; HOT_SLAB_SLOTS]>,
    pub(crate) live_slots: Box<[LiveCubeSlot; HOT_LIVE_SLOTS]>,
    pub(crate) exact_cache: Box<SiftPinCache>,
    pub(crate) dv_cache: Box<SiftPinCache>,
    pub(crate) slab_cache: Box<SiftPinCache>,
    pub(crate) live_cache: Box<SiftPinCache>,
    pub(crate) sub_slots: Box<[SubChunkSlot; HOT_SUB_SLOTS]>,
    sub_buckets: Box<[i16; HOT_SUB_BUCKETS]>,
    sub_lru_head: i16,
    sub_lru_tail: i16,
    sub_free_head: i16,
}
impl HotState {
    fn new() -> Self {
        {
            let mut exact_slots: Box<[ExactSlot; HOT_STREAM_SLOTS]> = Box::new(FromZeros::new_zeroed());
            let mut dv_slots: Box<[DvSlot; HOT_DV_SLOTS]> = Box::new(FromZeros::new_zeroed());
            let mut slab_slots: Box<[SlabSlot; HOT_SLAB_SLOTS]> = Box::new(FromZeros::new_zeroed());
            let mut live_slots: Box<[LiveCubeSlot; HOT_LIVE_SLOTS]> = Box::new(FromZeros::new_zeroed());
            fn init_pin_cache<T>(slots: &mut [T]) -> Box<SiftPinCache> {
                let mut c: Box<SiftPinCache> = Box::new(FromZeros::new_zeroed());
                c.slots = slots.as_mut_ptr().cast();
                c.stride = size_of::<T>();
                c.n = slots.len() as i32;
                c
            }
            let exact_cache = init_pin_cache(&mut *exact_slots);
            let dv_cache = init_pin_cache(&mut *dv_slots);
            let slab_cache = init_pin_cache(&mut *slab_slots);
            let live_cache = init_pin_cache(&mut *live_slots);
            let mut sub_slots: Box<[SubChunkSlot; HOT_SUB_SLOTS]> = Box::new(FromZeros::new_zeroed());
            for i in 0..HOT_SUB_SLOTS {
                sub_slots[i].hash_next = if i + 1 < HOT_SUB_SLOTS { (i + 1) as i16 } else { HOT_SUB_NONE };
                sub_slots[i].hash_prev = HOT_SUB_NONE;
                sub_slots[i].lru_prev = HOT_SUB_NONE;
                sub_slots[i].lru_next = HOT_SUB_NONE;
            }
            let sub_buckets = Box::new([HOT_SUB_NONE; HOT_SUB_BUCKETS]);
            Self {
                registered: false,
                counts: SiftCacheCounts { hits: 0, misses: 0 },
                exact_slots,
                dv_slots,
                slab_slots,
                live_slots,
                exact_cache,
                dv_cache,
                slab_cache,
                live_cache,
                sub_slots,
                sub_buckets,
                sub_lru_head: HOT_SUB_NONE,
                sub_lru_tail: HOT_SUB_NONE,
                sub_free_head: 0,
            }
        }
    }
    pub(crate) fn pools_mut(&mut self) -> [*mut SiftPinCache; 4] {
        [&raw mut *self.exact_cache, &raw mut *self.dv_cache, &raw mut *self.slab_cache, &raw mut *self.live_cache]
    }
}
sift_pg_base::pg_backend_local! {
    static HOT: RefCell<Option<Box<HotState>>> = const { RefCell::new(None) };
}
pub(crate) fn with_hot<R>(f: impl FnOnce(&mut HotState) -> R) -> R {
    HOT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(|| Box::new(HotState::new()));
        f(st)
    })
}
fn try_with_hot<R>(f: impl FnOnce(&mut HotState) -> R) -> Option<R> {
    HOT.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.get_or_insert_with(|| Box::new(HotState::new()));
        Some(f(st))
    })
}
#[inline]
pub(crate) fn slot_live(s: &SiftCacheSlot) -> bool {
    s.in_use && !s.stale
}
#[inline]
fn sub_hash(k: &CScopeHotSubKey) -> usize {
    let mut h =
        (u64::from(k.locator.rel_number) << 32) ^ u64::from(k.locator.db_oid) ^ (u64::from(k.locator.spc_oid) << 16);
    h ^= k.chunk_gen.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= (u64::from(k.stream_id) << 32) | u64::from(k.sub_idx);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    (h as usize) & (HOT_SUB_BUCKETS - 1)
}
#[inline]
fn sub_key_eq(a: &CScopeHotSubKey, b: &CScopeHotSubKey) -> bool {
    a.locator == b.locator && a.chunk_gen == b.chunk_gen && a.stream_id == b.stream_id && a.sub_idx == b.sub_idx
}
fn sub_lru_unlink(st: &mut HotState, idx: i16) {
    let s = st.sub_slots[idx as usize];
    if s.lru_prev != HOT_SUB_NONE {
        st.sub_slots[s.lru_prev as usize].lru_next = s.lru_next;
    } else {
        st.sub_lru_head = s.lru_next;
    }
    if s.lru_next != HOT_SUB_NONE {
        st.sub_slots[s.lru_next as usize].lru_prev = s.lru_prev;
    } else {
        st.sub_lru_tail = s.lru_prev;
    }
    st.sub_slots[idx as usize].lru_prev = HOT_SUB_NONE;
    st.sub_slots[idx as usize].lru_next = HOT_SUB_NONE;
}
fn sub_lru_push_head(st: &mut HotState, idx: i16) {
    let old_head = st.sub_lru_head;
    st.sub_slots[idx as usize].lru_prev = HOT_SUB_NONE;
    st.sub_slots[idx as usize].lru_next = old_head;
    if old_head != HOT_SUB_NONE {
        st.sub_slots[old_head as usize].lru_prev = idx;
    } else {
        st.sub_lru_tail = idx;
    }
    st.sub_lru_head = idx;
}
pub(crate) fn sub_drop(st: &mut HotState, idx: i16) {
    let s = st.sub_slots[idx as usize];
    if !s.in_use {
        return;
    }
    if s.hash_prev == HOT_SUB_NONE {
        st.sub_buckets[sub_hash(&s.key)] = s.hash_next;
    } else {
        st.sub_slots[s.hash_prev as usize].hash_next = s.hash_next;
    }
    if s.hash_next != HOT_SUB_NONE {
        st.sub_slots[s.hash_next as usize].hash_prev = s.hash_prev;
    }
    sub_lru_unlink(st, idx);
    let cx = s.cx;
    st.sub_slots[idx as usize] = SubChunkSlot {
        in_use: false,
        key: CScopeHotSubKey::default(),
        relhash: 0,
        len: 0,
        used: 0,
        cx: ptr::null_mut(),
        bytes: ptr::null_mut(),
        hash_next: st.sub_free_head,
        hash_prev: HOT_SUB_NONE,
        lru_prev: HOT_SUB_NONE,
        lru_next: HOT_SUB_NONE,
    };
    st.sub_free_head = idx;
    if !cx.is_null() {
        unsafe { (sift_pg_f2_storage::host::bindings().crt.sift_cache_delete_context)(cx) };
    }
}
fn sub_find(st: &HotState, key: &CScopeHotSubKey) -> i16 {
    let mut idx = st.sub_buckets[sub_hash(key)];
    while idx != HOT_SUB_NONE {
        if sub_key_eq(&st.sub_slots[idx as usize].key, key) {
            return idx;
        }
        idx = st.sub_slots[idx as usize].hash_next;
    }
    HOT_SUB_NONE
}
fn hot_victim(st: &mut HotState) -> (*mut SiftPinCache, *mut SiftCacheSlot, u64) {
    unsafe {
        let mut best_pool: *mut SiftPinCache = ptr::null_mut();
        let mut best_slot: *mut SiftCacheSlot = ptr::null_mut();
        let mut oldest =
            if st.sub_lru_tail != HOT_SUB_NONE { st.sub_slots[st.sub_lru_tail as usize].used } else { u64::MAX };
        for pool in st.pools_mut() {
            let s = sift_pin_cache_victim(pool);
            if !s.is_null() {
                let used = (*s).used;
                if used < oldest {
                    oldest = used;
                    best_pool = pool;
                    best_slot = s;
                }
            }
        }
        (best_pool, best_slot, oldest)
    }
}
/// The slots a pin cache can evict, one implementation for each registered cache.
pub(crate) trait CacheKind {
    /// The tick of the oldest slot, `u64::MAX` without one.
    fn oldest() -> u64;
    fn evict_one() -> bool;
    fn evict_all();
    fn bytes() -> usize;
}
impl CacheKind for HotState {
    fn oldest() -> u64 {
        try_with_hot(|st| hot_victim(st).2).unwrap_or(u64::MAX)
    }
    fn evict_one() -> bool {
        try_with_hot(|st| {
            let (pool, slot, _) = hot_victim(st);
            if !slot.is_null() {
                // SAFETY: the victim is a slot of that pool.
                unsafe { sift_pin_cache_drop(pool, slot) };
                true
            } else if st.sub_lru_tail != HOT_SUB_NONE {
                let tail = st.sub_lru_tail;
                sub_drop(st, tail);
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    }
    fn evict_all() {
        let _ = try_with_hot(|st| {
            while st.sub_lru_tail != HOT_SUB_NONE {
                let tail = st.sub_lru_tail;
                sub_drop(st, tail);
            }
            for pool in st.pools_mut() {
                // SAFETY: the pools belong to the state.
                unsafe { sift_pin_cache_drop_all(pool.cast()) };
            }
        });
    }
    fn bytes() -> usize {
        try_with_hot(|st| {
            // SAFETY: a sub chunk owns its context and the pools belong to the state.
            unsafe {
                let chunks: usize = st.sub_slots.iter().map(|s| sift_cache_cx_bytes(s.cx)).sum();
                chunks + st.pools_mut().into_iter().map(|pool| sift_pin_cache_bytes(pool.cast())).sum::<usize>()
            }
        })
        .unwrap_or(0)
    }
}
unsafe extern "C" fn kind_oldest<K: CacheKind>(_: *mut c_void) -> u64 {
    crate::ffi_catch_or!(u64::MAX, K::oldest())
}
unsafe extern "C" fn kind_evict_one<K: CacheKind>(_: *mut c_void) -> bool {
    crate::ffi_catch_or!(false, K::evict_one())
}
unsafe extern "C" fn kind_evict_all<K: CacheKind>(_: *mut c_void) {
    crate::ffi_catch_or!((), K::evict_all());
}
unsafe extern "C" fn kind_bytes<K: CacheKind>(_: *mut c_void) -> usize {
    crate::ffi_catch_or!(0, K::bytes())
}
/// What a lookup compares the slots of a pool with.
pub(crate) trait SlotKey<K> {
    fn matches(&self, key: &K) -> bool;
}
/// The comparator of a pool whose slots are `S`, looked up by a `K`.
pub(crate) unsafe extern "C" fn slot_matches<S: SlotKey<K>, K>(slot: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: a pool of `S` is only searched with this comparator and a `K`; a slot is the head of its `S`.
    unsafe { (*slot.cast::<S>()).matches(&*key.cast::<K>()) }
}
impl SlotKey<u32> for HotHead {
    /// Invalidation of the relation with this hash, of every relation for zero.
    fn matches(&self, hash: &u32) -> bool {
        !self.has_relhash || *hash == 0 || self.relhash == *hash
    }
}
unsafe extern "C" fn hot_invalidate_cb(hashvalue: u32) {
    sift_pg_base::ffi_catch_keep!((), {
        let _ = try_with_hot(|st| {
            for i in 0..HOT_SUB_SLOTS {
                let s = st.sub_slots[i];
                if s.in_use && (hashvalue == 0 || s.relhash == hashvalue) {
                    sub_drop(st, i as i16);
                }
            }
            for pool in st.pools_mut() {
                unsafe {
                    sift_pin_cache_drop_if(pool, slot_matches::<HotHead, u32>, (&raw const hashvalue).cast());
                }
            }
        });
    });
}
pub(crate) fn register_pin_cache_kind<K: CacheKind>(
    name: &'static core::ffi::CStr,
    counts: Option<&mut SiftCacheCounts>,
    invalidator: Option<unsafe extern "C" fn(u32)>,
) {
    let kind = Box::leak(Box::new(crate::shared::CCacheKind {
        name: name.as_ptr(),
        oldest: Some(kind_oldest::<K>),
        evict_one: Some(kind_evict_one::<K>),
        evict_all: Some(kind_evict_all::<K>),
        counts: counts.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        bytes: Some(kind_bytes::<K>),
        ctx: ptr::null_mut(),
    }));
    unsafe {
        crate::host::sift_cache_register(kind);
        if let Some(inv) = invalidator {
            sift_f2_invalidator_register(inv);
        }
    }
}
pub(crate) fn registration_counts(
    registered: &mut bool,
    counts: &mut SiftCacheCounts,
) -> Option<NonNull<SiftCacheCounts>> {
    (!core::mem::replace(registered, true)).then(|| NonNull::from(counts))
}
pub(crate) fn ensure_hot_registered() {
    let counts = with_hot(|st| registration_counts(&mut st.registered, &mut st.counts));
    if let Some(mut counts) = counts {
        // SAFETY: the state of the backend lives until the backend ends.
        register_pin_cache_kind::<HotState>(c"scope_hot", Some(unsafe { counts.as_mut() }), Some(hot_invalidate_cb));
    }
}
#[inline]
pub(crate) fn need_covers(have: &CSiftScopeNeedMask, want: &CSiftScopeNeedMask) -> bool {
    (have.meas_mask[0] & want.meas_mask[0]) == want.meas_mask[0]
        && (have.meas_mask[1] & want.meas_mask[1]) == want.meas_mask[1]
        && (have.dim_mask & want.dim_mask) == want.dim_mask
        && (have.map_mask[0] & want.map_mask[0]) == want.map_mask[0]
        && (have.map_mask[1] & want.map_mask[1]) == want.map_mask[1]
        && (have.rollup_mask & want.rollup_mask) == want.rollup_mask
        && {
            let hd = have.dset_mask | u8::from(have.distinct);
            let wd = want.dset_mask | u8::from(want.distinct);
            (hd & wd) == wd
        }
        && (!want.dim_bins || have.dim_bins)
}
#[inline]
pub(crate) fn settled_visible(mv: &HotVis, snap_xmin: u64) -> bool {
    mv.settled && snap_xmin != 0 && (mv.settled_after == 0 || mv.settled_after < snap_xmin)
}
#[inline]
pub(crate) unsafe fn mvcc_matches(mv: &HotVis, snap: Option<&HostSnap>, snap_xmin: u64) -> bool {
    settled_visible(mv, snap_xmin)
        || unsafe {
            sift_snap_vis_equal(&raw const mv.vis, snap.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()))
        }
}
pub(crate) fn build_hot_vis(
    cx: &HostMemCtx,
    snap: Option<&HostSnap>,
    settled: bool,
    settled_after: u64,
) -> Result<HotVis, sift_host::SiftError> {
    unsafe {
        let bytes = sift_snap_vis_bytes(snap.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()));
        let xids = if bytes > 0 {
            alloc_typed_in::<u32>(cx.as_ptr(), bytes / size_of::<u32>(), false)?
        } else {
            ptr::null_mut()
        };
        let vis = sift_snap_vis_copy(snap.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()), xids);
        Ok(HotVis { settled, settled_after, vis })
    }
}
/// Takes the slot that holds `key`, or a free one, and gives it the context `cx`.
///
/// # Safety
/// The selected pool must contain slots of type `S` with a leading cache header.
pub(crate) unsafe fn hot_claim_adopted<'a, S: SlotKey<K>, K>(
    st: &'a mut HotState,
    pool: impl FnOnce(&mut HotState) -> &mut SiftPinCache,
    key: &K,
    cx: Option<&HostMemCtx>,
) -> Option<(&'a mut SiftPinCache, &'a mut S)> {
    let pool = ptr::from_mut(pool(st));
    // SAFETY: the pool belongs to the state, its slots are `S` and live apart from it while the state is borrowed.
    unsafe {
        let slot = sift_pin_cache_replace(pool, slot_matches::<S, K>, ptr::from_ref(key).cast());
        if slot.is_null() {
            return None;
        }
        sift_pin_cache_fill(pool, slot, sift_pg_base::pg::mem::context_ptr(cx));
        Some((&mut *pool, &mut *slot.cast::<S>()))
    }
}
/// A claimed slot that the cache keeps once the transaction commits to it.
pub(crate) struct HotSlotClaim {
    pool: NonNull<SiftPinCache>,
    head: NonNull<HotHead>,
    used: u64,
}
impl HotSlotClaim {
    pub(crate) fn of(pool: &mut SiftPinCache, head: &mut HotHead) -> Self {
        let used = head.slot.used;
        Self { pool: NonNull::from(pool), head: NonNull::from(head), used }
    }
    pub(crate) fn commit(self, cx: Option<&HostMemCtx>) -> Result<(), sift_host::SiftError> {
        // SAFETY: the slots and pools of the backend state live until the backend ends.
        unsafe {
            if !sift_cache_commit()? {
                with_hot(|_st| {
                    let slot = &mut (*self.head.as_ptr()).slot;
                    if slot.in_use && slot.used == self.used && slot.cx == sift_pg_base::pg::mem::context_ptr(cx) {
                        sift_pin_cache_drop(self.pool.as_ptr(), slot);
                    }
                });
            }
        }
        Ok(())
    }
}
/// A hit of a pool, which it counts; a miss for none.
fn counted<'a>(counts: &mut SiftCacheCounts, head: Option<&'a mut HotHead>) -> Option<&'a mut HotHead> {
    match head {
        Some(_) => counts.hits += 1,
        None => counts.misses += 1,
    }
    head
}
pub(crate) struct HotCacheHit<T: ?Sized> {
    pool: NonNull<SiftPinCache>,
    slot: NonNull<SiftCacheSlot>,
    value: NonNull<T>,
}
impl<T: ?Sized> HotCacheHit<T> {
    /// # Safety
    /// The backend pool owns the slot and its value. Pin the hit before any other cache operation.
    pub(crate) unsafe fn lookup(
        counts: &mut SiftCacheCounts,
        pool: &mut SiftPinCache,
        head: Option<&mut HotHead>,
        value: Option<&T>,
    ) -> Option<Self> {
        let head = counted(counts, head)?;
        Some(unsafe { Self::from_slot(pool, &mut head.slot, value?) })
    }
    /// # Safety
    /// The pool owns this live slot and its value until the next cache operation. Pin it first.
    pub(crate) unsafe fn from_slot(pool: &mut SiftPinCache, slot: &mut SiftCacheSlot, value: &T) -> Self {
        Self { pool: NonNull::from(pool), slot: NonNull::from(slot), value: NonNull::from(value) }
    }
    pub(crate) fn pin(self) -> Result<PinnedHotValue<T>, sift_host::SiftError> {
        // SAFETY: the backend slot stays live between lookup and pin. Registration runs outside the state borrow.
        let pin = unsafe { sift_pin_cache_pin(self.pool.as_ptr(), self.slot.as_ptr(), sift_f2b_hook_current_mcxt()) };
        let pin = NonNull::new(pin)
            .ok_or_else(|| sift_host::SiftError::oom("could not pin a scope cache entry", String::new()))?;
        Ok(PinnedHotValue { value: self.value, pin })
    }
}
/// Counts the lookup and marks the hit as used.
pub(crate) fn hit_touched(counts: &mut SiftCacheCounts, pool: &mut SiftPinCache, head: Option<&mut HotHead>) -> bool {
    let Some(head) = counted(counts, head) else { return false };
    // SAFETY: the head is the head of a live slot of the pool.
    unsafe { sift_pin_cache_touch(pool, &mut head.slot) };
    true
}
/// A value of a cache, pinned while this holds it.
pub(crate) struct PinnedHotValue<T: ?Sized> {
    value: NonNull<T>,
    pin: NonNull<SiftCachePin>,
}
impl<T: ?Sized> core::ops::Deref for PinnedHotValue<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the pin keeps the value.
        unsafe { self.value.as_ref() }
    }
}
impl<T: ?Sized> Drop for PinnedHotValue<T> {
    fn drop(&mut self) {
        // SAFETY: this value owns the pin and releases it once.
        unsafe { sift_pin_cache_unpin(self.pin.as_ptr()) };
    }
}
pub(crate) unsafe fn with_hot_sub<T>(key: &CScopeHotSubKey, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    unsafe {
        with_hot(|st| {
            let idx = sub_find(st, key);
            let hit = idx != HOT_SUB_NONE;
            if xs_on() {
                let xs = &mut *sift_scope_xs.as_ptr();
                if hit {
                    xs.hot_sub.hit += 1;
                } else {
                    xs.hot_sub.miss += 1;
                }
            }
            if !hit {
                st.counts.misses += 1;
                return None;
            }
            st.counts.hits += 1;
            st.sub_slots[idx as usize].used = sift_cache_tick();
            if st.sub_lru_head != idx {
                sub_lru_unlink(st, idx);
                sub_lru_push_head(st, idx);
            }
            let slot = &st.sub_slots[idx as usize];
            Some(read(sift_pg_base::guard::opt_slice(slot.bytes, slot.len as usize)))
        })
    }
}
pub(crate) fn copy_hot_sub(key: &CScopeHotSubKey, off: u32, total: u32, dst: &mut [u8]) -> bool {
    unsafe {
        with_hot_sub(key, |bytes| {
            if bytes.len() != total as usize {
                return false;
            }
            let Some(src) = bytes.get(off as usize..).and_then(|tail| tail.get(..dst.len())) else {
                return false;
            };
            dst.copy_from_slice(src);
            true
        })
        .unwrap_or(false)
    }
}
pub(crate) fn hot_put(key_ptr: &CScopeHotSubKey, relhash: u32, bytes: &[u8]) -> Result<bool, sift_host::SiftError> {
    let Ok(len) = u32::try_from(bytes.len()) else {
        return Ok(false);
    };
    unsafe {
        let key = *key_ptr;
        ensure_hot_registered();
        let hit_same_len = with_hot(|st| {
            let idx = sub_find(st, &key);
            if idx != HOT_SUB_NONE {
                if st.sub_slots[idx as usize].len == len {
                    st.sub_slots[idx as usize].used = sift_cache_tick();
                    if st.sub_lru_head != idx {
                        sub_lru_unlink(st, idx);
                        sub_lru_push_head(st, idx);
                    }
                    return true;
                }
                sub_drop(st, idx);
            }
            false
        });
        if hit_same_len {
            return Ok(true);
        }
        if !sift_cache_room((len as usize).max(1))? {
            return Ok(false);
        }
        let mut cx = ptr::null_mut();
        sift_f2b_hook_cache_create_cx_in_current(c"sift cache scope hot stream".as_ptr(), &mut cx)?;
        let copy = alloc_typed_in::<u8>(cx, bytes.len().max(1), false)
            .inspect_err(|_| (sift_pg_f2_storage::host::bindings().crt.sift_cache_delete_context)(cx))?;
        if len > 0 {
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), copy, bytes.len());
        }
        sift_cache_adopt(cx)?;
        let (nidx, used) = with_hot(|st| {
            let existing = sub_find(st, &key);
            if existing != HOT_SUB_NONE {
                sub_drop(st, existing);
            }
            if st.sub_free_head == HOT_SUB_NONE {
                let tail = st.sub_lru_tail;
                sub_drop(st, tail);
            }
            let nidx = st.sub_free_head;
            st.sub_free_head = st.sub_slots[nidx as usize].hash_next;
            let b = sub_hash(&key);
            let old_bhead = st.sub_buckets[b];
            let used = sift_cache_tick();
            st.sub_slots[nidx as usize] = SubChunkSlot {
                in_use: true,
                key,
                relhash,
                len,
                used,
                cx,
                bytes: copy,
                hash_next: old_bhead,
                hash_prev: HOT_SUB_NONE,
                lru_prev: HOT_SUB_NONE,
                lru_next: HOT_SUB_NONE,
            };
            if old_bhead != HOT_SUB_NONE {
                st.sub_slots[old_bhead as usize].hash_prev = nidx;
            }
            st.sub_buckets[b] = nidx;
            sub_lru_push_head(st, nidx);
            (nidx, used)
        });
        let committed = sift_cache_commit()?;
        if !committed {
            with_hot(|st| {
                let s = st.sub_slots[nidx as usize];
                if s.in_use && s.cx == cx && s.used == used {
                    sub_drop(st, nidx);
                }
            });
        }
        Ok(committed)
    }
}
