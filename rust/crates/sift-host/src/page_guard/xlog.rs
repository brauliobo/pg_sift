//! Safe RAII generic-WAL transaction guard (`XlogGuard` / `XlogTx`).

use core::fmt;

use sift_abi::SIFT_RS_BLCKSZ;

use crate::{Host, RelHandle, SiftError};

use super::{
    BlockNo, CommitProof, MAX_GENERIC_XLOG_PAGES, PageValidator, XlogHandle, XlogImageMode,
};

/// Slot handle returned by [`XlogGuard`] when registering a page (`0..4`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct XlogSlot {
    idx: u8,
    tx_id: u64,
}

impl XlogSlot {
    #[inline]
    pub const fn index(self) -> usize {
        self.idx as usize
    }
}

struct XlogEntry {
    blkno: BlockNo,
    mode: XlogImageMode,
    before: Option<Box<[u8; SIFT_RS_BLCKSZ]>>,
    work: Box<[u8; SIFT_RS_BLCKSZ]>,
}

fn alloc_zeroed_page() -> Box<[u8; SIFT_RS_BLCKSZ]> {
    let v = vec![0u8; SIFT_RS_BLCKSZ];
    match v.into_boxed_slice().try_into() {
        Ok(page) => page,
        Err(_) => unreachable!("vec![0u8; SIFT_RS_BLCKSZ] always has exact length"),
    }
}

fn alloc_page_from(src: &[u8; SIFT_RS_BLCKSZ]) -> Box<[u8; SIFT_RS_BLCKSZ]> {
    let mut page = alloc_zeroed_page();
    page.copy_from_slice(src);
    page
}

/// Safe RAII generic-WAL transaction guard holding at most
/// [`MAX_GENERIC_XLOG_PAGES`] (4) dirty pages.
///
/// - Enforces pre-commit [`PageValidator`] checks in RAM before calling
///   `xlog_stage_page` / `xlog_finish`.
/// - Aborts via `xlog_abort` immediately on any validation or staging error.
/// - Automatically calls `xlog_abort` on `Drop` if dropped without committing.
pub struct XlogGuard<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    handle: Option<XlogHandle>,
    tx_id: u64,
    entries: [Option<XlogEntry>; MAX_GENERIC_XLOG_PAGES],
    len: usize,
}

/// Alias matching the storage blueprint's `XlogTx` terminology.
pub type XlogTx<'a, H> = XlogGuard<'a, H>;

impl<H: Host> fmt::Debug for XlogGuard<'_, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XlogGuard")
            .field("active", &self.handle.is_some())
            .field("tx_id", &self.tx_id)
            .field("registered_pages", &self.len)
            .finish()
    }
}

impl<'a, H: Host> XlogGuard<'a, H> {
    /// Starts a new generic-WAL transaction on `host` for `rel`.
    pub fn start(host: &'a H, rel: RelHandle) -> Result<Self, SiftError> {
        let handle = host.xlog_start(rel)?;
        Ok(Self {
            host,
            rel,
            handle: Some(handle),
            tx_id: handle.0,
            entries: [None, None, None, None],
            len: 0,
        })
    }

    /// Number of distinct pages currently registered (`0..=4`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the underlying host transaction handle while active.
    #[inline]
    pub const fn handle(&self) -> Option<XlogHandle> {
        self.handle
    }

    fn find_slot(&self, blkno: BlockNo) -> Option<XlogSlot> {
        for i in 0..self.len {
            if let Some(entry) = &self.entries[i]
                && entry.blkno == blkno
            {
                return Some(XlogSlot {
                    idx: i as u8,
                    tx_id: self.tx_id,
                });
            }
        }
        None
    }

    fn check_capacity(&self, blkno: BlockNo) -> Result<(), SiftError> {
        if self.len >= MAX_GENERIC_XLOG_PAGES {
            return Err(SiftError::limit(
                format!(
                    "cannot register block {}: generic WAL record exceeds {MAX_GENERIC_XLOG_PAGES}-page limit",
                    blkno.as_u32()
                ),
                "Split the update across multiple XlogGuard transactions.",
            ));
        }
        Ok(())
    }

    fn push_entry(&mut self, entry: XlogEntry) -> XlogSlot {
        let idx = self.len;
        self.entries[idx] = Some(entry);
        self.len += 1;
        XlogSlot {
            idx: idx as u8,
            tx_id: self.tx_id,
        }
    }

    /// Registers a full-image page (`XlogImageMode::FullImage`) initialized to
    /// zeros, performing zero extra disk reads.
    ///
    /// If `blkno` is already registered in this transaction, upgrades its mode
    /// to `FullImage` and returns the existing slot.
    pub fn register_full(&mut self, blkno: BlockNo) -> Result<XlogSlot, SiftError> {
        if let Some(slot) = self.find_slot(blkno) {
            if let Some(entry) = &mut self.entries[slot.index()] {
                entry.mode = XlogImageMode::FullImage;
            }
            return Ok(slot);
        }
        self.check_capacity(blkno)?;
        Ok(self.push_entry(XlogEntry {
            blkno,
            mode: XlogImageMode::FullImage,
            before: None,
            work: alloc_zeroed_page(),
        }))
    }

