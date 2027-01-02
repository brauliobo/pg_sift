//! Writes the slab that writers share as a part. They go on in a new directory meanwhile.

use core::ffi::c_void;
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::l0_wire::{L0ShardDirData, SIFT_L0_SHARD_ABS_MAX, slab_page_lsn};
use sift_f2_l0::rows::batch::Pick;
use sift_f2_l0::shard_page::seal_slab_page;
use sift_f2_manifest::BoundBytes;
use sift_f2_wire::page::page_used;
use sift_host::SiftError;
use sift_pg_base::pg::{HeldHeavyLock, LockMode, PartLock};
use sift_pg_table::rows::new_rows;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::compact::runner::part_io::sift_compact_release_outputs_quiet;
use crate::f2::storage::granule::part::write_abi::CPartAdmission;
use crate::f2::storage::l0::gc_retire::{dir_release, release_pages};
use crate::f2::storage::l0::ops::CL0Totals;
use crate::f2::storage::l0::ops::href::SIFT_L0_REC_PAGES;
use crate::f2::storage::l0::ops::pg::calls::{
    BaseChange, L0Gate, cool_part, gate, oldest_xid, request_derived, request_slab_flush, test_fails,
};
use crate::f2::storage::l0::ops::pg::heads::{NewSlabHead, part_of_key, part_tail};
use crate::f2::storage::l0::ops::pg::l0_hot::flush_now_pages;
use crate::f2::storage::l0::ops::pg::pages::SlabPages;
use crate::f2::storage::l0::ops::shard_dir::table::{HotSlab, HotTable};
use crate::f2::storage::l0::ops::shard_dir::walk::SlabWalk;
use crate::f2::storage::l0::ops::shard_dir::{dir_create, dir_totals, write_dir};
use crate::f2::storage::l0::ops::slab::slab_write_part;
use crate::f2::storage::root::stor::PartitionTier;

/// What a slab holds, to see later that nobody added to it.
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
struct DirStamp {
    lsn: u64,
    used: u64,
    rows: u64,
    pages: u64,
}

impl DirStamp {
    fn of(rel: &HostRel, part_id: u32, dir: u32) -> Result<Self, SiftError> {
        let mut stamp = Self::default();
        for page in SlabWalk::new(rel, part_id, dir) {
            let page = page?;
            stamp.lsn = stamp.lsn.wrapping_add(slab_page_lsn(page.bytes()));
            stamp.used += page_used(page.bytes()) as u64;
            stamp.rows += u64::from(page.header.page_rows);
            stamp.pages += 1;
        }
        Ok(stamp)
    }
}

/// A flush of the slab whose directory is at `old_dir`.
#[derive(Debug)]
struct HotFlush<'f, 'r> {
    pages: SlabPages<'r>,
    part_id: u64,
    key_lo: &'f BoundBytes,
    spec: &'f CSiftPartSpec,
    /// `None` without shared memory.
    slab: Option<&'f HotSlab>,
    /// The lock on the partition, while this has it.
    change: &'f mut Option<HeldHeavyLock>,
    old_dir: u32,
    /// The directory that writers use while the part is written.
    active_dir: Option<u32>,
    oldest: u64,
    /// How often writers had changed the slab when it was read.
    epoch: u64,
    stamp: DirStamp,
    /// How many bytes the maintenance step had written at its start. The writers then keep the slab until the size of
    /// the part is known.
    started: Option<u64>,
    part: Option<CPartDesc>,
    sealed: bool,
    published: bool,
}

