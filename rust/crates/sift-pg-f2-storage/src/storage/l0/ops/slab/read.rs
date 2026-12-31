//! Reading the rows of a slab.

use core::ptr;
use std::rc::Rc;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSnap};
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::{Pick, batch_tids};
use sift_host::SiftError;
use sift_pg_table::rows::{layout_of, new_rows};

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_rel_has_index;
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
    pub pages: Vec<u32>,
}

/// Appends the rows of the slab at `head` that `pick` takes to `rows`.
///
/// # Safety
/// `rel` must be open, `spec` that of its parts, `rows` made for it and `snap` a snapshot or null.
pub unsafe fn read_slab(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    snap: *mut HostSnap,
    pick: &Pick<'_>,
    rows: &mut Rows,
) -> Result<SlabRead, SiftError> {
    let mut granules = SlabGranules::new(rows.shared_layout());
    let (before, mut pages) = (rows.len(), Vec::new());
    for page in SlabWalk::new(rel, part_id as u32, head) {
        let page = page?;
        if page.holds_refs() {
            drop(page);
            // SAFETY: the caller promises it.
            return unsafe { read_refs(rel, part_id as u32, head, spec, snap, pick, rows) };
        }
        page.check()?;
        pages.push(page.blk);
        for batch in page.batches()? {
            rows.append_batch(batch?, pick, &mut granules)?;
            if pick.tid.is_some() && rows.len() > before {
                return Ok(SlabRead { refs: false, gone: false, pages });
            }
        }
    }
    Ok(SlabRead { refs: false, gone: false, pages })
}

unsafe fn read_refs(
    rel: &HostRel,
    part_id: u32,
    head: u32,
    spec: &CSiftPartSpec,
    snap: *mut HostSnap,
    pick: &Pick<'_>,
    rows: &mut Rows,
) -> Result<SlabRead, SiftError> {
    // SAFETY: the caller promises it.
    unsafe {
        if !sift_r3_l0h_rel_has_index(ptr::from_ref(rel).cast_mut()) {
            return Err(corrupt_err(format!(
                "Block {head}: the slab of partition {part_id} is marked as references to a heap, which a table does not have."
            )));
        }
        let SlabRefs { mut refs, pages } = SlabRefs::read(rel, part_id, head)?;
        if let Some(tid) = pick.tid {
            refs.retain(|href| href.ctid.to_u64() == tid);
        }
        let gone = href_rows(rel, spec, snap, ptr::null(), &mut refs, pick.cols, rows)?;
        Ok(SlabRead { refs: true, gone, pages })
    }
}

/// Reads the slab at `head` into the empty buffer `to`; says whether it holds references.
///
/// # Safety
/// As for [`read_slab`] and [`show_rows`].
pub unsafe fn show_slab(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
    snap: *mut HostSnap,
    cols: Option<&[bool]>,
    sorted: bool,
    to: *mut CRowBuf,
) -> Result<bool, SiftError> {
    let mut rows = new_rows(spec)?;
    // SAFETY: the caller promises it.
    unsafe {
        let read = read_slab(rel, part_id, head, spec, snap, &Pick { tid: None, cols }, &mut rows)?;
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
pub unsafe fn show_heap_rows(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    snap: *mut HostSnap,
    tids: &[u64],
    to: *mut CRowBuf,
) -> Result<(), SiftError> {
    let mut refs = tids
        .iter()
        .map(|&tid| CL0HeapRef { ctid: CItemPointerData::from_u64(tid), flags: 0, xmin: 0 })
        .collect::<Vec<_>>();
    let mut rows = new_rows(spec)?;
    // SAFETY: the caller promises it.
    unsafe {
        href_rows(rel, spec, snap, ptr::null(), &mut refs, None, &mut rows)?;
        show_rows(to, rows, spec)
    }
}

/// The heap addresses of the rows in the slab at `head`.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub unsafe fn slab_tids(rel: &HostRel, part_id: u64, head: u32, spec: &CSiftPartSpec) -> Result<Vec<u64>, SiftError> {
    if SlabKind::of(rel, part_id as u32, head)?.refs {
        let (no_col, mut rows) = (vec![false; spec.ncols.max(0) as usize], new_rows(spec)?);
        let pick = Pick { tid: None, cols: Some(&no_col) };
        // SAFETY: the caller promises it.
        unsafe { read_slab(rel, part_id, head, spec, ptr::null_mut(), &pick, &mut rows)? };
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
pub(crate) unsafe fn slab_entry_tids(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<Vec<u64>, SiftError> {
    if SlabKind::of(rel, part_id as u32, head)?.refs {
        return Ok(SlabRefs::read(rel, part_id as u32, head)?.tids());
    }
    // SAFETY: the caller promises it.
    unsafe { slab_tids(rel, part_id, head, spec) }
}

/// What the slab at `head` holds now, with the lowest and the highest heap address of its rows.
pub fn slab_tid_bounds(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<(CChainStamp, u64, u64), SiftError> {
    let layout = Rc::new(layout_of(spec));
    let mut granules = SlabGranules::new(&layout);
    let (mut stamp, mut lowest, mut highest) = (CChainStamp::default(), u64::MAX, 0);
    let mut add = |tid: u64| (lowest, highest) = (lowest.min(tid), highest.max(tid));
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
    Ok((stamp, lowest, highest))
}
