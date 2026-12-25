//! Hot-L0 partition table and promotion policy (`src/col/f2/l0/hot/*`).
//!
//! Manages open-addressed hot partition slots (`SIFT_L0_HOT_SLOTS = 2048`,
//! `SIFT_L0_HOT_PROBES = 32`) with atomic pin tracking (`active`), cold-first eviction,
//! and promotion of contended cold slab chains into sharded `L0SD` directories.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use sift_f2_fsm::BlockLifecycleHooks;
use sift_f2_wire::page::PageReader;
use sift_host::{BlockNo, Host, SiftError};

use crate::l0_shard::{FsmL0Store, L0ShardShm, dir_create, dir_promote, dir_read};
use crate::l0_wire::{
    L0SlabPageHeader, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_NONE, SIFT_L0_SHARD_ABS_MAX,
    read_dir_from_page,
};
use crate::wire::{INVALID_BLOCK_NO, fmix64};

pub const SIFT_L0_HOT_SLOTS: usize = 2048;
pub const SIFT_L0_HOT_PROBES: usize = 32;

/// Routing decision for a partition writer (`SiftL0Route`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum L0Route {
    Cold,
    Hot,
    Refused,
}

/// Pinned RAII handle to a slot in `L0HotTable`; automatically unpins on `Drop`.
#[derive(Debug)]
pub struct HotSlotPin {
    slot: Arc<L0ShardShm>,
}

impl HotSlotPin {
    #[inline]
    pub fn shm(&self) -> &L0ShardShm {
        &self.slot
    }
}

impl Drop for HotSlotPin {
    fn drop(&mut self) {
        self.slot.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug)]
struct HotEntry {
    key: Mutex<(u64, u64)>,
    shm: Arc<L0ShardShm>,
}

/// In-memory lock-striped hot partition table (`SiftL0HotTable`).
#[derive(Debug)]
pub struct L0HotTable {
    claim_lock: Mutex<()>,
    slots: Vec<HotEntry>,
}

impl L0HotTable {
    pub fn new() -> Self {
        Self::with_capacity(SIFT_L0_HOT_SLOTS)
    }

    pub fn with_capacity(nslots: usize) -> Self {
        let cap = nslots.max(1);
        let slots = (0..cap)
            .map(|_| HotEntry {
                key: Mutex::new((0, 0)),
                shm: Arc::new(L0ShardShm::new()),
            })
            .collect();
        Self {
            claim_lock: Mutex::new(()),
            slots,
        }
    }

    #[inline]
    fn key_hash(rel_id: u64, part_id: u64) -> usize {
        let h = fmix64(rel_id ^ part_id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        h as usize
    }

    /// Finds and pins the hot slot for `(rel_id, part_id)` without taking `claim_lock`
    /// (`sift_l0_hot_find`).
    pub fn find(&self, rel_id: u64, part_id: u64) -> Option<HotSlotPin> {
        let h = Self::key_hash(rel_id, part_id);
        let nslots = self.slots.len();
        let probes = SIFT_L0_HOT_PROBES.min(nslots);

        for i in 0..probes {
            let entry = &self.slots[(h + i) % nslots];
            let slot_gen = entry.shm.claimed.load(Ordering::Acquire);
            if slot_gen == 0 {
                return None;
            }
            if (slot_gen & 1) != 0 {
                continue;
            }
            let matched = {
                let k = entry.key.lock().unwrap_or_else(|e| e.into_inner());
                *k == (rel_id, part_id)
            };
            if matched {
                entry.shm.active.fetch_add(1, Ordering::AcqRel);
                if entry.shm.claimed.load(Ordering::Acquire) == slot_gen {
                    return Some(HotSlotPin {
                        slot: Arc::clone(&entry.shm),
                    });
                }
                entry.shm.active.fetch_sub(1, Ordering::AcqRel);
                return None;
            }
        }
        None
    }

    /// Finds or claims a slot for `(rel_id, part_id)`, preferring empty or cold unpinned
    /// slots first (`sift_l0_hot_claim`).
    pub fn claim(&self, rel_id: u64, part_id: u64) -> Option<HotSlotPin> {
        let _guard = self.claim_lock.lock().unwrap_or_else(|e| e.into_inner());
        let h = Self::key_hash(rel_id, part_id);
        let nslots = self.slots.len();
        let probes = SIFT_L0_HOT_PROBES.min(nslots);

        let mut found: Option<usize> = None;
        let mut cold: Option<usize> = None;
        let mut idle: Option<usize> = None;

        for i in 0..probes {
            let idx = (h + i) % nslots;
            let entry = &self.slots[idx];
            let slot_gen = entry.shm.claimed.load(Ordering::Acquire);
            if slot_gen == 0 {
                cold = cold.or(Some(idx));
                break;
            }
            let matched = *entry.key.lock().unwrap_or_else(|e| e.into_inner()) == (rel_id, part_id);
            if matched {
                found = Some(idx);
                break;
            }
            let active = entry.shm.active.load(Ordering::Acquire);
            if active == 0 {
                if entry.shm.dir_blk.load(Ordering::Acquire) == INVALID_BLOCK_NO {
                    cold = cold.or(Some(idx));
                } else {
                    idle = idle.or(Some(idx));
                }
            }
        }

        let target = if let Some(idx) = found {
            Some(idx)
        } else {
            cold.or(idle)
                .filter(|&idx| self.take_slot(idx, rel_id, part_id))
        }?;

        let entry = &self.slots[target];
        entry.shm.active.fetch_add(1, Ordering::AcqRel);
        Some(HotSlotPin {
            slot: Arc::clone(&entry.shm),
        })
    }

    fn take_slot(&self, idx: usize, rel_id: u64, part_id: u64) -> bool {
        let entry = &self.slots[idx];
        let slot_gen = entry.shm.claimed.load(Ordering::Acquire);
        entry.shm.claimed.store(slot_gen | 1, Ordering::SeqCst);
        if entry.shm.active.load(Ordering::SeqCst) != 0 {
            entry.shm.claimed.store(slot_gen, Ordering::Release);
            return false;
        }
        entry.shm.dir_blk.store(INVALID_BLOCK_NO, Ordering::Relaxed);
        entry
            .shm
            .flush_wanted
            .store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
        *entry.key.lock().unwrap_or_else(|e| e.into_inner()) = (rel_id, part_id);
        entry
            .shm
            .claimed
            .store(slot_gen.wrapping_add(2).max(2), Ordering::Release);
        true
    }
}

impl Default for L0HotTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Promotion policy deciding when a contended cold partition becomes a hot sharded `L0SD`
/// directory (`sift_l0_settle` + `promote`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HotPromotionPolicy {
    pub nshards: u16,
    pub promote_on_busy: bool,
}

