//! The keys that the published parts of a unique index hold, in filters that this backend keeps.

use crate::f2::storage::l0::uniq::bloom::{self, Block};
use crate::f2::storage::l0::uniq::cache::{CachedFilter, FilterKind, fits, has_room};
use crate::f2::storage::l0::uniq::part_io::{PinnedKeyPart, StoredFilter};
use crate::f2::storage::l0::uniq::persist::{uniq_persist_load, uniq_persist_store};
use crate::f2::storage::l0::uniq::plan::{KeyReach, UniquePlan};
use crate::f2::storage::l0::uniq::row::KeyRows;
use crate::f2::storage::l0::uniq::{
    CUniqPartId, SIFT_FIB64, SIFT_FOLD64, sift_r3_uniq_cache_limit_bytes, sift_r3_uniq_cache_used_in_xact,
    sift_r3_uniq_phase_visit,
};
use crate::f2::storage::part::base::format_abi::SIFT_PART_DESC_UNIQUE_FILTER;
use core::ffi::CStr;
use core::ops::Range;
use sift_host::SiftError;
use sift_host::sort::sort_by_key;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgSlice, PgVec, RelFields as _};

/// A larger part has no filter.
const PART_ROWS_MAX: u64 = 1_048_576;
/// The keys of a larger part are not in the common filter.
const COMMON_ROWS_MAX: u64 = 16384;
const COVERED_MAX: usize = 4096;
/// How many keys of parts that are gone the common filter can have.
const STALE_KEYS_MAX: u64 = 4096;
const PART_BITS_PER_KEY: u32 = 16;
const PART_BITS_PER_KEY_LARGE: u32 = 8;
const COMMON_PROBES: usize = 4;
const COMMON_BLOCKS_MIN: usize = 1024;
const COMMON_BLOCKS_MAX: usize = 262_144;
const COMMON_BITS_PER_KEY: usize = 8;
const BLOCK_BITS: usize = 8 * size_of::<Block>();

/// A part and the filter of its keys.
struct Covered<'c> {
    id: CUniqPartId,
    partition: usize,
    part: usize,
    bloom: PgSlice<'c, Block>,
    /// The keys, when the common filter has them too.
    tags: Option<PgSlice<'c, u32>>,
}

/// One filter for the keys of all small parts, to answer for most of them at once.
struct Common<'c> {
    blocks: PgSlice<'c, Block>,
    keys: usize,
}

/// The cache had no room for the filters.
struct GivenUp {
    budget: usize,
    used: u64,
}

pub(super) struct PartsFilter<'c> {
    common: Option<Common<'c>>,
    /// Some parts got no filter because there was no room.
    full: bool,
    /// By the generation of the part.
    covered: PgVec<'c, Covered<'c>>,
    /// The parts without a filter, by partition.
    others: PgVec<'c, (usize, CSiftPartDesc)>,
    /// The parts that the filter knows.
    parts_print: Option<u64>,
    visibility_print: u64,
    given_up: Option<GivenUp>,
    /// A change did not reach its end.
    torn: bool,
}

pub(super) struct PartKeys;

impl FilterKind for PartKeys {
    type In<'c> = PartsFilter<'c>;
    fn of_parts() -> bool {
        true
    }
    fn name() -> &'static CStr {
        c"sift cache unique part keys"
    }

    fn new<'c>(memory: McxtRef<'c>) -> Result<PartsFilter<'c>, SiftError> {
        Ok(PartsFilter {
            common: None,
            full: false,
            covered: PgVec::new_in(memory),
            others: PgVec::new_in(memory),
            parts_print: None,
            visibility_print: 0,
            given_up: None,
            torn: false,
        })
    }
}

const fn part_id(part: &CSiftPartDesc) -> CUniqPartId {
    CUniqPartId { part_gen: part.part_gen, xmin: part.min_xid, blk: part.header_blk, _pad: 0 }
}

fn common_place(tag: u32, blocks: usize) -> (usize, u64) {
    let hash = u64::from(tag).wrapping_mul(SIFT_FIB64);
    let hash = (hash ^ (hash >> 32)).wrapping_mul(SIFT_FOLD64);
    let hash = hash ^ (hash >> 29);
    (hash as usize & (blocks - 1), hash >> 20)
}

impl<'c> Common<'c> {
    /// An empty filter. `None` when the cache has no room for it.
    fn new(blocks: usize, memory: McxtRef<'c>) -> Result<Option<Self>, SiftError> {
        if !has_room(blocks * size_of::<Block>()) {
            return Ok(None);
        }
        Ok(Some(Self { blocks: memory.zeroed_slice(blocks)?, keys: 0 }))
    }

