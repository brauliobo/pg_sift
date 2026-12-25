//! Dimension tables (`StarDimTable`) and keyed/unkeyed dimension caches
//! (`UnkeyedDimCache`, `KeyedDimCache`) fed via control-flow-inverted child batches.
//!
//! Mirrors `src/agg/dim_cache.h`, `src/agg/dim_cache.c`, and `src/agg/dim_cache_keyed.c`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use sift_agg_group::GroupVal;
use sift_host::SiftError;
use sift_ht::hash_bytes;
use sift_vec::VecTag;

use crate::step::{TupleBatch, owned_col_val_at};

/// Join semantics for one dimension in [`crate::pipe::AggPipe`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum DimJoinKind {
    #[default]
    Inner = 0,
    Left = 1,
    Semi = 2,
    Anti = 3,
    Right = 4,
    Full = 5,
}

impl DimJoinKind {
    #[inline]
    pub const fn preserves_unmatched_dim(self) -> bool {
        matches!(self, Self::Right | Self::Full)
    }
}

/// Canonical byte key encoder for multi-column dimension/spine equi-join keys.
///
/// Returns `None` if any non-null-safe key column is `NULL` (so SQL `NULL = NULL` never joins).
pub fn encode_join_key(vals: &[GroupVal], null_safe: &[bool], out: &mut Vec<u8>) -> Option<u64> {
    out.clear();
    for (i, v) in vals.iter().enumerate() {
        let ns = null_safe.get(i).copied().unwrap_or(false);
        if v.is_null() {
            if !ns {
                return None;
            }
            out.push(0);
            continue;
        }
        out.push(1);
        encode_single_val(v, out);
    }
    Some(hash_bytes(out))
}

/// Encodes one non-null [`GroupVal`] into canonical hashable bytes.
pub fn encode_single_val(v: &GroupVal, out: &mut Vec<u8>) {
    crate::step::encode_group_val_bytes(v, true, out);
}

/// Build-side hash-indexed dimension table for star-join pipelines (`SiftStarDim`).
///
/// Built incrementally from deformed [`TupleBatch`]es without holding any child slot or pin.
#[derive(Clone, Debug)]
pub struct StarDimTable {
    pub col_tags: Vec<VecTag>,
    pub key_cols: Vec<usize>,
    pub null_safe: Vec<bool>,
    rows: Vec<Vec<GroupVal>>,
    /// Maps canonical encoded key bytes -> list of matching row indices in `rows`.
    index: HashMap<Vec<u8>, Vec<u32>>,
    matched: Vec<bool>,
    has_duplicates: bool,
    approx_bytes: usize,
}

impl StarDimTable {
    pub fn new(col_tags: Vec<VecTag>, key_cols: Vec<usize>, null_safe: Vec<bool>) -> Self {
        Self {
            col_tags,
            key_cols,
            null_safe,
            rows: Vec::new(),
            index: HashMap::new(),
            matched: Vec::new(),
            has_duplicates: false,
            approx_bytes: 0,
        }
    }

