//! Bounded, key-validated, `'static`, `Arc`-backed Scope Hot Cache matching
//! `src/col/f2/scope/{hot_cache.h,hot_cache_layout.h,hot_cache.c}`.
//!
//! Eliminates all C cross-query dangling pointer / `MemoryContext` lifetime
//! bugs by construction:
//! - Every cached payload is owned via `Arc<[u8]>` / `Arc<T>` (`'static`).
//! - Strict byte-budget LRU eviction (`max_bytes`) across all 5 cache classes.
//! - Generation invalidation (`invalidate_relation`, `invalidate_below_gen`,
//!   `bump_epoch`) prevents stale generations from ever being returned.
//! - MVCC-safe `settled_after < snap_xmin` visibility checks for DV mini-deltas,
//!   L0 slab mini-deltas, and live rebuilt cubes.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};

use sift_f2_cube::shape::{SiftScopeCubeAcc, SiftScopeNeedMask};
use sift_f2_wire::meas_mask::SiftMeasMask;

/// Relation locator key (`RelFileLocator` equivalent).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RelLocatorKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

/// Key for cached decompressed `SCT2` hot headers, 64 KiB sub-chunks, or
/// `SEC_SCOPE_OPT_DIR` 8 KiB blocks (`ScopeHotSubKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct HotSubKey {
    pub locator: RelLocatorKey,
    pub chunk_gen: u64,
    pub stream_id: u32,
    pub sub_idx: u32,
}

/// Key for per-part `variant_exact_mask` memo.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ExactMaskKey {
    pub locator: RelLocatorKey,
    pub part_gen: u64,
}

/// Key for MVCC-safe per-dirty-part DV mini-delta cache (`SiftDvDeltaKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DvDeltaKey {
    pub locator: RelLocatorKey,
    pub summary: RelLocatorKey,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_lsn: u64,
    pub dv_count: u64,
    pub dv_pages: u32,
    pub ord: i32,
    pub meta_gen: u64,
    pub excl_key: i32,
}

/// Owned columnar dead-row mini-delta entry (`SiftDvDeltaEntry`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DvDeltaEntry {
    pub nrows: u32,
    pub selected: Vec<u64>,
    pub nmeas: u16,
    pub ndims: u16,
    pub has_time: bool,
    pub member: Vec<i64>,
    pub time: Vec<i64>,
    pub time_null: Vec<u8>,
    pub dims: Vec<Vec<i64>>,
    pub meas: Vec<Vec<i64>>,
    pub meas_null: Vec<Vec<u8>>,
    pub need: SiftScopeNeedMask,
    pub settled: bool,
    pub settled_after: u64,
    pub snap_id: u64,
}

impl DvDeltaEntry {
    pub fn approx_bytes(&self) -> usize {
        let mut b = self.selected.len() * 8
            + self.member.len() * 8
            + self.time.len() * 8
            + self.time_null.len();
        for d in &self.dims {
            b += d.len() * 8;
        }
        for m in &self.meas {
            b += m.len() * 8;
        }
        for mn in &self.meas_null {
            b += mn.len();
        }
        b.max(64)
    }
}

/// Key for MVCC-safe per-L0-slab live-row + extra-ring mini-delta cache (`SiftSlabCacheKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct SlabCacheKey {
    pub locator: RelLocatorKey,
    pub summary: RelLocatorKey,
    pub part_id: u64,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_lsn: u64,
    pub dv_count: u64,
    pub dv_pages: u32,
    pub scope_key: i64,
    pub keyed: bool,
    pub slab_blk: u32,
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
}

/// Exactness bitmasks for a cached slab entry (`SiftSlabExact`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SlabExactMask {
    pub path: SiftMeasMask,
    pub dim: u32,
    pub map: SiftMeasMask,
}

