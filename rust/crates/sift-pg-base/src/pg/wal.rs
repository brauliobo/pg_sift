//! A write-ahead log record during replay, and the pages that it changes.

use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{FIRST_NORMAL_XID, INVALID_BUFFER};
use sift_host::SiftError;
use sift_page::PageBytes;
use sift_pg_sys::pg::{
    self, DecodedBkpBlock, DecodedXLogRecord, HotStandbyState, ReadBufferMode, RelFileLocator, StringInfoData,
    XLogReaderState, XLogRedoAction,
};

use super::guard;
use super::pages::{BufferPin, Exclusive};
use crate::guard::opt_slice;

/// What replay needs of the page before the record changes it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RedoRead {
    /// Its content.
    Content,
    /// Nothing: the record writes all of it.
    New,
    /// Its content, or zeros where it is missing or damaged.
    ContentOrZeros,
}

/// The record that a WAL reader stands at.
#[derive(Copy, Clone, Debug)]
pub struct WalRecord<'r> {
    reader: NonNull<XLogReaderState>,
    decoded: NonNull<DecodedXLogRecord>,
    of: PhantomData<&'r XLogReaderState>,
}

impl<'r> WalRecord<'r> {
    /// # Safety
    /// Call on the backend thread. `reader` holds a decoded record and stays at it for the lifetime.
    pub const unsafe fn new(reader: *mut XLogReaderState) -> Self {
        // SAFETY: the caller passes a reader with its record.
        unsafe {
            Self {
                reader: NonNull::new_unchecked(reader),
                decoded: NonNull::new_unchecked((*reader).record),
                of: PhantomData,
            }
        }
    }

    /// The operation of the resource manager, without the bits that PostgreSQL keeps for itself.
    pub const fn op(&self) -> u8 {
        // SAFETY: the record stays decoded for the lifetime.
        unsafe { (*self.decoded.as_ptr()).header.xl_info & !(pg::XLR_INFO_MASK as u8) }
    }

    /// The data that belongs to no block.
    pub fn data(&self) -> &'r [u8] {
        let record = self.decoded.as_ptr();
        // SAFETY: the record stays decoded for the lifetime and nothing writes its data.
        unsafe { opt_slice((*record).main_data.cast(), (*record).main_data_len as usize) }
    }

    fn block(&self, id: u8) -> Option<&'r DecodedBkpBlock> {
        let record = self.decoded.as_ptr();
        // SAFETY: the record has the references up to `max_block_id`, and sets every field that is read here in those
        // that are used. Nothing changes them for the lifetime.
        let block = unsafe {
            let blocks = (&raw const (*record).blocks).cast::<DecodedBkpBlock>();
            (i32::from(id) <= (*record).max_block_id).then(|| &*blocks.add(usize::from(id)))
        };
        block.filter(|block| block.in_use)
    }

    pub fn has_block(&self, id: u8) -> bool {
        self.block(id).is_some()
    }

    /// Whether the record writes the whole page of the block `id`.
    pub fn makes_block(&self, id: u8) -> bool {
        self.block(id).is_some_and(|block| block.flags & pg::BKPBLOCK_WILL_INIT as u8 != 0)
    }

    /// The data of the block `id`; none when the record holds an image of the page in its place.
    pub fn block_data(&self, id: u8) -> Option<&'r [u8]> {
        let block = self.block(id).filter(|block| block.has_data)?;
        // SAFETY: a used reference with data points to `data_len` bytes, which nothing writes.
        Some(unsafe { opt_slice(block.data.cast(), usize::from(block.data_len)) })
    }

    /// The number of the block `id` in its relation.
    pub fn block_number(&self, id: u8) -> Option<u32> {
        self.block(id).map(|block| block.blkno)
    }

    /// Locks the page of the block `id`.
    pub fn redo(&self, id: u8, read: RedoRead) -> Result<RedoBlock, SiftError> {
        let mode = match read {
            RedoRead::Content => ReadBufferMode::RBM_NORMAL,
            RedoRead::New => ReadBufferMode::RBM_ZERO_AND_LOCK,
            RedoRead::ContentOrZeros => ReadBufferMode::RBM_ZERO_ON_ERROR,
        };
        let mut buffer = INVALID_BUFFER;
        let to = &raw mut buffer;
        // SAFETY: the reader stands at the record, and `to` takes the buffer.
        let action = guard(|| unsafe { pg::XLogReadBufferForRedoExtended(self.reader.as_ptr(), id, mode, false, to) })?;
        let page = (buffer != INVALID_BUFFER).then(|| Exclusive(BufferPin::new(buffer)));
        // SAFETY: the reader stays at the record.
        let end = unsafe { (*self.reader.as_ptr()).EndRecPtr };
        Ok(RedoBlock { page, change: action == XLogRedoAction::BLK_NEEDS_REDO, end })
    }
}

/// A block of a record during replay. Its page is locked until this is dropped, also when it needs no change: a record
/// with several blocks holds all of them until the last one is changed, so that no query on a standby sees a part of it.
pub struct RedoBlock {
    page: Option<Exclusive>,
    change: bool,
    end: u64,
}

