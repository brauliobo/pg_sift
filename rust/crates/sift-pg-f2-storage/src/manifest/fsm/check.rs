use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::fsm::rt::read_root;
use crate::f2::manifest::pg_io::sift_f2_pg_rel_is_index;
use crate::manifest::{CSiftFsmStats, CSiftTailCoarse, rel_handle};
use sift_abi::HostRel;
use sift_f2_fsm::FsmReader;
use sift_f2_fsm::pages::{FsmMetaBlock0, FsmRootPage};
use sift_f2_fsm::quarantine::{FsmHorizons, TailCoarse, quarantine_backpressure_eval};
use sift_f2_fsm::slab::{SlabDirectory, meta_reserve, slab_ending_at, slab_used_count, slab_used_prefix};
use sift_f2_fsm::slab_reclaim::{
    effective_high_water, meta_move_short_below, meta_short_below, rehome_cut, slab_rehome_start, slabs_idle,
    split_slabs,
};
use sift_f2_fsm::wire::{SIFT_FSM_KEEP_SLABS, SIFT_FSM_SLAB_FIRST, SIFT_TAIL_SHRINK_MIN_BLOCKS};
use sift_host::{BlockNo, SiftError};
pub(crate) fn reader(rel: &HostRel) -> FsmReader<'static, CAbiHost> {
    FsmReader::new(&CAbiHost, rel_handle(rel))
}
pub(crate) fn query_slab_dir<T>(
    rel: &HostRel,
    f: impl FnOnce(&SlabDirectory, &FsmRootPage) -> T,
) -> Result<T, SiftError> {
    let fsm = reader(rel);
    let root = fsm.read_root()?;
    Ok(f(&fsm.load_slab_dir(&root)?, &root))
}
pub fn sift_rs_fsm_is_meta_block(rel: &HostRel, blk: u32) -> Result<bool, SiftError> {
    query_slab_dir(rel, |dir, root| dir.find(root, BlockNo::new(blk)).is_some())
}
pub fn sift_rs_fsm_slab_rehome_start(rel: &HostRel, end: u32) -> Result<u32, SiftError> {
    query_slab_dir(rel, |dir, root| {
        slab_rehome_start(dir, root, BlockNo::new(end)).map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32)
    })
}
pub fn sift_rs_fsm_rehome_cut(rel: &HostRel, top: u32, end: u32) -> Result<u32, SiftError> {
    query_slab_dir(rel, |dir, root| rehome_cut(dir, root, BlockNo::new(top), BlockNo::new(end)).as_u32())
}
pub fn sift_rs_fsm_rehome_ready(rel: &HostRel, top: u32, cut: u32) -> Result<bool, SiftError> {
    query_slab_dir(rel, |dir, root| {
        let s = split_slabs(dir, root, BlockNo::new(cut));
        s.boundary && s.top >= top
    })
}
pub fn sift_rs_fsm_meta_used_from(rel: &HostRel, from: u32) -> Result<u32, SiftError> {
    query_slab_dir(rel, |dir, root| split_slabs(dir, root, BlockNo::new(from)).used)
}
pub fn sift_rs_fsm_meta_short_below(rel: &HostRel, from: u32, for_move: bool) -> Result<u32, SiftError> {
    query_slab_dir(rel, |dir, root| meta_short_below(dir, root, BlockNo::new(from), for_move))
}
pub(crate) fn sift_rs_fsm_meta_move_short_below(
    rel: &HostRel,
    cut: u32,
    pages: u32,
    exclusive: bool,
) -> Result<u32, SiftError> {
    query_slab_dir(rel, |dir, root| meta_move_short_below(dir, root, BlockNo::new(cut), pages, exclusive))
}
/// Checks the allocator against its own pages and counts what it holds.
pub fn sift_rs_fsm_check(rel: &HostRel) -> Result<CSiftFsmStats, SiftError> {
    let meta_buf = PgBuf::lock_meta(rel, Lock::Share)?;
    let root_buf = read_root(rel, Lock::Share)?;
    let meta = FsmMetaBlock0::decode(meta_buf.page())?;
    let root = FsmRootPage::decode(root_buf.page())?;
    let mut st = reader(rel).check_with(&meta, &root)?;
    if !sift_f2_pg_rel_is_index(rel) {
        let idle = slabs_idle(&root, BlockNo::new(meta.high_water), false, false);
        st.meta_idle = idle.iter().map(|idle| u64::from(idle.nblocks)).sum();
    }
    Ok(CSiftFsmStats::from(st))
}
pub fn stats_fast(rel: &HostRel) -> Result<CSiftFsmStats, SiftError> {
    Ok(CSiftFsmStats::from(reader(rel).stats_fast()?))
}
/// The blocks that a truncation can cut now, and whether a metadata slab ends at the high-water mark.
pub fn tail_blocks_and_slab(rel: &HostRel, hw: u32, nblocks: u32) -> Result<(u64, bool), SiftError> {
    let mut tail = u64::from(nblocks.saturating_sub(hw));
    let root = reader(rel).read_root()?;
    let Some(slab) = slab_ending_at(&root.slabs, BlockNo::new(hw)) else {
        return Ok((tail, false));
    };
    let (used, nslabs, free) = (slab_used_count(slab), root.slabs.len() as u32, root.meta.meta_free_count);
    if used == 0 {
        if nslabs > SIFT_FSM_KEEP_SLABS && free >= slab.nblocks + meta_reserve(nslabs - 1) {
            tail += u64::from(slab.nblocks);
        }
    } else {
        let keep = slab_used_prefix(slab).max(SIFT_FSM_SLAB_FIRST);
        if u64::from(slab.nblocks) >= u64::from(keep) + SIFT_TAIL_SHRINK_MIN_BLOCKS
            && free >= (slab.nblocks - keep) + meta_reserve(nslabs)
        {
            tail += u64::from(slab.nblocks - keep);
        }
    }
    Ok((tail, true))
}
pub fn sift_rs_fsm_effective_high_water(rel: &HostRel, hw: u32, nblocks: u32) -> Result<u32, SiftError> {
    if hw <= nblocks {
        return Ok(hw);
    }
    query_slab_dir(rel, |dir, root| effective_high_water(dir, root, BlockNo::new(hw), nblocks).as_u32())
}
pub fn sift_rs_fsm_reusable_blocks(rel: &HostRel) -> Result<u64, SiftError> {
    Ok(reader(rel).read_root()?.meta.reusable_blocks())
}
pub fn sift_rs_fsm_tail_coarse(rel: &HostRel, hw: u32, nblocks: u32) -> Result<CSiftTailCoarse, SiftError> {
    let c = TailCoarse::from_root(&reader(rel).read_root()?, hw, nblocks);
    Ok(CSiftTailCoarse {
        reusable: c.reusable,
        quarantine: c.quarantine,
        meta_free: c.meta_free,
        struct_pending: c.struct_pending,
        beyond_hw: c.beyond_hw,
        total: c.total,
    })
}
pub fn sift_rs_fsm_quarantine_backpressure_eval(
    rel: &HostRel,
    nblocks: u32,
    min_blocks: u64,
    extra_blocks: u64,
    horizon_pinned: bool,
) -> Result<bool, SiftError> {
    let fsm = reader(rel);
    let meta = fsm.read_meta()?;
    let root = fsm.read_root()?;
    let mvcc_blocks = root.meta.quarantine_blocks;
    let not_live = mvcc_blocks + root.meta.reusable_blocks() + root.struct_queue.blocks;
    let horizon_xid = if horizon_pinned { 1 } else { 2 };
    let horizons = FsmHorizons { horizon_xid, next_xid: 2, ..FsmHorizons::default() };
    Ok(quarantine_backpressure_eval(
        meta.high_water,
        nblocks,
        mvcc_blocks,
        not_live,
        min_blocks,
        extra_blocks,
        &horizons,
    ))
}
