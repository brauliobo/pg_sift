//! The pages of a PostgreSQL relation, read and changed through shared buffers.

use core::ffi::c_void;
use core::marker::PhantomData;
use core::ops::Deref;
use core::{fmt, mem, ptr};

use sift_abi::pg::INVALID_BUFFER;
use sift_host::{BlockNo, RelHandle, SiftError};
use sift_page::{EditSlot, Fork, MAX_EDIT_PAGES, PageAt, PageBytes, PageEdit, PageEditor};
use sift_page::{PageId, PageSource, PinnedPage};
use sift_pg_sys::pg::{
    self, BlockNumber, Buffer, BufferAccessStrategy, BufferAccessStrategyType, BufferLockMode, ForkNumber,
    GenericXLogState, ReadBufferMode, ReadStream,
};

use super::{externs, guard};

const RING_KB: i32 = 2048;

const fn fork_number(fork: Fork) -> ForkNumber {
    match fork {
        Fork::Main => ForkNumber::MAIN_FORKNUM,
        Fork::Fsm => ForkNumber::FSM_FORKNUM,
        Fork::VisibilityMap => ForkNumber::VISIBILITYMAP_FORKNUM,
        Fork::Init => ForkNumber::INIT_FORKNUM,
    }
}

/// A pinned buffer of this backend.
#[derive(Debug)]
pub struct BufferPin(Buffer, PhantomData<*mut ()>);

impl BufferPin {
    pub(super) const fn new(buffer: Buffer) -> Self {
        Self(buffer, PhantomData)
    }

    pub(super) const fn buffer(&self) -> Buffer {
        self.0
    }

    fn lock(&self, mode: BufferLockMode) -> Result<(), SiftError> {
        // SAFETY: this value holds a pin.
        Ok(guard(|| unsafe { pg::LockBuffer(self.0, mode) })?)
    }

    fn unlock(&self) {
        // SAFETY: this value holds a pin, and releasing a lock raises nothing.
        unsafe { pg::LockBuffer(self.0, BufferLockMode::BUFFER_LOCK_UNLOCK) }
    }
}

impl Drop for BufferPin {
    fn drop(&mut self) {
        // SAFETY: this value owns one pin, and no lock outlives its borrow.
        unsafe { sift_pg_sys::pg::ReleaseBuffer(self.0) }
    }
}

/// Waits for the lock of a page, with a mode of [`BufferLock`](super::types::BufferLock), numbered alike for every
/// server version.
///
/// # Safety
/// This backend holds a pin of `buffer` and no lock of it.
pub unsafe fn lock_buffer(buffer: Buffer, mode: i32) -> Result<(), SiftError> {
    let mode = if mode == super::types::BufferLock::SHARE.as_raw() {
        BufferLockMode::BUFFER_LOCK_SHARE
    } else {
        BufferLockMode::BUFFER_LOCK_EXCLUSIVE
    };
    // SAFETY: the caller holds the pin.
    Ok(guard(|| unsafe { pg::LockBuffer(buffer, mode) })?)
}

/// # Safety
/// This backend holds a pin and a lock of `buffer`.
pub unsafe fn unlock_buffer(buffer: Buffer) {
    // SAFETY: the caller holds the pin and the lock, so there is a lock to release.
    unsafe { pg::LockBuffer(buffer, BufferLockMode::BUFFER_LOCK_UNLOCK) }
}

/// The bytes of a pinned page, share-locked until dropped.
#[derive(Debug)]
pub struct SharedPage<'p>(&'p BufferPin);

impl Deref for SharedPage<'_> {
    type Target = PageBytes;

    fn deref(&self) -> &PageBytes {
        // SAFETY: the pin keeps the page in place, and the lock keeps writers out.
        unsafe { &*pg::BufferGetPage(self.0.0).cast() }
    }
}

impl Drop for SharedPage<'_> {
    fn drop(&mut self) {
        self.0.unlock();
    }
}

impl PinnedPage for BufferPin {
    type Bytes<'p> = SharedPage<'p>;

