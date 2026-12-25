//! 64-shard dynamically-growing shared-memory hash table (`src/core/shm/dhash.c`).
//!
//! Each of the 64 cache-line-aligned shards owns an independent [`ShmLock`] at
//! `LEVEL_DHASH_SHARD` and a dynamically doubled bucket array (`64..65,536` buckets/shard).
//! Callers either access entries under the shard lock (`lookup_copy`, `visit`, `mutate`,
//! `insert_capped`, `take`, `delete`, `delete_if`) or acquire an RAII [`DHashPin`] whose
//! refcount guarantees concurrent deletions never free the entry while pinned.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::Deref;
use std::collections::hash_map::DefaultHasher;
use std::sync::Arc;

use crate::lock::{LEVEL_DHASH_SHARD, LockToken, ShmLock};

pub const DHASH_SHARDS: usize = 64;
pub const DHASH_INIT_BUCKETS: usize = 64;
pub const DHASH_MAX_BUCKETS: usize = 65_536;

#[derive(Debug)]
struct DHashNode<K, V> {
    hash: u64,
    key: K,
    val: V,
}

#[derive(Debug)]
struct DHashShardInner<K, V> {
    buckets: Vec<Vec<Arc<DHashNode<K, V>>>>,
    entries: usize,
}

impl<K: Eq, V> DHashShardInner<K, V> {
    fn new() -> Self {
        Self {
            buckets: Vec::new(),
            entries: 0,
        }
    }

    #[inline]
    fn bucket_idx(hash: u64, nbuckets: usize) -> usize {
        ((hash >> 6) as usize) & (nbuckets - 1)
    }

    fn ensure_buckets(&mut self) {
        if self.buckets.is_empty() {
            self.buckets = (0..DHASH_INIT_BUCKETS).map(|_| Vec::new()).collect();
            return;
        }
        let cur = self.buckets.len();
        if self.entries < cur * 2 || cur >= DHASH_MAX_BUCKETS {
            return;
        }
        let new_nb = (cur * 2).min(DHASH_MAX_BUCKETS);
        let mut new_buckets: Vec<Vec<Arc<DHashNode<K, V>>>> =
            (0..new_nb).map(|_| Vec::new()).collect();
        for bucket in self.buckets.drain(..) {
            for node in bucket {
                let b = Self::bucket_idx(node.hash, new_nb);
                new_buckets[b].push(node);
            }
        }
        self.buckets = new_buckets;
    }

    fn find(&self, key: &K, hash: u64) -> Option<&Arc<DHashNode<K, V>>> {
        if self.buckets.is_empty() {
            return None;
        }
        let b = Self::bucket_idx(hash, self.buckets.len());
        self.buckets[b]
            .iter()
            .find(|n| n.hash == hash && &n.key == key)
    }

    fn evict_one(&mut self, start_bucket: usize) -> bool {
        let nb = self.buckets.len();
        if nb == 0 {
            return false;
        }
        for i in 0..nb {
            let b = (start_bucket + i) % nb;
            if !self.buckets[b].is_empty() {
                self.buckets[b].remove(0);
                self.entries -= 1;
                return true;
            }
        }
        false
    }
}

/// RAII refcounted pin keeping a [`ShmDHash`] entry alive even if concurrently deleted.
pub struct DHashPin<K, V> {
    node: Arc<DHashNode<K, V>>,
}

impl<K, V> DHashPin<K, V> {
    #[inline]
    pub fn key(&self) -> &K {
        &self.node.key
    }

    #[inline]
    pub fn value(&self) -> &V {
        &self.node.val
    }

    /// Current strong reference count (table membership + active pins).
    #[inline]
    pub fn refcount(&self) -> usize {
        Arc::strong_count(&self.node)
    }
}

impl<K, V> Deref for DHashPin<K, V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &V {
        &self.node.val
    }
}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for DHashPin<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DHashPin")
            .field("key", &self.node.key)
            .field("val", &self.node.val)
            .field("refcount", &Arc::strong_count(&self.node))
            .finish()
    }
}

/// 64-shard dynamically-growing hash table with compile-time lock ordering (`LEVEL_DHASH_SHARD`).
#[derive(Debug)]
pub struct ShmDHash<K, V> {
    shards: Vec<ShmLock<DHashShardInner<K, V>, LEVEL_DHASH_SHARD>>,
}

