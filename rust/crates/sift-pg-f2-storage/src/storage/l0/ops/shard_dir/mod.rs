//! The slab of a partition whose writers share it: a directory, and one chain of pages for each shard.

pub(crate) mod apply;
pub mod table;
pub mod walk;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::xid::fxid_older;
use sift_f2_l0::l0_wire::{L0ShardDirData, SIFT_L0_DIR_HEAPREF, SIFT_L0_SHARD_ABS_MAX};
use sift_f2_l0::shard_page::format_shard_page;
use sift_host::SiftError;

use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::CL0Totals;
use crate::f2::storage::l0::ops::href::{SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_REC_PAGES};
use crate::f2::storage::l0::ops::pg::pages::SlabPages;

/// Writes `dir` with a page of its own, and a first page for every shard without a chain.
pub(crate) fn dir_create(
    pages: &mut SlabPages<'_>,
    mut dir: L0ShardDirData,
    oldest: u64,
) -> Result<(u32, L0ShardDirData), SiftError> {
    let dir_blk = pages.take()?;
    let mut started = Vec::new();
    for shard in 0..dir.tails().len() {
        if dir.slab_tail[shard] == INVALID_BLOCK_NUMBER {
            (dir.slab_tail[shard], dir.slab_pages[shard]) = (pages.take()?, 1);
            started.push(dir.slab_tail[shard]);
        }
    }
    for tails in started.chunks(SIFT_L0_REC_PAGES) {
        let mut change = pages.change()?;
        for &tail in tails {
            let page = change.create(tail)?;
            format_shard_page(change.page_mut(page), dir.is_heapref(), INVALID_BLOCK_NUMBER, 1, 0);
        }
        change.finish()?;
    }
    write_dir(pages, dir_blk, &dir, oldest)?;
    Ok((dir_blk, dir))
}

/// Writes `dir` on the page `blk`, which was taken for it.
pub(crate) fn write_dir(
    pages: &mut SlabPages<'_>,
    blk: u32,
    dir: &L0ShardDirData,
    oldest: u64,
) -> Result<(), SiftError> {
    let mut change = pages.change()?;
    let page = change.create(blk)?;
    dir.format(change.page_mut(page), oldest);
    change.finish()
}

pub(crate) fn new_dir(refs: bool) -> L0ShardDirData {
    let flags = if refs { SIFT_L0_DIR_HEAPREF } else { 0 };
    L0ShardDirData::empty(SIFT_L0_SHARD_ABS_MAX, 1, INVALID_BLOCK_NUMBER, flags)
}

/// Writes a directory whose first shard is the chain that ends at `tail`.
pub(crate) fn dir_promote(
    pages: &mut SlabPages<'_>,
    tail: u32,
    oldest: u64,
) -> Result<(u32, L0ShardDirData), SiftError> {
    let last = pages.read(tail)?.header;
    let mut dir = new_dir(last.is_heapref());
    (dir.slab_tail[0], dir.slab_pages[0], dir.slab_rows[0]) = (tail, last.chain_pages, last.chain_rows);
    let (mut oldest, mut blk) = (fxid_older(oldest, last.min_xid), last.link_blk);
    for _ in 1..SIFT_L0_HEAPREF_HARD_PAGES {
        if blk == INVALID_BLOCK_NUMBER {
            return dir_create(pages, dir, oldest);
        }
        let header = pages.read(blk)?.header;
        (oldest, blk) = (fxid_older(oldest, header.min_xid), header.link_blk);
    }
    if blk == INVALID_BLOCK_NUMBER {
        return dir_create(pages, dir, oldest);
    }
    Err(corrupt_err(format!("sift: the L0 chain through block {tail} exceeds {SIFT_L0_HEAPREF_HARD_PAGES} pages")))
}

/// What the shards of `dir` hold, with those of the directories which drain if `draining`.
pub(crate) fn dir_totals(pages: &SlabPages<'_>, dir: &L0ShardDirData, draining: bool) -> Result<CL0Totals, SiftError> {
    let (mut dir, mut totals) = (*dir, CL0Totals::default());
    for _ in 0..=u16::MAX {
        totals.pages += 1;
        for (&tail, &count) in dir.tails().iter().zip(&dir.slab_pages) {
            totals.rows += u64::from(pages.read(tail)?.header.chain_rows);
            totals.pages += u32::from(count);
        }
        if !draining || dir.draining_slab_blk == INVALID_BLOCK_NUMBER {
            return Ok(totals);
        }
        dir = pages.read(dir.draining_slab_blk)?.directory()?;
    }
    Err(corrupt_err("sift: the chain of L0 directories which drain loops back on itself"))
}