/// Writes the slab at `dir` of a partition as a part, and returns the part, or one without pages when no row is left.
/// `None` means that this has to wait: rows were added, or the maintenance step has no room for the part.
///
/// The caller holds the partition with `change` and against other flushes.
pub(crate) fn flush_dir<'r>(
    rel: &'r HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &CSiftPartSpec,
    dir: u32,
    started: Option<u64>,
    change: &mut Option<HeldHeavyLock>,
) -> Result<bool, SiftError> {
    let table = HotTable::get()?;
    let held = table.map(|table| table.claim(rel, part_id)).transpose()?.flatten();
    if held.is_none() && started.is_some() && table.is_some() {
        return Ok(false);
    }
    let mut flush = HotFlush {
        pages: SlabPages::new(rel, part_id as u32),
        part_id,
        key_lo,
        spec,
        slab: held.as_deref(),
        change,
        old_dir: dir,
        active_dir: None,
        oldest: 0,
        epoch: 0,
        stamp: DirStamp::default(),
        started,
        part: None,
        sealed: false,
        published: false,
    };
    let done = flush.run();
    if done.is_err() {
        flush.give_up();
    }
    let part = flush.part.take();
    drop(flush);
    drop(held);
    let done = done?;
    if done {
        after_part(rel, part_id, part.as_ref())?;
    }
    Ok(done)
}

/// Tells who waits for it that the slab of a partition became `part`.
pub(crate) fn after_part(rel: &HostRel, part_id: u64, part: Option<&CPartDesc>) -> Result<(), SiftError> {
    cool_part(rel, part_id)?;
    let Some(part) = part else {
        return Ok(());
    };
    let change = match part.level & 0xFF {
        0 => BaseChange::PUBLISHED,
        2 => BaseChange::REBUILT,
        _ => BaseChange::COMPRESSED,
    };
    request_derived(rel, change)
}

impl HotFlush<'_, '_> {
    fn run(&mut self) -> Result<bool, SiftError> {
        self.start()?;
        let Some(part) = self.write_part()? else {
            return Ok(false);
        };
        self.part = (part.header_blk != INVALID_BLOCK_NUMBER).then_some(part);
        if (self.slab.is_some() || self.started.is_some()) && test_fails(c"l0_hot_flush") {
            return Err(SiftError::limit(
                "sift test: the part of a hot flush was written and its publication failed (l0_hot_flush)",
                "Reset sift.test_dsm_fail.",
            ));
        }
        match self.slab {
            Some(slab) => self.publish(slab)?,
            None => self.publish_without_slab()?,
        }
        Ok(true)
    }

    fn start(&mut self) -> Result<(), SiftError> {
        match (self.slab, self.started) {
            (None, None) => return Ok(()),
            (None, Some(_)) => self.stamp = DirStamp::of(self.pages.rel, self.pages.part_id, self.old_dir)?,
            (Some(slab), started) => {
                self.oldest = oldest_xid()?;
                slab.sync(&self.pages, self.old_dir)?;
                if started.is_some() {
                    self.epoch = slab.epoch();
                } else {
                    self.seal(slab)?;
                }
            }
        }
        *self.change = None;
        if self.started.is_none() { gate(L0Gate::HotFlush) } else { Ok(()) }
    }

    fn write_part(&mut self) -> Result<Option<CPartDesc>, SiftError> {
        let (rel, part_id, old_dir, spec) = (self.pages.rel, self.part_id, self.old_dir, self.spec);
        let mut rows = new_rows(spec)?;
        // SAFETY: the relation is open and `spec` that of its parts. Nothing else uses this value while `admit` may.
        {
            let read = crate::storage::l0::ops::slab::read_slab_inner(
                rel,
                part_id,
                old_dir,
                spec,
                None,
                &Pick::default(),
                Some(&mut rows),
            )?;
            let mut admission = None;
            if self.started.is_some() {
                gate(L0Gate::HotFlushPrepare)?;
                let arg = ptr::from_mut(self).cast();
                admission = Some(CPartAdmission { started: 0, before_write: Some(admit), arg });
            }
            slab_write_part(rel, part_id, spec, &mut rows, read.gone, admission.as_ref())
        }
    }

