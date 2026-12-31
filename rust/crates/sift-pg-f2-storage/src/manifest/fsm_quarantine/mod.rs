//! The queue of released extents. Its pages form a forest of skew binary trees that finds the oldest release.

mod ops;
pub use self::ops::{
    quarantine_lag, quarantine_peek, quarantine_refresh, queue_select, reclaim_blocker, shrink_block, tail_blocker,
};
use super::{INVALID_BLOCK_NUMBER, corrupt_err, internal_err};
use crate::f2::manifest::edit::{Lock, PgXlog};
use crate::f2::manifest::fsm::rt::read_list_page;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::sift_f2_pg_phase_visit;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_f2_fsm::quarantine::quarantine_note;
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DIRECTORY, SiftFsmRootV2, SiftQueueDirectory,
};
use sift_host::SiftError;
pub(crate) const SHRINK_STILL_OPEN: c_int = sift_pg_base::abi::consts_shared::SIFT_SHRINK_OPEN as i32;
pub(crate) use crate::f2::consts::{SHRINK_LOCK_BUSY, SHRINK_ON_STANDBY};
const FOREST_TREES: usize = 32;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFsmQuarantinePeek {
    pub blocks: u64,
    pub min_safexid: u64,
    pub horizon: u64,
    pub standby_horizon: u64,
    pub feedback_horizon: u64,
    pub struct_pending_blocks: u64,
    pub vacuum_reading: bool,
    pub struct_reader_blocked: bool,
    pub struct_replay_blocked: bool,
}
const PV_NOTE_PAGE: c_int = 12;
const PV_READ_TREE: c_int = 13;
const PV_QUEUE_LOAD: c_int = 14;
const PV_QUEUE_SELECT: c_int = 15;
const PV_QUEUE_SUMMARY: c_int = 16;
const PV_QUARANTINE_REFRESH: c_int = 17;
const PV_REPAIR_PATH: c_int = 18;
const PV_WRITE_TREE: c_int = 19;

fn note_min(v2: &mut SiftFsmRootV2, xid: u64, count: u32) {
    if count == 0 {
        return;
    }
    if v2.quarantine_min_count == 0 || xid < v2.quarantine_min_safexid {
        v2.quarantine_min_safexid = xid;
        v2.quarantine_min_count = count;
    } else if xid == v2.quarantine_min_safexid {
        v2.quarantine_min_count = v2.quarantine_min_count.wrapping_add(count);
    }
}

fn note_page(summary: &mut SiftFsmRootV2, page: &Page, valid_only: bool) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(PV_NOTE_PAGE);
    let extents = page.extents()?;
    let (slot, count) = (page.list().pad & 0xFFFF, page.list().pad >> 16);
    let named = |fence: u64| !valid_only || fence != INVALID_FULL_XID;
    if count != 0
        && let Some(oldest) = extents.get(slot as usize).filter(|e| named(e.fence))
    {
        note_min(summary, oldest.fence, count);
        return Ok(());
    }
    extents.iter().filter(|e| named(e.fence)).for_each(|e| quarantine_note(summary, e.fence));
    Ok(())
}

/// The root of a tree: a page of the queue.
#[derive(Copy, Clone, Debug)]
struct Tree {
    blk: u32,
    dir: SiftQueueDirectory,
    summary: SiftFsmRootV2,
    next: u32,
    local_count: u32,
}

impl Tree {
    fn of(blk: u32, page: &Page) -> Result<Self, SiftError> {
        let list = page.list();
        let dir = SiftQueueDirectory { rank: u32::MAX, ..SiftQueueDirectory::default() };
        let mut tree = Self { blk, dir, summary: SiftFsmRootV2::default(), next: list.next_blk, local_count: 0 };
        if page.has_directory() {
            tree.dir = page.directory()?;
            tree.local_count = list.pad >> 16;
            note_min(&mut tree.summary, tree.dir.min_safexid, tree.local_count);
            note_min(&mut tree.summary, tree.dir.children_min, tree.dir.children_count);
        }
        Ok(tree)
    }

    fn read(rel: &HostRel, blk: u32) -> Result<Self, SiftError> {
        sift_f2_pg_phase_visit(PV_READ_TREE);
        Self::of(blk, read_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE, Lock::Share)?.page())
    }

    /// Queues of old versions have pages without a directory.
    const fn is_plain(&self) -> bool {
        self.dir.rank == u32::MAX
    }

    const fn is_inner(&self) -> bool {
        self.dir.rank != 0 && self.dir.rank < 32
    }

    fn merge_into(&self, summary: &mut SiftFsmRootV2) {
        note_min(summary, self.summary.quarantine_min_safexid, self.summary.quarantine_min_count);
    }

    const fn has_minimum(&self, minimum: u64) -> bool {
        self.summary.quarantine_min_count != 0 && self.summary.quarantine_min_safexid == minimum
    }
}

