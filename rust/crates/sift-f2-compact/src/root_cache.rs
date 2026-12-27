//! Per-backend budgeted LRU cache for decoded Format 2.3 `TransformRoot` views.
//!
//! Replaces the `HTAB` + `SiftPinLru` + `MemoryContext` machinery in
//! `src/col/f2/compact/transform_root_cache.c` with safe, `#![forbid(unsafe_code)]` Rust.

use std::collections::HashMap;

use crate::xform_wire::{ParsedRootLayout, parse_root_bytes_layout};

/// Stable relation key matching PG `RelFileLocator`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

/// Mirror of `SiftExtent` (8 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheExtent {
    pub start: u32,
    pub nblocks: u32,
}

/// Mirror of `SiftManifestScopeRef` (16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeRefKey {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

/// Stable handle identifying a pinned entry inside [`RootCache`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RootPinId(pub u64);

/// One cached decoded `TransformRoot` entry.
///
/// `raw` is a heap-allocated `Box<[u8]>` so moving `RootCacheEntry` between
/// `active` and `retired` maps never moves the underlying byte buffer; any
/// C-ABI pointers into `raw` remain valid until `pins` reaches 0 after retirement.
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct RootCacheEntry {
    pub id: u64,
    pub locator: RelLocator,
    pub scope_dir_gen: u64,
    pub scope_dir_blk: u32,
    pub scope_ref: ScopeRefKey,
    pub layout: ParsedRootLayout,
    pub raw: Box<[u8]>,
    pub extents: Vec<CacheExtent>,
    pub bytes: usize,
    pub used: u64,
    pub pins: u32,
    pub retired: bool,
}

/// Result of a cache hit/pin operation.
#[derive(Copy, Clone, Debug)]
pub struct PinnedRootRef<'a> {
    pub pin_id: RootPinId,
    pub scope_ref: &'a ScopeRefKey,
    pub layout: ParsedRootLayout,
    pub raw: &'a [u8],
    pub extents: &'a [CacheExtent],
}

/// Per-backend budgeted LRU cache for decoded `TransformRoot` buffers.
#[derive(Debug, Default)]
pub struct RootCache {
    next_id: u64,
    active: HashMap<RelLocator, RootCacheEntry>,
    retired: HashMap<u64, RootCacheEntry>,
    pin_index: HashMap<u64, RelLocator>,
    total_bytes: usize,
}

