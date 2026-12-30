//! Pure Format 1 build source selection & LRU cache-miss simulator (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use std::collections::HashMap;

pub const COLB_HEAP: c_int = 0;
pub const COLB_BTREE: c_int = 1;
pub const COLB_OLD: c_int = 2;
pub const COLB_HEAP_ROW_US: f64 = 8.4;
pub const COLB_BTREE_ROW_US: f64 = 4.8;
pub const COLB_OLD_ROW_US: f64 = 2.3;

const SIM_MAX_BLOCKS: u32 = 65536;
const SEQ_GAP: u32 = 16;
const TEMP_MB_US: f64 = 1000.0;
const COST_MIN_US: f64 = 0.5;
const COST_MAX_US: f64 = 20000.0;
const MUTANT_DEARER: c_int = 1;
const MUTANT_ROOM_IGNORED: c_int = 2;

#[derive(Debug)]
struct LruNode {
    blk: u32,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Sampled LRU block-cache miss simulator used to cost btree-ordered builds.
#[derive(Debug)]
pub struct PickSim {
    cap: u32,
    mask: u32,
    entries: u64,
    blocks: u64,
    seq_miss: u64,
    rand_miss: u64,
    prev: u32,
    have_prev: bool,
    map: HashMap<u32, usize>,
    nodes: Vec<LruNode>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PickSimSummary {
    pub entries: u64,
    pub blocks: u64,
    pub random_reads: f64,
    pub reads: f64,
    pub seq_blocks: f64,
    pub btree_us: f64,
}

#[inline]
fn hash_u32_simple(mut x: u32) -> u32 {
    x = x.wrapping_mul(0x9e37_79b9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85eb_ca6b);
    x ^= x >> 13;
    x
}

impl PickSim {
    pub fn new(cache_blocks: u32) -> Self {
        let mut mask = 0u32;
        while cache_blocks / (mask + 1) > SIM_MAX_BLOCKS {
            mask = mask * 2 + 1;
        }
        let cap = cache_blocks / (mask + 1);
        Self {
            cap,
            mask,
            entries: 0,
            blocks: 0,
            seq_miss: 0,
            rand_miss: 0,
            prev: 0,
            have_prev: false,
            map: HashMap::with_capacity((cap as usize).min(4096)),
            nodes: Vec::with_capacity((cap as usize).min(4096)),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    fn unlink(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        match prev {
            Some(p) => self.nodes[p].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].prev = prev,
            None => self.tail = prev,
        }
        self.nodes[idx].prev = None;
        self.nodes[idx].next = None;
    }

    fn push_front(&mut self, idx: usize) {
        self.nodes[idx].prev = None;
        self.nodes[idx].next = self.head;
        if let Some(h) = self.head {
            self.nodes[h].prev = Some(idx);
        }
        self.head = Some(idx);
        if self.tail.is_none() {
            self.tail = Some(idx);
        }
    }

    fn lru_touch(&mut self, blk: u32) -> bool {
        if self.cap == 0 {
            return true;
        }
        if let Some(&idx) = self.map.get(&blk) {
            self.unlink(idx);
            self.push_front(idx);
            return false;
        }
        let idx = if let Some(f) = self.free.pop() {
            self.nodes[f] = LruNode {
                blk,
                prev: None,
                next: None,
            };
            f
        } else {
            let i = self.nodes.len();
            self.nodes.push(LruNode {
                blk,
                prev: None,
                next: None,
            });
            i
        };
        self.map.insert(blk, idx);
        self.push_front(idx);
        if self.map.len() as u32 > self.cap
            && let Some(t) = self.tail
        {
            let gone = self.nodes[t].blk;
            self.unlink(t);
            self.map.remove(&gone);
            self.free.push(t);
        }
        true
    }

    pub fn entry(&mut self, blk: u32) {
        self.entries += 1;
        if self.have_prev && blk == self.prev {
            return;
        }
        let seq = self.have_prev && blk > self.prev && blk - self.prev <= SEQ_GAP;
        self.prev = blk;
        self.have_prev = true;
        self.blocks += 1;
        if (hash_u32_simple(blk) & self.mask) == 0 && self.lru_touch(blk) {
            if seq {
                self.seq_miss += 1;
            } else {
                self.rand_miss += 1;
            }
        }
    }

    pub fn entries(&self) -> u64 {
        self.entries
    }

    pub fn mem_bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + self.nodes.capacity() * core::mem::size_of::<LruNode>()
            + self.map.capacity()
                * (core::mem::size_of::<u32>() + core::mem::size_of::<usize>() + 1)
            + self.free.capacity() * core::mem::size_of::<usize>()
    }