/// Owned L0 slab mini-delta entry (`SiftSlabCacheEntry`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SlabCacheEntry {
    pub columns: DvDeltaEntry,
    pub nrings: u8,
    pub is_href: bool,
    pub exact: SlabExactMask,
    pub time_min: i64,
    pub time_max: i64,
    pub tid: Vec<u64>,
    pub raw_row: Vec<u32>,
    pub granule: Vec<u32>,
    pub rings: Vec<Vec<i64>>,
    pub ring_null: Vec<Vec<u8>>,
}

impl SlabCacheEntry {
    pub fn approx_bytes(&self) -> usize {
        let mut b = self.columns.approx_bytes()
            + self.tid.len() * 8
            + self.raw_row.len() * 4
            + self.granule.len() * 4;
        for r in &self.rings {
            b += r.len() * 8;
        }
        for rn in &self.ring_null {
            b += rn.len();
        }
        b
    }
}

/// Key for MVCC-safe rebuilt object-live cube cache (`SiftLiveCubeKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LiveCubeKey {
    pub locator: RelLocatorKey,
    pub summary: RelLocatorKey,
    pub meta_gen: u64,
    pub dv_sig: u64,
    pub ord: i32,
    pub excl_leaf: i32,
    pub unfiltered_excl: bool,
    pub distinct: bool,
    pub scope_key: i64,
    pub month_id: i32,
}

#[derive(Clone, Debug)]
struct LiveCubeValue {
    cube: Option<Arc<SiftScopeCubeAcc>>,
    need: SiftScopeNeedMask,
    settled: bool,
    settled_after: u64,
    snap_id: u64,
}

/// Checks whether cached column mask `have` covers `want` (`sift_scope_need_columns_cover`).
#[inline]
pub fn need_columns_cover(have: SiftScopeNeedMask, want: SiftScopeNeedMask) -> bool {
    (have.meas_mask & want.meas_mask) == want.meas_mask
        && (have.dim_mask & want.dim_mask) == want.dim_mask
        && (have.map_mask & want.map_mask) == want.map_mask
}

/// Checks whether cached cube need mask `have` covers `want` (`sift_scope_need_covers`).
#[inline]
pub fn need_covers(have: SiftScopeNeedMask, want: SiftScopeNeedMask) -> bool {
    need_columns_cover(have, want)
        && (have.rollup_mask & want.rollup_mask) == want.rollup_mask
        && (have.want_dset_mask() & want.want_dset_mask()) == want.want_dset_mask()
        && (!want.dim_bins || have.dim_bins)
}

#[inline]
fn settled_visible(
    settled: bool,
    settled_after: u64,
    entry_snap: u64,
    snap_id: u64,
    snap_xmin: u64,
) -> bool {
    if settled {
        snap_xmin != 0 && (settled_after == 0 || settled_after < snap_xmin)
    } else {
        snap_id != 0 && entry_snap == snap_id
    }
}

/// Telemetry counters for [`HotCache`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HotCacheStats {
    pub epoch: u64,
    pub live_bytes: usize,
    pub max_bytes: usize,
    pub sub_entries: usize,
    pub exact_entries: usize,
    pub dv_entries: usize,
    pub slab_entries: usize,
    pub live_cube_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub invalidations: u64,
}

#[derive(Debug)]
struct LruEntry<V> {
    value: V,
    bytes: usize,
    used: u64,
    epoch: u64,
}

#[derive(Debug)]
struct HotCacheInner {
    max_bytes: usize,
    live_bytes: usize,
    clock: u64,
    epoch: u64,
    subs: HashMap<HotSubKey, LruEntry<Arc<[u8]>>>,
    exact: HashMap<ExactMaskKey, LruEntry<u64>>,
    dv: HashMap<DvDeltaKey, LruEntry<Arc<DvDeltaEntry>>>,
    slabs: HashMap<SlabCacheKey, LruEntry<Arc<SlabCacheEntry>>>,
    live_cubes: HashMap<LiveCubeKey, LruEntry<LiveCubeValue>>,
    hits: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
}

