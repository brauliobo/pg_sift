//! How one writer at a time adds batches to the slab of a partition.

use core::ffi::c_int;

use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_alloc::BudgetVec;
use sift_f2_l0::batch_wire::BatchHeader;
use sift_f2_l0::l0_wire::{L0SlabPageHeader, l0_slab_sum_ok};
use sift_f2_l0::rows::Rows;
use sift_f2_l0::slab_page::{NewSlab, SlabAppend};
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::col_delta_helpers::xid_fxid_at;
use sift_f2_manifest::{SiftPartitionEntry, l0_bounds_widen};
use sift_f2_wire::page::{BLCKSZ, page_seal, page_used};
use sift_host::SiftError;
use sift_pg_base::pg::guard;

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::core_f2_wrap::sift_f2_pg_wal_conflict;
use crate::f2::manifest::edit::{PgBuf, PgXlog};
use crate::f2::manifest::mf::rt_tail::widen_l0_bounds;
use crate::f2::manifest::page::Page;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::SIFT_L0_SLAB_ROOM;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::del::pg::dels_fit;
use crate::f2::storage::l0::ops::href::{SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM};
use crate::f2::storage::l0::ops::pg::calls::{logs_own_records, next_fxid, note_written};
use crate::f2::storage::l0::ops::pg::fused::{FusedWrite, HeldPart};
use crate::f2::storage::l0::ops::pg::heads::NewSlabHead;
use crate::f2::storage::l0::ops::pg::pages::{TakenPages, lock_slab_page};
use crate::f2::storage::l0::ops::slab::{chain_to_append, slab_limits};
use crate::f2::storage::l0::ops::xlog::log_slab_append;
use crate::f2::storage::l0::ops::{CL0Bounds, CL0Totals, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED};
use crate::f2::storage::l0::rows::slab_batches;

/// Tells standbys that rows which a slab refers to are gone from the heap, and which queries can still need them.
pub(crate) fn log_dropped_rows(rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    let horizon = guard(|| unsafe { (crate::host::bindings().crt.sift_horizon)(rel.as_ptr()) })?;
    sift_f2_pg_wal_conflict(rel, sift_abi::xid::fxid_before(horizon.value))
}

/// Refuses a page which cannot take a batch.
fn check_slab_page(page: &Page, blk: u32, part_id: u32) -> Result<(), SiftError> {
    if l0_slab_sum_ok(page, false) {
        return Ok(());
    }
    Err(corrupt_err(format!("Block {blk}: the slab of partition {part_id} is damaged.")))
}

fn has_room(page: &[u8; BLCKSZ], batch: &[u8]) -> bool {
    page_used(page) + batch.len() <= SIFT_PAGE_PAYLOAD
}

/// The pages of a slab, and whether it takes more.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SlabChain {
    pub tail: u32,
    pub pages: c_int,
    pub rows: u32,
    pub sealed: bool,
    pub reverse: bool,
    pub live: bool,
}

impl SlabChain {
    pub const EMPTY: Self =
        Self { tail: INVALID_BLOCK_NUMBER, pages: 0, rows: 0, sealed: false, reverse: false, live: false };

    /// Puts a batch behind the rows of the chain, which then has `pages` pages.
    fn append<'b>(
        &self,
        new_page: Option<NewSlab>,
        batch: &'b [u8],
        pages: c_int,
    ) -> Result<SlabAppend<'b>, SiftError> {
        let head = BatchHeader::read(batch)?;
        let (max_pages, max_rows) = slab_limits();
        let chain_rows = self.rows + u32::from(head.nrows);
        let seal = pages as u32 >= max_pages || chain_rows >= max_rows;
        Ok(SlabAppend { new_page, batch, fxid: xid_fxid_at(next_fxid(), head.xmin), chain_rows, seal })
    }

    fn next_page(&self, page: CMetaNew, part_id: u32) -> NewSlab {
        let (prev_blk, chain_pages, flags) = if self.reverse {
            (self.tail, (self.pages + 1) as u16, SIFT_L0_SLAB_REV)
        } else {
            (INVALID_BLOCK_NUMBER, 0, 0)
        };
        NewSlab { generation: page.gen_id, part_id, prev_blk, chain_pages, flags }
    }
}

pub(crate) fn batch_rows(batch: &[u8]) -> usize {
    BatchHeader::read(batch).map_or(0, |head| head.nrows.into())
}

/// Adds batches at the end of a chain whose partition the caller holds.
struct ChainWriter<'a, 'r> {
    rel: &'r HostRel,
    part_id: u32,
    chain: &'a mut SlabChain,
    /// The page that the manifest names.
    anchor: u32,
    taken: TakenPages<'r>,
    /// Rows that others can read.
    placed: usize,
}

impl ChainWriter<'_, '_> {
    fn lock_tail(&self) -> Result<PgBuf, SiftError> {
        let page = lock_slab_page(self.rel, self.part_id, self.chain.tail)?;
        check_slab_page(page.page(), self.chain.tail, self.part_id)?;
        Ok(page)
    }

    fn write(&mut self, batch: &[u8]) -> Result<(), SiftError> {
        let is_open = self.chain.tail != INVALID_BLOCK_NUMBER;
        let page = is_open.then(|| self.lock_tail()).transpose()?.filter(|page| has_room(page.page(), batch));
        let rows = batch_rows(batch);
        match page {
            Some(page) => {
                self.add(page, batch)?;
                if !self.chain.reverse || self.chain.tail == self.anchor {
                    self.placed += rows;
                }
            }
            None => self.add_page(batch)?,
        }
        self.chain.rows += rows as u32;
        Ok(())
    }

