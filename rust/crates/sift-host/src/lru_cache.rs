//! Generic safe LRU caches and unpoisoned mutex helper shared across pure crates.

use core::hash::Hash;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks `m`, recovering the inner value if a previous holder panicked.
#[inline]
pub fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Entry metadata required by [`LruByteCache`].
pub trait LruEntry {
    fn used(&self) -> u64;
    fn bytes(&self) -> usize;
    fn evictable(&self) -> bool {
        true
    }
}

/// Byte-budgeted LRU cache keyed by `K` with tick-based victim selection.
#[derive(Clone, Debug)]
pub struct LruByteCache<K, V> {
    pub map: HashMap<K, V>,
    pub total_bytes: usize,
}

impl<K, V> Default for LruByteCache<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> LruByteCache<K, V> {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            total_bytes: 0,
        }
    }
}

impl<K: Copy + Eq + Hash, V: LruEntry> LruByteCache<K, V> {
    #[inline]
    pub fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    pub fn insert_entry(&mut self, key: K, val: V) -> Option<V> {
        let added = val.bytes();
        let prev = self.map.insert(key, val);
        if let Some(ref old) = prev {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes());
        }
        self.total_bytes = self.total_bytes.saturating_add(added);
        prev
    }

    pub fn oldest_tick(&self) -> u64 {
        self.map
            .values()
            .filter(|v| v.evictable())
            .map(LruEntry::used)
            .min()
            .unwrap_or(u64::MAX)
    }

    pub fn oldest_evictable_key(&self) -> Option<K> {
        self.map
            .iter()
            .filter(|(_, v)| v.evictable())
            .min_by_key(|(_, v)| v.used())
            .map(|(&k, _)| k)
    }

    pub fn remove_entry(&mut self, key: &K) -> Option<V> {
        let removed = self.map.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes());
        Some(removed)
    }

    pub fn evict_one_with(&mut self, mut on_remove: impl FnMut(&V)) -> bool {
        let Some(victim) = self.oldest_evictable_key() else {
            return false;
        };
        if let Some(removed) = self.remove_entry(&victim) {
            on_remove(&removed);
            true
        } else {
            false
        }
    }

    pub fn evict_one(&mut self) -> bool {
        self.evict_one_with(|_| {})
    }

    pub fn evict_all(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
    }

    pub fn ensure_room_with(
        &mut self,
        limit_bytes: usize,
        max_single: usize,
        need: usize,
        stress: bool,
        mut on_remove: impl FnMut(&V),
    ) -> bool {
        if limit_bytes == 0 || need > max_single {
            return false;
        }
        if stress {
            while self.evict_one_with(&mut on_remove) {}
        }
        while self.total_bytes.saturating_add(need) > limit_bytes {
            if !self.evict_one_with(&mut on_remove) {
                return false;
            }
        }
        true
    }

    pub fn ensure_room(&mut self, limit_bytes: usize, need: usize, stress: bool) -> bool {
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

    pub fn retain_entries(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        let mut freed = 0usize;
        self.map.retain(|k, v| {
            if keep(k, v) {
                true
            } else {
                freed += v.bytes();
                false
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
    }
}

/// Access-ordered LRU map backed by `HashMap<K, V>` and `VecDeque<K>` (front = LRU, back = MRU).
#[derive(Clone, Debug)]
pub struct LruOrderMap<K, V> {
    slots: HashMap<K, V>,
    lru: VecDeque<K>,
}

impl<K, V> Default for LruOrderMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> LruOrderMap<K, V> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[inline]
    pub fn values_mut(&mut self) -> std::collections::hash_map::ValuesMut<'_, K, V> {
        self.slots.values_mut()
    }
}

impl<K: Copy + Eq + Hash, V> LruOrderMap<K, V> {
    #[inline]
    #[must_use]
    pub fn get(&self, key: &K) -> Option<&V> {
        self.slots.get(key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.slots.get_mut(key)
    }

    /// Removes `key` from both the map and the LRU queue.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let val = self.slots.remove(key)?;
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            self.lru.remove(pos);
        }
        Some(val)
    }

    /// Inserts or replaces `key` at the MRU end, returning any displaced value.
    pub fn insert(&mut self, key: K, val: V) -> Option<V> {
        let displaced = self.remove(&key);
        self.slots.insert(key, val);
        self.lru.push_back(key);
        displaced
    }

    /// Moves `key` to the MRU end if not already there.
    pub fn touch(&mut self, key: &K) {
        if self.lru.back() != Some(key) {
            if let Some(pos) = self.lru.iter().position(|k| k == key) {
                self.lru.remove(pos);
            }
            self.lru.push_back(*key);
        }
    }

    /// Returns the least-recently-used value without removing it.
    #[inline]
    #[must_use]
    pub fn oldest(&self) -> Option<&V> {
        self.lru.front().and_then(|k| self.slots.get(k))
    }

    /// Finds the oldest key in LRU order whose value satisfies `pred`.
    pub fn oldest_key_matching(&self, pred: impl Fn(&V) -> bool) -> Option<K> {
        self.lru
            .iter()
            .copied()
            .find(|k| self.slots.get(k).is_some_and(&pred))
    }

    /// Evicts and returns the least-recently-used value.
    pub fn pop_oldest(&mut self) -> Option<V> {
        let key = self.lru.pop_front()?;
        self.slots.remove(&key)
    }

    /// Removes all entries whose value satisfies `pred`, returning them.
    pub fn remove_where(&mut self, pred: impl Fn(&V) -> bool) -> Vec<V> {
        let victims: Vec<K> = self
            .slots
            .iter()
            .filter_map(|(&k, v)| pred(v).then_some(k))
            .collect();
        let mut out = Vec::with_capacity(victims.len());
        for k in victims {
            if let Some(v) = self.remove(&k) {
                out.push(v);
            }
        }
        out
    }
}