fn join_children(dir: &mut SiftQueueDirectory, left: &Tree, right: &Tree) {
    let mut summary = SiftFsmRootV2::default();
    left.merge_into(&mut summary);
    right.merge_into(&mut summary);
    dir.children_min = summary.quarantine_min_safexid;
    dir.children_count = summary.quarantine_min_count;
    dir.rank = left.dir.rank + 1;
    dir.right = right.blk;
    dir.after = right.dir.after;
}

/// The trees of the queue. The last one starts at its head.
#[derive(Debug)]
pub(crate) struct Forest(Vec<Tree>);

impl Forest {
    pub(crate) fn load(rel: &HostRel, head: u32) -> Result<Self, SiftError> {
        sift_f2_pg_phase_visit(PV_QUEUE_LOAD);
        let mut trees = Vec::new();
        if head == INVALID_BLOCK_NUMBER {
            return Ok(Self(trees));
        }
        let mut tree = Tree::read(rel, head)?;
        if tree.dir.repair_path != 0 {
            repair_path(rel, tree)?;
            tree = Tree::read(rel, head)?;
        }
        loop {
            if trees.len() == FOREST_TREES {
                return Err(corrupt_err("Too many quarantine directory roots."));
            }
            trees.push(tree);
            if tree.is_plain() || tree.dir.after == INVALID_BLOCK_NUMBER {
                break;
            }
            tree = Tree::read(rel, tree.dir.after)?;
        }
        trees.reverse();
        Ok(Self(trees))
    }

    /// Makes a page that is not in the queue yet its new head.
    pub(crate) fn push(&mut self, blk: u32, page: &mut Page) -> Result<(), SiftError> {
        let after = page.list().next_blk;
        let mut dir = SiftQueueDirectory { right: INVALID_BLOCK_NUMBER, after, ..SiftQueueDirectory::default() };
        if let [.., right, left] = self.0[..]
            && left.dir.rank == right.dir.rank
        {
            join_children(&mut dir, &left, &right);
            self.0.truncate(self.0.len() - 2);
        }
        if self.0.len() == FOREST_TREES {
            return Err(internal_err("skew binary queue fits the block address space"));
        }
        page.list_mut().flags |= SIFT_FSM_PAGE_DIRECTORY;
        page.set_directory(&dir)?;
        page.summarize_queue()?;
        self.0.push(Tree::of(blk, page)?);
        Ok(())
    }
}

/// Writes the directory of a page. With a target the two pages also trade their extents.
fn write_tree(rel: &HostRel, blk: u32, dir: &SiftQueueDirectory, target: Option<u32>) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(PV_WRITE_TREE);
    let mut x = PgXlog::start(rel)?;
    let page = x.register(read_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE, Lock::Exclusive)?)?;
    if let Some(target) = target {
        let other = x.register(read_list_page(rel, target, SIFT_FSM_CLASS_QUEUE, Lock::Exclusive)?)?;
        let [page, other] = x.pages_mut([page, other])?;
        let kept = other.directory()?;
        let (own, others) = (page.extents()?.to_vec(), other.extents()?.to_vec());
        page.set_extents(&others)?;
        other.set_extents(&own)?;
        other.set_directory(&kept)?;
        other.seal_list()?;
    }
    let page = x.page_mut(page);
    page.set_directory(dir)?;
    page.seal_list()?;
    x.finish()
}

/// Brings the summaries on the noted path up to date, from the bottom to the head.
fn repair_path(rel: &HostRel, mut head: Tree) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(PV_REPAIR_PATH);
    let (mut path, mut blk) = (head.dir.repair_path, head.dir.repair_tree);
    let mut parents = Vec::new();
    while path > 1 {
        let tree = Tree::read(rel, blk)?;
        if !tree.is_inner() || parents.len() == FOREST_TREES {
            return Err(corrupt_err(format!("Invalid quarantine directory path at block {blk}.")));
        }
        parents.push(tree);
        blk = if path & 1 != 0 { tree.dir.right } else { tree.next };
        path >>= 1;
    }
    for mut tree in parents.into_iter().rev() {
        let left = Tree::read(rel, tree.next)?;
        let right = Tree::read(rel, tree.dir.right)?;
        join_children(&mut tree.dir, &left, &right);
        if tree.blk == head.blk {
            head.dir = tree.dir;
        } else {
            write_tree(rel, tree.blk, &tree.dir, None)?;
        }
    }
    head.dir.repair_path = 0;
    head.dir.repair_tree = 0;
    write_tree(rel, head.blk, &head.dir, None)
}