    fn read(&self) -> Result<SharedPage<'_>, SiftError> {
        self.lock(BufferLockMode::BUFFER_LOCK_SHARE)?;
        Ok(SharedPage(self))
    }
}

/// A page that this value pins and share-locks.
#[derive(Debug)]
pub struct LockedPage(BufferPin);

impl LockedPage {
    pub(crate) fn read(rel: &sift_abi::HostRel, block: u32) -> Result<Self, SiftError> {
        let mut buffer = INVALID_BUFFER;
        // SAFETY: the relation is open, and the lock is taken on the buffer that was just pinned.
        let locked = guard(|| unsafe {
            buffer = pg::ReadBuffer(rel.as_ptr().cast(), block);
            pg::LockBuffer(buffer, BufferLockMode::BUFFER_LOCK_SHARE);
        });
        let pin = (buffer != INVALID_BUFFER).then(|| BufferPin::new(buffer));
        locked?;
        pin.map(Self).ok_or_else(|| SiftError::invariant(format!("block {block} was read into no buffer")))
    }

    pub(crate) fn bytes(&self) -> *const PageBytes {
        // SAFETY: this value holds a pin.
        unsafe { pg::BufferGetPage(self.0.0) }.cast()
    }
}

impl Drop for LockedPage {
    fn drop(&mut self) {
        self.0.unlock();
    }
}

/// Names the error for a page that is not what its reader expects, or for a link to no page, which has no expected one.
pub type Refuse = fn(&PgPages<'_>, PageAt, Option<PageId>, SiftError) -> SiftError;

/// How long runs of pages are read.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum Runs {
    /// For a query. A run that would fill much of the buffer pool goes through a ring.
    #[default]
    Query,
    /// For maintenance: through the ring and at the pace of VACUUM.
    Maintenance,
}

/// The pages of an open relation.
#[derive(Copy, Clone, Debug)]
pub struct PgPages<'r> {
    rel: RelHandle,
    refuse: Refuse,
    runs: Runs,
    open: PhantomData<&'r RelHandle>,
}

impl PgPages<'_> {
    /// # Safety
    /// Call on the backend thread. `rel` is open and stays so for the lifetime, and the pins are
    /// dropped before the resource owner that is current when they are taken.
    pub const unsafe fn new(rel: RelHandle, refuse: Refuse) -> Self {
        Self { rel, refuse, runs: Runs::Query, open: PhantomData }
    }

    pub const fn with_runs(self, runs: Runs) -> Self {
        Self { runs, ..self }
    }

    pub const fn rel(&self) -> RelHandle {
        self.rel
    }

    fn buffer(&self, at: PageAt, mode: ReadBufferMode) -> Result<BufferPin, SiftError> {
        let block = at.block.as_u32();
        if block == sift_abi::pg::INVALID_BLOCK_NUMBER {
            let found = SiftError::corrupt_index(format!("A link names the invalid block number {block}."));
            return Err((self.refuse)(self, at, None, found));
        }
        // SAFETY: `new` got an open relation and the promise about resource owners.
        let buffer = guard(|| unsafe {
            externs::sift_progress_requests(1);
            let ring = externs::sift_maint_ring.cast();
            let buffer = pg::ReadBufferExtended(self.rel.as_raw().cast(), fork_number(at.fork), block, mode, ring);
            externs::sift_progress_page();
            buffer
        })?;
        Ok(BufferPin::new(buffer))
    }
}

