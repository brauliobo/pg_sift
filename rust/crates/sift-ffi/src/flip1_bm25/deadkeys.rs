//! C-ABI FFI replacement for `src/bm25/deadkeys.c` (per-backend dead-doc and
//! tightened live block-bound LRU cache + row max-bound computation).

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use core::ffi::{c_int, c_void};

use super::{SiftBm25, swar_pc64};

const SIFT_BLK_PAGES: usize = 16;
const SIFT_BLKS_PER_SB: usize = 16;
const DEAD_BLOCK_BYTES: usize = 4 + SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 8;
const BOUND_ENTRY_BYTES: usize = 16 + SIFT_BLKS_PER_SB;

use crate::r3_bm25_ffi::kernels::sift_kern_bound_u8;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct DeadKey {
    rel: CRelFileLocator,
    seg_gen: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct BoundKey {
    term_off: u64,
    sb: u32,
}

struct DeadSeg {
    used: u64,
    bytes: usize,
    blocks: HashMap<u32, [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES]>,
    bounds: HashMap<BoundKey, [u8; SIFT_BLKS_PER_SB]>,
}

struct DeadkeysCache {
    segs: HashMap<DeadKey, DeadSeg>,
    total_bytes: usize,
}

impl DeadkeysCache {
    fn new() -> Self {
        Self {
            segs: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn oldest_tick(&self) -> u64 {
        self.segs.values().map(|s| s.used).min().unwrap_or(u64::MAX)
    }

    fn evict_one(&mut self) -> bool {
        let Some((&victim, _)) = self.segs.iter().min_by_key(|(_, s)| s.used) else {
            return false;
        };
        if let Some(removed) = self.segs.remove(&victim) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }

    fn evict_all(&mut self) {
        self.segs.clear();
        self.total_bytes = 0;
    }

    fn ensure_room(&mut self, limit_bytes: usize, need: usize, stress: bool) -> bool {
        if limit_bytes == 0 || need > limit_bytes {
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
}

static DEADKEYS: LazyLock<Mutex<DeadkeysCache>> =
    LazyLock::new(|| Mutex::new(DeadkeysCache::new()));

/// Cache-budget callback: returns oldest tick across cached dead-doc segments.
pub extern "C" fn sift_rs_deadkeys_oldest(_ctx: *mut c_void) -> u64 {
    match DEADKEYS.lock() {
        Ok(g) => g.oldest_tick(),
        Err(e) => e.into_inner().oldest_tick(),
    }
}

/// Cache-budget callback: evicts least recently used dead-doc segment.
pub extern "C" fn sift_rs_deadkeys_evict_one(_ctx: *mut c_void) -> bool {
    match DEADKEYS.lock() {
        Ok(mut g) => g.evict_one(),
        Err(e) => e.into_inner().evict_one(),
    }
}

/// Cache-budget callback: evicts all dead-doc segments.
pub extern "C" fn sift_rs_deadkeys_evict_all(_ctx: *mut c_void) {
    match DEADKEYS.lock() {
        Ok(mut g) => g.evict_all(),
        Err(e) => e.into_inner().evict_all(),
    }
}

/// Cache-budget callback: reports tracked bytes in dead-doc cache.
pub extern "C" fn sift_rs_deadkeys_bytes(_ctx: *mut c_void) -> usize {
    match DEADKEYS.lock() {
        Ok(g) => g.total_bytes,
        Err(e) => e.into_inner().total_bytes,
    }
}

fn with_deadkeys_mut<R>(f: impl FnOnce(&mut DeadkeysCache) -> R) -> R {
    let mut cache = DEADKEYS.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut cache)
}

fn dead_seg_insert(
    cache: &mut DeadkeysCache,
    dk: DeadKey,
    exists: bool,
    limit_bytes: usize,
    entry_bytes: usize,
    tick: u64,
    stress: bool,
) -> Option<&mut DeadSeg> {
    if !exists && !cache.ensure_room(limit_bytes, entry_bytes, stress) {
        return None;
    }
    Some(cache.segs.entry(dk).or_insert_with(|| DeadSeg {
        used: tick,
        bytes: 0,
        blocks: HashMap::new(),
        bounds: HashMap::new(),
    }))
}

#[allow(clippy::too_many_arguments)]
fn note_seg_map<K: Eq + core::hash::Hash, V>(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    key: K,
    limit_bytes: usize,
    entry_bytes: usize,
    tick: u64,
    stress: bool,
    map_of: impl Fn(&mut DeadSeg) -> &mut HashMap<K, V>,
    init: impl FnOnce() -> V,
    update: impl FnOnce(&mut V),
) {
    let dk = DeadKey {
        // SAFETY: `rel` is valid.
        rel: unsafe { *rel },
        seg_gen,
    };
    with_deadkeys_mut(|cache| {
        let exists = cache
            .segs
            .get_mut(&dk)
            .is_some_and(|s| map_of(s).contains_key(&key));
        let Some(seg) = dead_seg_insert(cache, dk, exists, limit_bytes, entry_bytes, tick, stress)
        else {
            return;
        };
        let mut added = 0usize;
        let v = map_of(seg).entry(key).or_insert_with(|| {
            added = entry_bytes;
            init()
        });
        update(v);
        seg.used = tick;
        seg.bytes += added;
        cache.total_bytes += added;
    });
}

/// Records a dead document key `(rel, seg_gen, key)` in the backend deadkeys cache.
///
/// # Safety
/// `rel` must point to a valid `CRelFileLocator`.
pub unsafe extern "C" fn sift_rs_deadkeys_note(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    key: u64,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) {
    let page = (key >> 16) as u32;
    let block = page / SIFT_BLK_PAGES as u32;
    let off = ((key & 0xffff) as i32) - 1;
    if limit_bytes == 0 || !(0..(SIFT_OFFMASK_WORDS * 64) as i32).contains(&off) {
        return;
    }
    note_seg_map(
        rel,
        seg_gen,
        block,
        limit_bytes,
        DEAD_BLOCK_BYTES,
        tick,
        stress,
        |s| &mut s.blocks,
        || [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
        |blk| {
            let pg = (page as usize) % SIFT_BLK_PAGES;
            let off_u = off as usize;
            blk[pg][off_u / 64] |= 1u64 << (off_u % 64);
        },
    );
}

/// Clears cached dead docs for `(rel, seg_gen, sb, b)` from `res[16][8]`.
///
/// # Safety
/// `rel` must be valid; `res` must point to `16 * 8` writable `u64` words.
pub unsafe extern "C" fn sift_rs_deadkeys_clear(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    sb: u32,
    b: c_int,
    res: *mut [u64; SIFT_OFFMASK_WORDS],
    tick: u64,
) -> bool {
    let dk = DeadKey {
        // SAFETY: `rel` is valid.
        rel: unsafe { *rel },
        seg_gen,
    };
    let block = sb * (SIFT_BLKS_PER_SB as u32) + (b as u32);
    with_deadkeys_mut(|cache| {
        let Some(seg) = cache.segs.get_mut(&dk) else {
            return false;
        };
        let Some(dead_off) = seg.blocks.get(&block) else {
            return false;
        };
        // SAFETY: `res` points to `SIFT_BLK_PAGES` rows of `[u64; 8]`.
        let out = unsafe { core::slice::from_raw_parts_mut(res, SIFT_BLK_PAGES) };
        for pg in 0..SIFT_BLK_PAGES {
            for w in 0..SIFT_OFFMASK_WORDS {
                out[pg][w] &= !dead_off[pg][w];
            }
        }
        seg.used = tick;
        true
    })
}

/// Returns true when the segment has any cached tightened live bounds.
///
/// # Safety
/// `rel` must be valid.
pub unsafe extern "C" fn sift_rs_deadkeys_has_bounds(
    rel: *const CRelFileLocator,
    seg_gen: u64,
) -> bool {
    let dk = DeadKey {
        // SAFETY: `rel` is valid.
        rel: unsafe { *rel },
        seg_gen,
    };
    with_deadkeys_mut(|cache| cache.segs.get(&dk).is_some_and(|s| !s.bounds.is_empty()))
}

/// Applies cached tightened live bounds onto `disk[16]` into `out[16]`.
///
/// # Safety
/// `rel`, `disk` (16 bytes), and `out` (16 bytes) must be valid.
pub unsafe extern "C" fn sift_rs_deadkeys_apply_bounds(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    term_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
    tick: u64,
) -> bool {
    let dk = DeadKey {
        // SAFETY: `rel` is valid.
        rel: unsafe { *rel },
        seg_gen,
    };
    let bk = BoundKey { term_off, sb };
    with_deadkeys_mut(|cache| {
        let Some(seg) = cache.segs.get_mut(&dk) else {
            return false;
        };
        let Some(cached) = seg.bounds.get(&bk) else {
            return false;
        };
        // SAFETY: `disk` and `out` point to 16 bytes each.
        unsafe {
            for (b, &cb) in cached.iter().enumerate() {
                *out.add(b) = (*disk.add(b)).min(cb);
            }
        }
        seg.used = tick;
        true
    })
}

/// Records a tightened live bound for `(rel, seg_gen, term_off, sb, b)`.
///
/// # Safety
/// `rel` must be valid.
pub unsafe extern "C" fn sift_rs_deadkeys_note_bound(
    rel: *const CRelFileLocator,
    seg_gen: u64,
    term_off: u64,
    sb: u32,
    b: c_int,
    bound: u8,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) {
    if limit_bytes == 0 || !(0..SIFT_BLKS_PER_SB as c_int).contains(&b) || bound == 255 {
        return;
    }
    note_seg_map(
        rel,
        seg_gen,
        BoundKey { term_off, sb },
        limit_bytes,
        BOUND_ENTRY_BYTES,
        tick,
        stress,
        |s| &mut s.bounds,
        || [255u8; SIFT_BLKS_PER_SB],
        |entry| {
            if bound < entry[b as usize] {
                entry[b as usize] = bound;
            }
        },
    );
}

/// Drops all cached dead-doc entries for index file `loc`.
///
/// # Safety
/// `loc` must be a valid `CRelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deadkeys_drop_file(loc: *const CRelFileLocator) {
    // SAFETY: `loc` is valid.
    let target = unsafe { *loc };
    let mut cache = match DEADKEYS.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let mut freed = 0usize;
    cache.segs.retain(|k, v| {
        if k.rel == target {
            freed += v.bytes;
            false
        } else {
            true
        }
    });
    cache.total_bytes = cache.total_bytes.saturating_sub(freed);
}

/// Computes the maximum u8 BM25 bound across live postings of one page row.
///
/// # Safety
/// `bm`, `all_row[8]`, `live_row[8]`, `drow[512]`, `rankp` must be valid; `tf` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_row_max_bound(
    bm: *const SiftBm25,
    all_row: *const u64,
    live_row: *const u64,
    tf: *const u8,
    drow: *const u16,
    mut max_q: u8,
    cur_bound: u8,
    rankp: *mut u32,
) -> u8 {
    // SAFETY: `rankp` is valid and readable/writable.
    let mut rank = unsafe { *rankp };
    for w in 0..SIFT_OFFMASK_WORDS {
        // SAFETY: `all_row` and `live_row` have 8 `u64` words.
        let (mut all, live) = unsafe { (*all_row.add(w), *live_row.add(w)) };
        if all == 0 {
            continue;
        }
        if live == 0 {
            rank += swar_pc64(all);
            continue;
        }
        while all != 0 {
            let bit = all.trailing_zeros() as usize;
            let m = 1u64 << bit;
            if (live & m) != 0 {
                let tf_val = if tf.is_null() {
                    1u32
                } else {
                    // SAFETY: `tf` is non-null and covers `rank`.
                    u32::from(unsafe { *tf.add(rank as usize) })
                };
                // SAFETY: `w * 64 + bit < 512`.
                let dl_val = u32::from(unsafe { *drow.add(w * 64 + bit) });
                // SAFETY: `bm` is valid.
                let q = unsafe { sift_kern_bound_u8(bm.cast(), tf_val, dl_val) };
                if q > max_q {
                    max_q = q;
                    if max_q >= cur_bound {
                        // SAFETY: `rankp` is writable.
                        unsafe { *rankp = rank };
                        return cur_bound;
                    }
                }
            }
            rank += 1;
            all &= all - 1;
        }
    }
    // SAFETY: `rankp` is writable.
    unsafe { *rankp = rank };
    max_q
}
