//! Bounded per-backend LRU cache for BM25 query selectivity estimates (`src/bm25/estimate.c`).

/// Cached BM25 planner estimate values (`SiftEstimate` in `src/bm25/eval/eval.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct EstimateVal {
    pub docs: f64,
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
    pub ndocs: f64,
}

#[derive(Clone, Debug)]
struct EstimateEntry {
    key: Vec<u8>,
    est: EstimateVal,
    tick: u64,
    tracked_bytes: usize,
}

const ENTRY_OVERHEAD_BYTES: usize = 256;

/// Per-backend LRU estimate cache with byte-budget eviction and locator-prefix drop.
#[derive(Debug, Default)]
pub struct EstimateCache {
    entries: Vec<EstimateEntry>,
    total_bytes: usize,
}

impl EstimateCache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            total_bytes: 0,
        }
    }

    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the oldest LRU tick across all entries, or `u64::MAX` when empty.
    #[must_use]
    pub fn oldest_tick(&self) -> u64 {
        self.entries
            .iter()
            .map(|e| e.tick)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Evicts the least recently used entry, returning `true` if one was removed.
    pub fn evict_one(&mut self) -> bool {
        let Some((idx, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.tick) else {
            return false;
        };
        let removed = self.entries.swap_remove(idx);
        self.total_bytes = self.total_bytes.saturating_sub(removed.tracked_bytes);
        true
    }

    /// Evicts all entries.
    pub fn evict_all(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    /// Looks up `key`, refreshing its LRU tick on hit.
    pub fn find(&mut self, key: &[u8], tick: u64) -> Option<EstimateVal> {
        for e in &mut self.entries {
            if e.key.as_slice() == key {
                e.tick = tick;
                return Some(e.est);
            }
        }
        None
    }

    /// Inserts or updates `(key, est)` within `limit_bytes` (evicting LRU entries as needed).
    /// Returns `true` if stored, `false` if budget cannot fit the entry.
    pub fn store(
        &mut self,
        key: &[u8],
        est: EstimateVal,
        limit_bytes: usize,
        tick: u64,
        stress: bool,
    ) -> bool {
        let need = key.len().saturating_add(ENTRY_OVERHEAD_BYTES);
        if limit_bytes == 0 || need > limit_bytes {
            return false;
        }
        for e in &mut self.entries {
            if e.key.as_slice() == key {
                e.est = est;
                e.tick = tick;
                return true;
            }
        }
        if stress {
            self.evict_all();
        }
        while self.total_bytes.saturating_add(need) > limit_bytes {
            if !self.evict_one() {
                return false;
            }
        }
        self.entries.push(EstimateEntry {
            key: key.to_vec(),
            est,
            tick,
            tracked_bytes: need,
        });
        self.total_bytes = self.total_bytes.saturating_add(need);
        true
    }

    /// Drops every entry whose key begins with `prefix` (e.g., matching a `RelFileLocator`).
    pub fn drop_prefix(&mut self, prefix: &[u8]) -> usize {
        let mut dropped = 0usize;
        let mut i = 0usize;
        while i < self.entries.len() {
            if self.entries[i].key.starts_with(prefix) {
                let removed = self.entries.swap_remove(i);
                self.total_bytes = self.total_bytes.saturating_sub(removed.tracked_bytes);
                dropped += 1;
            } else {
                i += 1;
            }
        }
        dropped
    }
}