    /// Adds the keys of a part, or none of them when the filter has too many.
    fn add(&mut self, tags: &[u32]) -> bool {
        if !self.takes(tags.len()) {
            return false;
        }
        for &tag in tags {
            let (at, bits) = common_place(tag, self.blocks.len());
            bloom::put(&mut self.blocks[at], bits, COMMON_PROBES);
        }
        self.keys += tags.len();
        true
    }

    fn takes(&self, more: usize) -> bool {
        self.keys + more <= self.blocks.len() * BLOCK_BITS / COMMON_BITS_PER_KEY
    }

    fn can_hold(&self, tag: u32) -> bool {
        let (at, bits) = common_place(tag, self.blocks.len());
        bloom::has(&self.blocks[at], bits, COMMON_PROBES)
    }
}

/// A filter for the keys of one part. `None` when the cache has no room for it and `more` bytes.
fn bloom_of<'c>(tags: &[u32], more: usize, memory: McxtRef<'c>) -> Result<Option<PgSlice<'c, Block>>, SiftError> {
    let large = tags.len() as u64 > COMMON_ROWS_MAX * 4;
    let count = bloom::blocks_for(tags.len() as u32, if large { PART_BITS_PER_KEY_LARGE } else { PART_BITS_PER_KEY });
    if !has_room(count * size_of::<Block>() + more) {
        return Ok(None);
    }
    let mut blocks = memory.zeroed_slice(count)?;
    tags.iter().for_each(|&tag| bloom::put_tag(&mut blocks, tag));
    Ok(Some(blocks))
}

/// The filter of a part and, for a small part, its keys.
type Made<'c> = (PgSlice<'c, Block>, Option<PgSlice<'c, u32>>);

impl<'c> PartsFilter<'c> {
    fn find(&self, id: &CUniqPartId) -> Option<usize> {
        let at = self.covered.binary_search_by_key(&id.part_gen, |known| known.id.part_gen).ok()?;
        (self.covered[at].id == *id).then_some(at)
    }

    /// Makes room in the common filter for `rows` keys. Tells how many of the parts in `keep` still have a filter.
    fn fit_common(&mut self, rows: u64, keep: &[Covered<'c>], memory: McxtRef<'c>) -> Result<usize, SiftError> {
        let blocks = (rows as usize * 4 * COMMON_BITS_PER_KEY).div_ceil(BLOCK_BITS);
        let blocks = blocks.clamp(COMMON_BLOCKS_MIN, COMMON_BLOCKS_MAX).next_power_of_two();
        let good = |common: &Common<'_>| {
            (self.full || blocks <= common.blocks.len()) && common.keys as u64 <= 2 * rows + STALE_KEYS_MAX
        };
        if self.common.as_ref().is_some_and(good) {
            return Ok(keep.len());
        }
        self.common = None;
        let Some(mut common) = Common::new(blocks, memory)? else {
            self.full = true;
            return Ok(0);
        };
        let taken = keep.iter().take_while(|part| part.tags.as_ref().is_none_or(|tags| common.add(tags))).count();
        (self.common, self.full) = (Some(common), taken < keep.len());
        Ok(taken)
    }