    pub fn finish(
        self,
        bt_blocks: u32,
        degree: f64,
        seq_us: f64,
        random_us: f64,
    ) -> PickSimSummary {
        let scale = f64::from(self.mask) + 1.0;
        let random_reads = (self.rand_miss as f64) * scale;
        let reads = random_reads + (self.seq_miss as f64) * scale;
        let seq_blocks = reads - random_reads + f64::from(bt_blocks);
        let btree_us = (random_reads * random_us
            + seq_blocks * seq_us
            + (self.entries as f64) * COLB_BTREE_ROW_US)
            / degree;
        PickSimSummary {
            entries: self.entries,
            blocks: self.blocks,
            random_reads,
            reads,
            seq_blocks,
            btree_us,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn price_files(
    entries: u64,
    row_bytes: f64,
    heap_blocks: f64,
    seq_blocks: f64,
    random_reads: f64,
    degree: f64,
    seq_us: f64,
) -> (f64, f64, f64) {
    let spool_mb = (entries as f64) * row_bytes / 1_048_576.0;
    let spool_us =
        heap_blocks * seq_us + 2.0 * spool_mb * TEMP_MB_US + (entries as f64) * COLB_HEAP_ROW_US;
    let break_even = if random_reads > 0.0 {
        ((spool_us * degree - seq_blocks * seq_us - (entries as f64) * COLB_BTREE_ROW_US)
            / random_reads)
            .min(1e6)
    } else {
        1e6
    };
    (spool_mb, spool_us, break_even)
}

pub fn clamp_us(us: f64) -> f64 {
    us.clamp(COST_MIN_US, COST_MAX_US)
}

pub fn key_type_ordered(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID
            | INT4OID
            | INT8OID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | NUMERICOID
            | FLOAT4OID
            | FLOAT8OID
    )
}

#[allow(clippy::too_many_arguments)]
pub fn choose_source(
    old_serves: bool,
    old_us_in: f64,
    has_btree: bool,
    btree_us_in: f64,
    heap_us_in: f64,
    no_room: bool,
    force_old: bool,
    force_btree: bool,
    mutant_id: c_int,
) -> c_int {
    if old_serves && force_old {
        return COLB_OLD;
    }
    if has_btree && force_btree {
        return COLB_BTREE;
    }
    let mut heap_us = if no_room && mutant_id != MUTANT_ROOM_IGNORED {
        f64::MAX
    } else {
        heap_us_in
    };
    let mut btree_us = if has_btree { btree_us_in } else { f64::MAX };
    let mut old_us = if old_serves { old_us_in } else { f64::MAX };
    if mutant_id == MUTANT_DEARER {
        if heap_us != f64::MAX {
            heap_us = -heap_us;
        }
        if btree_us != f64::MAX {
            btree_us = -btree_us;
        }
        if old_us != f64::MAX {
            old_us = -old_us;
        }
    }
    if old_us <= btree_us && old_us <= heap_us {
        COLB_OLD
    } else if btree_us <= heap_us {
        COLB_BTREE
    } else {
        COLB_HEAP
    }
}

pub fn old_us(blocks: u32, seq_us: f64, rows: u64) -> f64 {
    f64::from(blocks) * seq_us + (rows as f64) * COLB_OLD_ROW_US
}

pub fn heap_floor_us(blocks: u32, seq_us: f64, rows: u64) -> f64 {
    f64::from(blocks) * seq_us + (rows as f64) * COLB_HEAP_ROW_US
}
