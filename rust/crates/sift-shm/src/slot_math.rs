#![forbid(unsafe_code)]

//! Pure shared-memory slot, layout, bitfield, and hash-probe math.
//!
//! Extracted from `sift-pg-runtime/src/shm/{dhash,lease,retired,tbl_fast_intent}.rs`
//! so every index calculation, resize threshold, and bitfield pack/unpack is
//! unit-tested in `#![forbid(unsafe_code)]` Rust.

use crate::{RelFileLocator, fmix64, fold64};
use sift_abi::align::align_up;

/* ---- DHash layout & resize math ---- */

pub const DHASH_INIT_BUCKETS: u32 = 64;
pub const DHASH_MAX_BUCKETS: u32 = 65536;

/// Byte-offset layout for a `DHashNode` followed by aligned key and value payloads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DHashLayout {
    pub node_size: usize,
    pub key_size: usize,
    pub val_size: usize,
    pub maxalign: usize,
}

impl DHashLayout {
    #[inline]
    pub const fn new(node_size: usize, key_size: usize, val_size: usize, maxalign: usize) -> Self {
        Self {
            node_size,
            key_size,
            val_size,
            maxalign,
        }
    }

    #[inline]
    pub const fn key_off(self) -> usize {
        align_up(self.node_size, self.maxalign)
    }

    #[inline]
    pub const fn val_off(self) -> usize {
        self.key_off() + align_up(self.key_size, self.maxalign)
    }

    #[inline]
    pub const fn node_bytes(self) -> usize {
        self.val_off() + align_up(self.val_size, self.maxalign)
    }
}

#[inline]
pub const fn dhash_shard_idx(hash: u64, shards: usize) -> usize {
    (hash as usize) & (shards - 1)
}

#[inline]
pub const fn dhash_bucket_idx(hash: u64, nbuckets: u32) -> usize {
    ((hash >> 6) as usize) & ((nbuckets as usize) - 1)
}

/// Returns `Some(new_nbuckets)` when a dhash shard needs initial allocation or doubling,
/// or `None` when the existing bucket table has sufficient capacity.
#[inline]
pub const fn dhash_next_nbuckets(has_buckets: bool, entries: u32, cur_nb: u32) -> Option<u32> {
    if has_buckets {
        if entries < cur_nb.saturating_mul(2) || cur_nb >= DHASH_MAX_BUCKETS {
            return None;
        }
        let doubled = cur_nb.saturating_mul(2);
        Some(if doubled > DHASH_MAX_BUCKETS {
            DHASH_MAX_BUCKETS
        } else {
            doubled
        })
    } else {
        Some(DHASH_INIT_BUCKETS)
    }
}

/* ---- Lease pool packed word & probe math ---- */

/// Packed 64-bit lease page-pool word: `[claim:16 | fills:16 | mask:32]`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LeasePoolWord(pub u64);

impl LeasePoolWord {
    #[inline]
    pub const fn pack(claim: u32, count: u16, mask: u32) -> Self {
        Self((((claim as u16) as u64) << 48) | ((count as u64) << 32) | (mask as u64))
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn mask(self) -> u32 {
        self.0 as u32
    }

    #[inline]
    pub const fn claim(self) -> u32 {
        (self.0 >> 48) as u32
    }

    #[inline]
    pub const fn fills(self) -> u16 {
        (self.0 >> 32) as u16
    }

    #[inline]
    pub const fn fills_next(self) -> u16 {
        let f = self.fills();
        if f == u16::MAX { 1 } else { f + 1 }
    }

    #[inline]
    pub const fn seq_claim(seq: u64) -> u16 {
        (seq >> 1) as u16
    }
}

#[inline]
pub const fn lease_claim_shard(hash: u32, shards: u32) -> u32 {
    hash & (shards - 1)
}

#[inline]
pub const fn lease_probe_slot(hash: u32, nslots: u32, shards: u32, probe: u32) -> u32 {
    let sh = lease_claim_shard(hash, shards);
    let per_shard = nslots / shards;
    let off = ((hash >> 6).wrapping_add(probe)) & (per_shard - 1);
    sh * per_shard + off
}

/* ---- Retired page-pool slot math ---- */

pub const RETIRED_LEASE_PAGES: usize = 32;
pub const RETIRED_SLOTS: usize = 1024;

#[inline]
pub const fn retired_hash64(loc: &RelFileLocator) -> u64 {
    let k = ((loc.db_oid as u64) << 32) | (loc.spc_oid as u64);
    fmix64(fold64(k, loc.rel_number as u64))
}

#[inline]
pub const fn retired_shard_of(hash: u32, shards: usize) -> usize {
    (hash as usize) & (shards - 1)
}

#[inline]
pub const fn retired_slot_index(hash: u32, shards: usize, probe: usize) -> usize {
    let per_shard = RETIRED_SLOTS / shards;
    let sh = retired_shard_of(hash, shards);
    let off = (((hash >> 4) as usize) + probe) & (per_shard - 1);
    sh * per_shard + off
}

/* ---- Fast-intent partition lock key ---- */

#[inline]
pub const fn fast_intent_lock_key(part_id: u64, part_all: u64, esc_slots: u64) -> u64 {
    if part_id == part_all {
        part_all
    } else {
        1 + (part_id % esc_slots)
    }
}
