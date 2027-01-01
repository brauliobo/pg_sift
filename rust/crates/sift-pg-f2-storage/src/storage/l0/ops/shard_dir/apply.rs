//! Adds what the writers of a shard have queued to its chain. One of them does it for all.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::bytes::u32_at;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_l0::l0_wire::{
    L0ShardDirData, L0SlabPageHeader, SIFT_L0_HREF_WIRE_SIZE, raw_page_free, shard_slab_add_batch_raw,
};
use sift_f2_l0::shard_page::{add_refs, format_shard_page, ref_page_room, seal_slab_page};
use sift_f2_manifest::col_delta_helpers::xid_fxid_at;
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::common::AlignedPage;

use super::table::{HotSlab, HotTable};
use crate::abi::consts::SIFT_COMB_APPLIED;
use crate::f2::consts::SIFT_L0_GC_SHARD_MASK;
use crate::f2::storage::l0::ops::href::SIFT_L0_GC_SHARD_HEAPREF;
use crate::f2::storage::l0::ops::pg::calls::{next_fxid, test_rotation};
use crate::f2::storage::l0::ops::pg::pages::SlabPages;
use crate::f2::storage::l0::ops::{INVALID_BLOCK_NUMBER, SIFT_L0_GC_APPLIED, SIFT_L0_GC_NO_PAGES, SIFT_L0_GC_STALE};
use crate::f2::storage::root::stor::StorageAccess;

const BATCH_XMIN_OFF: usize = 8;
const PAYLOAD_OFF: usize = 128;
const SHARD_MASK: u16 = SIFT_L0_GC_SHARD_MASK as u16;

/// The head of what a writer queues for a shard; `SiftL0GcSlotHdr` in C.
#[repr(C)]
#[derive(Debug)]
struct SlotHead {
    state: AtomicU32,
    next: u32,
    procno: i32,
    result: AtomicU32,
    out: u64,
    slab_bytes: u32,
    shard_id: u16,
    _pad: u16,
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    expect_slab_blk: u32,
    _pad1: u32,
}
const _: () = assert!(size_of::<SlotHead>() == 64);

impl SlotHead {
    /// Notes the answer, which the writer gets when all of its queue is done.
    fn answer(&self, result: u32) {
        self.result.store(result, Ordering::Relaxed);
    }

    /// Gives the writer its answer now. It may use the slot again from here on.
    fn finish(&self, result: u32) {
        self.answer(result);
        self.state.store(SIFT_COMB_APPLIED, Ordering::Release);
    }
}

/// What a writer queued, until it is told that this is applied.
struct ShardSlot<'s> {
    head: &'s SlotHead,
    /// A batch of rows, or references as they are on their page.
    rec: &'s [u8],
}

impl<'s> ShardSlot<'s> {
    /// # Safety
    /// `slot` is a queued slot, whose writer waits for its answer.
    unsafe fn at(head: &'s SlotHead) -> Self {
        // SAFETY: as the caller promises; what is queued follows its head.
        unsafe {
            let slot = ptr::from_ref(head);
            ShardSlot { head, rec: opt_slice(slot.cast::<u8>().add(PAYLOAD_OFF), head.slab_bytes as usize) }
        }
    }
}

