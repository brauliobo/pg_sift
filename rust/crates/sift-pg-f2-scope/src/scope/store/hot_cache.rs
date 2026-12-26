//! Live Rust FFI implementation replacing `src/col/f2/scope/hot_cache.c`.
//!
//! Uses `crate::sys::compat::flip7_core_root::{cache_slot, vis_snapkey}` directly for
//! pinned-slot LRU pools and MVCC snapshot-visibility keys.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::cell::RefCell;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::CRelFileLocator;
use super::chunk_cow::CScopeHotSubKey;
use super::misc_utils::{sift_scope_xs, xs_on};
use crate::c_host::sift_host_alloc;
use crate::ffi_guard;
use crate::host::sift_pin_cache_bytes;
use crate::host::sift_pin_cache_drop;
use crate::host::sift_pin_cache_drop_all;
use crate::host::sift_pin_cache_drop_if;
use crate::host::sift_pin_cache_fill;
use crate::host::sift_pin_cache_pin;
use crate::host::sift_pin_cache_replace;
use crate::host::sift_pin_cache_touch;
use crate::host::sift_pin_cache_victim;
use crate::host::sift_snap_vis_bytes;
use crate::host::sift_snap_vis_copy;
use crate::host::sift_snap_vis_equal;
use crate::shared::SiftCachePin;
use crate::shared::SiftCacheSlot;
use crate::shared::SiftPinCache;
use sift_pg_base::abi::engine::SiftSnapVisKey;

pub(crate) const HOT_SUB_SLOTS: usize = 1024;
const HOT_SUB_BUCKETS: usize = 2048;
const HOT_SUB_NONE: i16 = -1;
const HOT_STREAM_SLOTS: usize = 32;
const HOT_DV_SLOTS: usize = 64;
const HOT_SLAB_SLOTS: usize = 64;
const HOT_LIVE_SLOTS: usize = 64;

/// Exact C ABI layout of `SiftScopeNeedMask` (48 bytes).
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

/// Exact C ABI layout of `SiftDvDeltaKey` (136 bytes).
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

/// Exact C ABI layout of `SiftSlabCacheKey` (216 bytes).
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

/// Exact C ABI layout of `SiftLiveCubeKey` (128 bytes).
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

#[repr(C)]
pub(crate) struct DvSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftDvDeltaKey,
    pub(crate) val: *mut c_void,
}

#[repr(C)]
pub(crate) struct SlabSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftSlabCacheKey,
    pub(crate) val: *mut c_void,
}

