//! The keys that the slab of a partition holds, in a filter that follows the slab.

use crate::f2::storage::l0::ops::shard_dir::walk::SlabWalk;
use crate::f2::storage::l0::uniq::bloom::{self, Block};
use crate::f2::storage::l0::uniq::cache::{CachedFilter, FilterKind, has_room};
use crate::f2::storage::l0::uniq::plan::UniquePlan;
use crate::f2::storage::l0::uniq::row::KeyRows;
use crate::f2::storage::l0::uniq::slab_io::{ChainHead, SlabSeen, added_rows, page_refs};
use crate::f2::storage::l0::uniq::{
    CF2KeyRange, CItemPointerData, INVALID_BLOCK_NUMBER, SIFT_L0_SHARD_ABS_MAX, sift_fmix64, sift_r3_uniq_phase_visit,
};
use core::ffi::CStr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgSlice, RelFields as _};

const SLOTS: usize = 16384;
const SLOTS_MIN: usize = 256;
const PROBES: usize = 6;
const BLOCKS_MAX: usize = 2048;
const BLOCKS_MIN: usize = 256;
const KEYS_PER_BLOCK: usize = 128;

/// Zero is no key.
enum Keys<'c> {
    Table(PgSlice<'c, u64>),
    Bloom(PgSlice<'c, Block>),
    /// More keys than the filter can tell apart.
    Full,
}

/// The slot of the key, or the free one where it belongs. A table is never full.
fn slot(table: &[u64], key: u64) -> usize {
    let mask = table.len() - 1;
    let mut at = key as usize & mask;
    while table[at] != 0 && table[at] != key {
        at = (at + 1) & mask;
    }
    at
}

fn place(key: u64, blocks: usize) -> (usize, u64) {
    let hash = sift_fmix64(key);
    (hash as usize & (blocks - 1), sift_fmix64(hash))
}

fn put_bloom(blocks: &mut [Block], key: u64) {
    let (at, bits) = place(key, blocks.len());
    bloom::put(&mut blocks[at], bits, PROBES);
}

impl<'c> Keys<'c> {
    fn new(memory: McxtRef<'c>) -> Result<Self, SiftError> {
        Ok(Self::Table(memory.zeroed_slice(SLOTS_MIN)?))
    }

    fn can_hold(&self, key: u64) -> bool {
        match self {
            Self::Table(table) => table[slot(table, key)] == key,
            Self::Bloom(blocks) => {
                let (at, bits) = place(key, blocks.len());
                bloom::has(&blocks[at], bits, PROBES)
            }
            Self::Full => true,
        }
    }

    /// The keys of a table in one of twice its size.
    fn grown(table: &[u64], memory: McxtRef<'c>) -> Result<Self, SiftError> {
        let slots = 2 * table.len();
        if !has_room(slots * size_of::<u64>()) {
            return Self::condensed(table, memory);
        }
        let mut grown = memory.zeroed_slice(slots)?;
        for &key in table.iter().filter(|&&key| key != 0) {
            let at = slot(&grown, key);
            grown[at] = key;
        }
        Ok(Self::Table(grown))
    }

    /// The keys of a table in the largest Bloom filter that the cache has room for.
    fn condensed(table: &[u64], memory: McxtRef<'c>) -> Result<Self, SiftError> {
        let sizes = core::iter::successors(Some(BLOCKS_MAX), |blocks| Some(blocks / 2));
        let fits = |blocks: &usize| {
            let more = (blocks * size_of::<Block>()).saturating_sub(size_of_val(table));
            more == 0 || has_room(more)
        };
        let Some(count) = sizes.take_while(|&blocks| blocks >= BLOCKS_MIN).find(fits) else { return Ok(Self::Full) };
        let mut blocks = memory.zeroed_slice(count)?;
        table.iter().filter(|&&key| key != 0).for_each(|&key| put_bloom(&mut blocks, key));
        Ok(Self::Bloom(blocks))
    }
}

/// One chain of pages of the slab.
#[derive(Clone, Copy)]
enum Chain {
    Active(usize),
    Draining(usize),
}

type Chains = [Option<SlabSeen>; SIFT_L0_SHARD_ABS_MAX];

pub(super) struct SlabFilter<'c> {
    keys: Keys<'c>,
    count: usize,
    /// The page at the head of the slab, once the filter follows one.
    head: Option<u32>,
    is_dir: bool,
    active: Chains,
    draining: Chains,
    drains: u32,
    /// Nobody adds rows to the draining directory any more, and the filter has all of them.
    drained: bool,
}

pub(super) struct SlabKeys;