impl HotCacheInner {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(4096),
            live_bytes: 0,
            clock: 0,
            epoch: 1,
            subs: HashMap::new(),
            exact: HashMap::new(),
            dv: HashMap::new(),
            slabs: HashMap::new(),
            live_cubes: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1).max(1);
        self.clock
    }

    fn evict_to_fit(&mut self, incoming: usize) {
        while self.live_bytes.saturating_add(incoming) > self.max_bytes {
            let candidates = [
                (1u8, oldest_used(&self.subs)),
                (2u8, oldest_used(&self.dv)),
                (3u8, oldest_used(&self.slabs)),
                (4u8, oldest_used(&self.live_cubes)),
                (5u8, oldest_used(&self.exact)),
            ];
            let Some((bucket, _)) = candidates
                .into_iter()
                .filter_map(|(b, u)| u.map(|t| (b, t)))
                .min_by_key(|&(_, t)| t)
            else {
                break;
            };
            let evicted = match bucket {
                1 => evict_oldest_from(&mut self.subs),
                2 => evict_oldest_from(&mut self.dv),
                3 => evict_oldest_from(&mut self.slabs),
                4 => evict_oldest_from(&mut self.live_cubes),
                5 => evict_oldest_from(&mut self.exact),
                _ => None,
            };
            let Some(freed) = evicted else {
                break;
            };
            self.live_bytes = self.live_bytes.saturating_sub(freed);
            self.evictions += 1;
        }
    }

    fn get_from<K, V, R>(
        &mut self,
        get_map: impl FnOnce(&mut Self) -> &mut HashMap<K, LruEntry<V>>,
        key: &K,
        accept: impl FnOnce(&V) -> Option<R>,
    ) -> Option<R>
    where
        K: Eq + Hash,
    {
        let cur_epoch = self.epoch;
        let tick = self.next_tick();
        let hit = get_map(self).get_mut(key).and_then(|entry| {
            if entry.epoch != cur_epoch {
                return None;
            }
            let out = accept(&entry.value)?;
            entry.used = tick;
            Some(out)
        });
        if hit.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        hit
    }

    fn put_into<K, V>(
        &mut self,
        get_map: impl Fn(&mut Self) -> &mut HashMap<K, LruEntry<V>>,
        key: K,
        value: V,
        sz: usize,
        check_oversize: bool,
        check_fit_after_evict: bool,
    ) -> bool
    where
        K: Eq + Hash,
    {
        if check_oversize && sz > self.max_bytes / 2 {
            return false;
        }
        if let Some(old) = get_map(self).remove(&key) {
            self.live_bytes = self.live_bytes.saturating_sub(old.bytes);
        }
        self.evict_to_fit(sz);
        if check_fit_after_evict && self.live_bytes.saturating_add(sz) > self.max_bytes {
            return false;
        }
        let tick = self.next_tick();
        let epoch = self.epoch;
        self.live_bytes += sz;
        get_map(self).insert(
            key,
            LruEntry {
                value,
                bytes: sz,
                used: tick,
                epoch,
            },
        );
        true
    }
}

fn oldest_used<K, V>(map: &HashMap<K, LruEntry<V>>) -> Option<u64> {
    map.values().map(|e| e.used).min()
}

fn retain_accounting<K, V>(
    map: &mut HashMap<K, LruEntry<V>>,
    freed: &mut usize,
    mut should_drop: impl FnMut(&K) -> bool,
) {
    map.retain(|k, v| {
        let drop = should_drop(k);
        if drop {
            *freed += v.bytes;
        }
        !drop
    });
}

fn evict_oldest_from<K: Copy + Eq + Hash, V>(map: &mut HashMap<K, LruEntry<V>>) -> Option<usize> {
    let victim = map.iter().min_by_key(|(_, e)| e.used).map(|(&k, _)| k)?;
    map.remove(&victim).map(|e| e.bytes)
}