    /// Whether a part of `bytes` may be written now. The writers get their new directory then.
    fn admit(&mut self, bytes: u64) -> Result<bool, SiftError> {
        let lock = PartLock::Change.of(self.pages.rel, self.part_id).hold(LockMode::EXCLUSIVE)?;
        if !self.is_unchanged()? {
            return Ok(false);
        }
        let Some(slab) = self.slab else {
            let has_room = self.has_room(bytes)?;
            *self.change = has_room.then_some(lock);
            return Ok(has_room);
        };
        // SAFETY: the relation is open.
        let new_pages = unsafe {
            (crate::host::bindings().maint.sift_maint_page_write_cost)(
                self.pages.rel.as_ptr(),
                24 + 4 * SIFT_L0_SHARD_ABS_MAX as u64,
            )
        };
        let has_room = self.has_room(bytes.saturating_add(new_pages))?;
        if has_room {
            self.seal(slab)?;
        } else {
            slab.resume(self.old_dir);
        }
        Ok(has_room)
    }

    /// Whether the slab is as it was read. Its writers are kept from it then.
    fn is_unchanged(&self) -> Result<bool, SiftError> {
        let rel = self.pages.rel;
        let entry = part_of_key(rel, self.key_lo)?;
        if entry.part_id != self.part_id || part_tail(rel, &entry)?.l0_head != self.old_dir {
            return Ok(false);
        }
        match self.slab {
            Some(slab) => Ok(slab.pause(Some(self.epoch))),
            None if HotTable::get()?.is_some() => Ok(false),
            None => Ok(DirStamp::of(rel, self.pages.part_id, self.old_dir)? == self.stamp),
        }
    }

    fn has_room(&self, bytes: u64) -> Result<bool, SiftError> {
        let started = self.started.unwrap_or_default() as i64;
        let admission = CPartAdmission { started, before_write: None, arg: ptr::null_mut() };
        let mut ask = PartitionTier {
            partition: (&raw const admission).cast_mut().cast(),
            value: bytes,
            kind: 2,
            mode: 0,
            relation: self.pages.rel.as_ptr().cast(),
            ..Default::default()
        };
        // SAFETY: the relation is open, and the admission lives until the answer.
        { ask.read_result() }?;
        Ok(ask.mode != 0)
    }

    /// Gives the writers a new directory, behind which the old one drains, and closes the pages of the old one.
    fn seal(&mut self, slab: &HotSlab) -> Result<(), SiftError> {
        let rel = self.pages.rel;
        let old = self.pages.read(self.old_dir)?.directory()?;
        let new = L0ShardDirData::empty(usize::from(old.nshards), old.dir_gen + 1, self.old_dir, old.dir_flags);
        let (blk, dir) = dir_create(&mut self.pages, new, self.oldest)?;
        if slab.is_open() {
            slab.pause(None);
        }
        let head = NewSlabHead::new(self.part_id, self.key_lo, blk, dir_totals(&self.pages, &dir, true)?);
        gate(L0Gate::HotSeal)?;
        self.active_dir = Some(blk);
        let entry = part_of_key(rel, self.key_lo)?;
        if entry.part_id == self.part_id {
            head.commit_to(rel, &entry, &part_tail(rel, &entry)?, &mut self.sealed)?;
        } else {
            head.commit(rel, &mut self.sealed)?;
        }
        {
            let _locks = slab.lock_shards();
            slab.install(blk, &dir);
        }
        let old = self.pages.read(self.old_dir)?.directory()?;
        let closed: Vec<_> = old.tails().iter().copied().chain([self.old_dir]).collect();
        for blocks in closed.chunks(SIFT_L0_REC_PAGES) {
            let mut change = self.pages.change()?;
            for &blk in blocks {
                let page = change.open(blk)?;
                seal_slab_page(change.page_mut(page));
            }
            change.finish()?;
        }
        Ok(())
    }