#[repr(C)]
pub(crate) struct LiveCubeSlot {
    pub(crate) h: HotHead,
    pub(crate) mv: HotVis,
    pub(crate) key: CSiftLiveCubeKey,
    pub(crate) cube: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct SiftCacheCounts {
    pub(crate) hits: u64,
    pub(crate) misses: u64,
}

#[repr(C)]
struct SiftCacheKind {
    name: *const c_char,
    oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    counts: *mut SiftCacheCounts,
    bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    ctx: *mut c_void,
}

pub(crate) use super::caches::{
    sift_cache_adopt, sift_cache_commit, sift_cache_cx_bytes, sift_cache_delete_context,
    sift_cache_room, sift_cache_tick,
};

#[inline]
unsafe fn sift_cache_register(kind: *const SiftCacheKind) {
    // SAFETY: `SiftCacheKind` is ABI-identical to `CCacheKind`.
    unsafe { crate::host::sift_cache_register(kind.cast()) };
}

use super::delta_rt::sift_pg_cache_create_cx as sift_f2b_hook_cache_create_cx_in_current;
pub(crate) use super::delta_rt::{
    sift_f2b_hook_dv_delta_copy_in, sift_f2b_hook_dv_entry_nselected,
    sift_f2b_hook_live_cube_copy_in, sift_f2b_hook_scube_copy, sift_f2b_hook_slab_entry_copy_in,
};
use super::pg_leaf::sift_host_current_mcxt as sift_f2b_hook_current_mcxt;
use crate::pg::externs::sift_f2_invalidator_register;

pub(crate) struct HotState {
    registered: bool,
    counts: SiftCacheCounts,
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
        // SAFETY: zero-initializing `#[repr(C)]` slot arrays matches static C BSS arrays.
        let mut exact_slots: Box<[ExactSlot; HOT_STREAM_SLOTS]> =
            unsafe { Box::new(core::mem::zeroed()) };
        // SAFETY: zero-initializing `#[repr(C)]` slot arrays matches static C BSS arrays.
        let mut dv_slots: Box<[DvSlot; HOT_DV_SLOTS]> = unsafe { Box::new(core::mem::zeroed()) };
        // SAFETY: zero-initializing `#[repr(C)]` slot arrays matches static C BSS arrays.
        let mut slab_slots: Box<[SlabSlot; HOT_SLAB_SLOTS]> =
            unsafe { Box::new(core::mem::zeroed()) };
        // SAFETY: zero-initializing `#[repr(C)]` slot arrays matches static C BSS arrays.
        let mut live_slots: Box<[LiveCubeSlot; HOT_LIVE_SLOTS]> =
            unsafe { Box::new(core::mem::zeroed()) };
        fn init_pin_cache<T>(slots: &mut [T]) -> Box<SiftPinCache> {
            // SAFETY: zero-initializing `SiftPinCache`.
            let mut c: Box<SiftPinCache> = unsafe { Box::new(core::mem::zeroed()) };
            c.slots = slots.as_mut_ptr().cast();
            c.stride = size_of::<T>();
            c.n = slots.len() as i32;
            c
        }
        let exact_cache = init_pin_cache(&mut *exact_slots);
        let dv_cache = init_pin_cache(&mut *dv_slots);
        let slab_cache = init_pin_cache(&mut *slab_slots);
        let live_cache = init_pin_cache(&mut *live_slots);