impl RedoBlock {
    /// The page when the record still has to change it.
    pub fn page(&mut self) -> Option<RedoPage<'_>> {
        let page = self.page.as_ref().filter(|_| self.change)?;
        Some(RedoPage { page, end: self.end, alone: PhantomData })
    }
}

impl core::fmt::Debug for RedoBlock {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RedoBlock").field("change", &self.change).finish_non_exhaustive()
    }
}

/// A page that the record changes. [`RedoPage::finish`] keeps the change.
pub struct RedoPage<'b> {
    page: &'b Exclusive,
    end: u64,
    alone: PhantomData<&'b mut PageBytes>,
}

impl core::fmt::Debug for RedoPage<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RedoPage").field("end", &self.end).finish_non_exhaustive()
    }
}

impl Deref for RedoPage<'_> {
    type Target = PageBytes;

    fn deref(&self) -> &PageBytes {
        // SAFETY: the pin keeps the page in place, and the exclusive lock keeps others out.
        unsafe { &*pg::BufferGetPage(self.page.0.buffer()).cast() }
    }
}

impl DerefMut for RedoPage<'_> {
    fn deref_mut(&mut self) -> &mut PageBytes {
        // SAFETY: the pin keeps the page in place, and the exclusive lock keeps others out.
        unsafe { &mut *pg::BufferGetPage(self.page.0.buffer()).cast() }
    }
}

impl RedoPage<'_> {
    /// Makes the page an empty one with `special` bytes at its end.
    pub fn init(&mut self, special: usize) {
        let page = ptr::from_mut::<PageBytes>(self).cast();
        // SAFETY: `page` is a whole page of this buffer.
        unsafe { pg::PageInit(page, size_of::<PageBytes>(), special) }
    }

    /// Marks the page as changed by the record.
    pub fn finish(mut self) {
        let end = self.end;
        self[..4].copy_from_slice(&((end >> 32) as u32).to_ne_bytes());
        self[4..8].copy_from_slice(&(end as u32).to_ne_bytes());
        // SAFETY: the buffer is pinned and exclusively locked.
        unsafe { pg::MarkBufferDirty(self.page.0.buffer()) }
    }
}

/// A value in the data of a record, which has no alignment and the byte order of the machine.
pub trait WalField: Sized {
    fn at(data: &[u8], at: usize) -> Self;
}

macro_rules! wal_int {
    ($($int:ty)*) => {$(
        impl WalField for $int {
            fn at(data: &[u8], at: usize) -> Self {
                Self::from_ne_bytes(core::array::from_fn(|i| data[at + i]))
            }
        }
    )*};
}
wal_int!(u8 u16 u32 u64);

impl<T: WalField, const N: usize> WalField for [T; N] {
    fn at(data: &[u8], at: usize) -> Self {
        core::array::from_fn(|i| T::at(data, at + i * size_of::<T>()))
    }
}

impl WalField for CRelFileLocator {
    fn at(data: &[u8], at: usize) -> Self {
        let [spc_oid, db_oid, rel_number] = WalField::at(data, at);
        Self { spc_oid, db_oid, rel_number }
    }
}

/// The record at the start of `$data`, which holds all of it, from the names of its fields.
#[macro_export]
macro_rules! wal_record {
    ($data:expr, $record:ident { $($field:ident),* $(,)? }) => {{
        let data: &[u8] = $data;
        $record { $($field: $crate::pg::wal::WalField::at(data, core::mem::offset_of!($record, $field))),* }
    }};
}

/// The text for the data of a record that begins with a `T`.
pub fn describe<T>(data: &[u8], of: impl FnOnce(&[u8]) -> String) -> String {
    if data.len() < size_of::<T>() { format!("short record of {} bytes", data.len()) } else { of(data) }
}

/// On a standby, ends the queries that still see what the record removes: those with a snapshot older than `horizon`.
///
/// Only for the replay of a record.
pub fn resolve_snapshot_conflict(horizon: u32, rel: &CRelFileLocator) -> Result<(), SiftError> {
    // SAFETY: a variable of the startup process, read on its own thread.
    let standby = unsafe { pg::standbyState }.0 >= HotStandbyState::STANDBY_SNAPSHOT_PENDING.0;
    if !standby || horizon < FIRST_NORMAL_XID {
        return Ok(());
    }
    let rel = RelFileLocator { spcOid: rel.spc_oid, dbOid: rel.db_oid, relNumber: rel.rel_number };
    // SAFETY: the call takes plain values.
    Ok(guard(|| unsafe { pg::ResolveRecoveryConflictWithSnapshot(horizon, false, rel) })?)
}

/// The text that describes a record.
#[derive(Debug)]
pub struct WalText<'t>(&'t mut StringInfoData);

impl<'t> WalText<'t> {
    /// # Safety
    /// Call on the backend thread. `text` is a live string that nothing else uses during the lifetime.
    pub const unsafe fn new(text: *mut StringInfoData) -> Self {
        // SAFETY: the caller passes a live string.
        Self(unsafe { &mut *text })
    }

    pub fn push(&mut self, text: &str) -> Result<(), SiftError> {
        let to = &raw mut *self.0;
        // SAFETY: the string is live, and the bytes are copied.
        Ok(guard(|| unsafe { pg::appendBinaryStringInfo(to, text.as_ptr().cast(), text.len() as i32) })?)
    }
}
