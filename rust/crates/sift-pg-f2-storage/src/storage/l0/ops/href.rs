//! How references to rows of a heap get into the slab of a partition.

use core::ffi::c_int;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::l0_wire::{
    L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE, href_eff_limits, href_page_takes, l0_hot_result,
};
use sift_f2_l0::shard_page::{add_refs, format_shard_page, ref_page_room, seal_slab_page};
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::l0_bounds_widen;
use sift_f2_wire::page::{BLCKSZ, page_init};
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;

use crate::abi::consts::SIFT_PT_L0_SLAB;
use crate::f2::manifest::edit::PgXlog;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::mf::io::is_tail_backed;
use crate::f2::manifest::page::Page;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::del::pg::{DelsPage, dels_fit, lock_dels};
use crate::f2::storage::l0::ops::hot::{Sharing, hot_write, is_busy, settle};
use crate::f2::storage::l0::ops::pg::calls::{L0Event, next_fxid, note, request_slab_flush};
use crate::f2::storage::l0::ops::pg::fused::{FusedWrite, HeldPart, LockedPages};
use crate::f2::storage::l0::ops::pg::heads::NewSlabHead;
use crate::f2::storage::l0::ops::pg::pages::{SlabPages, lock_slab_page};
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabPage, slab_stamp};
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::l0::ops::{CL0Bounds, CL0Totals, slab_flush_rows};

pub const SIFT_L0_REC_PAGES: usize = 4;
pub const SIFT_L0_HEAPREF_HARD_PAGES: u32 = 64;
const SIFT_L0_HEAPREF_MAX_PAGES: usize = 16;
pub use crate::f2::consts::SIFT_L0_MICRO_MIN;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_FLUSH_ROWS;
const SIFT_L0_HOT_MAX_REFS: usize = 298;
pub const SIFT_L0_GC_MAX_BYTES: usize = 3584;
pub const SIFT_L0_GC_SHARD_HEAPREF: u16 = 0x8000;
pub const SIFT_L0_APPENDED: c_int = 0;
pub const SIFT_L0_NO_ROOM: c_int = 1;
pub const SIFT_L0_MOVED: c_int = 2;

const PAGE_BYTES: usize = SIFT_L0_HEAPREF_CAP * SIFT_L0_HREF_WIRE_SIZE;

fn count_of(refs: &[u8]) -> usize {
    refs.len() / SIFT_L0_HREF_WIRE_SIZE
}

/// Whether `page`, the last one of a chain, takes `count` more references; with `in_place` without a new page.
fn page_takes(page: &[u8; BLCKSZ], count: usize, in_place: bool) -> bool {
    !L0SlabPageHeader::of(page).is_dir() && href_page_takes(page, count as u32, in_place, slab_flush_rows())
}

/// Adds references, in their form on the page, to the slab of a partition, and says whether they were, or why not.
/// `stored` counts those that are there, also when an error follows. With `flush_cold` a slab that is full is written as
/// a part first.
pub(crate) fn append_refs(
    rel: &HostRel,
    range: &PartRange,
    refs: &[u8],
    bounds: &CL0Bounds,
    spec: &crate::abi::sift_types::CSiftPartSpec,
    flush_cold: bool,
    stored: &mut usize,
) -> Result<c_int, SiftError> {
    let (part_id, count) = (range.part_id, count_of(refs));
    if count > SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP {
        return Ok(SIFT_L0_NO_ROOM);
    }
    let shares = count <= SIFT_L0_HOT_MAX_REFS;
    let mut part = loop {
        check_interrupts()?;
        if shares {
            let mut applied = 0;
            let hot = hot_write(rel, range, true, Some(bounds), &[refs], &mut applied);
            *stored = applied * count;
            if let Some(done) = l0_hot_result(hot?) {
                return Ok(done);
            }
        }
        let busy = is_busy(rel, part_id)?;
        let Some(part) = HeldPart::lock(rel, range)? else {
            return Ok(SIFT_L0_MOVED);
        };
        if shares {
            match settle(rel, &part.entry, true, busy)? {
                Sharing::Hot => continue,
                Sharing::Refused => return Ok(SIFT_L0_NO_ROOM),
                Sharing::Cold => {}
            }
        }
        let head = part.tail.l0_head;
        if head == INVALID_BLOCK_NUMBER || page_takes(SlabPage::read(rel, part_id as u32, head)?.bytes(), count, false)
        {
            break part;
        }
        let kind = SlabKind::of(rel, part_id as u32, head)?;
        if !flush_cold || count >= SIFT_L0_MICRO_MIN as usize || !kind.refs || kind.directory {
            return Ok(SIFT_L0_NO_ROOM);
        }
        drop(part);
        note(L0Event::ColdHrefFlush);
        flush_slab(rel, part_id, &range.key_lo, spec, head)?;
    };
    let is_first = part.tail.l0_head == INVALID_BLOCK_NUMBER;
    let tail = append_chain(rel, &mut part, refs, bounds, stored)?;
    let overdue = seal_if_full(rel, part_id as u32, tail)?;
    drop(part);
    if is_first || overdue {
        request_slab_flush(rel, part_id, &range.key_lo, overdue)?;
    }
    Ok(SIFT_L0_APPENDED)
}

