//! Rehoming the metadata slabs that end a file into lower slabs
//! (`src/col/f2/tail_rehome.c`): windows of the partition directory run one at a
//! time under the tail lock until nothing is left in the slabs.

use core::ffi::CStr;

use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

const RELOC_MIN_PCT: u64 = 5;
const RELOC_MIN_BLOCKS: u64 = 256 * 1024 * 1024 / BLCKSZ as u64;

pub static IDLE: &CStr = c"idle";
pub static READER: &CStr = c"reader";
pub static ROOM: &CStr = c"room";
pub static BUSY: &CStr = c"busy";
pub static CHANGED: &CStr = c"changed";
pub static PINNED: &CStr = c"pinned";
pub static LIST: &CStr = c"list";
pub static COMPLETE: &CStr = c"complete";

/// `SiftRehomeStats`; `reason` is one of the strings above.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Stats {
    pub requests: u64,
    pub windows: u64,
    pub holders: u64,
    pub peak_holders: u64,
    pub pages: u64,
    pub peak_pages: u64,
    pub peak_bytes: u64,
    pub peak_writes: u64,
    pub changes: u64,
    pub advances: u64,
    pub before: u64,
    pub after: u64,
    pub moved: u64,
    pub cut: u64,
    pub used: u64,
    pub reusable: u64,
    pub key_advances: u64,
    pub offset_advances: u64,
    pub checkpoints: u64,
    pub checkpoint_pages: u64,
    pub hits: u64,
    pub reads: u64,
    pub dirtied: u64,
    pub written: u64,
    pub wal: u64,
    pub temp_read: u64,
    pub temp_written: u64,
    pub reason: *const core::ffi::c_char,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            requests: 0,
            windows: 0,
            holders: 0,
            peak_holders: 0,
            pages: 0,
            peak_pages: 0,
            peak_bytes: 0,
            peak_writes: 0,
            changes: 0,
            advances: 0,
            before: 0,
            after: 0,
            moved: 0,
            cut: 0,
            used: 0,
            reusable: 0,
            key_advances: 0,
            offset_advances: 0,
            checkpoints: 0,
            checkpoint_pages: 0,
            hits: 0,
            reads: 0,
            dirtied: 0,
            written: 0,
            wal: 0,
            temp_read: 0,
            temp_written: 0,
            reason: IDLE.as_ptr(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Meta {
    pub high_water: u32,
    pub manifest_version: u64,
    pub nscopes: i32,
}

/// What one collected window of the directory holds.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Collected {
    pub holders: i32,
    pub lists: i32,
    pub offset: i32,
    pub scope: i32,
    pub checkpoint: bool,
    pub incomplete: bool,
    pub directory_done: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Lock {
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}

/// The counters a window moves, read before and after it.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Counters {
    pub list_pages: u64,
    pub page_writes: u64,
    pub owner_writes: u64,
    pub owner_peak: u64,
}

/// The server's side of a rehome run.
pub trait Host {
    type Error;

    fn standby_blocks_tail(&mut self) -> Result<bool, Self::Error>;
    fn standby_streams(&mut self) -> Result<bool, Self::Error>;
    fn vacuum_reading(&mut self) -> Result<bool, Self::Error>;
    fn scanned_here(&mut self) -> Result<bool, Self::Error>;
    fn nblocks(&mut self) -> Result<u32, Self::Error>;
    fn check_interrupts(&mut self) -> Result<(), Self::Error>;
    /// Marks the buffer and WAL usage the run's stats start from.
    fn mark_io(&mut self) -> Result<(), Self::Error>;
    fn account_io(&mut self) -> Result<(), Self::Error>;
    fn meta(&mut self) -> Result<Meta, Self::Error>;
    fn same_file(&mut self) -> Result<bool, Self::Error>;

    fn slab_rehome_start(&mut self, high_water: u32) -> Result<u32, Self::Error>;
    fn rehome_cut(&mut self, top: u32, high_water: u32) -> Result<u32, Self::Error>;
    fn rehome_ready(&mut self, top: u32, cut: u32) -> Result<bool, Self::Error>;
    fn slab_room_below(&mut self, cut: u32) -> Result<bool, Self::Error>;
    fn meta_short_below(&mut self, cut: u32) -> Result<u32, Self::Error>;
    fn meta_used_from(&mut self, cut: u32) -> Result<u32, Self::Error>;
    fn reusable_blocks(&mut self) -> Result<u64, Self::Error>;
    fn space(&mut self) -> Result<Space, Self::Error>;
    fn suffix_matured(&mut self, nblocks: u32) -> Result<u64, Self::Error>;

