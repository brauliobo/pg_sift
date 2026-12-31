//! New rows of a partition and deletes of older ones in one WAL record.

use core::ffi::CStr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::pend_del::PendDelPageHeader;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::SiftPartitionEntry;
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;
use sift_pg_base::pg::HeldHeavyLock;

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::edit::{PgBuf, PgXlog};
use crate::f2::manifest::mf::rt_tail::widen_l0_bounds;
use crate::f2::manifest::page::Page;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::{
    SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING,
};
use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::del::pg::{add_dels, start_dels};
use crate::f2::storage::l0::del::route_slab::{
    sift_pend_del_wait_reason, sift_r3_pend_del_request_ready, sift_r3_pend_del_request_ready_at,
};
use crate::f2::storage::l0::ops::hot::lock_range;
use crate::f2::storage::l0::ops::pg::calls::{request_slab_flush, test_fails};
use crate::f2::storage::l0::ops::pg::heads::{NewDelsHead, NewSlabHead, commit_heads, part_tail};
use crate::f2::storage::l0::ops::pg::pages::{TakenPages, lock_slab_page};
use crate::f2::storage::l0::ops::{CL0Bounds, CL0Totals};

const FIRST_NORMAL_FXID: u64 = 3;

/// A partition that this backend holds, as the manifest has it.
#[derive(Debug)]
pub(crate) struct HeldPart {
    pub(crate) entry: SiftPartitionEntry,
    pub(crate) tail: CSiftPartTailView,
    _lock: HeldHeavyLock,
}

impl HeldPart {
    /// `None` when the partition no longer has this range.
    pub(crate) fn lock(rel: &HostRel, range: &PartRange) -> Result<Option<Self>, SiftError> {
        let Some((lock, entry)) = lock_range(rel, range)? else {
            return Ok(None);
        };
        Ok(Some(Self { entry, tail: part_tail(rel, &entry)?, _lock: lock }))
    }

    /// Makes the manifest say that the slab, if there is one, can have what is in `bounds`.
    pub(crate) fn widen_bounds(&mut self, rel: &HostRel, bounds: &CL0Bounds) -> Result<(), SiftError> {
        if self.tail.l0_head == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        widen_l0_bounds(rel, &self.entry, &mut self.tail, bounds)
    }
}

/// The last page of the slab and the page of the deletes, which take what is to be written.
#[derive(Debug)]
pub(crate) struct LockedPages {
    pub(crate) slab: PgBuf,
    pub(crate) dels: PgBuf,
}

#[derive(Debug)]
pub(crate) struct FusedWrite<'a> {
    pub(crate) bounds: &'a CL0Bounds,
    pub(crate) dels: &'a [CPendDelRec],
    pub(crate) rows: usize,
    pub(crate) locked: Option<LockedPages>,
    /// The name of the step for tests that let it fail.
    pub(crate) step: &'a CStr,
}

impl FusedWrite<'_> {
    /// Lets `put` add the rows to the page of the slab, a new one when it gets its place, and adds the deletes. Returns
    /// `false`, and has changed nothing, when `put` does. `stored` counts the rows once they are there, also when an
    /// error follows.
    pub(crate) fn run(
        self,
        rel: &HostRel,
        part: HeldPart,
        put: impl FnOnce(&mut Page, Option<CMetaNew>) -> Result<bool, SiftError>,
        stored: &mut usize,
    ) -> Result<bool, SiftError> {
        let Self { bounds, dels, rows, locked, step } = self;
        let (entry, tail) = (&part.entry, &part.tail);
        let (part_id, key_lo) = (entry.part_id, entry.key_lo);
        let mut taken = TakenPages::new(rel);
        let mut first_page = |head: u32| (head == INVALID_BLOCK_NUMBER).then(|| taken.take()).transpose();
        let (new_slab, new_dels) = (first_page(tail.l0_head)?, first_page(tail.pd_head)?);
        if test_fails(step) {
            return Err(test_failure(step));
        }
        let (slab_page, dels_page) = locked.map(|LockedPages { slab, dels }| (slab, dels)).unzip();
        let mut log = PgXlog::start(rel)?;
        let old_dels = match new_dels {
            Some(page) => start_dels(&mut log, rel, page, part_id, dels).map(|()| None)?,
            None => Some(add_dels(&mut log, rel, part_id, tail.pd_head, dels_page, dels)?),
        };
        let slab = match (new_slab, slab_page) {
            (Some(page), _) => log.register_new(PgBuf::new_blk(rel, page.blk)?)?,
            (None, Some(page)) => log.register(page)?,
            (None, None) => log.register(lock_slab_page(rel, part_id as u32, tail.l0_head)?)?,
        };
        if !put(log.page_mut(slab), new_slab)? {
            return Ok(false);
        }
        let is_ready = old_dels.map(|page| is_foldable(rel, log.page(page))).transpose()?.unwrap_or(false);
        log.finish()?;
        if new_slab.is_none() {
            *stored = rows;
        }
        if new_slab.is_some() || new_dels.is_some() {
            let totals = CL0Totals { rows: rows as u64, pages: 1 };
            let slab = new_slab.map(|page| NewSlabHead {
                bounds: Some(bounds),
                ..NewSlabHead::new(part_id, &entry.key_lo, page.blk, totals)
            });
            let dels = new_dels.map(|page| NewDelsHead { blk: page.blk, recs: dels.len() });
            let mut published = false;
            let committed = commit_heads(rel, entry, tail, slab.as_ref(), dels, &mut published);
            if published {
                taken.keep();
                *stored = rows;
            }
            committed?;
            sift_r3_pend_del_request_ready(rel.as_ptr(), part_id, key_lo.as_ptr())?;
        } else {
            let (entry, tail) = (core::ptr::from_ref(entry).cast(), core::ptr::from_ref(tail).cast());
            // SAFETY: the relation is open, and the entry and its tail are live.
            unsafe { sift_r3_pend_del_request_ready_at(rel.as_ptr(), entry, tail, is_ready) }?;
        }
        drop(part);
        if new_slab.is_some() {
            request_slab_flush(rel, part_id, &key_lo, false)?;
        }
        Ok(true)
    }
}

fn test_failure(step: &CStr) -> SiftError {
    let step = step.to_string_lossy();
    SiftError::limit(
        format!("sift test: the pages of a new slab were taken and its append failed ({step})"),
        "Reset sift.test_dsm_fail.",
    )
}

/// Whether the deletes on their only page can go to the parts, as soon as their transactions have ended.
fn is_foldable(rel: &HostRel, page: &Page) -> Result<bool, SiftError> {
    let header = PendDelPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..])?;
    let held_back = SIFT_PEND_DEL_SETTLED | SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_SLAB;
    // SAFETY: the relation is open.
    let waits_for = unsafe { sift_pend_del_wait_reason(rel.as_ptr(), false) };
    Ok(header.flags & held_back == 0
        && header.link_blk == INVALID_BLOCK_NUMBER
        && header.max_xid >= FIRST_NORMAL_FXID
        && waits_for & SIFT_PEND_DEL_WAIT_INDEX == 0)
}
