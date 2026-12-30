//! Generic byte-budgeted LRU cache and unpoisoned mutex helper.

use core::hash::Hash;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[inline]
pub fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub trait LruEntry {
    fn used(&self) -> u64;
    fn bytes(&self) -> usize;
    fn evictable(&self) -> bool {
        true
    }
}

#[derive(Debug)]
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
    pub fn oldest_tick(&self) -> u64 {
        self.map
            .values()
            .filter(|v| v.evictable())
            .map(LruEntry::used)
            .min()
            .unwrap_or(u64::MAX)
    }

    pub fn remove_entry(&mut self, key: &K) -> Option<V> {
        let removed = self.map.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes());
        Some(removed)
    }

    pub fn evict_one_with(&mut self, mut on_remove: impl FnMut(&V)) -> bool {
        let Some((&victim, _)) = self
            .map
            .iter()
            .filter(|(_, v)| v.evictable())
            .min_by_key(|(_, v)| v.used())
        else {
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