impl PageSource for PgPages<'_> {
    type Page = BufferPin;

    fn blocks(&self, fork: Fork) -> Result<u32, SiftError> {
        // SAFETY: `rel` is open for the lifetime of `self`.
        Ok(guard(|| unsafe { pg::RelationGetNumberOfBlocksInFork(self.rel.as_raw().cast(), fork_number(fork)) })?)
    }

    fn pin(&self, at: PageAt) -> Result<BufferPin, SiftError> {
        self.buffer(at, ReadBufferMode::RBM_NORMAL)
    }

    fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError> {
        // SAFETY: `rel` is open for the lifetime of `self`; a prefetch takes no pin.
        guard(|| unsafe {
            for block in blocks {
                pg::PrefetchBuffer(self.rel.as_raw().cast(), fork_number(fork), block.as_u32());
            }
        })?;
        Ok(())
    }

    fn misses(&self) -> u64 {
        // SAFETY: a counter of this backend, read on its own thread.
        let usage = unsafe { &*(&raw const pg::pgBufferUsage) };
        (usage.shared_blks_read + usage.local_blks_read) as u64
    }

    fn visit(
        &self,
        fork: Fork,
        mut blocks: &mut dyn Iterator<Item = BlockNo>,
        each: &mut dyn FnMut(BlockNo, &PageBytes) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let stream = Stream::open(self, fork, &mut blocks)?;
        while let Some((block, pin)) = stream.next(self.runs)? {
            each(block, &SharedPage(&pin))?;
        }
        Ok(())
    }

    fn refuse(&self, at: Option<PageAt>, expected: PageId, found: SiftError) -> SiftError {
        match at {
            Some(at) => (self.refuse)(self, at, Some(expected), found),
            None => found,
        }
    }
}

type Blocks<'b> = &'b mut dyn Iterator<Item = BlockNo>;

unsafe extern "C-unwind" fn next_block(_: *mut ReadStream, blocks: *mut c_void, _: *mut c_void) -> BlockNumber {
    // SAFETY: `Stream` borrows the iterator for as long as the read stream exists.
    let blocks = unsafe { &mut *blocks.cast::<Blocks<'_>>() };
    blocks.next().map_or(sift_abi::pg::INVALID_BLOCK_NUMBER, BlockNo::as_u32)
}

/// A read stream of PostgreSQL and the ring it reads through.
struct Stream<'b> {
    stream: *mut ReadStream,
    own_ring: BufferAccessStrategy,
    blocks: PhantomData<Blocks<'b>>,
}

impl<'b> Stream<'b> {
    fn open(pages: &PgPages<'_>, fork: Fork, blocks: &mut Blocks<'b>) -> Result<Self, SiftError> {
        let count = blocks.size_hint().0;
        let maintenance = if pages.runs == Runs::Maintenance { pg::READ_STREAM_MAINTENANCE } else { 0 };
        let flags = pg::READ_STREAM_FULL | pg::READ_STREAM_SEQUENTIAL | pg::READ_STREAM_USE_BATCHING | maintenance;
        let blocks = (&raw mut *blocks).cast::<c_void>();
        // SAFETY: the relation is open, the iterator outlives the stream, and it reads no pages itself.
        let (stream, own_ring) = guard(|| unsafe {
            externs::sift_progress_requests(count as u64);
            let ring = match pages.runs {
                Runs::Maintenance => Some(BufferAccessStrategyType::BAS_VACUUM),
                Runs::Query => {
                    (count >= (pg::NBuffers as usize / 4).max(16)).then_some(BufferAccessStrategyType::BAS_BULKREAD)
                }
            };
            let shared: BufferAccessStrategy = externs::sift_maint_ring.cast();
            let own_ring = match ring {
                Some(BufferAccessStrategyType::BAS_BULKREAD) if shared.is_null() => {
                    pg::GetAccessStrategyWithSize(BufferAccessStrategyType::BAS_BULKREAD, RING_KB)
                }
                Some(kind) if shared.is_null() => pg::GetAccessStrategy(kind),
                _ => ptr::null_mut(),
            };
            let ring = if own_ring.is_null() { shared } else { own_ring };
            let rel = pages.rel.as_raw().cast();
            let fork = fork_number(fork);
            (pg::read_stream_begin_relation(flags, ring, rel, fork, Some(next_block), blocks, 0), own_ring)
        })?;
        Ok(Self { stream, own_ring, blocks: PhantomData })
    }