    /// Makes the filter of a part. `None` when there is no room for it.
    fn cover(
        &mut self,
        rows: &KeyRows<'_>,
        partition_id: u64,
        part: &CSiftPartDesc,
        memory: McxtRef<'c>,
    ) -> Result<Option<Made<'c>>, SiftError> {
        let (id, locator) = (part_id(part), rows.index.locator());
        let (large, stored) = (part.nrows > COMMON_ROWS_MAX, part.section_flags & SIFT_PART_DESC_UNIQUE_FILTER != 0);
        if (large || stored)
            && let Some(bloom) = uniq_persist_load(&locator, &id, memory)?
        {
            return Ok(Some((bloom, None)));
        }
        let pinned = PinnedKeyPart::new(rows.index, partition_id, part)?;
        if stored {
            match pinned.filter(memory)? {
                StoredFilter::Missing => {}
                StoredFilter::NoRoom => return Ok(None),
                StoredFilter::Read(bloom) => {
                    uniq_persist_store(&locator, &id, &bloom)?;
                    return Ok(Some((bloom, None)));
                }
            }
        }
        let most = part.nrows.max(1) as usize;
        let mut tags = Vec::with_capacity(most);
        let whole = pinned.fold(rows, &mut |key| {
            let room = tags.len() < most;
            if room {
                tags.push(bloom::tag(key));
            }
            Ok(room)
        })?;
        drop(pinned);
        if !whole {
            return Ok(None);
        }
        if large {
            let Some(bloom) = bloom_of(&tags, 0, memory)? else { return Ok(None) };
            uniq_persist_store(&locator, &id, &bloom)?;
            return Ok(Some((bloom, None)));
        }
        let Some(common) = self.common.as_mut().filter(|common| common.takes(tags.len())) else { return Ok(None) };
        let Some(bloom) = bloom_of(&tags, size_of_val(&tags[..]), memory)? else { return Ok(None) };
        let kept = memory.copy_slice(&tags)?;
        common.add(&tags);
        Ok(Some((bloom, Some(kept))))
    }

    /// Learns the parts of a plan. With `cover` the parts that the probe can meet get a filter.
    fn refresh(
        &mut self,
        rows: &KeyRows<'_>,
        plan: UniquePlan<'_>,
        reach: &KeyReach,
        cover: bool,
        memory: McxtRef<'c>,
    ) -> Result<(), SiftError> {
        self.torn = true;
        let (mut kept, mut small_rows, mut missing) = (Vec::new(), 0, Vec::new());
        for partition in 0..plan.len() {
            let mut at = 0usize;
            let _ = plan.visit_parts(rows.index, partition, |part| {
                let idx = at;
                at += 1;
                if part.nrows <= PART_ROWS_MAX {
                    if part.nrows <= COMMON_ROWS_MAX {
                        small_rows += part.nrows;
                    }
                    match self.find(&part_id(part)) {
                        Some(known) => kept.push((known, partition, idx)),
                        None if cover && reach.partitions.contains(&partition) && reach.meets(part) => {
                            missing.push((partition, idx, *part));
                        }
                        None => {}
                    }
                }
                core::ops::ControlFlow::Continue::<()>(())
            })?;
        }
        kept.truncate(COVERED_MAX);
        let mut before = core::mem::replace(&mut self.covered, PgVec::new_in(memory))
            .into_vec()
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        let known = |(known, partition, part): (usize, usize, usize)| {
            before[known].take().map(|covered| Covered { partition, part, ..covered })
        };
        let mut now: Vec<Covered<'c>> = kept.into_iter().filter_map(known).collect();
        drop(before);
        let taken = self.fit_common(small_rows, &now, memory)?;
        now.truncate(taken);
        for (partition, at, part) in missing {
            if self.full || now.len() >= COVERED_MAX {
                break;
            }
            match self.cover(rows, plan.partitions()[partition].part_id, &part, memory)? {
                Some((bloom, tags)) => now.push(Covered { id: part_id(&part), partition, part: at, bloom, tags }),
                None => self.full = true,
            }
        }
        sort_by_key(&mut now[..], |covered| covered.id.part_gen);
        self.covered = PgVec::with_capacity_in(memory, now.len())?;
        for covered in now {
            self.covered.push(covered)?;
        }
        self.list_others(rows.index, plan, memory)?;
        self.parts_print = Some(plan.parts_print());
        self.torn = false;
        Ok(())
    }

    /// Lists the parts that have no filter.
    fn list_others(
        &mut self,
        index: &sift_abi::HostRel,
        plan: UniquePlan<'_>,
        memory: McxtRef<'c>,
    ) -> Result<(), SiftError> {
        let mut others = Vec::new();
        for at in 0..plan.len() {
            let _ = plan.visit_parts(index, at, |part| {
                if self.find(&part_id(part)).is_none() {
                    others.push((at, *part));
                }
                core::ops::ControlFlow::Continue::<()>(())
            })?;
        }
        let mut list = PgVec::with_capacity_in(memory, others.len())?;
        for (partition, part) in others {
            list.push((partition, part))?;
        }
        (self.others, self.visibility_print) = (list, plan.visibility_print());
        Ok(())
    }

    /// The parts of the plan that can hold the key.
    fn candidates(
        &self,
        index: &sift_abi::HostRel,
        plan: UniquePlan<'_>,
        tag: u32,
    ) -> Result<Vec<(usize, CSiftPartDesc)>, SiftError> {
        let mut found: Vec<_> = self.others.iter().map(|&(partition, part)| (partition, part)).collect();
        let common = self.common.as_ref().is_some_and(|common| common.can_hold(tag));
        let holds = |part: &&Covered<'_>| (common || part.tags.is_none()) && bloom::has_tag(&part.bloom, tag);
        for hit in self.covered.iter().filter(holds) {
            if let Some(part) = plan.part_at(index, hit.partition, hit.part)? {
                found.push((hit.partition, part));
            }
        }
        Ok(found)
    }
}

