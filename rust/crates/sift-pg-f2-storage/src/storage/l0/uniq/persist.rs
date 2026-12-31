use crate::f2::storage::l0::uniq::bloom::Block;
use crate::f2::storage::l0::uniq::cache::has_room;
use crate::f2::storage::l0::uniq::{CRelFileLocator, CUniqPartId, sift_fmix64, sift_fold64};
use crate::host::segment::{SegmentKind, SharedState, attach};
use core::cell::Cell;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::lwlock::{LwLock, Tranche};
use sift_pg_base::pg::{McxtRef, PgSlice, PgVec};
const UNIQ_PERSIST_SHARDS: usize = 16;
const UNIQ_PERSIST_WAYS: usize = 2;
const UNIQ_PERSIST_MAX_BLOCKS: usize = 131_072 / size_of::<Block>();
#[repr(C)]
struct UniqBloomSlot {
    in_use: Cell<bool>,
    loc: Cell<CRelFileLocator>,
    id: Cell<CUniqPartId>,
    nblocks: Cell<u32>,
    tick: AtomicU64,
    blocks: [Cell<Block>; UNIQ_PERSIST_MAX_BLOCKS],
}
#[repr(C, align(128))]
struct UniqBloomShard {
    lock: LwLock,
    slots: [UniqBloomSlot; UNIQ_PERSIST_WAYS],
}
#[repr(C, align(64))]
struct UniqBloomPool {
    clock: AtomicU64,
    stores: AtomicU64,
    hits: AtomicU64,
    shard: [UniqBloomShard; UNIQ_PERSIST_SHARDS],
}
// SAFETY: only cells, atomics and locks; zeros are valid for all of them, and the whole pool is zeroed.
unsafe impl SharedState for UniqBloomPool {
    fn segment() -> SegmentKind {
        SegmentKind { name: c"sift_uniq_bloom_2", locks: c"SiftUniqBloom", zeroed: size_of::<Self>() }
    }
    fn init(&self, tranche: Tranche) {
        self.shard.iter().for_each(|s| s.lock.init(tranche));
    }
}
sift_pg_base::pg_backend_local! {
    static POOL: Cell<Option<&'static UniqBloomPool>> = const { Cell::new(None) };
}
fn pool() -> Result<Option<&'static UniqBloomPool>, SiftError> {
    if POOL.get().is_none() {
        POOL.set(attach()?);
    }
    Ok(POOL.get())
}
impl UniqBloomSlot {
    fn holds(&self, loc: &CRelFileLocator, id: &CUniqPartId) -> bool {
        self.in_use.get() && self.loc.get() == *loc && self.id.get() == *id
    }
}
impl UniqBloomPool {
    fn shard_of(&self, loc: &CRelFileLocator, id: &CUniqPartId) -> &UniqBloomShard {
        let h1 = ((loc.db_oid as u64) << 32) | (loc.rel_number as u64);
        let h2 = sift_fold64(id.part_gen, ((id.blk as u64) << 32) | id.xmin);
        &self.shard[(sift_fmix64(sift_fold64(h1, h2)) as usize) & (UNIQ_PERSIST_SHARDS - 1)]
    }
    fn touch(&self, slot: &UniqBloomSlot) {
        slot.tick.store(self.clock.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
    }
}
/// A copy of the filter of a part in `memory`.
pub(super) fn uniq_persist_load<'m>(
    loc: &CRelFileLocator,
    id: &CUniqPartId,
    memory: McxtRef<'m>,
) -> Result<Option<PgSlice<'m, Block>>, SiftError> {
    let Some(pool) = pool()? else { return Ok(None) };
    let shard = pool.shard_of(loc, id);
    let held = shard.lock.share();
    let found = shard.slots.iter().find(|s| s.holds(loc, id)).map(|s| s.nblocks.get());
    drop(held);
    let Some(count) = found else { return Ok(None) };
    if !has_room(count as usize * size_of::<Block>()) {
        return Ok(None);
    }
    let mut blocks = PgVec::with_capacity_in(memory, count as usize)?;
    let held = shard.lock.share();
    let Some(s) = shard.slots.iter().find(|s| s.holds(loc, id) && s.nblocks.get() == count) else { return Ok(None) };
    for block in &s.blocks[..count as usize] {
        blocks.push(block.get())?;
    }
    pool.touch(s);
    pool.hits.fetch_add(1, Ordering::Relaxed);
    drop(held);
    blocks.into_slice().map(Some)
}
pub(super) fn uniq_persist_store(loc: &CRelFileLocator, id: &CUniqPartId, blocks: &[Block]) -> Result<(), SiftError> {
    if blocks.is_empty() || blocks.len() > UNIQ_PERSIST_MAX_BLOCKS {
        return Ok(());
    }
    let Some(pool) = pool()? else { return Ok(()) };
    let shard = pool.shard_of(loc, id);
    let _held = shard.lock.lock();
    let age = |s: &&UniqBloomSlot| if s.in_use.get() { s.tick.load(Ordering::Relaxed) } else { 0 };
    let same = shard.slots.iter().find(|s| s.holds(loc, id));
    let Some(s) = same.or_else(|| shard.slots.iter().min_by_key(age)) else { return Ok(()) };
    s.in_use.set(true);
    s.loc.set(*loc);
    s.id.set(*id);
    s.nblocks.set(blocks.len() as u32);
    pool.touch(s);
    s.blocks.iter().zip(blocks).for_each(|(to, from)| to.set(*from));
    pool.stores.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
/// How many filters the shared pool has taken and handed out.
///
/// # Safety
/// Called from C, with room for a number at both addresses.
pub unsafe fn sift_uniq_persist_stats(stores: *mut u64, hits: *mut u64) {
    let counts = |p: &UniqBloomPool| (p.stores.load(Ordering::Relaxed), p.hits.load(Ordering::Relaxed));
    let read = |out: &mut (u64, u64)| Ok(*out = pool()?.map_or((0, 0), counts));
    // SAFETY: the caller upholds the contract.
    unsafe { (*stores, *hits) = pg_result_out(ptr::null_mut(), (0, 0), read) }
}