    /// The next page, share-locked. The caller unlocks it.
    fn next(&self, runs: Runs) -> Result<Option<(BlockNo, BufferPin)>, SiftError> {
        // SAFETY: the stream is open, and its buffers arrive pinned.
        let (block, buffer) = guard(|| unsafe {
            if runs == Runs::Maintenance {
                externs::sift_f2_pace_pages(1);
            }
            let buffer = pg::read_stream_next_buffer(self.stream, ptr::null_mut());
            if buffer == INVALID_BUFFER {
                return (0, buffer);
            }
            externs::sift_progress_page();
            pg::LockBuffer(buffer, BufferLockMode::BUFFER_LOCK_SHARE);
            (pg::BufferGetBlockNumber(buffer), buffer)
        })?;
        Ok((buffer != INVALID_BUFFER).then(|| (BlockNo::new(block), BufferPin::new(buffer))))
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        // SAFETY: both are owned here, and the stream goes before its ring.
        unsafe {
            pg::read_stream_end(self.stream);
            if !self.own_ring.is_null() {
                pg::FreeAccessStrategy(self.own_ring);
            }
        }
    }
}

/// A buffer locked for changes until dropped.
pub(super) struct Exclusive(pub(super) BufferPin);

impl Drop for Exclusive {
    fn drop(&mut self) {
        self.0.unlock();
    }
}

/// A change of up to [`MAX_EDIT_PAGES`] pages in one generic WAL record.
pub struct WalEdit<'r> {
    of: PgPages<'r>,
    state: *mut GenericXLogState,
    pages: Vec<(&'r mut PageBytes, Exclusive)>,
}

impl fmt::Debug for WalEdit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WalEdit").field("pages", &self.pages.len()).finish_non_exhaustive()
    }
}

impl<'r> PageEditor for PgPages<'r> {
    type Edit = WalEdit<'r>;

    fn edit(&self) -> Result<WalEdit<'r>, SiftError> {
        // SAFETY: `rel` is open for the lifetime of `self`.
        let state = guard(|| unsafe { pg::GenericXLogStart(self.rel.as_raw().cast()) })?;
        Ok(WalEdit { of: *self, state, pages: Vec::with_capacity(MAX_EDIT_PAGES) })
    }
}

impl WalEdit<'_> {
    fn register(&mut self, page: Exclusive, flags: i32) -> Result<EditSlot, SiftError> {
        if self.pages.len() == MAX_EDIT_PAGES {
            return Err(SiftError::invariant(format!("an edit holds at most {MAX_EDIT_PAGES} pages")));
        }
        // SAFETY: the edit is open and the buffer is locked. The image lives as long as the edit, which
        // alone reaches it.
        let image =
            guard(|| unsafe { &mut *pg::GenericXLogRegisterBuffer(self.state, page.0.0, flags).cast::<PageBytes>() })?;
        self.pages.push((image, page));
        Ok(EditSlot::new(self.pages.len() as u8 - 1))
    }
}

impl PageEdit for WalEdit<'_> {
    fn change(&mut self, at: PageAt) -> Result<EditSlot, SiftError> {
        let pin = self.of.buffer(at, ReadBufferMode::RBM_NORMAL)?;
        pin.lock(BufferLockMode::BUFFER_LOCK_EXCLUSIVE)?;
        self.register(Exclusive(pin), 0)
    }

    fn replace(&mut self, at: PageAt) -> Result<EditSlot, SiftError> {
        let pin = self.of.buffer(at, ReadBufferMode::RBM_ZERO_AND_LOCK)?;
        let slot = self.register(Exclusive(pin), pg::GENERIC_XLOG_FULL_IMAGE as i32)?;
        self.page_mut(slot).fill(0);
        Ok(slot)
    }

    fn page(&self, slot: EditSlot) -> &PageBytes {
        self.pages[slot.index()].0
    }

    fn page_mut(&mut self, slot: EditSlot) -> &mut PageBytes {
        self.pages[slot.index()].0
    }

    fn commit(mut self) -> Result<u64, SiftError> {
        let state = mem::replace(&mut self.state, ptr::null_mut());
        // SAFETY: the edit is open, and its pages are locked until `self` goes.
        Ok(guard(|| unsafe { pg::GenericXLogFinish(state) })?)
    }
}

impl Drop for WalEdit<'_> {
    fn drop(&mut self) {
        if !self.state.is_null() {
            // SAFETY: the edit is still open. This frees its images and raises nothing.
            unsafe { pg::GenericXLogAbort(self.state) }
        }
    }
}
