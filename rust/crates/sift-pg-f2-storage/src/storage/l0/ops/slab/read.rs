//! Reading the rows of a slab.

use std::rc::Rc;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSnap};
use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::batch_wire::BatchHeader;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::{Pick, batch_tids};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_table::rows::{layout_of, new_rows};
use sift_pg_table::types::SlabAddresses;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::pg::href::href_rows;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabRefs, SlabWalk};
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::l0::rows::{SlabGranules, show_rows};
use crate::f2::storage::l0::uniq::CL0HeapRef;

/// Where the rows of a slab came from.
#[derive(Debug)]
pub struct SlabRead {
    pub refs: bool,
    /// Rows that the slab refers to are no longer in the heap.
    pub gone: bool,
    pub count: u64,
    pub pages: Vec<u32>,
}

/// Appends the rows of the slab at `head` that `pick` takes to `rows`, or counts them when `rows` is `None`.
///
/// # Safety
/// `rel` must be open, `spec` that of its parts, `rows` (when present) made for it.
pub(crate) fn read_slab_inner(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    pick: &Pick<'_>,
    mut rows: Option<&mut Rows>,
) -> Result<SlabRead, SiftError> {
    let mut granules = rows.as_ref().map(|r| SlabGranules::new(r.shared_layout()));
    let (before, mut count, mut pages) = (rows.as_ref().map_or(0, |r| r.len()), 0u64, Vec::new());
    for page in SlabWalk::new(rel, part_id as u32, head) {
        let page = page?;
        if page.holds_refs() {
            drop(page);
            // SAFETY: the caller promises it.
            return read_refs(rel, part_id as u32, head, spec, snap, pick, rows);
        }
        page.check()?;
        pages.push(page.blk);
        for batch in page.batches()? {
            if let (Some(rows), Some(granules)) = (rows.as_deref_mut(), granules.as_mut()) {
                rows.append_batch(batch?, pick, granules)?;
                if pick.tid.is_some() && rows.len() > before {
                    return Ok(SlabRead { refs: false, gone: false, count: (rows.len() - before) as u64, pages });
                }
            } else {
                count += u64::from(BatchHeader::read(batch?)?.nrows);
            }
        }
    }
    if let Some(rows) = rows {
        count = (rows.len() - before) as u64;
    }
    Ok(SlabRead { refs: false, gone: false, count, pages })
}
pub unsafe fn read_slab(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    pick: &Pick<'_>,
    rows: Option<&mut Rows>,
) -> Result<SlabRead, SiftError> {
    read_slab_inner(rel, part_id, head, spec, snap, pick, rows)
}

fn read_refs(
    rel: &HostRel,
    part_id: u32,
    head: u32,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    pick: &Pick<'_>,
    rows: Option<&mut Rows>,
) -> Result<SlabRead, SiftError> {
    // SAFETY: the caller promises it.
    {
        if rel.index().is_none() {
            return Err(corrupt_err(format!(
                "Block {head}: the slab of partition {part_id} is marked as references to a heap, which a table does not have."
            )));
        }
        let SlabRefs { mut refs, pages } = SlabRefs::read(rel, part_id, head)?;
        if let Some(tid) = pick.tid {
            refs.retain(|href| href.ctid.to_u64() == tid);
        }
        let (gone, count) = href_rows(rel, spec, snap, None, &mut refs, pick.cols, rows)?;
        Ok(SlabRead { refs: true, gone, count, pages })
    }
}

/// Reads the slab at `head` into the empty buffer `to`; says whether it holds references.
///
/// # Safety
/// As for [`read_slab`] and [`show_rows`].
pub fn show_slab(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    cols: Option<&[bool]>,
    sorted: bool,
    to: &mut CRowBuf,
) -> Result<bool, SiftError> {
    let mut rows = new_rows(spec)?;
    // SAFETY: the caller promises it.
    {
        let read = read_slab_inner(rel, part_id, head, spec, snap, &Pick { tid: None, cols }, Some(&mut rows))?;
        if sorted {
            rows.sort()?;
        }
        show_rows(to, rows, spec)?;
        Ok(read.refs)
    }
}

/// Reads the rows at the heap addresses `tids` into the empty buffer `to`.
///
/// # Safety
/// As for [`show_slab`].
pub fn show_heap_rows(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    tids: &[u64],
    to: &mut CRowBuf,
) -> Result<(), SiftError> {
    let mut refs = tids
        .iter()
        .map(|&tid| CL0HeapRef { ctid: CItemPointerData::from_u64(tid), flags: 0, xmin: 0 })
        .collect::<Vec<_>>();
    let mut rows = new_rows(spec)?;
    // SAFETY: the caller promises it.
    {
        href_rows(rel, spec, snap, None, &mut refs, None, Some(&mut rows))?;
        show_rows(to, rows, spec)
    }
}

/// The heap addresses of the rows in the slab at `head`.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub fn slab_tids(rel: &HostRel, part_id: u64, head: u32, spec: &CSiftPartSpec) -> Result<Vec<u64>, SiftError> {
    if SlabKind::of(rel, part_id as u32, head)?.refs {
        let (no_col, mut rows) = (vec![false; spec.ncols.max(0) as usize], new_rows(spec)?);
        let pick = Pick { tid: None, cols: Some(&no_col) };
        // SAFETY: the caller promises it.
        read_slab_inner(rel, part_id, head, spec, None, &pick, Some(&mut rows))?;
        return Ok(rows.tids().to_vec());
    }
    let layout = Rc::new(layout_of(spec));
    let (mut granules, mut tids) = (SlabGranules::new(&layout), Vec::new());
    for page in SlabWalk::new(rel, part_id as u32, head) {
        let page = page?;
        page.check()?;
        for batch in page.batches()? {
            tids.extend(batch_tids(batch?, &layout, &mut granules)?);
        }
    }
    Ok(tids)
}

/// The heap addresses of all entries of the slab at `head`, also of references whose row is gone.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub(crate) fn slab_entry_tids(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<Vec<u64>, SiftError> {
    if SlabKind::of(rel, part_id as u32, head)?.refs {
        return Ok(SlabRefs::read(rel, part_id as u32, head)?.tids());
    }
    // SAFETY: the caller promises it.
    slab_tids(rel, part_id, head, spec)
}

/// The heap addresses of the rows in the slab at `head`, all of them if `room` has place for them.
pub fn slab_addresses(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    room: &Budget,
) -> Result<SlabAddresses, SiftError> {
    let layout = Rc::new(layout_of(spec));
    let mut granules = SlabGranules::new(&layout);
    let (mut stamp, mut lowest, mut highest) = (CChainStamp::default(), u64::MAX, 0);
    let mut all = BudgetVec::new(room).ok();
    let mut add = |tid: u64| {
        (lowest, highest) = (lowest.min(tid), highest.max(tid));
        if all.as_mut().is_some_and(|all| all.push(tid).is_err()) {
            all = None;
        }
    };
    for page in SlabWalk::new(rel, part_id as u32, head) {
        let page = page?;
        page.check()?;
        page.add_to(&mut stamp);
        if page.header.is_heapref() {
            page.refs()?.for_each(|href| add(href.ctid.to_u64()));
            continue;
        }
        for batch in page.batches()? {
            batch_tids(batch?, &layout, &mut granules)?.into_iter().for_each(&mut add);
        }
    }
    if let Some(all) = &mut all {
        all.sort_unstable();
    }
    Ok(SlabAddresses { head, stamp, lowest, highest, all })
}