    fn add(&self, mut page: PgBuf, batch: &[u8]) -> Result<(), SiftError> {
        let append = self.chain.append(None, batch, self.chain.pages)?;
        if logs_own_records() {
            return log_slab_append(self.rel, &mut page, append);
        }
        let mut log = PgXlog::start(self.rel)?;
        let slot = log.register(page)?;
        append.ready(log.page_mut(slot))?.apply();
        log.finish()
    }

    fn add_page(&mut self, batch: &[u8]) -> Result<(), SiftError> {
        let taken = self.taken.take()?;
        let new_page = self.chain.next_page(taken, self.part_id);
        let append = self.chain.append(Some(new_page), batch, self.chain.pages + 1)?;
        let mut page = PgBuf::new_blk(self.rel, taken.blk)?;
        if self.chain.reverse && logs_own_records() {
            log_slab_append(self.rel, &mut page, append)?;
        } else {
            let mut log = PgXlog::start(self.rel)?;
            let slot = log.register_new(page)?;
            append.ready(log.page_mut(slot))?.apply();
            if !self.chain.reverse {
                let last = log.register(self.lock_tail()?)?;
                link_next(log.page_mut(last), taken.blk);
            }
            log.finish()?;
            if !self.chain.reverse {
                self.taken.keep();
                self.placed += batch_rows(batch);
            }
        }
        self.chain.tail = taken.blk;
        self.chain.pages += 1;
        Ok(())
    }
}

/// Closes the last page of a chain of the old form, and links the one after it.
fn link_next(page: &mut Page, blk: u32) {
    let mut header = L0SlabPageHeader::of(page);
    header.link_blk = blk;
    header.flags |= SIFT_L0_SLAB_SEALED;
    header.put(page);
    page_seal(page);
}

/// Writes batches at the end of `chain`, in new pages where they are needed, and adds the rows that are readable to
/// `stored`, also when an error follows. The caller holds the partition.
pub(crate) fn slab_commit_batches(
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &mut CSiftPartTailView,
    batches: &[BudgetVec<u8>],
    bounds: &CL0Bounds,
    chain: &mut SlabChain,
    stored: &mut usize,
) -> Result<(), SiftError> {
    let (part_id, anchor) = (entry.part_id, chain.tail);
    let is_first = anchor == INVALID_BLOCK_NUMBER;
    if !is_first {
        widen_l0_bounds(rel, entry, tail, bounds)?;
    }
    let mut writer =
        ChainWriter { rel, part_id: part_id as u32, chain, anchor, taken: TakenPages::new(rel), placed: 0 };
    let mut published = false;
    let run = (|| {
        batches.iter().try_for_each(|batch| writer.write(batch))?;
        note_written(rel, batches.iter().map(|batch| batch.len() as u64).sum())?;
        let SlabChain { tail: blk, pages, rows, reverse, .. } = *writer.chain;
        if !reverse || blk == anchor {
            return Ok(());
        }
        let totals = CL0Totals { rows: rows.into(), pages: pages as u32 };
        let bounds = l0_bounds_widen(!is_first, &tail.l0_bounds, bounds);
        let head = NewSlabHead { bounds: Some(&bounds), ..NewSlabHead::new(part_id, &entry.key_lo, blk, totals) };
        head.commit_to(rel, entry, tail, &mut published)
    })();
    if published {
        writer.taken.keep();
    }
    *stored += if published { batches.iter().map(|batch| batch_rows(batch)).sum() } else { writer.placed };
    run
}

/// Adds rows to the slab of a partition together with deletes, in one record, and says whether they were, or why not.
/// `stored` counts the rows that are there, also when an error follows.
pub(crate) fn slab_append_deleting(
    rel: &HostRel,
    range: &PartRange,
    rows: &Rows,
    bounds: &CL0Bounds,
    dels: &[CPendDelRec],
    stored: &mut usize,
) -> Result<c_int, SiftError> {
    let batches = slab_batches(rows)?.unwrap_or_default();
    let [batch] = &batches[..] else {
        return Ok(SIFT_L0_NO_ROOM);
    };
    if batch.len() > SIFT_L0_SLAB_ROOM {
        return Ok(SIFT_L0_NO_ROOM);
    }
    let Some(mut part) = HeldPart::lock(rel, range)? else {
        return Ok(SIFT_L0_MOVED);
    };
    let part_id = range.part_id as u32;
    let chain = chain_to_append(rel, part_id, part.tail.l0_head)?;
    let (max_pages, _) = slab_limits();
    let takes_page = !chain.live && !chain.sealed && (chain.pages + 1) as u32 <= max_pages;
    if !dels_fit(rel, &part.entry, &part.tail, dels)? || !takes_page {
        return Ok(SIFT_L0_NO_ROOM);
    }
    part.widen_bounds(rel, bounds)?;
    let put = |page: &mut Page, new: Option<CMetaNew>| {
        let append = match new {
            Some(new) => chain.append(Some(chain.next_page(new, part_id)), batch, 1)?,
            None => {
                check_slab_page(page, chain.tail, part_id)?;
                if !has_room(page, batch) {
                    return Ok(false);
                }
                chain.append(None, batch, chain.pages)?
            }
        };
        append.ready(page)?.apply();
        Ok(true)
    };
    let write = FusedWrite { bounds, dels, rows: rows.len(), locked: None, step: c"l0_slab_append" };
    Ok(if write.run(rel, part, put, stored)? { SIFT_L0_APPENDED } else { SIFT_L0_NO_ROOM })
}