/// The plan with only the partitions and the parts that the probe can meet.
fn narrowed<'a>(
    plan: UniquePlan<'a>,
    reach: &KeyReach,
    mut parts: Vec<(usize, CSiftPartDesc)>,
    memory: McxtRef<'a>,
) -> Result<UniquePlan<'a>, SiftError> {
    parts.retain(|(at, part)| reach.partitions.contains(at) && (!reach.bounded || reach.meets(part)));
    sort_by_key(&mut parts[..], |(at, _)| *at);
    let mut copies = PgVec::with_capacity_in(memory, parts.len())?;
    for (_, part) in &parts {
        copies.push(*part)?;
    }
    let mut copies: &'a [CSiftPartDesc] = copies.into_slice()?.leak();
    let mut lists = Vec::with_capacity(reach.partitions.len());
    for at in reach.partitions.clone() {
        let (own, rest) = copies.split_at(parts.iter().filter(|(of, _)| *of == at).count());
        lists.push(plan.list_stub(at).with_parts(own));
        copies = rest;
    }
    plan.with_parts(reach.partitions.clone(), memory.alloc_slice(&lists)?, memory)
}

/// The filter knows the parts of the plan, or there is none that helps.
fn ready(
    filter: &mut CachedFilter<PartKeys>,
    rows: &KeyRows<'_>,
    plan: UniquePlan<'_>,
    reach: &KeyReach,
    cover: bool,
) -> Result<bool, SiftError> {
    if filter.with(|_, filter| filter.torn) {
        filter.renew()?;
    }
    let (print, budget, used) = (Some(plan.parts_print()), sift_r3_uniq_cache_limit_bytes(), filter.used());
    let still_no_room = filter.with(|_, filter| {
        let Some(GivenUp { budget: then, used }) = filter.given_up else { return false };
        let still = then == budget && (filter.parts_print == print || sift_r3_uniq_cache_used_in_xact(used));
        if !still {
            (filter.given_up, filter.full, filter.parts_print) = (None, false, None);
        }
        still
    });
    if still_no_room {
        return Ok(false);
    }
    let changed = filter.with(|memory, filter| {
        let changed = filter.parts_print != print;
        if changed {
            filter.refresh(rows, plan, reach, cover, memory)?;
        } else if !filter.others.is_empty() && filter.visibility_print != plan.visibility_print() {
            filter.list_others(rows.index, plan, memory)?;
        }
        Ok::<_, SiftError>(changed)
    })?;
    if changed && cover && !fits() {
        filter.renew()?;
        filter.with(|_, filter| {
            (filter.given_up, filter.full, filter.parts_print) = (Some(GivenUp { budget, used }), true, print);
        });
        fits();
        return Ok(false);
    }
    Ok(filter.with(|_, filter| !filter.full || !filter.covered.is_empty()))
}

/// The plan without the partitions that the probe cannot meet and without the parts that cannot hold the key.
///
/// With `cover` it reads the keys of parts that have no filter yet.
pub(super) fn without_parts<'a>(
    rows: &KeyRows<'_>,
    plan: UniquePlan<'a>,
    reach: &KeyReach,
    key: u64,
    cover: bool,
    memory: McxtRef<'a>,
) -> Result<UniquePlan<'a>, SiftError> {
    let part_id = match reach.partitions {
        Range { start, end } if start + 1 == end => plan.partitions()[start].part_id,
        _ => 0,
    };
    let locator = rows.index.locator();
    let filter =
        if cover { CachedFilter::find_or_make(locator, part_id)? } else { CachedFilter::find(locator, part_id)? };
    if let Some(mut filter) = filter
        && ready(&mut filter, rows, plan, reach, cover)?
    {
        sift_r3_uniq_phase_visit(1);
        return filter.with(|_, filter| {
            let cands = filter.candidates(rows.index, plan, bloom::tag(key))?;
            narrowed(plan, reach, cands, memory)
        });
    }
    sift_r3_uniq_phase_visit(1);
    if !reach.bounded {
        return Ok(plan);
    }
    let mut all = Vec::new();
    for at in reach.partitions.clone() {
        let _ = plan.visit_parts(rows.index, at, |part| {
            all.push((at, *part));
            core::ops::ControlFlow::Continue::<()>(())
        })?;
    }
    narrowed(plan, reach, all, memory)
}
