//! The slab that the manifest has for a partition.

use sift_abi::HostRel;
use sift_f2_manifest::{BoundBytes, SiftPartitionEntry};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros as _;

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::l0::ops::{CL0Bounds, CL0Totals};

pub(crate) fn part_tail(rel: &HostRel, entry: &SiftPartitionEntry) -> Result<CSiftPartTailView, SiftError> {
    let mut tail = CSiftPartTailView::new_zeroed();
    part_tail_read_inner(rel, entry, &mut tail)?;
    Ok(tail)
}

/// The partition that has the key now.
pub(crate) fn part_of_key(rel: &HostRel, key: &BoundBytes) -> Result<SiftPartitionEntry, SiftError> {
    Ok(find_key_ver_inner(rel, Some(key), false)?.1)
}

/// The slab that a partition gets, with what else changes at the same time.
#[derive(Clone, Debug)]
pub(crate) struct NewSlabHead<'a> {
    pub(crate) part_id: u64,
    pub(crate) key_lo: &'a BoundBytes,
    /// The invalid block when the partition has none from then on.
    pub(crate) blk: u32,
    pub(crate) totals: CL0Totals,
    pub(crate) bounds: Option<&'a CL0Bounds>,
    pub(crate) part: Option<&'a CPartDesc>,
    pub(crate) key_sig: u32,
    pub(crate) release: &'a [CExtent],
}

impl<'a> NewSlabHead<'a> {
    pub(crate) fn new(part_id: u64, key_lo: &'a BoundBytes, blk: u32, totals: CL0Totals) -> Self {
        Self { part_id, key_lo, blk, totals, bounds: None, part: None, key_sig: 0, release: &[] }
    }

    fn edit(&self) -> CSiftManifestEdit {
        CSiftManifestEdit {
            part_id: self.part_id,
            key_lo: self.key_lo.as_ptr(),
            set_l0_slab: true,
            new_l0_slab_blk: self.blk,
            new_l0_pages: self.totals.pages,
            new_l0_rows: self.totals.rows,
            set_l0_bounds: self.bounds.is_some(),
            new_l0_bounds: self.bounds.copied().unwrap_or(CL0Bounds::ZERO),
            add_parts: self.part.map_or(core::ptr::null(), core::ptr::from_ref).cast(),
            nadd: i32::from(self.part.is_some()),
            key_sig: self.key_sig,
            release: self.release.as_ptr(),
            nrelease: self.release.len() as i32,
            ..CSiftManifestEdit::default()
        }
    }

    /// `committed` says whether others can see it, also when an error follows.
    pub(crate) fn commit(&self, rel: &HostRel, committed: &mut bool) -> Result<(), SiftError> {
        *committed = false;
        manifest_commit_inner(rel, &CSiftManifestEdit { committed, ..self.edit() }).map(drop)
    }

    /// As [`commit`](Self::commit), for the partition `entry` that the caller holds and whose tail is `tail`.
    pub(crate) fn commit_to(
        &self,
        rel: &HostRel,
        entry: &SiftPartitionEntry,
        tail: &CSiftPartTailView,
        committed: &mut bool,
    ) -> Result<(), SiftError> {
        commit_heads(rel, entry, tail, Some(self), None, committed)
    }
}

/// The first page of the pending deletes of a partition that had none.
#[derive(Copy, Clone, Debug)]
pub(crate) struct NewDelsHead {
    pub(crate) blk: u32,
    pub(crate) recs: usize,
}

/// Gives the partition a slab, pending deletes, or both. `committed` says whether others can see them, also when an
/// error follows.
pub(crate) fn commit_heads(
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    slab: Option<&NewSlabHead<'_>>,
    dels: Option<NewDelsHead>,
    committed: &mut bool,
) -> Result<(), SiftError> {
    *committed = false;
    let same =
        CSiftManifestEdit { part_id: entry.part_id, key_lo: entry.key_lo.as_ptr(), ..CSiftManifestEdit::default() };
    let mut edit = CSiftManifestEdit { committed, ..slab.map_or(same, NewSlabHead::edit) };
    if let Some(NewDelsHead { blk, recs }) = dels {
        (edit.set_pend_del, edit.new_pend_del_blk) = (true, blk);
        (edit.new_pend_del_pages, edit.new_pend_del_recs) = (1, recs as u64);
    }
    // SAFETY: every pointer of the edit is one of the references here.
    unsafe { part_tail_commit_heads_inner(rel, entry, tail, &edit) }
}
