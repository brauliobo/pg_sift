//! C-ABI FFI replacement for `src/bm25/prefix_cache.c` (process-wide LRU cache of
//! wide-leaf union blobs with 64-byte SIMD alignment and pin-safe deferred eviction).

use sift_abi::ffi::CRelFileLocator;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use super::SiftTermInfo;

use crate::bm25::consts::SIFT_KERN_PAD;

/// 64-byte aligned block storage for SIMD-safe padded posting blobs (100% safe allocation).
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct Align64([u8; 64]);

struct AlignedBlob {
    blocks: Box<[Align64]>,
}

impl AlignedBlob {
    fn from_padded(src: &[u8]) -> Self {
        let total = src.len() + SIFT_KERN_PAD;
        let nblocks = total.div_ceil(64).max(1);
        let mut blocks = vec![Align64([0u8; 64]); nblocks].into_boxed_slice();
        let dst_ptr = blocks.as_mut_ptr().cast::<u8>();
        if !src.is_empty() {
            // SAFETY: `dst_ptr` points to `nblocks * 64 >= src.len()` writable bytes.
            unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, src.len()) };
        }
        Self { blocks }
    }

    fn as_ptr(&self) -> *const u8 {
        self.blocks.as_ptr().cast::<u8>()
    }
}

// SAFETY: `AlignedBlob` owns immutable heap bytes (`Box<[Align64]>`).
unsafe impl Send for AlignedBlob {}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct PrefixKey {
    rel: CRelFileLocator,
    seg_gen: u64,
    header_blk: u32,
    live_ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    scoring: bool,
    min_bound: u8,
    key: Box<[u8]>,
}

struct PrefixEntry {
    key: PrefixKey,
    info: SiftTermInfo,
    blob: Option<AlignedBlob>,
    left_out: u8,
    nterms: u64,
    bytes: usize,
    used: u64,
    stale: bool,
    pins: u32,
}

// SAFETY: `SiftTermInfo.inline_pos` is null for non-inline cached blobs and
// cached union blobs never store interior pointers into caller memory.
unsafe impl Send for PrefixEntry {}

struct PrefixCache {
    next_id: u64,
    entries: HashMap<u64, PrefixEntry>,
    by_key: HashMap<PrefixKey, u64>,
    total_bytes: usize,
}

impl PrefixCache {
    fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
            by_key: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn oldest_tick(&self) -> u64 {
        self.entries
            .values()
            .filter(|e| e.pins == 0 && !e.stale)
            .map(|e| e.used)
            .min()
            .unwrap_or(u64::MAX)
    }

    fn drop_entry(&mut self, id: u64) {
        if let Some(e) = self.entries.remove(&id) {
            if !e.stale {
                self.by_key.remove(&e.key);
            }
            self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
        }
    }

    fn evict_one(&mut self) -> bool {
        let Some((&victim_id, _)) = self
            .entries
            .iter()
            .filter(|(_, e)| e.pins == 0 && !e.stale)
            .min_by_key(|(_, e)| e.used)
        else {
            return false;
        };
        self.drop_entry(victim_id);
        true
    }

    fn evict_all(&mut self) {
        while self.evict_one() {}
    }