    fn new_head(&self, blk: u32, totals: CL0Totals) -> NewSlabHead<'_> {
        let key_sig = crate::storage::l0::ops::spec_key_sig(self.spec);
        let head = NewSlabHead::new(self.part_id, self.key_lo, blk, totals);
        NewSlabHead { part: self.part.as_ref(), key_sig, ..head }
    }

    /// Puts the part in the place of the old directory, and what writers added since behind it.
    fn publish(&mut self, slab: &HotSlab) -> Result<(), SiftError> {
        let (rel, part) = (self.pages.rel, self.pages.part_id);
        let Some(active) = self.active_dir else {
            return Err(SiftError::invariant("a flush publishes a slab that its writers still use"));
        };
        let lock = PartLock::Change.of(rel, self.part_id).hold(LockMode::EXCLUSIVE)?;
        slab.pause(None);
        let mut dir = self.pages.read(active)?.directory()?;
        let totals = dir_totals(&self.pages, &dir, false)?;
        let mut replacement = None;
        if totals.rows != 0 {
            let blk = self.pages.take()?;
            dir.draining_slab_blk = INVALID_BLOCK_NUMBER;
            dir.dir_gen += 1;
            write_dir(&mut self.pages, blk, &dir, self.oldest)?;
            replacement = Some(blk);
        }
        let head = replacement.map_or((INVALID_BLOCK_NUMBER, CL0Totals::default()), |blk| (blk, totals));
        let mut published = false;
        let committed = self.new_head(head.0, head.1).commit(rel, &mut published);
        self.published = published;
        committed?;
        slab.want_no_flush();
        if let Some(blk) = replacement {
            slab.note_flush(&dir, flush_now_pages());
            slab.install(blk, &dir);
        }
        drop(lock);
        dir_release(rel, part, self.old_dir, true)?;
        match replacement {
            Some(_) => release_pages(rel, &[active]),
            None => dir_release(rel, part, active, false),
        }
    }

    /// Puts the part in the place of the slab, which had no other writer: this still has the partition.
    fn publish_without_slab(&mut self) -> Result<(), SiftError> {
        let rel = self.pages.rel;
        let mut published = false;
        let committed = self.new_head(INVALID_BLOCK_NUMBER, CL0Totals::default()).commit(rel, &mut published);
        self.published = published;
        *self.change = None;
        if published {
            dir_release(rel, self.pages.part_id, self.old_dir, true)?;
        }
        committed
    }

    /// Leaves the slab to its writers after an error.
    fn give_up(&mut self) {
        let rel = self.pages.rel;
        if !self.published {
            if let Some(part) = &mut self.part {
                // SAFETY: the pages of the part are those that this flush wrote, and nothing names them.
                unsafe {
                    sift_compact_release_outputs_quiet(
                        rel,
                        self.part_id,
                        core::slice::from_mut(&mut *ptr::from_mut(part).cast()),
                    )
                };
            }
            if let Some(slab) = self.slab {
                self.reopen(slab);
            }
        }
        note_orphans(rel);
    }

    fn reopen(&self, slab: &HotSlab) {
        let dir = self.active_dir.filter(|_| self.sealed);
        if dir.is_none() && slab.is_open() {
            return;
        }
        crate::storage::common::or_raise(slab.sync(&self.pages, dir.unwrap_or(self.old_dir)));
        if dir.is_some() {
            slab.queue_flush_again();
            crate::storage::common::or_raise(request_slab_flush(self.pages.rel, self.part_id, self.key_lo, true));
        }
    }
}

/// # Safety
/// `flush` is a [`HotFlush`] that nothing else uses until this returns.
unsafe extern "C" fn admit(rel: *mut HostRel, bytes: u64, flush: *mut c_void) -> bool {
    // SAFETY: as the caller promises; only plain values are alive when the error is raised.
    unsafe { crate::manifest::pg_io::pg_call_res(rel.as_ref(), || (*flush.cast::<HotFlush<'_, '_>>()).admit(bytes)) }
}
