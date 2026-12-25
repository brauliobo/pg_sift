//! Per-backend `ManifestCache`: snapshot memoization keyed by
//! `(rel_id, manifest_version, scope_dir_gen)` with zero-copy `Arc<ManifestSnapshot>`,
//! incremental per-partition `PartList` refresh (re-reading only partitions whose
//! `manifest_gen` moved), and LRU byte-budget eviction.
//!
//! Mirrors `src/col/f2/cache.{h,c}` and `src/col/f2/meta_plan.c`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use sift_host::{Host, RelHandle, SiftError};

use crate::meta::MetaPage;
use crate::partdir::{leaf_search, read_range};
use crate::partlist::read_partlist;
use crate::scopedir::read_scope_dir;
use crate::wire::{SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry};

/// Immutable cached partition descriptor list (`SiftPlanPartList`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub parts: Arc<[SiftPartDesc]>,
}

/// Immutable per-version manifest snapshot shared via zero-copy `Arc` (`SiftPlanSnapshot`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestSnapshot {
    pub rel_id: u64,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub partitions: Arc<[SiftPartitionEntry]>,
    pub partlists: Arc<[CachedPartList]>,
    pub scopes: Arc<[SiftManifestScopeRef]>,
    pub approx_bytes: usize,
}

impl ManifestSnapshot {
    /// Binary searches partitions in key order for the partition containing `key`.
    pub fn find_partition_idx(&self, key: &crate::bounds::BoundBytes) -> Option<usize> {
        if self.partitions.is_empty() {
            return None;
        }
        Some(leaf_search(&self.partitions, key))
    }

    /// Returns the cached `PartList` slice for partition index `idx`.
    pub fn parts_at(&self, idx: usize) -> Option<&[SiftPartDesc]> {
        self.partlists.get(idx).map(|pl| pl.parts.as_ref())
    }
}

/// Cache telemetry matching `SiftPlanCacheStats`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ManifestCacheStats {
    pub hits: u64,
    pub refreshes: u64,
    pub builds: u64,
    pub partlists_read: u64,
    pub evictions: u64,
}

/// Per-backend bounded LRU manifest snapshot cache.
#[derive(Debug)]
pub struct ManifestCache {
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<u64, Arc<ManifestSnapshot>>,
    lru: VecDeque<u64>,
    stats: ManifestCacheStats,
}

impl Default for ManifestCache {
    fn default() -> Self {
        Self::new(8 * 1024 * 1024)
    }
}

impl ManifestCache {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes: budget_bytes.max(4096),
            used_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
            stats: ManifestCacheStats::default(),
        }
    }

    #[inline]
    pub const fn stats(&self) -> ManifestCacheStats {
        self.stats
    }

    #[inline]
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Drops any cached snapshot for `rel_id` (`sift_plan_cache_forget`).
    pub fn forget(&mut self, rel_id: u64) {
        if let Some(old) = self.entries.remove(&rel_id) {
            self.used_bytes = self.used_bytes.saturating_sub(old.approx_bytes);
            self.lru.retain(|&id| id != rel_id);
        }
    }

    /// Drops every cached snapshot (`sift_plan_cache_evict_all`).
    pub fn evict_all(&mut self) {
        self.stats.evictions += self.entries.len() as u64;
        self.entries.clear();
        self.lru.clear();
        self.used_bytes = 0;
    }

    /// Returns a zero-copy `Arc<ManifestSnapshot>` matching Block 0's current
    /// `(manifest_version, scope_dir_gen)`.
    ///
    /// - Fast path: if cached snapshot matches Block 0 version + `scope_dir_gen`,
    ///   returns `Arc::clone` with zero `PartDir`/`PartList` reads.
    /// - Incremental refresh: when `manifest_version` advanced, reuses `Arc<[SiftPartDesc]>`
    ///   for every partition whose `(part_id, manifest_gen)` is unchanged!
    pub fn get_or_refresh<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        rel_id: u64,
    ) -> Result<Arc<ManifestSnapshot>, SiftError> {
        let meta = MetaPage::read(host, rel, None, false)?;
        let ver = meta.data.manifest_version;
        let sgen = meta.data.scope_dir_gen;

        if let Some(existing) = self.entries.get(&rel_id)
            && existing.manifest_version == ver
            && existing.scope_dir_gen == sgen
        {
            self.stats.hits += 1;
            let hit = Arc::clone(existing);
            self.touch_lru(rel_id);
            return Ok(hit);
        }

        let prev = self.entries.get(&rel_id).cloned();
        let mut prev_lists: HashMap<(u64, u64), Arc<[SiftPartDesc]>> = HashMap::new();
        if let Some(ref p) = prev {
            for pl in p.partlists.iter() {
                prev_lists.insert((pl.part_id, pl.manifest_gen), Arc::clone(&pl.parts));
            }
            self.stats.refreshes += 1;
        } else {
            self.stats.builds += 1;
        }

        let mr = read_range(host, rel, &meta, None, None, false, false)?;
        let mut partlists = Vec::with_capacity(mr.entries.len());
        let mut approx_bytes = mr.entries.len() * core::mem::size_of::<SiftPartitionEntry>();

        for e in &mr.entries {
            let parts_arc = if let Some(reused) = prev_lists.get(&(e.part_id, e.manifest_gen)) {
                Arc::clone(reused)
            } else {
                self.stats.partlists_read += 1;
                let pl = read_partlist(host, rel, e, meta.data.high_water.max(64) as usize)?;
                Arc::from(pl.parts.into_boxed_slice())
            };
            approx_bytes += parts_arc.len() * core::mem::size_of::<SiftPartDesc>();
            partlists.push(CachedPartList {
                part_id: e.part_id,
                manifest_gen: e.manifest_gen,
                parts: parts_arc,
            });
        }

        let scopes_arc: Arc<[SiftManifestScopeRef]> = match prev {
            Some(ref p) if p.scope_dir_gen == sgen => Arc::clone(&p.scopes),
            _ => {
                let sd = read_scope_dir(host, rel, &meta.data)?;
                Arc::from(sd.refs.into_boxed_slice())
            }
        };
        approx_bytes += scopes_arc.len() * core::mem::size_of::<SiftManifestScopeRef>();

        let snap = Arc::new(ManifestSnapshot {
            rel_id,
            manifest_version: ver,
            scope_dir_gen: sgen,
            total_rows: meta.data.total_rows,
            total_dead: meta.data.total_dead,
            total_bytes: meta.data.total_bytes,
            partitions: Arc::from(mr.entries.into_boxed_slice()),
            partlists: Arc::from(partlists.into_boxed_slice()),
            scopes: scopes_arc,
            approx_bytes,
        });

        // Insert if within budget; otherwise return private snapshot without polluting cache.
        if approx_bytes <= self.budget_bytes {
            self.forget(rel_id);
            while self.used_bytes + approx_bytes > self.budget_bytes {
                let Some(victim) = self.lru.pop_front() else {
                    break;
                };
                if let Some(old) = self.entries.remove(&victim) {
                    self.used_bytes = self.used_bytes.saturating_sub(old.approx_bytes);
                    self.stats.evictions += 1;
                }
            }
            self.used_bytes += approx_bytes;
            self.entries.insert(rel_id, Arc::clone(&snap));
            self.lru.push_back(rel_id);
        }

        Ok(snap)
    }

    fn touch_lru(&mut self, rel_id: u64) {
        self.lru.retain(|&id| id != rel_id);
        self.lru.push_back(rel_id);
    }
}