/// Adds the first of `slots` to a page, as many as have room, and says how many, and whether that changed it.
fn place(page: &mut [u8; BLCKSZ], refs: bool, slots: &[ShardSlot<'_>]) -> (usize, bool) {
    let (next, mut changed) = (next_fxid(), false);
    for (at, ShardSlot { rec, .. }) in slots.iter().enumerate() {
        let has_room = if refs {
            rec.len() / SIFT_L0_HREF_WIRE_SIZE <= ref_page_room(page)
        } else {
            rec.len() <= raw_page_free(page) as usize
        };
        if !has_room {
            return (at, changed);
        }
        if rec.is_empty() {
            continue;
        }
        changed = true;
        if refs {
            add_refs(page, rec, next);
        } else {
            shard_slab_add_batch_raw(page, rec, xid_fxid_at(next, u32_at(rec, BATCH_XMIN_OFF)));
        }
    }
    (slots.len(), changed)
}

/// What a writer needs to add to a shard for all that wait there.
#[derive(Debug)]
pub(crate) struct ShardWriter<'w, 'r> {
    pub(crate) pages: &'w mut SlabPages<'r>,
    pub(crate) slab: &'w HotSlab,
    /// The writer, as its own slot names it.
    pub(crate) procno: i32,
    /// How many pages of the slab cannot wait for a flush.
    pub(crate) flush_pages: u32,
    /// What the writer itself queued is stored, whatever becomes of the others.
    pub(crate) applied: bool,
}

impl ShardWriter<'_, '_> {
    /// Queues `rec` for a shard of the slab whose directory is at `dir`, and says what became of it.
    pub(crate) fn submit(&mut self, table: HotTable, shard_id: u16, dir: u32, rec: &[u8]) -> Result<u32, SiftError> {
        let (locator, part_id) = (self.pages.rel.locator(), u64::from(self.pages.part_id));
        let head = SlotHead {
            state: AtomicU32::new(0),
            next: 0,
            procno: self.procno,
            result: AtomicU32::new(0),
            out: 0,
            slab_bytes: rec.len() as u32,
            shard_id,
            _pad: 0,
            locator,
            _pad0: 0,
            part_id,
            expect_slab_blk: dir,
            _pad1: 0,
        };
        let bytes = PAYLOAD_OFF + rec.len();
        let mut slot = vec![0u64; bytes.div_ceil(size_of::<u64>())];
        let at = slot.as_mut_ptr().cast::<u8>();
        // SAFETY: the buffer has room for the head and for `rec` behind it, the writer is not used while the group
        // commit runs, and the callback is the one that takes it.
        unsafe {
            at.cast::<SlotHead>().write(head);
            sift_pg_base::guard::copy_opt(rec.as_ptr(), at.add(PAYLOAD_OFF), rec.len());
            let apply: unsafe extern "C" fn(*mut c_void, *const *mut c_void, u32) = apply_to_shard;
            let mut commit = StorageAccess {
                context: at.cast(),
                result: (apply as *const c_void).cast_mut().cast(),
                source: ptr::from_mut(self).cast(),
                oid: (crate::host::bindings().crt.sift_part_shard_stripe)(
                    &raw const locator,
                    part_id,
                    u32::from(shard_id & SHARD_MASK),
                ),
                value: bytes as u64,
                kind: 9,
                mode: 0,
                relation: table.group_commit().as_ptr().cast(),
                ..Default::default()
            };
            commit.open_result()?;
            Ok((*at.cast::<SlotHead>()).result.load(Ordering::Relaxed))
        }
    }

    fn apply(&mut self, slots: &[ShardSlot<'_>]) -> Result<(), SiftError> {
        let Some(ShardSlot { head: first, .. }) = slots.first() else {
            return Ok(());
        };
        let (shard, refs) = (usize::from(first.shard_id & SHARD_MASK), first.shard_id & SIFT_L0_GC_SHARD_HEAPREF != 0);
        if first.expect_slab_blk != self.slab.dir_blk() {
            slots.iter().for_each(|slot| slot.head.answer(SIFT_L0_GC_STALE));
            return Ok(());
        }
        let count = self.new_pages(shard, refs, slots)?;
        let Some(new_pages) = self.pages.take_spares(count)? else {
            slots.iter().for_each(|slot| slot.head.answer(SIFT_L0_GC_NO_PAGES));
            return Ok(());
        };
        self.slab.note_write();
        let mut left = self.fill_tail(shard, refs, slots)?;
        for blk in new_pages {
            self.add_page(shard, refs, blk)?;
            left = self.fill_tail(shard, refs, left)?;
        }
        if left.is_empty() { Ok(()) } else { Err(SiftError::invariant("a shard got fewer pages than its rows need")) }
    }

    /// How many pages the shard needs besides its last one.
    fn new_pages(&self, shard: usize, refs: bool, mut slots: &[ShardSlot<'_>]) -> Result<usize, SiftError> {
        let tail = self.pages.read(self.slab.tail(shard))?;
        if slots.iter().map(|slot| slot.rec.len()).sum::<usize>() <= raw_page_free(tail.bytes()) as usize {
            return Ok(0);
        }
        let mut page = AlignedPage::zero();
        page.0.copy_from_slice(tail.bytes());
        drop(tail);
        for count in 0.. {
            slots = &slots[place(&mut page.0, refs, slots).0..];
            if slots.is_empty() {
                return Ok(count);
            }
            format_shard_page(&mut page.0, refs, INVALID_BLOCK_NUMBER, 1, 0);
        }
        Ok(0)
    }

    /// Fills the last page of the shard, tells the writers of what it took, and returns the slots that are left.
    fn fill_tail<'s, 'm>(
        &mut self,
        shard: usize,
        refs: bool,
        slots: &'s [ShardSlot<'m>],
    ) -> Result<&'s [ShardSlot<'m>], SiftError> {
        let mut change = self.pages.change()?;
        let page = change.open(self.slab.tail(shard))?;
        let (count, changed) = place(change.page_mut(page), refs, slots);
        if changed {
            change.finish()?;
        } else {
            drop(change);
        }
        let (placed, left) = slots.split_at(count);
        for ShardSlot { head, .. } in placed {
            self.applied |= head.procno == self.procno;
            head.finish(SIFT_L0_GC_APPLIED);
        }
        Ok(left)
    }

    /// Adds the page `blk` at the end of the shard.
    fn add_page(&mut self, shard: usize, refs: bool, blk: u32) -> Result<(), SiftError> {
        test_rotation()?;
        let last = self.slab.tail(shard);
        let mut change = self.pages.change()?;
        let new_page = change.create(blk)?;
        let last_page = change.open(last)?;
        let dir_blk = self.slab.dir_blk();
        let dir_page = change.open(dir_blk)?;
        let header = L0SlabPageHeader::of(change.page(last_page));
        let mut dir = L0ShardDirData::decode(change.page(dir_page), dir_blk)?;
        let chain_pages = header.chain_pages + 1;
        seal_slab_page(change.page_mut(last_page));
        format_shard_page(change.page_mut(new_page), refs, last, chain_pages, header.chain_rows);
        (dir.slab_tail[shard], dir.slab_pages[shard], dir.slab_rows[shard]) = (blk, chain_pages, header.chain_rows);
        dir.put(change.page_mut(dir_page));
        change.finish()?;
        self.slab.note_flush(&dir, self.flush_pages);
        self.slab.set_tail(shard, blk);
        Ok(())
    }
}

/// Adds the queued `slots` to a shard, as the writer at `writer` does for all.
///
/// # Safety
/// `writer` is a [`ShardWriter`] that nothing else uses, and `slots` has `count` queued slots.
unsafe extern "C" fn apply_to_shard(writer: *mut c_void, slots: *const *mut c_void, count: u32) {
    // SAFETY: as the caller promises; only plain values are alive when the error is raised.
    unsafe {
        pg_global::result(|| {
            let slots: Vec<_> =
                opt_slice(slots, count as usize).iter().map(|&slot| ShardSlot::at(&*slot.cast())).collect();
            (*writer.cast::<ShardWriter<'_, '_>>()).apply(&slots)
        });
    }
}