impl FilterKind for SlabKeys {
    type In<'c> = SlabFilter<'c>;
    fn of_parts() -> bool {
        false
    }
    fn name() -> &'static CStr {
        c"sift cache unique slab hashes"
    }

    fn new<'c>(memory: McxtRef<'c>) -> Result<SlabFilter<'c>, SiftError> {
        SlabFilter::new(memory)
    }
}

/// The slab of one partition and what the filter needs to read its keys.
struct Slab<'a, 'c> {
    rows: &'a KeyRows<'a>,
    part_id: u64,
    memory: McxtRef<'c>,
}

impl<'c> SlabFilter<'c> {
    fn new(memory: McxtRef<'c>) -> Result<Self, SiftError> {
        Ok(Self {
            keys: Keys::new(memory)?,
            count: 0,
            head: None,
            is_dir: false,
            active: [None; SIFT_L0_SHARD_ABS_MAX],
            draining: [None; SIFT_L0_SHARD_ABS_MAX],
            drains: INVALID_BLOCK_NUMBER,
            drained: false,
        })
    }

    const fn is_full(&self) -> bool {
        matches!(self.keys, Keys::Full)
    }

    /// Forgets all keys. The filter still follows the same slab.
    fn clear(&mut self, memory: McxtRef<'c>) -> Result<(), SiftError> {
        *self = Self { head: self.head, is_dir: self.is_dir, ..Self::new(memory)? };
        Ok(())
    }

    fn put(&mut self, memory: McxtRef<'c>, key: u64) -> Result<(), SiftError> {
        match &mut self.keys {
            Keys::Full => {}
            Keys::Bloom(blocks) => {
                put_bloom(blocks, key);
                self.count += 1;
                if self.count >= blocks.len() * KEYS_PER_BLOCK {
                    self.keys = Keys::Full;
                }
            }
            Keys::Table(table) => {
                let at = slot(table, key);
                if table[at] == key {
                    return Ok(());
                }
                table[at] = key;
                self.count += 1;
                if self.count >= SLOTS / 2 {
                    self.keys = Keys::condensed(table, memory)?;
                } else if self.count * 2 >= table.len() {
                    self.keys = Keys::grown(table, memory)?;
                }
            }
        }
        Ok(())
    }

    fn fold(&mut self, slab: &Slab<'_, 'c>, tids: impl IntoIterator<Item = CItemPointerData>) -> Result<(), SiftError> {
        if self.is_full() {
            return Ok(());
        }
        slab.rows.fold(tids, &mut |key| {
            self.put(slab.memory, key)?;
            Ok(!self.is_full())
        })?;
        Ok(())
    }

    const fn seen(&mut self, chain: Chain) -> &mut Option<SlabSeen> {
        match chain {
            Chain::Active(at) => &mut self.active[at],
            Chain::Draining(at) => &mut self.draining[at],
        }
    }

    /// Adds the references that a chain got since the filter saw it.
    fn follow_refs(
        &mut self,
        slab: &Slab<'_, 'c>,
        chain: Chain,
        head: &ChainHead,
        clear_on_miss: bool,
    ) -> Result<(), SiftError> {
        sift_r3_uniq_phase_visit(0);
        let before = *self.seen(chain);
        let mut newest = SlabSeen::nothing(head);
        let mut matched = false;
        for page in SlabWalk::new(slab.rows.index, slab.part_id as u32, head.blk) {
            let page = page?;
            let (blk, (generation, refs)) = (page.blk, page_refs(&page, slab.part_id)?);
            drop(page);
            if blk == head.blk {
                newest = newest.with_refs(generation, &refs);
            }
            let known = before.and_then(|seen| seen.refs_on(blk, generation, &refs));
            matched = known.is_some();
            self.fold(slab, refs[known.unwrap_or(0)..].iter().map(|row| row.ctid))?;
            if matched || (self.is_full() && !clear_on_miss) {
                break;
            }
        }
        if !matched && clear_on_miss && before.is_some() {
            self.clear(slab.memory)?;
            return self.follow_refs(slab, chain, head, false);
        }
        *self.seen(chain) = Some(newest);
        Ok(())
    }

    /// Adds the rows that a chain got since the filter saw it.
    fn follow(&mut self, slab: &Slab<'_, 'c>, chain: Chain, tail: u32, clear_on_miss: bool) -> Result<(), SiftError> {
        if self.is_full() && !clear_on_miss {
            return Ok(());
        }
        let head = ChainHead::of_chain(slab.rows.index, slab.part_id, tail)?;
        let before = *self.seen(chain);
        if before.is_some_and(|seen| seen.is_at(&head)) {
            return Ok(());
        }
        if head.refs {
            return self.follow_refs(slab, chain, &head, clear_on_miss);
        }
        let Some(added) = added_rows(slab.rows.index, slab.part_id, &head, before)? else { return Ok(()) };
        if !added.continues && clear_on_miss && before.is_some() {
            self.clear(slab.memory)?;
        }
        self.fold(slab, added.tids.into_iter().map(CItemPointerData::from_u64))?;
        *self.seen(chain) = Some(added.seen);
        Ok(())
    }

