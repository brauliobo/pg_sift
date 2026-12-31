use std::collections::{BTreeMap, HashMap, HashSet};

/// Key identifying one cached segment/leaf/unit object.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DictKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub header_blk: u32,
    pub gen_id: u64,
    pub ndocs: u64,
    pub col: i32,
    pub unit: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RelLoc {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

impl RelLoc {
    #[inline]
    pub const fn from_key(k: &DictKey) -> Self {
        Self { spc_oid: k.spc_oid, db_oid: k.db_oid, rel_number: k.rel_number }
    }
}

#[derive(Clone, Debug)]
pub struct DictEnt {
    pub key: DictKey,
    pub cx: usize,
    pub obj: usize,
    pub size: usize,
    pub pins: i32,
    pub stale: bool,
    pub used: u64,
    pub seq: u64,
}

#[derive(Clone, Debug, Default)]
pub struct AskEnt {
    pub asks: u32,
    pub spent: u64,
    pub nokeep: bool,
}

/// Pure-Rust dictionary/metadata LRU cache state using opaque `usize` context/object handles.
#[derive(Debug, Default)]
pub struct DictCacheState {
    pub entries: HashMap<DictKey, u64>,
    pub by_id: HashMap<u64, DictEnt>,
    pub by_rel: HashMap<RelLoc, HashSet<DictKey>>,
    pub eligible: BTreeMap<(u64, u64), u64>,
    pub asks: HashMap<DictKey, AskEnt>,
    pub retire_memo: Vec<(RelLoc, u32)>,
    pub cache_cx: usize,
    pub cache_bytes: usize,
    pub next_id: u64,
    pub next_seq: u64,
}

impl DictCacheState {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            by_id: HashMap::new(),
            by_rel: HashMap::new(),
            eligible: BTreeMap::new(),
            asks: HashMap::new(),
            retire_memo: Vec::new(),
            cache_cx: 0,
            cache_bytes: 0,
            next_id: 1,
            next_seq: 1,
        }
    }

    pub fn is_registered(&self) -> bool {
        self.cache_cx != 0
    }

    /// Accounts for `bytes` more in entry `id`. Returns its context and its new size.
    pub fn grow(&mut self, id: u64, bytes: usize) -> Option<(usize, usize)> {
        let e = self.by_id.get_mut(&id)?;
        e.size = e.size.wrapping_add(bytes);
        self.cache_bytes = self.cache_bytes.wrapping_add(bytes);
        Some((e.cx, e.size))
    }

    /// Whether a directory of `version` was not yet looked at for `loc`. The oldest answers give way in `slot`.
    pub fn is_newer(&mut self, loc: RelLoc, version: u32, kept: usize, slot: impl FnOnce() -> usize) -> bool {
        if let Some((_, seen)) = self.retire_memo.iter_mut().find(|(r, _)| *r == loc) {
            if (version.wrapping_sub(*seen) as i32) <= 0 {
                return false;
            }
            *seen = version;
            return true;
        }
        if self.retire_memo.len() < kept {
            self.retire_memo.resize(kept, (RelLoc { spc_oid: 0, db_oid: 0, rel_number: 0 }, 0));
        }
        self.retire_memo[slot() % kept] = (loc, version);
        true
    }

    pub(crate) fn bump_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        s
    }

    pub fn oldest_tick(&self) -> u64 {
        self.eligible.keys().next().map_or(u64::MAX, |&(tick, _)| tick)
    }

    /// Detaches an entry by ID. Returns `(cx, should_delete_immediately)`.
    pub fn detach_by_id(&mut self, id: u64, delete_if_unpinned: bool) -> (usize, bool) {
        let Some(e) = self.by_id.get_mut(&id) else {
            return (0, false);
        };
        if e.stale {
            return (0, false);
        }
        e.stale = true;
        let (key, size, pins, cx, used, seq) = (e.key, e.size, e.pins, e.cx, e.used, e.seq);
        self.cache_bytes = self.cache_bytes.saturating_sub(size);
        self.entries.remove(&key);
        let rel = RelLoc::from_key(&key);
        if let Some(set) = self.by_rel.get_mut(&rel) {
            set.remove(&key);
            if set.is_empty() {
                self.by_rel.remove(&rel);
            }
        }
        if pins == 0 {
            self.eligible.remove(&(used, seq));
            if delete_if_unpinned {
                self.by_id.remove(&id);
                return (cx, true);
            }
            return (0, false);
        }
        (cx, false)
    }

    /// Removes an unpinned entry by ID and returns its context handle (`0` if absent).
    pub fn unlink_and_drop_id(&mut self, id: u64) -> usize {
        let Some(e) = self.by_id.remove(&id) else {
            return 0;
        };
        self.cache_bytes = self.cache_bytes.saturating_sub(e.size);
        self.eligible.remove(&(e.used, e.seq));
        self.entries.remove(&e.key);
        let rel = RelLoc::from_key(&e.key);
        if let Some(set) = self.by_rel.get_mut(&rel) {
            set.remove(&e.key);
            if set.is_empty() {
                self.by_rel.remove(&rel);
            }
        }
        e.cx
    }

    /// Evicts the least-recently-used eligible entry, returning its context handle (`0` if none).
    pub fn evict_one(&mut self) -> usize {
        let Some(&id) = self.eligible.values().next() else {
            return 0;
        };
        self.unlink_and_drop_id(id)
    }

    /// Evicts all eligible entries and resets ask history, returning all context handles to delete.
    pub fn evict_all(&mut self) -> Vec<usize> {
        let ids: Vec<u64> = self.eligible.values().copied().collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let cx = self.unlink_and_drop_id(id);
            if cx != 0 {
                out.push(cx);
            }
        }
        self.asks = HashMap::new();
        if self.entries.is_empty() {
            self.entries = HashMap::new();
            self.by_rel = HashMap::new();
        }
        out
    }

    /// Decrements pin count for `ent_id`, making it LRU-eligible or returning its stale `cx` to delete.
    pub fn unpin(&mut self, ent_id: u64, tick_fn: impl FnOnce() -> u64) -> usize {
        let Some(e) = self.by_id.get_mut(&ent_id) else {
            return 0;
        };
        e.pins -= 1;
        if e.pins != 0 {
            return 0;
        }
        if e.stale {
            let cx = e.cx;
            self.by_id.remove(&ent_id);
            return cx;
        }
        let tick = tick_fn();
        let seq = self.bump_seq();
        if let Some(e2) = self.by_id.get_mut(&ent_id) {
            e2.used = tick;
            e2.seq = seq;
        }
        self.eligible.insert((tick, seq), ent_id);
        0
    }

    /// Looks up `key`, increments its pin count, removes it from `eligible`, and returns `(id, obj)`.
    pub fn pin_lookup(&mut self, key: &DictKey, tick_fn: impl FnOnce() -> u64) -> Option<(u64, usize)> {
        let &id = self.entries.get(key)?;
        let e = self.by_id.get_mut(&id)?;
        let was_zero = e.pins == 0;
        let (old_used, old_seq) = (e.used, e.seq);
        e.pins += 1;
        e.used = tick_fn();
        let obj = e.obj;
        if was_zero {
            self.eligible.remove(&(old_used, old_seq));
        }
        Some((id, obj))
    }

    /// Inserts a newly pinned entry and returns its assigned `id`.
    pub fn insert_pinned(&mut self, key: DictKey, cx: usize, obj: usize, size: usize, tick: u64) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let seq = self.bump_seq();
        self.by_id.insert(id, DictEnt { key, cx, obj, size, pins: 1, stale: false, used: tick, seq });
        self.entries.insert(key, id);
        self.by_rel.entry(RelLoc::from_key(&key)).or_default().insert(key);
        self.cache_bytes = self.cache_bytes.wrapping_add(size);
        id
    }

    /// Drops unpinned entries for `loc` whose `gen_id` is not in `keep`, returning context handles to delete.
    pub fn drop_rel_unpinned(&mut self, loc: RelLoc, keep: Option<&HashSet<u64>>) -> Vec<usize> {
        let Some(keys) = self.by_rel.get(&loc).cloned() else {
            return Vec::new();
        };
        let mut to_delete = Vec::new();
        for k in keys {
            if let Some(&id) = self.entries.get(&k) {
                let drop_it =
                    self.by_id.get(&id).is_some_and(|e| e.pins == 0 && keep.is_none_or(|g| !g.contains(&e.key.gen_id)));
                if drop_it {
                    let cx = self.unlink_and_drop_id(id);
                    if cx != 0 {
                        to_delete.push(cx);
                    }
                }
            }
        }
        to_delete
    }
}