impl<K: Eq + Hash, V> ShmDHash<K, V> {
    /// Construct an empty 64-shard hash table.
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(DHASH_SHARDS);
        for i in 0..DHASH_SHARDS {
            shards.push(ShmLock::new(DHashShardInner::new(), i as u32));
        }
        Self { shards }
    }

    #[inline]
    pub fn hash_key(key: &K) -> u64 {
        let mut h = DefaultHasher::new();
        key.hash(&mut h);
        h.finish()
    }

    #[inline]
    fn shard_idx(hash: u64) -> usize {
        (hash as usize) & (DHASH_SHARDS - 1)
    }

    /// Copy the value for `key` under a shared shard lock.
    pub fn lookup_copy<const HELD: u8>(&self, key: &K, tok: &LockToken<HELD>) -> Option<V>
    where
        V: Clone,
    {
        let hash = Self::hash_key(key);
        let (guard, _) = self.shards[Self::shard_idx(hash)].read(tok);
        guard.find(key, hash).map(|n| n.val.clone())
    }

    /// Run `visit_fn(&val)` under a shared shard lock (useful when `V` holds atomics).
    pub fn visit<const HELD: u8, R>(
        &self,
        key: &K,
        tok: &LockToken<HELD>,
        visit_fn: impl FnOnce(&V) -> R,
    ) -> Option<R> {
        let hash = Self::hash_key(key);
        let (guard, _) = self.shards[Self::shard_idx(hash)].read(tok);
        guard.find(key, hash).map(|n| visit_fn(&n.val))
    }

    /// Lookup or insert a refcounted RAII [`DHashPin`] for `key`.
    ///
    /// Returns `(pin, created)`. Dropping the pin decrements the refcount; if the
    /// entry was already deleted from the table, the last pin drop frees its storage.
    pub fn pin_or_insert<const HELD: u8>(
        &self,
        key: K,
        tok: &mut LockToken<HELD>,
        init_val: impl FnOnce() -> V,
    ) -> (DHashPin<K, V>, bool) {
        let hash = Self::hash_key(&key);
        let (mut guard, _) = self.shards[Self::shard_idx(hash)].write(tok);
        if let Some(node) = guard.find(&key, hash) {
            return (
                DHashPin {
                    node: Arc::clone(node),
                },
                false,
            );
        }
        guard.ensure_buckets();
        let b = DHashShardInner::<K, V>::bucket_idx(hash, guard.buckets.len());
        let node = Arc::new(DHashNode {
            hash,
            key,
            val: init_val(),
        });
        guard.buckets[b].push(Arc::clone(&node));
        guard.entries += 1;
        (DHashPin { node }, true)
    }

    /// Mutate an entry under exclusive shard lock; inserts using `default_val` if missing
    /// when `insert_if_missing` is true.
    ///
    /// Returns `Some(created)` if an entry was visited/created, or `None` if absent and
    /// `insert_if_missing` was false.
    pub fn mutate<const HELD: u8>(
        &self,
        key: K,
        insert_if_missing: bool,
        tok: &mut LockToken<HELD>,
        default_val: impl FnOnce() -> V,
        mutate_fn: impl FnOnce(&mut V, bool),
    ) -> Option<bool>
    where
        V: Clone,
    {
        self.mutate_inner(key, insert_if_missing, None, tok, default_val, mutate_fn)
    }

    /// Like [`Self::mutate`] with `insert_if_missing = true`, evicting an entry from
    /// the shard if its entry count reaches `shard_cap`.
    pub fn insert_capped<const HELD: u8>(
        &self,
        key: K,
        shard_cap: usize,
        tok: &mut LockToken<HELD>,
        default_val: impl FnOnce() -> V,
        mutate_fn: impl FnOnce(&mut V, bool),
    ) -> bool
    where
        V: Clone,
    {
        self.mutate_inner(
            key,
            true,
            Some(shard_cap.max(1)),
            tok,
            default_val,
            mutate_fn,
        )
        .unwrap_or(false)
    }

    fn mutate_inner<const HELD: u8>(
        &self,
        key: K,
        insert_if_missing: bool,
        shard_cap: Option<usize>,
        tok: &mut LockToken<HELD>,
        default_val: impl FnOnce() -> V,
        mutate_fn: impl FnOnce(&mut V, bool),
    ) -> Option<bool>
    where
        V: Clone,
    {
        let hash = Self::hash_key(&key);
        let (mut guard, _) = self.shards[Self::shard_idx(hash)].write(tok);
        if !guard.buckets.is_empty() {
            let b = DHashShardInner::<K, V>::bucket_idx(hash, guard.buckets.len());
            if let Some(pos) = guard.buckets[b]
                .iter()
                .position(|n| n.hash == hash && n.key == key)
            {
                if let Some(node_mut) = Arc::get_mut(&mut guard.buckets[b][pos]) {
                    mutate_fn(&mut node_mut.val, false);
                } else {
                    // Entry is pinned externally; copy-on-write replacement preserves pin safety.
                    let mut next_val = guard.buckets[b][pos].val.clone();
                    mutate_fn(&mut next_val, false);
                    guard.buckets[b][pos] = Arc::new(DHashNode {
                        hash,
                        key,
                        val: next_val,
                    });
                }
                return Some(false);
            }
        }
        if !insert_if_missing {
            return None;
        }
        guard.ensure_buckets();
        let b = DHashShardInner::<K, V>::bucket_idx(hash, guard.buckets.len());
        if let Some(cap) = shard_cap {
            while guard.entries >= cap {
                if !guard.evict_one(b) {
                    break;
                }
            }
        }
        let mut val = default_val();
        mutate_fn(&mut val, true);
        guard.buckets[b].push(Arc::new(DHashNode { hash, key, val }));
        guard.entries += 1;
        Some(true)
    }

    /// Atomically remove and return the value for `key` under exclusive shard lock.
    pub fn take<const HELD: u8>(&self, key: &K, tok: &mut LockToken<HELD>) -> Option<V>
    where
        V: Clone,
    {
        let hash = Self::hash_key(key);
        let (mut guard, _) = self.shards[Self::shard_idx(hash)].write(tok);
        if guard.buckets.is_empty() {
            return None;
        }
        let b = DHashShardInner::<K, V>::bucket_idx(hash, guard.buckets.len());
        let pos = guard.buckets[b]
            .iter()
            .position(|n| n.hash == hash && &n.key == key)?;
        let node = guard.buckets[b].swap_remove(pos);
        guard.entries -= 1;
        match Arc::try_unwrap(node) {
            Ok(inner) => Some(inner.val),
            Err(shared) => Some(shared.val.clone()),
        }
    }

    /// Remove `key` from the table; returns `true` if present.
    pub fn delete<const HELD: u8>(&self, key: &K, tok: &mut LockToken<HELD>) -> bool {
        let hash = Self::hash_key(key);
        let (mut guard, _) = self.shards[Self::shard_idx(hash)].write(tok);
        if guard.buckets.is_empty() {
            return false;
        }
        let b = DHashShardInner::<K, V>::bucket_idx(hash, guard.buckets.len());
        let Some(pos) = guard.buckets[b]
            .iter()
            .position(|n| n.hash == hash && &n.key == key)
        else {
            return false;
        };
        guard.buckets[b].swap_remove(pos);
        guard.entries -= 1;
        true
    }

    /// Remove all entries matching `pred(&key, &val)` across all 64 shards.
    /// Returns the number of entries removed.
    pub fn delete_if<const HELD: u8>(
        &self,
        tok: &mut LockToken<HELD>,
        mut pred: impl FnMut(&K, &V) -> bool,
    ) -> u64 {
        let mut removed = 0u64;
        for shard in &self.shards {
            let (mut guard, _) = shard.write(tok);
            let mut shard_removed = 0usize;
            for bucket in &mut guard.buckets {
                let before = bucket.len();
                bucket.retain(|node| !pred(&node.key, &node.val));
                shard_removed += before - bucket.len();
            }
            guard.entries -= shard_removed;
            removed += shard_removed as u64;
        }
        removed
    }

    /// Total number of entries across all 64 shards.
    pub fn len<const HELD: u8>(&self, tok: &LockToken<HELD>) -> usize {
        let mut total = 0;
        for shard in &self.shards {
            let (guard, _) = shard.read(tok);
            total += guard.entries;
        }
        total
    }

    /// True if all 64 shards are empty.
    pub fn is_empty<const HELD: u8>(&self, tok: &LockToken<HELD>) -> bool {
        self.len(tok) == 0
    }

    /// Bucket count of shard `shard_idx` (for verifying dynamic bucket doubling).
    pub fn shard_buckets<const HELD: u8>(&self, shard_idx: usize, tok: &LockToken<HELD>) -> usize {
        let (guard, _) = self.shards[shard_idx & (DHASH_SHARDS - 1)].read(tok);
        guard.buckets.len()
    }
}

impl<K: Eq + Hash, V> Default for ShmDHash<K, V> {
    fn default() -> Self {
        Self::new()
    }
}