    fn ensure_room(&mut self, limit_bytes: usize, need: usize, stress: bool) -> bool {
        if limit_bytes == 0 || need > limit_bytes / 2 {
            return false;
        }
        if stress {
            self.evict_all();
        }
        while self.total_bytes.saturating_add(need) > limit_bytes {
            if !self.evict_one() {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn find_id(
        &self,
        rel: CRelFileLocator,
        seg_gen: u64,
        header_blk: u32,
        live_ndocs: u64,
        seg_sb_lo: u32,
        seg_sb_hi: u32,
        sb_lo: u32,
        sb_hi: u32,
        scoring: bool,
        min_bound: u8,
        key: &[u8],
    ) -> Option<u64> {
        let nr = if sb_lo != seg_sb_lo || sb_hi != seg_sb_hi {
            2
        } else {
            1
        };
        let rlo = [seg_sb_lo, sb_lo];
        let rhi = [seg_sb_hi, sb_hi];
        let nb = if min_bound > 0 { 2 } else { 1 };
        let bounds = [0u8, min_bound];
        let nplain = if scoring { 1 } else { 2 };
        let key_box: Box<[u8]> = key.to_vec().into_boxed_slice();
        for r in 0..nr {
            for &bound in bounds.iter().take(nb) {
                for plain in 0..nplain {
                    let probe = PrefixKey {
                        rel,
                        seg_gen,
                        header_blk,
                        live_ndocs,
                        sb_lo: rlo[r],
                        sb_hi: rhi[r],
                        scoring: plain == 0,
                        min_bound: bound,
                        key: key_box.clone(),
                    };
                    if let Some(&id) = self.by_key.get(&probe)
                        && let Some(e) = self.entries.get(&id)
                        && !e.stale
                    {
                        return Some(id);
                    }
                }
            }
        }
        None
    }
}

static PREFIX_CACHE: LazyLock<Mutex<PrefixCache>> =
    LazyLock::new(|| Mutex::new(PrefixCache::new()));

/// Cache-budget callback: returns oldest unpinned tick.
pub extern "C" fn sift_rs_prefix_oldest(_ctx: *mut c_void) -> u64 {
    match PREFIX_CACHE.lock() {
        Ok(g) => g.oldest_tick(),
        Err(e) => e.into_inner().oldest_tick(),
    }
}

/// Cache-budget callback: evicts least recently used unpinned entry.
pub extern "C" fn sift_rs_prefix_evict_one(_ctx: *mut c_void) -> bool {
    match PREFIX_CACHE.lock() {
        Ok(mut g) => g.evict_one(),
        Err(e) => e.into_inner().evict_one(),
    }
}

/// Cache-budget callback: evicts all unpinned entries.
pub extern "C" fn sift_rs_prefix_evict_all(_ctx: *mut c_void) {
    match PREFIX_CACHE.lock() {
        Ok(mut g) => g.evict_all(),
        Err(e) => e.into_inner().evict_all(),
    }
}

/// Cache-budget callback: reports tracked bytes.
pub extern "C" fn sift_rs_prefix_bytes(_ctx: *mut c_void) -> usize {
    match PREFIX_CACHE.lock() {
        Ok(g) => g.total_bytes,
        Err(e) => e.into_inner().total_bytes,
    }
}

/// Drops (or marks stale while pinned) all cached prefix unions for index file `loc`.
///
/// # Safety
/// `loc` must point to a valid `CRelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_drop_file(loc: *const CRelFileLocator) {
    // SAFETY: `loc` is valid.
    let target = unsafe { *loc };
    let mut cache = match PREFIX_CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let mut to_drop = Vec::new();
    let mut to_stale = Vec::new();
    for (&id, e) in &cache.entries {
        if e.key.rel == target {
            if e.pins > 0 {
                to_stale.push(id);
            } else {
                to_drop.push(id);
            }
        }
    }
    let cache_ref = &mut *cache;
    for id in to_stale {
        if let Some(e) = cache_ref.entries.get_mut(&id)
            && !e.stale
        {
            cache_ref.by_key.remove(&e.key);
            e.stale = true;
        }
    }
    for id in to_drop {
        cache.drop_entry(id);
    }
}

/// Parameters identifying a prefix-union cache probe.
#[derive(Clone, Copy)]
pub(crate) struct PrefixProbe {
    pub(crate) rel: *const CRelFileLocator,
    pub(crate) seg_gen: u64,
    pub(crate) header_blk: u32,
    pub(crate) live_ndocs: u64,
    pub(crate) seg_sb_lo: u32,
    pub(crate) seg_sb_hi: u32,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) scoring: bool,
    pub(crate) min_bound: c_int,
    pub(crate) key: *const c_char,
    pub(crate) keylen: c_int,
}

unsafe fn with_prefix_entry<R>(
    p: &PrefixProbe,
    default: R,
    f: impl FnOnce(u64, &mut PrefixEntry) -> R,
) -> R {
    if p.key.is_null() || p.keylen <= 0 {
        return default;
    }
    // SAFETY: `p.rel` and `p.key[..p.keylen]` are valid.
    let (rel_v, key_bytes) = unsafe {
        (
            *p.rel,
            slice::from_raw_parts(p.key.cast::<u8>(), p.keylen as usize),
        )
    };
    let mut cache = PREFIX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(id) = cache.find_id(
        rel_v,
        p.seg_gen,
        p.header_blk,
        p.live_ndocs,
        p.seg_sb_lo,
        p.seg_sb_hi,
        p.sb_lo,
        p.sb_hi,
        p.scoring,
        p.min_bound as u8,
        key_bytes,
    ) else {
        return default;
    };
    let Some(e) = cache.entries.get_mut(&id) else {
        return default;
    };
    f(id, e)
}

/// Checks if the prefix cache holds an entry with `nterms > lim`.
///
/// # Safety
/// `p.rel` and `p.key[..p.keylen]` must be valid.
pub(crate) unsafe fn sift_rs_prefix_cache_has(p: &PrefixProbe, lim: c_int) -> bool {
    // SAFETY: `p.rel` and `p.key[..p.keylen]` are valid.
    unsafe { with_prefix_entry(p, false, |_, e| e.nterms > lim as u64) }
}

/// Looks up and pins a cached prefix union, returning `entry_id != 0` on hit.
///
/// # Safety
/// `p.rel`, `p.key[..p.keylen]`, `info_out`, `left_out`, `blob_out` must be valid.
pub(crate) unsafe fn sift_rs_prefix_cache_pin(
    p: &PrefixProbe,
    info_out: *mut SiftTermInfo,
    left_out: *mut u8,
    blob_out: *mut *const u8,
) -> u64 {
    // SAFETY: `p.rel` and `p.key[..p.keylen]` are valid.
    unsafe {
        with_prefix_entry(p, 0, |id, e| {
            e.pins += 1;
            let bptr = e.blob.as_ref().map_or(ptr::null(), AlignedBlob::as_ptr);
            *info_out = e.info;
            if !left_out.is_null() {
                *left_out = e.left_out;
            }
            *blob_out = bptr;
            id
        })
    }
}

/// Unpins a previously pinned prefix-cache entry (called from host `MemoryContextCallback`).
pub extern "C" fn sift_rs_prefix_cache_unpin(entry_id: u64, tick: u64) {
    let mut cache = match PREFIX_CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let mut drop_now = false;
    if let Some(e) = cache.entries.get_mut(&entry_id) {
        e.pins = e.pins.saturating_sub(1);
        if e.pins == 0 {
            if e.stale {
                drop_now = true;
            } else {
                e.used = tick;
            }
        }
    }
    if drop_now {
        cache.drop_entry(entry_id);
    }
}

/// Stores a freshly built prefix union blob into the cache.
///
/// # Safety
/// `rel`, `key[..keylen]`, `info` must be valid; `blob` null or readable for `info.post_len`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_prefix_cache_put(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    header_blk: u32,
    live_ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    scoring: bool,
    min_bound: c_int,
    key: *const c_char,
    keylen: c_int,
    info: *const SiftTermInfo,
    blob: *const u8,
    left_out: u8,
    nterms: u64,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) {
    if key.is_null() || keylen <= 0 || limit_bytes == 0 {
        return;
    }
    // SAFETY: `rel`, `key[..keylen]`, and `info` are valid.
    let (rel_v, key_bytes, info_v) = unsafe {
        (
            *rel,
            slice::from_raw_parts(key.cast::<u8>(), keylen as usize),
            *info,
        )
    };
    let blob_len = if blob.is_null() {
        0usize
    } else {
        info_v.post_len as usize
    };
    let entry_bytes = core::mem::size_of::<PrefixEntry>()
        + if blob.is_null() {
            0
        } else {
            blob_len + SIFT_KERN_PAD
        };
    let pk = PrefixKey {
        rel: rel_v,
        seg_gen,
        header_blk,
        live_ndocs,
        sb_lo,
        sb_hi,
        scoring,
        min_bound: min_bound as u8,
        key: key_bytes.to_vec().into_boxed_slice(),
    };
    let mut cache = match PREFIX_CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if cache.by_key.contains_key(&pk) {
        return;
    }
    if !cache.ensure_room(limit_bytes, entry_bytes, stress) {
        return;
    }
    let aligned = if blob.is_null() {
        None
    } else {
        // SAFETY: `blob[..blob_len]` is readable.
        let src = unsafe { slice::from_raw_parts(blob, blob_len) };
        Some(AlignedBlob::from_padded(src))
    };
    let id = cache.next_id;
    cache.next_id += 1;
    cache.by_key.insert(pk.clone(), id);
    cache.entries.insert(
        id,
        PrefixEntry {
            key: pk,
            info: info_v,
            blob: aligned,
            left_out,
            nterms,
            bytes: entry_bytes,
            used: tick,
            stale: false,
            pins: 0,
        },
    );
    cache.total_bytes += entry_bytes;
}