    fn drain_pool_and_reclaim(&mut self) -> Result<(), Self::Error>;
    fn reclaim_exclusive(&mut self) -> Result<(), Self::Error>;
    fn meta_move(&mut self, on: bool) -> Result<(), Self::Error>;
    fn rehome_lists(&mut self, cut: u32) -> Result<u64, Self::Error>;
    fn tail_shrink(&mut self) -> Result<(), Self::Error>;
    /// Whether the owners are all rehomed, and how many this call moved.
    fn rehome_owners(&mut self, cut: u32, cursor: &mut u64) -> Result<(bool, i32), Self::Error>;
    fn collect(&mut self, cut: u32) -> Result<Collected, Self::Error>;
    /// False when the directory changed under the window.
    fn rehome_manifest(&mut self, cut: u32) -> Result<bool, Self::Error>;
    fn rehome_holders(&mut self, cut: u32) -> Result<(), Self::Error>;

    fn open_window(&mut self) -> Result<Lock, Self::Error>;
    fn note_lock_yield(&mut self, lock_skipped: bool) -> Result<(), Self::Error>;
    /// Unlocks and leaves the window's memory context; always runs.
    fn close_window(&mut self) -> Result<(), Self::Error>;
    fn counters(&mut self) -> Result<Counters, Self::Error>;
    /// The bytes the window held, then frees them.
    fn reset_window(&mut self) -> Result<u64, Self::Error>;
    /// Relists the checkpoint partition; false when it changed.
    fn relist_checkpoint(&mut self, version: u64) -> Result<bool, Self::Error>;
    fn report(&mut self, advanced: u64, written: u64) -> Result<(), Self::Error>;
    fn gate(&mut self, finishing: bool) -> Result<(), Self::Error>;
}

/// The blocks of a file that a rehome can give back.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Space {
    pub nblocks: u32,
    pub reusable: u64,
    pub quarantine: u64,
    pub struct_pending: u64,
    pub meta_free: u64,
}

/// `sift_f2_reclaimable_blocks`: the free and pending blocks, and the slack of
/// the slabs from `top` when the slabs below can take their pages.
pub fn reclaimable<H: Host>(host: &mut H, space: &Space, high_water: u32, top: u32) -> Result<u64, H::Error> {
    let hw = high_water.min(space.nblocks);
    let mut total =
        space.reusable + space.quarantine + space.struct_pending + u64::from(space.nblocks.saturating_sub(high_water));
    if top != INVALID_BLOCK_NUMBER && hw > top && space.reusable >= u64::from(host.meta_short_below(top)?) {
        let used = host.meta_used_from(top)?;
        if hw - top > used {
            total += u64::from(hw - top - used).min(space.meta_free);
        }
    }
    Ok(total)
}

/// Whether what a rehome gives back is worth the tail lock.
pub fn significant<H: Host>(host: &mut H, high_water: u32, top: u32) -> Result<bool, H::Error> {
    let space = host.space()?;
    let free = reclaimable(host, &space, high_water, top)?;
    Ok(free > 0 && high_water > 0 && (free >= RELOC_MIN_BLOCKS || free * 100 >= u64::from(high_water) * RELOC_MIN_PCT))
}

/// A completed rehome left nothing more worth moving (`sift_f2_tail_rehome_settled`).
pub fn settled<H: Host>(host: &mut H) -> Result<bool, H::Error> {
    let meta = host.meta()?;
    let top = host.slab_rehome_start(meta.high_water)?;
    Ok(top == INVALID_BLOCK_NUMBER || !significant(host, meta.high_water, top)?)
}

#[derive(Debug, Default)]
struct Rehome {
    hw: u32,
    top: u32,
    cut: u32,
    version: u64,
    owner_cursor: u64,
    owners: bool,
    finish: bool,
    deferred: bool,
    checkpoint: bool,
    dirty: bool,
}

struct Run<'a, H: Host> {
    host: &'a mut H,
    stats: &'a mut Stats,
    state: Rehome,
}

