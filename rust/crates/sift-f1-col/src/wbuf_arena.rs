#![forbid(unsafe_code)]

//! Shared write-buffer arena (`REFBUF` cached row payloads) and backend batch cache
//! (`src/col/f1/wbuf/{arena.c,batches.c}`).

use std::collections::HashMap;

use sift_col_api::ColRow;

/// Sentinel length marking a `REFBUF` tuple that is permanently gone (`ARENA_GONE`).
pub const ARENA_GONE: u32 = u32::MAX;

/// Outcome of inserting a row payload into [`WbufArena`] (`ArenaPut`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ArenaPut {
    NotStored,
    Stored,
    Full,
}

/// Token tracking a cached write-buffer batch set (`SiftCWbufToken`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WbufToken {
    pub serial: u64,
    pub fills: u32,
}

/// Cached `REFBUF` entry in a write-buffer arena slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArenaPayload {
    /// Encoded row payload bytes cached from the heap tuple.
    Live { xmin: u32, bytes: Vec<u8> },
    /// Heap tuple is gone (`ARENA_GONE`).
    Gone,
}

#[derive(Clone, Debug)]
struct ArenaSlot {
    index_oid: u32,
    generation: u64,
    bytes_used: usize,
    entries: HashMap<u64, ArenaPayload>,
}

/// Shared memory arena caching decoded `REFBUF` payloads per `(index_oid, generation)`
/// and backend-cached decoded write-buffer batches (`WbufToken`).
#[derive(Debug)]
pub struct WbufArena {
    max_slots: usize,
    max_slot_bytes: usize,
    gc_wanted: bool,
    slots: Vec<ArenaSlot>,
    next_serial: u64,
    batch_cache: HashMap<(u32, u64), CachedWbufBatches>,
}

/// Backend-cached decoded rows of an open/sealed write buffer keyed by `(index_oid, gen)`.
#[derive(Clone, Debug)]
pub struct CachedWbufBatches {
    pub token: WbufToken,
    pub dir_version: u32,
    pub stamp_xmin: u32,
    pub rows: Vec<ColRow>,
}

impl Default for WbufArena {
    fn default() -> Self {
        Self::new(64, 4 << 20)
    }
}

impl WbufArena {
    pub fn new(max_slots: usize, max_slot_bytes: usize) -> Self {
        Self {
            max_slots: max_slots.max(1),
            max_slot_bytes: max_slot_bytes.max(1024),
            gc_wanted: false,
            slots: Vec::new(),
            next_serial: 1,
            batch_cache: HashMap::new(),
        }
    }

    pub fn gc_wanted(&self) -> bool {
        self.gc_wanted
    }

    pub fn put_ref(
        &mut self,
        index_oid: u32,
        generation: u64,
        tid: u64,
        xmin: u32,
        payload: Option<&[u8]>,
    ) -> ArenaPut {
        let pos = match self
            .slots
            .iter()
            .position(|s| s.index_oid == index_oid && s.generation == generation)
        {
            Some(i) => i,
            None => {
                if self.slots.len() >= self.max_slots {
                    self.gc_wanted = true;
                    return ArenaPut::Full;
                }
                self.slots.push(ArenaSlot {
                    index_oid,
                    generation,
                    bytes_used: 0,
                    entries: HashMap::new(),
                });
                self.slots.len() - 1
            }
        };
        let slot = &mut self.slots[pos];
        let entry_bytes = payload.map_or(16, |p| p.len() + 32);
        if slot.bytes_used + entry_bytes > self.max_slot_bytes {
            return ArenaPut::Full;
        }
        let val = match payload {
            Some(bytes) => ArenaPayload::Live {
                xmin,
                bytes: bytes.to_vec(),
            },
            None => ArenaPayload::Gone,
        };
        if slot.entries.insert(tid, val).is_none() {
            slot.bytes_used += entry_bytes;
        }
        ArenaPut::Stored
    }

    pub fn get_ref(&self, index_oid: u32, generation: u64, tid: u64) -> Option<&ArenaPayload> {
        self.slots
            .iter()
            .find(|s| s.index_oid == index_oid && s.generation == generation)
            .and_then(|s| s.entries.get(&tid))
    }

    /// Drops the arena slot for a promoted write buffer (`sift_cwbuf_arena_drop`).
    pub fn drop_gen(&mut self, index_oid: u32, generation: u64) {
        self.slots
            .retain(|s| !(s.index_oid == index_oid && s.generation == generation));
        self.batch_cache.remove(&(index_oid, generation));
    }

    /// Forgets every slot and cached batch for a dropped/rebuilt index (`sift_cwbuf_arena_forget`).
    pub fn forget_index(&mut self, index_oid: u32) {
        self.slots.retain(|s| s.index_oid != index_oid);
        self.batch_cache.retain(|&(oid, _), _| oid != index_oid);
    }

    /// Evicts oldest slots when arena pressure was signaled (`sift_cwbuf_arena_gc`).
    pub fn gc(&mut self) -> usize {
        self.gc_wanted = false;
        let target = self.max_slots / 2;
        let mut removed = 0usize;
        while self.slots.len() > target {
            self.slots.remove(0);
            removed += 1;
        }
        removed
    }

    /// Stores or updates backend-cached decoded rows for `(index_oid, generation)`.
    pub fn put_batches(
        &mut self,
        index_oid: u32,
        generation: u64,
        dir_version: u32,
        stamp_xmin: u32,
        rows: Vec<ColRow>,
    ) -> WbufToken {
        let entry = self
            .batch_cache
            .entry((index_oid, generation))
            .or_insert_with(|| {
                let serial = self.next_serial;
                self.next_serial += 1;
                CachedWbufBatches {
                    token: WbufToken { serial, fills: 0 },
                    dir_version,
                    stamp_xmin,
                    rows: Vec::new(),
                }
            });
        entry.token.fills += 1;
        entry.dir_version = dir_version;
        entry.stamp_xmin = stamp_xmin;
        entry.rows = rows;
        entry.token
    }

    pub fn get_batches(
        &self,
        index_oid: u32,
        generation: u64,
        dir_version: u32,
    ) -> Option<&CachedWbufBatches> {
        self.batch_cache
            .get(&(index_oid, generation))
            .filter(|c| c.dir_version == dir_version)
    }

    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }
}