impl RootCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Oldest `used` tick among unpinned (`pins == 0`) active entries, or `u64::MAX`.
    pub fn oldest_evictable_tick(&self) -> u64 {
        self.active
            .values()
            .filter(|e| e.pins == 0 && !e.retired)
            .map(|e| e.used)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Evicts the least-recently-used unpinned active entry.
    pub fn evict_one(&mut self) -> bool {
        let victim = self
            .active
            .iter()
            .filter(|(_, e)| e.pins == 0 && !e.retired)
            .min_by_key(|(_, e)| e.used)
            .map(|(&loc, _)| loc);
        if let Some(loc) = victim {
            self.retire_by_locator(loc);
            true
        } else {
            false
        }
    }

    /// Retires the active entry for `locator` (if any).
    pub fn invalidate(&mut self, locator: RelLocator) {
        self.retire_by_locator(locator);
    }

    fn retire_by_locator(&mut self, locator: RelLocator) {
        if let Some(mut e) = self.active.remove(&locator) {
            self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
            e.retired = true;
            if e.pins == 0 {
                self.pin_index.remove(&e.id);
            } else {
                self.retired.insert(e.id, e);
            }
        }
    }

    /// Updates a cached entry's scope ref in place after a root relocation, or retires it on mismatch.
    pub fn repoint(
        &mut self,
        locator: RelLocator,
        old_header_blk: u32,
        old_meta_gen: u64,
        new_ref: ScopeRefKey,
        invalid_blk: u32,
    ) {
        let matches = self.active.get(&locator).is_some_and(|e| {
            e.scope_ref.header_blk == old_header_blk && e.scope_ref.meta_gen == old_meta_gen
        });
        if matches {
            if let Some(e) = self.active.get_mut(&locator) {
                e.scope_ref = new_ref;
                e.scope_dir_gen = 0;
                e.scope_dir_blk = invalid_blk;
                e.extents.clear();
            }
        } else {
            self.retire_by_locator(locator);
        }
    }

    /// Fast lookup by `(locator, scope_dir_gen, scope_dir_blk)`. Pins the entry on hit.
    pub fn lookup_fast(
        &mut self,
        locator: RelLocator,
        scope_dir_gen: u64,
        scope_dir_blk: u32,
        tick: u64,
    ) -> Option<PinnedRootRef<'_>> {
        let hit = self.active.get(&locator).is_some_and(|e| {
            e.scope_dir_gen != 0
                && e.scope_dir_gen == scope_dir_gen
                && e.scope_dir_blk == scope_dir_blk
        });
        if !hit {
            return None;
        }
        self.pin_active(locator, tick)
    }

    /// Secondary lookup after reading the scope ref: updates `(scope_dir_gen, scope_dir_blk)` on match.
    pub fn lookup_by_ref(
        &mut self,
        locator: RelLocator,
        header_blk: u32,
        meta_gen: u64,
        new_scope_dir_gen: Option<(u64, u32)>,
        tick: u64,
    ) -> Option<PinnedRootRef<'_>> {
        let hit = self.active.get(&locator).is_some_and(|e| {
            e.scope_ref.header_blk == header_blk && e.scope_ref.meta_gen == meta_gen
        });
        if !hit {
            return None;
        }
        if let Some((gen_v, blk)) = new_scope_dir_gen
            && let Some(e) = self.active.get_mut(&locator)
        {
            e.scope_dir_gen = gen_v;
            e.scope_dir_blk = blk;
        }
        self.pin_active(locator, tick)
    }

    fn pin_active(&mut self, locator: RelLocator, tick: u64) -> Option<PinnedRootRef<'_>> {
        let e = self.active.get_mut(&locator)?;
        e.pins = e.pins.saturating_add(1);
        e.used = tick;
        Some(PinnedRootRef {
            pin_id: RootPinId(e.id),
            scope_ref: &e.scope_ref,
            layout: e.layout,
            raw: &e.raw,
            extents: &e.extents,
        })
    }

    /// Computes entry memory footprint matching PG context sizing.
    pub fn estimate_entry_bytes(raw_len: usize, nextents: usize) -> usize {
        raw_len
            .saturating_add(nextents.saturating_mul(core::mem::size_of::<CacheExtent>()))
            .saturating_add(256)
    }

    /// Validates `raw` and installs a new entry. If `bytes <= limit_bytes`, caches it;
    /// otherwise keeps it in `retired` only when `pin` is true.
    #[allow(clippy::too_many_arguments)]
    pub fn install(
        &mut self,
        locator: RelLocator,
        scope_dir_gen: u64,
        scope_dir_blk: u32,
        scope_ref: ScopeRefKey,
        raw: &[u8],
        extents: &[CacheExtent],
        limit_bytes: usize,
        tick: u64,
        pin: bool,
    ) -> Result<Option<PinnedRootRef<'_>>, crate::xform_wire::RootParseErr> {
        let layout = parse_root_bytes_layout(raw)?;
        let bytes = Self::estimate_entry_bytes(raw.len(), extents.len());
        self.retire_by_locator(locator);

        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let entry = RootCacheEntry {
            id,
            locator,
            scope_dir_gen,
            scope_dir_blk,
            scope_ref,
            layout,
            raw: raw.to_vec().into_boxed_slice(),
            extents: extents.to_vec(),
            bytes,
            used: tick,
            pins: u32::from(pin),
            retired: bytes > limit_bytes,
        };

        if bytes <= limit_bytes {
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            self.pin_index.insert(id, locator);
            self.active.insert(locator, entry);
            if pin {
                return Ok(self.active.get(&locator).map(Self::pinned_ref));
            }
            return Ok(None);
        }

        if pin {
            self.retired.insert(id, entry);
            return Ok(self.retired.get(&id).map(Self::pinned_ref));
        }
        Ok(None)
    }

    #[inline]
    fn pinned_ref(e: &RootCacheEntry) -> PinnedRootRef<'_> {
        PinnedRootRef {
            pin_id: RootPinId(e.id),
            scope_ref: &e.scope_ref,
            layout: e.layout,
            raw: &e.raw,
            extents: &e.extents,
        }
    }

    /// Releases one pin on `pin_id`, updating its `used` tick or dropping it if retired.
    pub fn release_pin(&mut self, pin_id: RootPinId, tick: u64) {
        let id = pin_id.0;
        if id == 0 {
            return;
        }
        if let Some(e) = self.retired.get_mut(&id) {
            e.pins = e.pins.saturating_sub(1);
            if e.pins == 0 {
                self.retired.remove(&id);
                self.pin_index.remove(&id);
            }
            return;
        }
        if let Some(&loc) = self.pin_index.get(&id)
            && let Some(e) = self.active.get_mut(&loc)
            && e.id == id
        {
            e.pins = e.pins.saturating_sub(1);
            if e.pins == 0 {
                if e.retired {
                    self.active.remove(&loc);
                    self.pin_index.remove(&id);
                } else {
                    e.used = tick;
                }
            }
        }
    }
}