impl Default for HotPromotionPolicy {
    fn default() -> Self {
        Self {
            nshards: SIFT_L0_SHARD_ABS_MAX as u16,
            promote_on_busy: true,
        }
    }
}

/// Settles routing for a partition under its lock (`sift_l0_settle`):
/// - If `anchor` is already an `L0SD` directory of matching kind, loads it into `table` and
///   returns `(L0Route::Hot, Some(anchor))`.
/// - If `anchor` is cold and `busy && policy.promote_on_busy`, promotes it into a fresh `L0SD`
///   directory (adopting an open href tail as shard 0!) and returns `(L0Route::Hot, Some(new_dir))`.
/// - Otherwise returns `(L0Route::Cold, anchor)`.
pub fn settle_hot_partition<H: Host, L: BlockLifecycleHooks>(
    table: &L0HotTable,
    store: &FsmL0Store<'_, H, L>,
    rel_id: u64,
    part_id: u64,
    anchor: Option<BlockNo>,
    href: bool,
    busy: bool,
    floor_fxid: u64,
    policy: HotPromotionPolicy,
) -> Result<(L0Route, Option<BlockNo>), SiftError> {
    let mut is_dir = false;
    let mut other_kind = false;
    let mut tail_open_refs = false;

    if let Some(blk) = anchor {
        let pg = store.read_page(blk.as_u32())?;
        let pr = PageReader::open(&pg)?;
        let hdr = L0SlabPageHeader::decode(pr.payload())?;
        is_dir = hdr.is_dir();
        if is_dir {
            let (_, d) = read_dir_from_page(&pg)?;
            other_kind = d.is_heapref() != href;
        } else {
            tail_open_refs = hdr.is_heapref() && !hdr.is_sealed();
        }
    }

    if other_kind {
        return Ok((L0Route::Cold, anchor));
    }
    if !is_dir && !(busy && policy.promote_on_busy) {
        return Ok((L0Route::Cold, anchor));
    }

    let Some(pin) = table.claim(rel_id, part_id) else {
        return Ok((
            if is_dir {
                L0Route::Refused
            } else {
                L0Route::Cold
            },
            anchor,
        ));
    };

    if is_dir && let Some(dir_blk) = anchor {
        if pin.shm().dir_blk.load(Ordering::Acquire) != dir_blk.as_u32() {
            let d = dir_read(store, dir_blk)?;
            pin.shm().install(dir_blk.as_u32(), &d);
        }
        return Ok((L0Route::Hot, Some(dir_blk)));
    }

    let dir_blk = if let Some(cold) = anchor
        && href
        && tail_open_refs
    {
        dir_promote(store, cold, policy.nshards, floor_fxid)?
    } else {
        let flags = if href { SIFT_L0_DIR_HEAPREF } else { 0 };
        dir_create(
            store,
            policy.nshards,
            INVALID_BLOCK_NO,
            1,
            flags,
            floor_fxid,
        )?
    };
    let d = dir_read(store, dir_blk)?;
    pin.shm()
        .flush_wanted
        .store(SIFT_L0_FLUSH_NONE, Ordering::Release);
    pin.shm().install(dir_blk.as_u32(), &d);
    Ok((L0Route::Hot, Some(dir_blk)))
}
