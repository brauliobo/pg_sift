//! C-ABI FFI replacement for `src/bm25/prefix_cache.c` (process-wide LRU cache of
use super::SiftTermInfo;
use crate::consts::SIFT_KERN_PAD;
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::ffi::CRelFileLocator;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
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
        unsafe { sift_pg_base::guard::write_slice(dst_ptr, src.as_ref()) };
        Self { blocks }
    }
    fn as_ptr(&self) -> *const u8 {
        self.blocks.as_ptr().cast::<u8>()
    }
}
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
unsafe impl Send for PrefixEntry {}
struct PrefixCache {
    next_id: u64,
    entries: HashMap<u64, PrefixEntry>,
    by_key: HashMap<PrefixKey, u64>,
    total_bytes: usize,
}
struct FindIdArgs<'a0> {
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
    key: &'a0 [u8],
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
    fn find_id(
        &self,
        FindIdArgs {
            rel,
            seg_gen,
            header_blk,
            live_ndocs,
            seg_sb_lo,
            seg_sb_hi,
            sb_lo,
            sb_hi,
            scoring,
            min_bound,
            key,
        }: FindIdArgs<'_>,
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
pub extern "C" fn sift_rs_prefix_oldest(_ctx: *mut c_void) -> u64 {
    match PREFIX_CACHE.lock() {
        Ok(g) => g.oldest_tick(),
        Err(e) => e.into_inner().oldest_tick(),
    }
}
pub extern "C" fn sift_rs_prefix_evict_one(_ctx: *mut c_void) -> bool {
    match PREFIX_CACHE.lock() {
        Ok(mut g) => g.evict_one(),
        Err(e) => e.into_inner().evict_one(),
    }
}
pub extern "C" fn sift_rs_prefix_evict_all(_ctx: *mut c_void) {
    match PREFIX_CACHE.lock() {
        Ok(mut g) => g.evict_all(),
        Err(e) => e.into_inner().evict_all(),
    }
}
pub extern "C" fn sift_rs_prefix_bytes(_ctx: *mut c_void) -> usize {
    match PREFIX_CACHE.lock() {
        Ok(g) => g.total_bytes,
        Err(e) => e.into_inner().total_bytes,
    }
}
pub unsafe fn sift_prefix_drop_file(loc: *const CRelFileLocator) {
    let target = unsafe { *loc };
    let mut cache = match PREFIX_CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let (mut to_drop, mut to_stale) = (Vec::new(), Vec::new());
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
fn with_prefix_entry<R>(
    p: &PrefixProbe,
    default: R,
    f: impl FnOnce(u64, &mut PrefixEntry) -> R,
) -> R {
    if p.key.is_null() || p.keylen <= 0 {
        return default;
    }
    let (rel_v, key_bytes) = unsafe {
        (
            *p.rel,
            slice::from_raw_parts(p.key.cast::<u8>(), p.keylen as usize),
        )
    };
    let mut cache = PREFIX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(id) = cache.find_id(FindIdArgs {
        rel: rel_v,
        seg_gen: p.seg_gen,
        header_blk: p.header_blk,
        live_ndocs: p.live_ndocs,
        seg_sb_lo: p.seg_sb_lo,
        seg_sb_hi: p.seg_sb_hi,
        sb_lo: p.sb_lo,
        sb_hi: p.sb_hi,
        scoring: p.scoring,
        min_bound: p.min_bound as u8,
        key: key_bytes,
    }) else {
        return default;
    };
    let Some(e) = cache.entries.get_mut(&id) else {
        return default;
    };
    f(id, e)
}
pub(crate) fn sift_rs_prefix_cache_has(p: &PrefixProbe, lim: c_int) -> bool {
    with_prefix_entry(p, false, |_, e| e.nterms > lim as u64)
}
pub(crate) unsafe fn sift_rs_prefix_cache_pin(
    p: &PrefixProbe,
    info_out: *mut SiftTermInfo,
    left_out: *mut u8,
    blob_out: &mut *const u8,
) -> u64 {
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
pub fn sift_rs_prefix_cache_unpin(entry_id: u64, tick: u64) {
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
#[derive(Debug)]
pub struct SiftRsPrefixCachePutArgs {
    pub rel: *const CRelFileLocator,
    pub seg_gen: u64,
    pub header_blk: u32,
    pub live_ndocs: u64,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub scoring: bool,
    pub min_bound: c_int,
    pub key: *const c_char,
    pub keylen: c_int,
    pub info: *const SiftTermInfo,
    pub blob: *const u8,
    pub left_out: u8,
    pub nterms: u64,
    pub limit_bytes: usize,
    pub tick: u64,
    pub stress: bool,
}
pub unsafe fn sift_rs_prefix_cache_put(
    SiftRsPrefixCachePutArgs {
        rel,
        seg_gen,
        header_blk,
        live_ndocs,
        sb_lo,
        sb_hi,
        scoring,
        min_bound,
        key,
        keylen,
        info,
        blob,
        left_out,
        nterms,
        limit_bytes,
        tick,
        stress,
    }: SiftRsPrefixCachePutArgs,
) {
    unsafe {
        if key.is_null() || keylen <= 0 || limit_bytes == 0 {
            return;
        }
        let (rel_v, key_bytes, info_v) = (
            *rel,
            slice::from_raw_parts(key.cast::<u8>(), keylen as usize),
            *info,
        );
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
            let src = slice::from_raw_parts(blob, blob_len);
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
}