    /// Registers a full-image page pre-populated from `initial` (zero disk reads).
    ///
    /// If `blkno` is already registered, replaces its working copy with `initial`
    /// and sets `XlogImageMode::FullImage`.
    pub fn register_full_page(
        &mut self,
        blkno: BlockNo,
        initial: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<XlogSlot, SiftError> {
        if let Some(slot) = self.find_slot(blkno) {
            if let Some(entry) = &mut self.entries[slot.index()] {
                entry.mode = XlogImageMode::FullImage;
                entry.work.copy_from_slice(initial);
            }
            return Ok(slot);
        }
        self.check_capacity(blkno)?;
        Ok(self.push_entry(XlogEntry {
            blkno,
            mode: XlogImageMode::FullImage,
            before: None,
            work: alloc_page_from(initial),
        }))
    }

    /// Registers a delta-logged page by reading its current image via
    /// [`Host::read_page`]. Deduplicates by `blkno`.
    pub fn register_delta(&mut self, blkno: BlockNo) -> Result<XlogSlot, SiftError> {
        if let Some(slot) = self.find_slot(blkno) {
            return Ok(slot);
        }
        self.check_capacity(blkno)?;
        let mut before = alloc_zeroed_page();
        self.host.read_page(self.rel, blkno.as_u32(), &mut before)?;
        let work = alloc_page_from(&before);
        Ok(self.push_entry(XlogEntry {
            blkno,
            mode: XlogImageMode::Delta,
            before: Some(before),
            work,
        }))
    }

    /// Registers a delta-logged page using an already-pinned in-RAM before-image
    /// (zero extra disk reads). Deduplicates by `blkno`.
    pub fn register_delta_with_before(
        &mut self,
        blkno: BlockNo,
        before: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<XlogSlot, SiftError> {
        if let Some(slot) = self.find_slot(blkno) {
            return Ok(slot);
        }
        self.check_capacity(blkno)?;
        Ok(self.push_entry(XlogEntry {
            blkno,
            mode: XlogImageMode::Delta,
            before: Some(alloc_page_from(before)),
            work: alloc_page_from(before),
        }))
    }

    fn entry_ref(&self, slot: XlogSlot) -> &XlogEntry {
        assert_eq!(
            slot.tx_id, self.tx_id,
            "XlogSlot belongs to a different XlogGuard transaction"
        );
        let Some(entry) = self.entries.get(slot.index()).and_then(Option::as_ref) else {
            panic!("XlogSlot {} is out of bounds for XlogGuard", slot.idx);
        };
        entry
    }

    fn entry_mut(&mut self, slot: XlogSlot) -> &mut XlogEntry {
        assert_eq!(
            slot.tx_id, self.tx_id,
            "XlogSlot belongs to a different XlogGuard transaction"
        );
        let Some(entry) = self.entries.get_mut(slot.index()).and_then(Option::as_mut) else {
            panic!("XlogSlot {} is out of bounds for XlogGuard", slot.idx);
        };
        entry
    }

    /// Immutable view of a registered slot's working copy.
    #[inline]
    pub fn page(&self, slot: XlogSlot) -> &[u8; SIFT_RS_BLCKSZ] {
        &self.entry_ref(slot).work
    }

    /// Mutable view of a registered slot's working copy (in RAM, never the live
    /// on-disk page until [`Self::commit`] validates and flushes it).
    #[inline]
    pub fn page_mut(&mut self, slot: XlogSlot) -> &mut [u8; SIFT_RS_BLCKSZ] {
        &mut self.entry_mut(slot).work
    }

    /// Original before-image for delta-registered pages (`None` for full images).
    #[inline]
    pub fn before_page(&self, slot: XlogSlot) -> Option<&[u8; SIFT_RS_BLCKSZ]> {
        self.entry_ref(slot).before.as_deref()
    }

    #[inline]
    pub fn slot_blkno(&self, slot: XlogSlot) -> BlockNo {
        self.entry_ref(slot).blkno
    }

    #[inline]
    pub fn slot_mode(&self, slot: XlogSlot) -> XlogImageMode {
        self.entry_ref(slot).mode
    }

    fn abort_inner(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.host.xlog_abort(handle);
        }
    }

    /// Explicitly aborts the transaction without applying any dirty pages.
    #[inline]
    pub fn abort(mut self) {
        self.abort_inner();
    }

    /// Validates every registered page IN RAM with `validator`, stages them to
    /// the host, and commits via `xlog_finish`.
    ///
    /// If any page fails validation (or staging fails), immediately calls
    /// `xlog_abort` and returns `Err(_)` so zero corrupt bytes ever reach disk.
    pub fn commit<V: PageValidator>(mut self, validator: &V) -> Result<CommitProof, SiftError> {
        for i in 0..self.len {
            if let Some(entry) = &self.entries[i] {
                let res = match (entry.mode, entry.before.as_deref()) {
                    (XlogImageMode::Delta, Some(before)) => {
                        validator.validate_delta(entry.blkno, before, &entry.work)
                    }
                    _ => validator.validate_page(entry.blkno, &entry.work),
                };
                if let Err(err) = res {
                    self.abort_inner();
                    return Err(err);
                }
            }
        }

        let Some(handle) = self.handle else {
            return Err(SiftError::Invariant {
                msg: "XlogGuard::commit called on inactive transaction".to_owned(),
            });
        };

        for i in 0..self.len {
            if let Some(entry) = &self.entries[i]
                && let Err(err) = self.host.xlog_stage_page(
                    handle,
                    self.rel,
                    entry.blkno,
                    entry.mode,
                    &entry.work,
                )
            {
                self.abort_inner();
                return Err(err);
            }
        }

        // Consume `handle` before calling `xlog_finish` so `Drop` never double-aborts.
        self.handle = None;
        let lsn = self.host.xlog_finish(handle)?;
        Ok(CommitProof::new(lsn, self.len as u8))
    }
}

impl<H: Host> Drop for XlogGuard<'_, H> {
    fn drop(&mut self) {
        self.abort_inner();
    }
}