    fn forget_draining(&mut self) {
        (self.draining, self.drained) = ([None; SIFT_L0_SHARD_ABS_MAX], false);
    }

    fn follow_draining(&mut self, slab: &Slab<'_, 'c>, blk: u32) -> Result<(), SiftError> {
        if self.drains != blk {
            self.forget_draining();
            self.drains = blk;
        }
        if self.drained || self.is_full() {
            return Ok(());
        }
        let head = ChainHead::read(slab.rows.index, slab.part_id, blk)?;
        match &head.dir {
            None => self.follow(slab, Chain::Draining(0), blk, false)?,
            Some(dir) => {
                for (at, &tail) in dir.slab_tail[..usize::from(dir.nshards)].iter().enumerate() {
                    self.follow(slab, Chain::Draining(at), tail, false)?;
                }
            }
        }
        self.drained = head.sealed && !self.is_full();
        Ok(())
    }

    /// Brings the filter up to date with the slab at `blk`. The first chain can clear it, so what drains comes last.
    fn refresh(&mut self, slab: &Slab<'_, 'c>, blk: u32) -> Result<(), SiftError> {
        let Some(dir) = ChainHead::read(slab.rows.index, slab.part_id, blk)?.dir else {
            if self.head.is_some() && self.is_dir {
                self.clear(slab.memory)?;
            }
            (self.head, self.is_dir) = (Some(blk), false);
            return self.follow(slab, Chain::Active(0), blk, true);
        };
        let mut promoted = false;
        match self.head {
            Some(_) if !self.is_dir => promoted = true,
            Some(head) if head != blk => {
                if dir.draining_slab_blk == head {
                    let active = core::mem::replace(&mut self.active, [None; SIFT_L0_SHARD_ABS_MAX]);
                    (self.draining, self.drains, self.drained) = (active, head, false);
                } else if dir.draining_slab_blk == INVALID_BLOCK_NUMBER && self.drains != INVALID_BLOCK_NUMBER {
                    self.forget_draining();
                    self.drains = INVALID_BLOCK_NUMBER;
                    let rows: u64 = dir.slab_rows[..usize::from(dir.nshards)].iter().map(|&rows| u64::from(rows)).sum();
                    if self.count as u64 > 2 * rows + 8192 {
                        self.clear(slab.memory)?;
                    }
                } else {
                    self.clear(slab.memory)?;
                }
            }
            _ => {}
        }
        (self.head, self.is_dir) = (Some(blk), true);
        for (at, &tail) in dir.slab_tail[..usize::from(dir.nshards)].iter().enumerate() {
            if self.is_full() {
                break;
            }
            self.follow(slab, Chain::Active(at), tail, at == 0 && promoted)?;
        }
        if dir.draining_slab_blk != INVALID_BLOCK_NUMBER {
            self.follow_draining(slab, dir.draining_slab_blk)?;
        }
        Ok(())
    }
}

/// The plan without the slabs that cannot hold the key.
pub(super) fn without_slabs<'a>(
    rows: &KeyRows<'_>,
    plan: UniquePlan<'a>,
    range: &CF2KeyRange,
    key: u64,
    memory: McxtRef<'a>,
) -> Result<UniquePlan<'a>, SiftError> {
    let plan = if plan.has_slabs() { plan } else { UniquePlan::current(rows.index, None, memory)? };
    let mut without = Vec::new();
    let reach = plan.reach(range).partitions;
    for (at, blk) in plan.slabs().enumerate().take(reach.end).skip(reach.start) {
        if blk == INVALID_BLOCK_NUMBER {
            continue;
        }
        let part_id = plan.partitions()[at].part_id;
        let Some(mut filter) = CachedFilter::<SlabKeys>::find_or_make(rows.index.locator(), part_id)? else { continue };
        let can_hold = filter.with(|memory, filter| {
            filter.refresh(&Slab { rows, part_id, memory }, blk)?;
            Ok::<_, SiftError>(filter.keys.can_hold(key))
        })?;
        if !can_hold {
            without.push(at);
        }
    }
    if without.is_empty() { Ok(plan) } else { plan.without_slabs(&without, memory) }
}