/// Adds references at the end of the chain of a partition and returns its last page. `stored` counts those that are
/// readable, also when an error follows.
fn append_chain(
    rel: &HostRel,
    part: &mut HeldPart,
    refs: &[u8],
    bounds: &CL0Bounds,
    stored: &mut usize,
) -> Result<u32, SiftError> {
    part.widen_bounds(rel, bounds)?;
    let (entry, tail) = (&part.entry, &part.tail);
    let (part_id, head) = (entry.part_id, tail.l0_head);
    let is_first = head == INVALID_BLOCK_NUMBER;
    let mut pages = SlabPages::new(rel, part_id as u32);
    let run = (|| {
        let blk = if is_first {
            let (first, rest) = refs.split_at(refs.len().min(PAGE_BYTES));
            let blk = start_chain(&mut pages, first)?;
            extend_chain(&mut pages, blk, rest, &mut 0)?
        } else {
            extend_chain(&mut pages, head, refs, stored)?
        };
        if blk != head {
            let stamp = slab_stamp(rel, part_id as u32, blk)?;
            let totals = CL0Totals { rows: stamp.count, pages: stamp.pages };
            let bounds = l0_bounds_widen(!is_first, &tail.l0_bounds, bounds);
            let slab = NewSlabHead { bounds: Some(&bounds), ..NewSlabHead::new(part_id, &entry.key_lo, blk, totals) };
            let mut published = false;
            let committed = slab.commit_to(rel, entry, tail, &mut published);
            if published {
                *stored = count_of(refs);
            }
            committed?;
        }
        Ok(blk)
    })();
    run.inspect_err(|_| note_orphans(rel))
}

fn start_chain(pages: &mut SlabPages<'_>, refs: &[u8]) -> Result<u32, SiftError> {
    let blk = pages.take()?;
    let mut change = pages.change()?;
    let slot = change.create(blk)?;
    let page = change.page_mut(slot);
    format_shard_page(page, true, INVALID_BLOCK_NUMBER, 1, 0);
    add_refs(page, refs, next_fxid());
    change.finish()?;
    Ok(blk)
}

/// Adds references behind the page at `tail`, and returns the last page. `stored` gets how many are on that page.
fn extend_chain(
    pages: &mut SlabPages<'_>,
    mut tail: u32,
    mut refs: &[u8],
    stored: &mut usize,
) -> Result<u32, SiftError> {
    let first = tail;
    while !refs.is_empty() {
        let page = pages.read(tail)?;
        let mut header = page.header;
        let room = if header.is_sealed() { 0 } else { ref_page_room(page.bytes()) };
        drop(page);
        let fresh = count_of(refs).saturating_sub(room).div_ceil(SIFT_L0_HEAPREF_CAP).min(SIFT_L0_REC_PAGES - 1);
        let fresh = (0..fresh).map(|_| pages.take()).collect::<Result<Vec<_>, _>>()?;
        let (next, mut last, mut blk) = (next_fxid(), None, tail);
        let mut change = pages.change()?;
        if !header.is_sealed() {
            let slot = change.open(tail)?;
            let page = change.page_mut(slot);
            let (now, rest) = refs.split_at(refs.len().min(ref_page_room(page) * SIFT_L0_HREF_WIRE_SIZE));
            if !now.is_empty() {
                add_refs(page, now, next);
            }
            if tail == first {
                *stored = count_of(now);
            }
            (refs, last) = (rest, Some(slot));
        }
        for new in fresh {
            if refs.is_empty() {
                break;
            }
            if let Some(slot) = last {
                seal_slab_page(change.page_mut(slot));
                header = L0SlabPageHeader::of(change.page(slot));
            }
            let slot = change.create(new)?;
            let page = change.page_mut(slot);
            format_shard_page(page, true, blk, header.chain_pages + 1, header.chain_rows);
            let (now, rest) = refs.split_at(refs.len().min(PAGE_BYTES));
            add_refs(page, now, next);
            (refs, last, blk) = (rest, Some(slot), new);
        }
        change.finish()?;
        tail = blk;
    }
    Ok(tail)
}

