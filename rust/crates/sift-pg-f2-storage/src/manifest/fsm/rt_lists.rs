use crate::f2::manifest::core_f2_wrap::rel_nblocks;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::core::sift_fsm_class_floor;
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
#[cfg(feature = "testing")]
use crate::f2::manifest::fsm::rt::read_root;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_list_page};
use crate::f2::manifest::fsm::rt_chain::{SlabDir, change_chain_page, read_chain_page};
use crate::f2::manifest::fsm::rt_slab::slab_take_window;
use crate::f2::manifest::fsm::slab_sweep::{
    chain_memo_find, chain_memo_put, chain_memo_set_free, chain_memo_with_free, locator,
};
use crate::f2::manifest::page::Table;
use crate::f2::manifest::pg_io::{SIFT_FSM_BLKNO, XLOG_PAGE_LIMIT, pg_check_interrupts, sift_f2_pg_now_us};
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::alloc::pick_free_slab_owner;
use sift_f2_fsm::pages::FsmListPage;
use sift_f2_fsm::repack::visit_list_pages;
use sift_f2_fsm::slab::slab_table_find;
use sift_f2_fsm::slab_ops::slab_set_in_page;
#[cfg(feature = "testing")]
use sift_f2_fsm::wire::SIFT_FSM_CLASS_QUEUE;
use sift_f2_fsm::wire::{SIFT_FSM_PAGE_CAP, SiftFsmExtent};
use sift_host::{BlockNo, SiftError};

/// The first page of a list when it has room for one more extent.
fn head_with_room(rel: &HostRel, x: &mut PgXlog<'_>, cls: usize, head: u32) -> Result<Option<PageSlot>, SiftError> {
    if head == INVALID_BLOCK_NUMBER {
        return Ok(None);
    }
    if let Some(slot) = x.find(head) {
        return Ok(((x.page(slot).list().nentries as usize) < SIFT_FSM_PAGE_CAP).then_some(slot));
    }
    let buf = read_list_page(rel, head, cls as u16, Lock::Exclusive)?;
    if buf.page().list().nentries as usize >= SIFT_FSM_PAGE_CAP {
        return Ok(None);
    }
    x.register(buf).map(Some)
}

/// Lists free extents of one class, and returns how many had room.
pub(crate) fn push_class_in(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    cls: usize,
    extents: &[SiftFsmExtent],
) -> Result<usize, SiftError> {
    let head = x.page(root).meta().class_head[cls];
    let page = match head_with_room(rel, x, cls, head)? {
        Some(page) => page,
        None => {
            if x.len() == XLOG_PAGE_LIMIT as usize - 1 && x.page(root).table(Table::Root).chain != 0 {
                return Ok(0);
            }
            let Some(blk) = slab_take(rel, x, root)? else {
                return Ok(0);
            };
            let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
            x.page_mut(page).init_list(cls as u16, 0, head);
            x.page_mut(root).meta_mut().class_head[cls] = blk;
            page
        }
    };
    let taken = FsmListPage::insert_sorted_desc_in_buf(x.page_mut(page), extents)?;
    let listed = &mut x.page_mut(root).meta_mut().class_free_extents[cls];
    *listed = listed.wrapping_add(taken as u32);
    Ok(taken)
}

/// Lists the front of a free run as far as the change has room, and returns how many blocks of it.
pub(crate) fn push_run_in(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    start: u32,
    n: u32,
) -> Result<u32, SiftError> {
    let mut left = n;
    while left > 0 && !x.is_full() {
        let cls = sift_fsm_class_floor(u64::from(left));
        let extent = SiftFsmExtent { start: start + (n - left), nblocks: 1 << cls, fence: 0 };
        if push_class_in(rel, x, root, cls, &[extent])? == 0 {
            break;
        }
        left -= extent.nblocks;
    }
    Ok(n - left)
}

/// Lists the front of a free run in one change, and returns how many blocks of it.
pub(crate) fn push_free_run_step(c: &mut FsmCtx<'_>, start: u32, n: u32) -> Result<u32, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let listed = push_run_in(rel, &mut x, root, start, n)?;
    if listed > 0 {
        x.page_mut(root).seal_root();
        x.finish()?;
    }
    Ok(listed)
}

pub(crate) fn note_shrink(rel: &HostRel, meta: PgBuf, blocked: u16, cut: bool) -> Result<(), SiftError> {
    let mut x = PgXlog::start(rel)?;
    let meta = x.register(meta)?;
    x.page_mut(meta).edit_index_meta(|m| {
        m.shrink_blocked = blocked;
        if cut {
            m.last_shrink_at = sift_f2_pg_now_us();
        }
    });
    x.finish()
}

/// Hands every page of a list to `visit`, and returns the last page.
pub(crate) fn visit_list(
    rel: &HostRel,
    head: u32,
    size_class: u16,
    mut visit: impl FnMut(&FsmListPage) -> Result<(), SiftError>,
) -> Result<u32, SiftError> {
    let read = |blk| Ok(**read_list_page(rel, blk, size_class, Lock::Share)?.page());
    visit_list_pages(head, size_class, rel_nblocks(rel)? as usize, read, pg_check_interrupts, |_, page| visit(page))
}

/// The extents in the queue of released blocks.
#[cfg(feature = "testing")]
pub fn queue_extents(rel: &HostRel) -> Result<Vec<SiftFsmExtent>, SiftError> {
    let root = read_root(rel, Lock::Share)?;
    let mut queue = Vec::new();
    visit_list(rel, root.page().meta().quarantine_head, SIFT_FSM_CLASS_QUEUE, |page| {
        queue.extend_from_slice(&page.entries);
        Ok(())
    })?;
    Ok(queue)
}