    /// Inserts all active rows from a deformed child [`TupleBatch`].
    pub fn insert_batch(&mut self, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        let ncols = self.col_tags.len();
        let mut key_vals = Vec::with_capacity(self.key_cols.len());
        let mut key_buf = Vec::with_capacity(32);

        for r in batch.sel.iter() {
            let row_idx_in_batch = usize::from(r);
            let mut row = Vec::with_capacity(ncols);
            for c in 0..ncols {
                let v = batch.cols.get(c).map_or(GroupVal::Null, |col| {
                    owned_col_val_at(col, row_idx_in_batch)
                });
                row.push(v);
            }

            key_vals.clear();
            for &kc in &self.key_cols {
                key_vals.push(row.get(kc).cloned().unwrap_or(GroupVal::Null));
            }

            let dim_row_id = u32::try_from(self.rows.len()).map_err(|_| SiftError::Limit {
                msg: "StarDimTable exceeded u32::MAX rows".to_owned(),
                detail: String::new(),
                hint: "Reduce dimension cardinality or disable star-join caching.".to_owned(),
            })?;

            self.approx_bytes = self
                .approx_bytes
                .saturating_add(64 + ncols.saturating_mul(24));
            self.rows.push(row);
            self.matched.push(false);

            if encode_join_key(&key_vals, &self.null_safe, &mut key_buf).is_some() {
                let entry = self.index.entry(key_buf.clone()).or_default();
                if !entry.is_empty() {
                    self.has_duplicates = true;
                }
                entry.push(dim_row_id);
            }
        }
        Ok(())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[inline]
    pub const fn has_duplicates(&self) -> bool {
        self.has_duplicates
    }

    #[inline]
    pub const fn approx_bytes(&self) -> usize {
        self.approx_bytes
    }

    /// Probes for all dimension row indices matching `key_vals`.
    pub fn probe_key(&self, key_vals: &[GroupVal], scratch: &mut Vec<u8>) -> Option<&[u32]> {
        encode_join_key(key_vals, &self.null_safe, scratch)?;
        self.index.get(scratch.as_slice()).map(Vec::as_slice)
    }

    #[inline]
    pub fn row(&self, row_id: u32) -> Option<&[GroupVal]> {
        self.rows.get(row_id as usize).map(Vec::as_slice)
    }

    #[inline]
    pub fn mark_matched(&mut self, row_id: u32) {
        if let Some(m) = self.matched.get_mut(row_id as usize) {
            *m = true;
        }
    }

    /// Resets match tracking before a rescan.
    pub fn reset_matched(&mut self) {
        self.matched.fill(false);
    }

    /// Returns row indices of all dimension rows that were never matched (`RIGHT`/`FULL` joins).
    pub fn unmatched_row_ids(&self) -> Vec<u32> {
        self.matched
            .iter()
            .enumerate()
            .filter_map(|(i, &m)| (!m).then_some(i as u32))
            .collect()
    }
}

/// Journal-stamped backend-local cache for unkeyed star-join dimensions (`src/agg/dim_cache.c`).
#[derive(Clone, Debug)]
pub struct UnkeyedDimCache {
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<String, UnkeyedEntry>,
    lru: VecDeque<String>,
    pub hits: u64,
    pub misses: u64,
}

#[derive(Clone, Debug)]
struct UnkeyedEntry {
    journal_epoch: u64,
    table: Arc<StarDimTable>,
    bytes: usize,
}

impl UnkeyedDimCache {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes: budget_bytes.max(1024),
            used_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
            hits: 0,
            misses: 0,
        }
    }

    /// Looks up a cached dimension table if its journal epoch still matches `current_epoch`.
    pub fn find(&mut self, identity: &str, current_epoch: u64) -> Option<Arc<StarDimTable>> {
        if let Some(entry) = self.entries.get(identity) {
            if entry.journal_epoch == current_epoch {
                self.hits += 1;
                return Some(Arc::clone(&entry.table));
            }
            self.remove(identity);
        }
        self.misses += 1;
        None
    }

    /// Caches `table` under `identity` if `pre_read_epoch == post_read_epoch` (journal vouching)
    /// and its footprint fits within `budget_bytes`.
    pub fn keep(
        &mut self,
        identity: impl Into<String>,
        pre_read_epoch: u64,
        post_read_epoch: u64,
        table: StarDimTable,
    ) -> bool {
        if pre_read_epoch != post_read_epoch {
            return false;
        }
        let bytes = table.approx_bytes().max(64);
        if bytes > self.budget_bytes {
            return false;
        }
        let id = identity.into();
        self.remove(&id);
        while self.used_bytes.saturating_add(bytes) > self.budget_bytes {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if let Some(ev) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(ev.bytes);
            }
        }
        self.used_bytes = self.used_bytes.saturating_add(bytes);
        self.entries.insert(
            id.clone(),
            UnkeyedEntry {
                journal_epoch: post_read_epoch,
                table: Arc::new(table),
                bytes,
            },
        );
        self.lru.push_back(id);
        true
    }

    pub fn invalidate(&mut self, identity: &str) {
        self.remove(identity);
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    fn remove(&mut self, identity: &str) {
        if let Some(ev) = self.entries.remove(identity) {
            self.used_bytes = self.used_bytes.saturating_sub(ev.bytes);
            self.lru.retain(|k| k != identity);
        }
    }
}

/// Parameterized `LIMIT 1` lookup cache for keyed dimensions (`src/agg/dim_cache_keyed.c`).
#[derive(Clone, Debug)]
pub struct KeyedDimCache {
    identity: String,
    journal_epoch: u64,
    max_entries: usize,
    /// Maps canonical encoded lookup parameter bytes -> `Option<Vec<GroupVal>>` (`None` = negative cache).
    entries: HashMap<Vec<u8>, Option<Vec<GroupVal>>>,
    order: VecDeque<Vec<u8>>,
    pub hits: u64,
    pub misses: u64,
}

impl KeyedDimCache {
    pub fn new(identity: impl Into<String>, journal_epoch: u64, max_entries: usize) -> Self {
        Self {
            identity: identity.into(),
            journal_epoch,
            max_entries: max_entries.max(16),
            entries: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
        }
    }

    #[inline]
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Invalidates the cache if the relation's journal epoch advanced.
    pub fn check_epoch(&mut self, current_epoch: u64) -> bool {
        if current_epoch != self.journal_epoch {
            self.entries.clear();
            self.order.clear();
            self.journal_epoch = current_epoch;
            return false;
        }
        true
    }

    /// Probes for a cached `LIMIT 1` lookup result for `params`.
    /// Returns `Some(None)` on a negative hit (known no match), `Some(Some(row))` on a hit,
    /// and `None` on a cache miss (caller must issue `NeedChildBatch` with `reset_child: true`).
    pub fn get(&mut self, params: &[GroupVal]) -> Option<Option<&[GroupVal]>> {
        let mut key = Vec::with_capacity(32);
        let ns = vec![true; params.len()];
        encode_join_key(params, &ns, &mut key)?;
        if let Some(entry) = self.entries.get(&key) {
            self.hits += 1;
            return Some(entry.as_deref());
        }
        self.misses += 1;
        None
    }

    /// Inserts the result of a `LIMIT 1` keyed lookup (`None` records a negative lookup).
    pub fn put(&mut self, params: &[GroupVal], row: Option<Vec<GroupVal>>) {
        let mut key = Vec::with_capacity(32);
        let ns = vec![true; params.len()];
        if encode_join_key(params, &ns, &mut key).is_none() {
            return;
        }
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.max_entries {
                let Some(old) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&old);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, row);
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