/// Thread-safe, bounded, `'static` `Arc`-backed Scope Hot Cache with
/// generation invalidation.
#[derive(Clone, Debug)]
pub struct HotCache {
    inner: Arc<Mutex<HotCacheInner>>,
}

impl HotCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HotCacheInner::new(max_bytes))),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HotCacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns a cloned `Arc<[u8]>` if present, epoch-valid, and matching `expect_total`.
    pub fn get_sub(&self, key: HotSubKey, expect_total: Option<usize>) -> Option<Arc<[u8]>> {
        self.lock().get_from(
            |g| &mut g.subs,
            &key,
            |v| {
                expect_total
                    .is_none_or(|len| v.len() == len)
                    .then(|| Arc::clone(v))
            },
        )
    }

    /// Inserts a decompressed sub-chunk / hot header / opt-dir block into the hot cache.
    /// Declines oversized payloads exceeding `max_bytes / 2`.
    pub fn put_sub(&self, key: HotSubKey, bytes: Arc<[u8]>) -> bool {
        let sz = bytes.len().max(1);
        self.lock()
            .put_into(|g| &mut g.subs, key, bytes, sz, true, true)
    }

    pub fn get_exact_mask(&self, key: ExactMaskKey) -> Option<u64> {
        self.lock().get_from(|g| &mut g.exact, &key, |&v| Some(v))
    }

    pub fn put_exact_mask(&self, key: ExactMaskKey, mask: u64) {
        self.lock()
            .put_into(|g| &mut g.exact, key, mask, 32, false, false);
    }

    /// Looks up a cached DV mini-delta if MVCC-visible to `(snap_id, snap_xmin)`
    /// and its cached column mask covers `want`.
    pub fn get_dv_delta(
        &self,
        key: DvDeltaKey,
        want: SiftScopeNeedMask,
        snap_id: u64,
        snap_xmin: u64,
    ) -> Option<Arc<DvDeltaEntry>> {
        self.lock().get_from(
            |g| &mut g.dv,
            &key,
            |v| {
                (need_columns_cover(v.need, want)
                    && settled_visible(v.settled, v.settled_after, v.snap_id, snap_id, snap_xmin))
                .then(|| Arc::clone(v))
            },
        )
    }

    pub fn put_dv_delta(&self, key: DvDeltaKey, val: Arc<DvDeltaEntry>) -> bool {
        let sz = val.approx_bytes();
        self.lock()
            .put_into(|g| &mut g.dv, key, val, sz, true, false)
    }

    pub fn get_slab(
        &self,
        key: SlabCacheKey,
        want: SiftScopeNeedMask,
        snap_id: u64,
        snap_xmin: u64,
    ) -> Option<Arc<SlabCacheEntry>> {
        self.lock().get_from(
            |g| &mut g.slabs,
            &key,
            |v| {
                let c = &v.columns;
                (need_columns_cover(c.need, want)
                    && settled_visible(c.settled, c.settled_after, c.snap_id, snap_id, snap_xmin))
                .then(|| Arc::clone(v))
            },
        )
    }

    pub fn put_slab(&self, key: SlabCacheKey, val: Arc<SlabCacheEntry>) -> bool {
        let sz = val.approx_bytes();
        self.lock()
            .put_into(|g| &mut g.slabs, key, val, sz, true, false)
    }

    /// Looks up a cached rebuilt live cube (`Some(Some(cube))` = non-empty hit,
    /// `Some(None)` = cached empty hit, `None` = cache miss).
    pub fn get_live_cube(
        &self,
        key: LiveCubeKey,
        want: SiftScopeNeedMask,
        snap_id: u64,
        snap_xmin: u64,
    ) -> Option<Option<Arc<SiftScopeCubeAcc>>> {
        self.lock().get_from(
            |g| &mut g.live_cubes,
            &key,
            |v| {
                (need_covers(v.need, want)
                    && settled_visible(v.settled, v.settled_after, v.snap_id, snap_id, snap_xmin))
                .then(|| v.cube.as_ref().map(Arc::clone))
            },
        )
    }

    pub fn put_live_cube(
        &self,
        key: LiveCubeKey,
        cube: Option<Arc<SiftScopeCubeAcc>>,
        need: SiftScopeNeedMask,
        settled: bool,
        settled_after: u64,
        snap_id: u64,
    ) -> bool {
        let sz = cube
            .as_ref()
            .map_or(64, |c| 128 + c.leaf.len() * 128 + c.dims.len() * 64);
        self.lock().put_into(
            |g| &mut g.live_cubes,
            key,
            LiveCubeValue {
                cube,
                need,
                settled,
                settled_after,
                snap_id,
            },
            sz,
            true,
            false,
        )
    }

    /// Removes every entry referencing `locator` (`sift_scope_hot_cache_forget`).
    pub fn invalidate_relation(&self, locator: RelLocatorKey) {
        let mut g = self.lock();
        let mut freed = 0usize;
        retain_accounting(&mut g.subs, &mut freed, |k| k.locator == locator);
        retain_accounting(&mut g.exact, &mut freed, |k| k.locator == locator);
        retain_accounting(&mut g.dv, &mut freed, |k| {
            k.locator == locator || k.summary == locator
        });
        retain_accounting(&mut g.slabs, &mut freed, |k| {
            k.locator == locator || k.summary == locator
        });
        retain_accounting(&mut g.live_cubes, &mut freed, |k| {
            k.locator == locator || k.summary == locator
        });
        g.live_bytes = g.live_bytes.saturating_sub(freed);
        g.invalidations += 1;
    }

    /// Evicts entries for `locator` whose generation is strictly below `min_gen`.
    pub fn invalidate_below_gen(&self, locator: RelLocatorKey, min_gen: u64) {
        let mut g = self.lock();
        let mut freed = 0usize;
        retain_accounting(&mut g.subs, &mut freed, |k| {
            k.locator == locator && k.chunk_gen < min_gen
        });
        retain_accounting(&mut g.exact, &mut freed, |k| {
            k.locator == locator && k.part_gen < min_gen
        });
        retain_accounting(&mut g.dv, &mut freed, |k| {
            (k.locator == locator || k.summary == locator) && k.meta_gen < min_gen
        });
        retain_accounting(&mut g.slabs, &mut freed, |k| {
            (k.locator == locator || k.summary == locator) && k.meta_gen < min_gen
        });
        retain_accounting(&mut g.live_cubes, &mut freed, |k| {
            (k.locator == locator || k.summary == locator) && k.meta_gen < min_gen
        });
        g.live_bytes = g.live_bytes.saturating_sub(freed);
        g.invalidations += 1;
    }

    /// Atomically bumps the global cache generation epoch, invalidating all
    /// prior entries and clearing backing maps.
    pub fn bump_epoch(&self) -> u64 {
        let mut g = self.lock();
        g.epoch = g.epoch.wrapping_add(1).max(1);
        g.subs.clear();
        g.exact.clear();
        g.dv.clear();
        g.slabs.clear();
        g.live_cubes.clear();
        g.live_bytes = 0;
        g.invalidations += 1;
        g.epoch
    }

    pub fn stats(&self) -> HotCacheStats {
        let g = self.lock();
        HotCacheStats {
            epoch: g.epoch,
            live_bytes: g.live_bytes,
            max_bytes: g.max_bytes,
            sub_entries: g.subs.len(),
            exact_entries: g.exact.len(),
            dv_entries: g.dv.len(),
            slab_entries: g.slabs.len(),
            live_cube_entries: g.live_cubes.len(),
            hits: g.hits,
            misses: g.misses,
            evictions: g.evictions,
            invalidations: g.invalidations,
        }
    }
}