/// The page that lists the slab with the block, if a slab has it.
fn slab_owner(rel: &HostRel, x: &PgXlog<'_>, root: PageSlot, blk: u32) -> Result<Option<u32>, SiftError> {
    let page = x.page(root);
    if slab_table_find(page.slabs(Table::Root)?, BlockNo::new(blk)).is_some() {
        return Ok(Some(SIFT_FSM_BLKNO));
    }
    let head = page.table(Table::Root).chain;
    if head == 0 {
        return Ok(None);
    }
    let (loc, stamp) = (locator(rel), page.chain_stamp());
    if let Some(owner) = chain_memo_find(loc, head, stamp, blk) {
        return Ok(owner);
    }
    chain_memo_put(loc, head, stamp, SlabDir::read(rel, x, root)?.chain_addresses());
    Ok(chain_memo_find(loc, head, stamp, blk).flatten())
}

pub(crate) fn slab_contains(rel: &HostRel, x: &PgXlog<'_>, root: PageSlot, blk: u32) -> Result<bool, SiftError> {
    Ok(slab_owner(rel, x, root, blk)?.is_some())
}

/// A slab with a free page: the page that lists it, now part of the change, and its place there.
pub(crate) fn slab_pick(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
) -> Result<Option<(PageSlot, usize)>, SiftError> {
    let page = x.page(root);
    let head = page.table(Table::Root).chain;
    let (loc, stamp) = (locator(rel), page.chain_stamp());
    let skip = if head == 0 { 0 } else { chain_memo_with_free(loc, head, stamp) };
    let picked = pick_free_slab_owner(page, !meta_move_active(rel), skip, |blk| {
        Ok(match x.find(blk) {
            Some(slot) => **x.page(slot),
            None => **read_chain_page(rel, blk, Lock::Share)?.page(),
        })
    })?;
    let Some((owner, index, hint)) = picked else {
        return Ok(None);
    };
    if owner == SIFT_FSM_BLKNO {
        return Ok(Some((root, index)));
    }
    if hint != 0 && head != 0 {
        chain_memo_set_free(loc, head, stamp, hint);
    }
    Ok(Some((change_chain_page(rel, x, owner)?, index)))
}

/// Takes one free metadata page.
pub(crate) fn slab_take(rel: &HostRel, x: &mut PgXlog<'_>, root: PageSlot) -> Result<Option<u32>, SiftError> {
    Ok(slab_take_window(rel, x, root, 1)?.map(|(first, _)| first))
}

fn slab_set(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    owner: Option<u32>,
    blk: u32,
    free: bool,
) -> Result<(), SiftError> {
    let outside = || SiftError::corrupt_index(format!("Block {blk} is outside the metadata slabs."));
    let owner = owner.ok_or_else(outside)?;
    let (root, chain) = if owner == SIFT_FSM_BLKNO {
        (x.page_mut(root), None)
    } else {
        let chain = change_chain_page(rel, x, owner)?;
        let [root, chain] = x.pages_mut([root, chain])?;
        (root, Some(&mut **chain))
    };
    slab_set_in_page(root, chain, BlockNo::new(owner), BlockNo::new(blk), free)
}

fn owner_fits(x: &PgXlog<'_>, owner: Option<u32>) -> bool {
    owner == Some(SIFT_FSM_BLKNO) || !x.is_full() || owner.is_some_and(|owner| x.find(owner).is_some())
}

/// Whether the change has room to return the page to its slab.
pub(crate) fn slab_can_put(rel: &HostRel, x: &PgXlog<'_>, root: PageSlot, blk: u32) -> Result<bool, SiftError> {
    Ok(owner_fits(x, slab_owner(rel, x, root, blk)?))
}

/// Returns the front of a run to its slabs as far as the change has room, and returns how many blocks of it.
pub(crate) fn slab_put_run(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    start: u32,
    n: u32,
) -> Result<u32, SiftError> {
    for i in 0..n {
        let owner = slab_owner(rel, x, root, start + i)?;
        if !owner_fits(x, owner) {
            return Ok(i);
        }
        slab_set(rel, x, root, owner, start + i, true)?;
    }
    Ok(n)
}

pub(crate) fn slab_put(rel: &HostRel, x: &mut PgXlog<'_>, root: PageSlot, blk: u32) -> Result<(), SiftError> {
    let owner = slab_owner(rel, x, root, blk)?;
    slab_set(rel, x, root, owner, blk, true)
}

/// Marks metadata pages as free or taken, in as many changes as they need.
pub(crate) fn slab_mark(rel: &HostRel, mut blks: &[u32], free: bool) -> Result<(), SiftError> {
    while !blks.is_empty() {
        let mut x = PgXlog::start(rel)?;
        let root = x.register(PgBuf::read(rel, SIFT_FSM_BLKNO, Lock::Exclusive)?)?;
        let mut marked = 0;
        for &blk in blks {
            let owner = slab_owner(rel, &x, root, blk)?;
            if owner.is_some() && !owner_fits(&x, owner) {
                break;
            }
            slab_set(rel, &mut x, root, owner, blk, free)?;
            marked += 1;
        }
        blks = &blks[marked..];
        x.page_mut(root).seal_root();
        x.finish()?;
    }
    Ok(())
}