/// Closes a chain that has as many references as it may. Returns whether its flush cannot wait.
fn seal_if_full(rel: &HostRel, part_id: u32, tail: u32) -> Result<bool, SiftError> {
    let (soft_rows, hard_rows, hard_pages) = href_eff_limits(slab_flush_rows());
    let is_full =
        |header: &L0SlabPageHeader| header.chain_rows >= hard_rows || u32::from(header.chain_pages) >= hard_pages;
    let header = SlabPage::read(rel, part_id, tail)?.header;
    if !is_full(&header) {
        let is_long = usize::from(header.chain_pages) >= SIFT_L0_HEAPREF_MAX_PAGES / 2;
        return Ok(header.chain_rows >= soft_rows / 2 || is_long || header.is_sealed());
    }
    let page = lock_slab_page(rel, part_id, tail)?;
    if is_full(&L0SlabPageHeader::of(page.page())) {
        let mut log = PgXlog::start(rel)?;
        let slot = log.register(page)?;
        seal_slab_page(log.page_mut(slot));
        log.finish()?;
    }
    Ok(true)
}

/// Finds room for `count` references on the last page of a partition, and for deletes. `None` when there is none, or else
/// the pages, where both are there and need no other change first.
fn find_room(
    rel: &HostRel,
    part: &mut HeldPart,
    count: usize,
    bounds: &CL0Bounds,
    dels: &[CPendDelRec],
) -> Result<Option<Option<LockedPages>>, SiftError> {
    let (entry, tail) = (&part.entry, &part.tail);
    let (part_id, head) = (entry.part_id as u32, tail.l0_head);
    let has_slab = head != INVALID_BLOCK_NUMBER;
    let keeps_bounds = !is_tail_backed(entry) || sift_f2_manifest::l0_bounds_contains(&tail.l0_bounds, bounds);
    if has_slab && tail.pd_head != INVALID_BLOCK_NUMBER && keeps_bounds {
        match lock_dels(rel, entry, tail, dels)? {
            DelsPage::Full => return Ok(None),
            DelsPage::Forward => {}
            DelsPage::Locked(dels) => {
                let slab = lock_slab_page(rel, part_id, head)?;
                let takes = page_takes(slab.page(), count, true);
                return Ok(takes.then_some(Some(LockedPages { slab, dels })));
            }
        }
    }
    let takes = if has_slab {
        page_takes(SlabPage::read(rel, part_id, head)?.bytes(), count, true)
    } else {
        count <= SIFT_L0_HEAPREF_CAP
    };
    if !takes || !dels_fit(rel, entry, tail, dels)? {
        return Ok(None);
    }
    part.widen_bounds(rel, bounds)?;
    Ok(Some(None))
}

/// As [`append_refs`], together with deletes in one record; not when that takes more than a page.
pub(crate) fn append_refs_deleting(
    rel: &HostRel,
    range: &PartRange,
    refs: &[u8],
    bounds: &CL0Bounds,
    dels: &[CPendDelRec],
    stored: &mut usize,
) -> Result<c_int, SiftError> {
    let Some(mut part) = HeldPart::lock(rel, range)? else {
        return Ok(SIFT_L0_MOVED);
    };
    let rows = count_of(refs);
    let Some(locked) = find_room(rel, &mut part, rows, bounds, dels)? else {
        return Ok(SIFT_L0_NO_ROOM);
    };
    let put = |page: &mut Page, new: Option<CMetaNew>| {
        if let Some(new) = new {
            page_init(page, SIFT_PT_L0_SLAB, new.gen_id, range.part_id as u32);
            format_shard_page(page, true, INVALID_BLOCK_NUMBER, 1, 0);
        }
        add_refs(page, refs, next_fxid());
        Ok(true)
    };
    FusedWrite { bounds, dels, rows, locked, step: c"l0_href_append" }.run(rel, part, put, stored)?;
    Ok(SIFT_L0_APPENDED)
}