impl<H: Host> Run<'_, H> {
    fn reason(&mut self, reason: &'static CStr) {
        self.stats.reason = reason.as_ptr();
    }

    fn defer(&mut self, reason: &'static CStr) {
        self.state.deferred = true;
        self.reason(reason);
    }

    fn changed(&mut self) {
        self.stats.changes += 1;
        self.defer(CHANGED);
    }

    /// Picks the slabs to empty and the block their pages move below.
    fn begin(&mut self, meta: &Meta) -> Result<bool, H::Error> {
        let top = self.host.slab_rehome_start(meta.high_water)?;
        self.state.top = top;
        if top == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let cut = self.host.rehome_cut(top, meta.high_water)?;
        (self.state.hw, self.state.cut) = (meta.high_water, cut);
        let mut shortage = self.host.meta_short_below(cut)?;
        if shortage == 0 && self.host.meta_used_from(cut)? == 0 {
            return Ok(false);
        }
        while shortage > 0 && !self.host.slab_room_below(cut)? {
            let left = self.host.meta_short_below(cut)?;
            if left >= shortage {
                self.reason(ROOM);
                return Ok(false);
            }
            shortage = left;
        }
        if self.stats.windows == 0 {
            self.stats.before = u64::from(meta.high_water);
            self.stats.cut = u64::from(cut);
            self.stats.used = u64::from(self.host.meta_used_from(cut)?);
            self.stats.reusable = self.host.reusable_blocks()?;
        }
        Ok(true)
    }

    /// Whether the window can go on with the slabs the run began with.
    fn resume(&mut self, meta: &Meta) -> Result<bool, H::Error> {
        if self.state.hw == 0 {
            return self.begin(meta);
        }
        let same = self.host.same_file()?
            && meta.high_water == self.state.hw
            && meta.manifest_version == self.state.version
            && self.host.rehome_ready(self.state.top, self.state.cut)?;
        if !same {
            self.changed();
        }
        Ok(same)
    }

    fn finish(&mut self) -> Result<(), H::Error> {
        let cut = self.state.cut;
        if self.host.meta_used_from(cut)? != 0 {
            self.stats.moved += self.host.rehome_lists(cut)?;
        }
        self.host.meta_move(false)?;
        if self.host.meta_used_from(cut)? != 0 {
            self.reason(PINNED);
            return Ok(());
        }
        self.host.tail_shrink()?;
        self.host.tail_shrink()?;
        self.stats.after = u64::from(self.host.meta()?.high_water);
        self.reason(COMPLETE);
        Ok(())
    }

    fn owners(&mut self) -> Result<(), H::Error> {
        let (done, moved) = self.host.rehome_owners(self.state.cut, &mut self.state.owner_cursor)?;
        self.state.finish = done;
        self.stats.moved += u64::from(moved.unsigned_abs());
        if moved != 0 {
            self.host.reclaim_exclusive()?;
        }
        Ok(())
    }

    /// One window of the directory; `None` ends the run, otherwise the holders moved.
    fn directory(&mut self, meta: &Meta) -> Result<Option<u64>, H::Error> {
        let got = self.host.collect(self.state.cut)?;
        let split = got.offset != 0 && got.lists > 0;
        self.stats.key_advances += u64::from((got.lists - i32::from(split)).unsigned_abs());
        self.stats.offset_advances += u64::from(got.offset != 0);
        if got.checkpoint {
            self.state.checkpoint = true;
            self.state.version = meta.manifest_version;
            return Ok(None);
        }
        if got.incomplete {
            self.defer(LIST);
            return Ok(None);
        }
        let before = self.host.meta_used_from(self.state.cut)?;
        if !self.host.rehome_manifest(self.state.cut)? {
            self.changed();
            return Ok(None);
        }
        self.host.rehome_holders(self.state.cut)?;
        let after = self.host.meta_used_from(self.state.cut)?;
        let delta = before.saturating_sub(after);
        self.stats.moved += u64::from(delta);
        self.state.dirty = delta > 0 || self.host.meta()?.manifest_version != meta.manifest_version;
        self.state.owners = got.directory_done && got.scope == meta.nscopes;
        Ok(Some(u64::from(got.holders.unsigned_abs())))
    }

    /// Whether another window follows.
    fn window(&mut self) -> Result<bool, H::Error> {
        if self.host.standby_blocks_tail()? || self.host.vacuum_reading()? {
            self.reason(READER);
            self.state.deferred = self.state.hw != 0;
            return Ok(false);
        }
        if self.state.hw == 0 || self.state.dirty || self.state.owners || self.state.finish {
            self.host.drain_pool_and_reclaim()?;
            self.state.dirty = false;
        }
        let meta = self.host.meta()?;
        if !self.resume(&meta)? {
            return Ok(false);
        }
        self.host.meta_move(true)?;
        if self.state.finish {
            self.finish()?;
            return Ok(false);
        }
        let mut holders = 0;
        if self.state.owners {
            self.owners()?;
        } else {
            match self.directory(&meta)? {
                Some(moved) => holders = moved,
                None => return Ok(self.state.checkpoint),
            }
        }
        self.state.version = self.host.meta()?.manifest_version;
        self.stats.holders += holders;
        self.stats.peak_holders = self.stats.peak_holders.max(holders);
        self.stats.windows += 1;
        self.stats.advances += u64::from(!self.state.finish);
        Ok(true)
    }

    fn note_window(&mut self, was: &Counters, bytes: u64) -> Result<(), H::Error> {
        let now = self.host.counters()?;
        let pages = now.list_pages - was.list_pages;
        let owners = if now.owner_writes != was.owner_writes { now.owner_peak } else { 0 };
        self.stats.pages += pages;
        self.stats.peak_pages = self.stats.peak_pages.max(pages);
        self.stats.peak_bytes = self.stats.peak_bytes.max(bytes + owners);
        self.stats.peak_writes = self.stats.peak_writes.max(now.page_writes - was.page_writes);
        Ok(())
    }

    /// Relists the split partition outside the tail lock; false when it changed.
    fn checkpoint(&mut self) -> Result<bool, H::Error> {
        let was = self.host.counters()?.list_pages;
        let relisted = self.host.relist_checkpoint(self.state.version)?;
        self.stats.checkpoints += 1;
        self.stats.checkpoint_pages += self.host.counters()?.list_pages - was;
        self.state.checkpoint = false;
        self.state.version += 1;
        if !relisted {
            self.changed();
        }
        Ok(relisted)
    }

    /// Locks, runs one window and unlocks; whether another step follows.
    fn step(&mut self, lock_skipped: &mut bool) -> Result<bool, H::Error> {
        let was = self.host.counters()?;
        let holders = self.stats.holders;
        self.host.check_interrupts()?;
        self.stats.requests += 1;
        let lock = self.host.open_window()?;
        if lock.lock_skipped || lock.standby_skipped {
            self.host.note_lock_yield(lock.lock_skipped)?;
            *lock_skipped |= lock.lock_skipped;
            self.state.deferred = lock.lock_skipped || self.state.hw != 0;
            self.reason(if lock.standby_skipped { READER } else { BUSY });
            return Ok(false);
        }
        let more = self.window();
        self.host.close_window()?;
        let more = more?;
        let bytes = self.host.reset_window()?;
        self.note_window(&was, bytes)?;
        if more && self.state.checkpoint {
            return self.checkpoint();
        }
        let written = self.host.counters()?.page_writes - was.page_writes;
        self.host.report(self.stats.holders - holders, written)?;
        if more && self.stats.windows == 1 {
            self.host.gate(false)?;
        }
        if more && self.state.finish {
            self.host.gate(true)?;
        }
        Ok(more)
    }

    fn eligible(&mut self) -> Result<Option<bool>, H::Error> {
        if self.host.standby_blocks_tail()? || self.host.scanned_here()? || self.host.vacuum_reading()? {
            self.reason(READER);
            return Ok(Some(true));
        }
        let meta = self.host.meta()?;
        let top = self.host.slab_rehome_start(meta.high_water)?;
        if top == INVALID_BLOCK_NUMBER || !significant(self.host, meta.high_water, top)? {
            return Ok(Some(true));
        }
        if self.host.standby_streams()? {
            let nblocks = self.host.nblocks()?;
            let matured = self.host.suffix_matured(nblocks)?;
            if self.host.reusable_blocks()? == 0 && matured == 0 && nblocks <= meta.high_water {
                return Ok(Some(true));
            }
        }
        Ok(None)
    }
}

/// `sift_f2_tail_rehome_run`: false when the rest is left to a later pass.
pub fn run<H: Host>(host: &mut H, stats: &mut Stats, lock_skipped: &mut bool) -> Result<bool, H::Error> {
    let mut run = Run { host, stats, state: Rehome::default() };
    if let Some(done) = run.eligible()? {
        return Ok(done);
    }
    run.host.mark_io()?;
    while run.step(lock_skipped)? {}
    run.host.account_io()?;
    Ok(!run.state.deferred)
}