        // SAFETY: zero-initializing `SubChunkSlot` array.
        let mut sub_slots: Box<[SubChunkSlot; HOT_SUB_SLOTS]> =
            unsafe { Box::new(core::mem::zeroed()) };
        for i in 0..HOT_SUB_SLOTS {
            sub_slots[i].hash_next = if i + 1 < HOT_SUB_SLOTS {
                (i + 1) as i16
            } else {
                HOT_SUB_NONE
            };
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

    pub(crate) fn pools_mut(&mut self) -> [*mut SiftPinCache; 4] {
        [
            &raw mut *self.exact_cache,
            &raw mut *self.dv_cache,
            &raw mut *self.slab_cache,
            &raw mut *self.live_cache,
        ]
    }
}

thread_local! {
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
    let mut h = (u64::from(k.locator.rel_number) << 32)
        ^ u64::from(k.locator.db_oid)
        ^ (u64::from(k.locator.spc_oid) << 16);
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
    a.locator == b.locator
        && a.chunk_gen == b.chunk_gen
        && a.stream_id == b.stream_id
        && a.sub_idx == b.sub_idx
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
        // SAFETY: deletes PG MemoryContext owned by dropped sub-chunk slot.
        unsafe { sift_cache_delete_context(cx) };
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
    let mut best_pool: *mut SiftPinCache = ptr::null_mut();
    let mut best_slot: *mut SiftCacheSlot = ptr::null_mut();
    let mut oldest = if st.sub_lru_tail != HOT_SUB_NONE {
        st.sub_slots[st.sub_lru_tail as usize].used
    } else {
        u64::MAX
    };
    for pool in st.pools_mut() {
        // SAFETY: `pool` is a valid pinned cache pool.
        let s = unsafe { sift_pin_cache_victim(pool) };
        if !s.is_null() {
            // SAFETY: `s` is non-null.
            let used = unsafe { (*s).used };
            if used < oldest {
                oldest = used;
                best_pool = pool;
                best_slot = s;
            }
        }
    }
    (best_pool, best_slot, oldest)
}

unsafe extern "C" fn hot_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::ffi_catch_or!(u64::MAX, {
        try_with_hot(|st| hot_victim(st).2).unwrap_or(u64::MAX)
    })
}

unsafe extern "C" fn hot_evict_one_cb(_ctx: *mut c_void) -> bool {
    crate::ffi_catch_or!(false, {
        try_with_hot(|st| {
            let (pool, slot, _) = hot_victim(st);
            if !slot.is_null() {
                // SAFETY: `pool` and `slot` are valid.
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
    })
}

unsafe extern "C" fn hot_evict_all_cb(_ctx: *mut c_void) {
    crate::ffi_catch_or!((), {
        let _ = try_with_hot(|st| {
            while st.sub_lru_tail != HOT_SUB_NONE {
                let tail = st.sub_lru_tail;
                sub_drop(st, tail);
            }
            for pool in st.pools_mut() {
                // SAFETY: `pool` is valid.
                unsafe { sift_pin_cache_drop_all(pool.cast()) };
            }
        });
    });
}

unsafe extern "C" fn hot_bytes_cb(_ctx: *mut c_void) -> usize {
    crate::ffi_catch_or!(0, {
        try_with_hot(|st| {
            let mut bytes = 0usize;
            for s in st.sub_slots.iter() {
                // SAFETY: `s.cx` is null or a valid cache MemoryContext.
                bytes += unsafe { sift_cache_cx_bytes(s.cx) };
            }
            for pool in st.pools_mut() {
                // SAFETY: `pool` is valid.
                bytes += unsafe { sift_pin_cache_bytes(pool.cast()) };
            }
            bytes
        })
        .unwrap_or(0)
    })
}

unsafe extern "C" fn head_inval_hit(s: *const SiftCacheSlot, arg: *const c_void) -> bool {
    // SAFETY: `s` is embedded at offset 0 of `HotHead` and `arg` points to `u32`.
    let (h, hash) = unsafe { (&*(s.cast::<HotHead>()), *(arg.cast::<u32>())) };
    !h.has_relhash || hash == 0 || h.relhash == hash
}

unsafe extern "C" fn hot_invalidate_cb(hashvalue: u32) {
    crate::ffi_catch_or!((), {
        let _ = try_with_hot(|st| {
            for i in 0..HOT_SUB_SLOTS {
                let s = st.sub_slots[i];
                if s.in_use && (hashvalue == 0 || s.relhash == hashvalue) {
                    sub_drop(st, i as i16);
                }
            }
            for pool in st.pools_mut() {
                // SAFETY: `pool` is valid.
                unsafe {
                    sift_pin_cache_drop_if(pool, head_inval_hit, (&raw const hashvalue).cast());
                }
            }
        });
    });
}

pub(crate) fn register_pin_cache_kind(
    name: &'static core::ffi::CStr,
    oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    counts: *mut c_void,
    ctx: *mut c_void,
    invalidator: Option<unsafe extern "C" fn(u32)>,
) {
    let kind = Box::leak(Box::new(SiftCacheKind {
        name: name.as_ptr(),
        oldest,
        evict_one,
        evict_all,
        counts: counts.cast(),
        bytes,
        ctx,
    }));
    // SAFETY: registers static-lifetime `SiftCacheKind` and optional relcache invalidator once.
    unsafe {
        sift_cache_register(kind);
        if let Some(inv) = invalidator {
            sift_f2_invalidator_register(inv);
        }
    }
}

pub(crate) fn ensure_hot_registered() {
    let counts = with_hot(|st| {
        if st.registered {
            None
        } else {
            st.registered = true;
            Some((&raw mut st.counts).cast::<c_void>())
        }
    });
    if let Some(counts) = counts {
        register_pin_cache_kind(
            c"scope_hot",
            Some(hot_oldest_cb),
            Some(hot_evict_one_cb),
            Some(hot_evict_all_cb),
            Some(hot_bytes_cb),
            counts,
            ptr::null_mut(),
            Some(hot_invalidate_cb),
        );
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
pub(crate) unsafe fn mvcc_matches(mv: &HotVis, snap: *const c_void, snap_xmin: u64) -> bool {
    // SAFETY: `sift_snap_vis_equal` validates `snap` and `mv.vis`.
    settled_visible(mv, snap_xmin) || unsafe { sift_snap_vis_equal(&raw const mv.vis, snap) }
}

pub(crate) fn build_hot_vis(
    cx: *mut HostMemCtx,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
) -> Result<HotVis, sift_host::SiftError> {
    // SAFETY: `snap` is a valid PG `Snapshot`.
    let bytes = unsafe { sift_snap_vis_bytes(snap) };
    let xids = if bytes > 0 {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: guarded PG alloc inside `cx`.
        let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 4, false, &mut eb) };
        if p.is_null() {
            return Err(sift_host::SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        p.cast::<u32>()
    } else {
        ptr::null_mut()
    };
    // SAFETY: `xids` has `bytes` writable bytes.
    let vis = unsafe { sift_snap_vis_copy(snap, xids) };
    Ok(HotVis {
        settled,
        settled_after,
        vis,
    })
}

pub(crate) fn hot_claim_adopted(
    pool: *mut SiftPinCache,
    same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    key: *const c_void,
    cx: *mut HostMemCtx,
) -> *mut HotHead {
    // SAFETY: `pool` is a valid pinned cache pool; `cx` (if non-null) was adopted outside `HOT`.
    let s = unsafe { sift_pin_cache_replace(pool, same, key) };
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: fills `s` in `pool`.
    unsafe { sift_pin_cache_fill(pool, s, cx) };
    s.cast::<HotHead>()
}

pub(crate) fn hot_finish_commit(
    pool: *mut SiftPinCache,
    h: *mut HotHead,
    cx: *mut HostMemCtx,
    used: u64,
) {
    // SAFETY: `HOT` borrow is released before `sift_cache_commit()`, which may synchronously
    // invoke `hot_oldest_cb` / `hot_evict_one_cb` on this thread.
    if !unsafe { sift_cache_commit() } {
        with_hot(|_st| {
            // SAFETY: `pool` and `h` belong to `HotState`; verify slot identity before drop.
            unsafe {
                if (*h).slot.in_use && (*h).slot.used == used && (*h).slot.cx == cx {
                    sift_pin_cache_drop(pool, &raw mut (*h).slot);
                }
            }
        });
    }
}

pub(crate) fn hot_hit(
    st: &mut HotState,
    pool: *mut SiftPinCache,
    h: *mut HotHead,
    pin: *mut *mut SiftCachePin,
) -> bool {
    if h.is_null() {
        st.counts.misses += 1;
        return false;
    }
    st.counts.hits += 1;
    if !pin.is_null() {
        // SAFETY: pins slot to `CurrentMemoryContext`.
        unsafe {
            *pin = sift_pin_cache_pin(pool, &raw mut (*h).slot, sift_f2b_hook_current_mcxt());
        }
    } else {
        // SAFETY: updates LRU tick for `h`.
        unsafe { sift_pin_cache_touch(pool, &raw mut (*h).slot) };
    }
    true
}

/// Replaces `sift_scope_hot_sub_get` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `key` and `len` must be valid pointers.
pub(crate) unsafe fn sift_scope_hot_sub_get(
    key: *const CScopeHotSubKey,
    len: *mut u32,
) -> *const u8 {
    // SAFETY: `key` is valid.
    let k = unsafe { *key };
    with_hot(|st| {
        let idx = sub_find(st, &k);
        let hit = idx != HOT_SUB_NONE;
        if xs_on() {
            // SAFETY: updates optional EXPLAIN counter on single-threaded PG backend.
            unsafe {
                let xs = sift_scope_xs.as_ptr();
                if hit {
                    (*xs).hot_sub.hit += 1;
                } else {
                    (*xs).hot_sub.miss += 1;
                }
            }
        }
        if !hit {
            st.counts.misses += 1;
            return ptr::null();
        }
        st.counts.hits += 1;
        // SAFETY: pure tick query.
        st.sub_slots[idx as usize].used = unsafe { sift_cache_tick() };
        if st.sub_lru_head != idx {
            sub_lru_unlink(st, idx);
            sub_lru_push_head(st, idx);
        }
        // SAFETY: `len` is writable.
        unsafe { *len = st.sub_slots[idx as usize].len };
        st.sub_slots[idx as usize].bytes
    })
}

/// Replaces `sift_scope_hot_sub_copy` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `key` and `dst` (`len` bytes) must be valid.
pub(crate) unsafe fn sift_scope_hot_sub_copy(
    key: *const CScopeHotSubKey,
    off: u32,
    len: u32,
    expect_total: u32,
    dst: *mut u8,
) -> bool {
    let mut clen = 0u32;
    // SAFETY: delegates to `sift_scope_hot_sub_get`.
    let cached = unsafe { sift_scope_hot_sub_get(key, &mut clen) };
    if cached.is_null() || clen != expect_total || off > clen || len > clen - off {
        return false;
    }
    if len > 0 {
        // SAFETY: `cached` covers `off..off+len` and `dst` covers `len`.
        unsafe { ptr::copy_nonoverlapping(cached.add(off as usize), dst, len as usize) };
    }
    true
}

/// Replaces `sift_scope_hot_sub_put` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `key`, `bytes` (`len`), `ok_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_hot_sub_put(
    key_ptr: *const CScopeHotSubKey,
    relhash: u32,
    bytes: *const u8,
    len: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `key_ptr` is valid.
        let key = unsafe { *key_ptr };
        ensure_hot_registered();
        let hit_same_len = with_hot(|st| {
            let idx = sub_find(st, &key);
            if idx != HOT_SUB_NONE {
                if st.sub_slots[idx as usize].len == len {
                    // SAFETY: pure tick query.
                    st.sub_slots[idx as usize].used = unsafe { sift_cache_tick() };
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
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = true };
            return Ok(());
        }
        // SAFETY: checks cache budget room with `HOT` unborrowed so eviction callbacks can run.
        if !unsafe { sift_cache_room((len as usize).max(1)) } {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: creates PG cache context inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cache_create_cx_in_current(
                    c"sift cache scope hot stream".as_ptr(),
                    &mut cx,
                    eb,
                )
            }
        })?;
        // SAFETY: allocates copy buffer inside `cx`.
        let copy = unsafe {
            sift_host_alloc(
                cx,
                ptr::null_mut(),
                (len as usize).max(1),
                8,
                false,
                &mut eb,
            )
        }
        .cast::<u8>();
        if copy.is_null() {
            // SAFETY: frees `cx` on OOM.
            unsafe { sift_cache_delete_context(cx) };
            return Err(sift_host::SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        if len > 0 {
            // SAFETY: `bytes` and `copy` each cover `len` bytes.
            unsafe { ptr::copy_nonoverlapping(bytes, copy, len as usize) };
        }
        // SAFETY: adopts `cx` into cache hierarchy with `HOT` unborrowed.
        unsafe { sift_cache_adopt(cx) };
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
            // SAFETY: pure tick query.
            let used = unsafe { sift_cache_tick() };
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
        // SAFETY: commits cache accounting with `HOT` unborrowed so eviction callbacks can run.
        let committed = unsafe { sift_cache_commit() };
        if !committed {
            with_hot(|st| {
                let s = st.sub_slots[nidx as usize];
                if s.in_use && s.cx == cx && s.used == used {
                    sub_drop(st, nidx);
                }
            });
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = committed };
        Ok(())
    })
}
