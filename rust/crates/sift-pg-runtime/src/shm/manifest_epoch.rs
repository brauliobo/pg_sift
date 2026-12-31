use crate::crt::dispatch::{sift_xact_callback, sift_xact_touch};
use crate::crt::host::shm::sift_shm_host_my_procno;
use crate::crt::host::{pg, shm_budget};
use crate::shm::lease::{sift_lease_invalidate, sift_lease_invalidate_db};
use crate::shm::segments::{Segment, segment};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::shmem::SpinLock;
pub(crate) use sift_pg_table::types::{InvalidateDbFn, InvalidateRelFn};
use sift_shm::RelFileLocator;

#[derive(Copy, Clone, Default)]
struct InvalidatorEntry {
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
    drop_only: bool,
}

sift_pg_base::pg_backend_local! {
    static INVALIDATORS: RefCell<Vec<InvalidatorEntry>> = const { RefCell::new(Vec::new()) };
    static EPOCH_TABLE: Cell<Option<Option<EpochTable>>> = const { Cell::new(None) };
}

fn register_invalidator(on_rel: Option<InvalidateRelFn>, on_db: Option<InvalidateDbFn>, drop_only: bool) {
    INVALIDATORS.with(|cell| {
        let mut tbl = cell.borrow_mut();
        let same = |e: &InvalidatorEntry| {
            e.drop_only == drop_only
                && match (e.on_rel, on_rel) {
                    (Some(a), Some(b)) => ptr::fn_addr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
                && match (e.on_db, on_db) {
                    (Some(a), Some(b)) => ptr::fn_addr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        };
        if !tbl.iter().any(same) {
            tbl.push(InvalidatorEntry { on_rel, on_db, drop_only });
        }
    });
}

pub fn sift_shm_manifest_register_invalidator(on_rel: Option<InvalidateRelFn>, on_db: Option<InvalidateDbFn>) {
    register_invalidator(on_rel, on_db, false);
}

pub fn sift_shm_manifest_register_drop(on_rel: Option<InvalidateRelFn>, on_db: Option<InvalidateDbFn>) {
    register_invalidator(on_rel, on_db, true);
}

fn dispatch_rel(locator: &RelFileLocator, committed_drop: bool) -> Result<(), SiftError> {
    sift_lease_invalidate(locator)?;
    let snapshot = INVALIDATORS.with(|cell| cell.borrow().clone());
    for e in &snapshot {
        if (!e.drop_only || committed_drop)
            && let Some(f) = e.on_rel
        {
            // SAFETY: registered invalidators accept a valid locator reference.
            unsafe { f(locator) };
        }
    }
    Ok(())
}

pub unsafe extern "C" fn sift_shm_manifest_invalidate(locator: *const RelFileLocator) {
    // SAFETY: C calls this function with a live locator.
    unsafe { pg_global::result(|| manifest_invalidate(&*locator)) };
}

pub fn manifest_invalidate(locator: &RelFileLocator) -> Result<(), SiftError> {
    dispatch_rel(locator, false)
}

pub(crate) fn sift_shm_manifest_drop_rel(locator: &RelFileLocator) -> Result<(), SiftError> {
    dispatch_rel(locator, true)
}

pub(crate) fn sift_shm_manifest_invalidate_db(db: u32) -> Result<(), SiftError> {
    sift_lease_invalidate_db(db)?;
    let snapshot = INVALIDATORS.with(|cell| cell.borrow().clone());
    for e in &snapshot {
        if let Some(f) = e.on_db {
            // SAFETY: registered invalidators accept a database OID.
            unsafe { f(db) };
        }
    }
    Ok(())
}

pub const STRUCT_READERS: usize = 8;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStructReader {
    pub locator: RelFileLocator,
    pub depth: u32,
    pub epoch: u64,
}
const _: () = assert!(size_of::<CStructReader>() == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStructEpochStats {
    pub samples: u64,
    pub checked: u64,
    pub conflicts: u64,
    pub reader_blocked: u64,
    pub replay_blocked: u64,
    pub meta_locks: u64,
    pub registrations: u64,
    pub overflows: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ReaderState {
    used: u32,
    wide: u32,
    wide_epoch: u64,
    slots: [CStructReader; STRUCT_READERS],
}

impl ReaderState {
    fn index(&self, loc: RelFileLocator) -> Option<usize> {
        let used = (self.used as usize).min(STRUCT_READERS);
        self.slots[..used].iter().position(|r| r.locator == loc)
    }
}

#[repr(C, align(128))]
#[derive(Debug)]
struct BackendReaders {
    count: AtomicU32,
    state: SpinLock<ReaderState>,
}

#[repr(C, align(128))]
#[derive(Debug)]
struct EpochHead {
    clock: AtomicU64,
}

fn max_backends() -> usize {
    // SAFETY: a fixed server setting, read on the backend thread.
    unsafe { pg::sift_crt_pg_max_backends() as usize }
}

fn epoch_readers(head: *mut EpochHead) -> *mut BackendReaders {
    const { assert!(size_of::<EpochHead>().is_multiple_of(128) && size_of::<BackendReaders>().is_multiple_of(128)) };
    head.wrapping_add(1).cast()
}

// SAFETY: `bytes` covers the head and all backend reader rows, and `init` initializes the clock and every spinlock.
unsafe impl Segment for EpochHead {
    fn bytes() -> usize {
        size_of::<Self>() + max_backends() * size_of::<BackendReaders>()
    }

    unsafe fn init(head: *mut Self) {
        let readers = epoch_readers(head);
        // SAFETY: the caller passes a zeroed segment of `bytes()` bytes.
        unsafe {
            (*head).clock.store(1, Ordering::Relaxed);
            for i in 0..max_backends() {
                SpinLock::init(&raw mut (*readers.add(i)).state, |_| ());
            }
        }
    }
}

/// The shared structural-epoch clock and per-backend active-reader rows.
#[derive(Copy, Clone, Debug)]
pub(crate) struct EpochTable {
    clock: &'static AtomicU64,
    readers: &'static [BackendReaders],
}

impl EpochTable {
    fn mine(&self) -> Option<&'static BackendReaders> {
        usize::try_from(sift_shm_host_my_procno()).ok().and_then(|i| self.readers.get(i))
    }

    /// Number of active structural reads registered by this backend.
    pub(crate) fn active_count(&self) -> u32 {
        self.mine().map_or(0, |m| m.count.load(Ordering::Relaxed))
    }

    /// Registers a structural read on `loc`. Returns `None` if this process has no backend slot;
    /// otherwise returns `Some(true)` on the first active read so the caller can touch the transaction.
    pub(crate) fn enter(&self, loc: RelFileLocator, stats: &mut CStructEpochStats) -> Option<bool> {
        let mine = self.mine()?;
        let mut st = mine.state.lock();
        if let Some(i) = st.index(loc) {
            st.slots[i].depth += 1;
            return Some(false);
        }
        let n = mine.count.load(Ordering::Relaxed);
        let epoch = self.clock.load(Ordering::Relaxed);
        let mut widened = false;
        if (st.used as usize) < STRUCT_READERS {
            let idx = st.used as usize;
            st.slots[idx] = CStructReader { locator: loc, depth: 1, epoch };
            st.used += 1;
        } else {
            if st.wide == 0 {
                st.wide_epoch = epoch;
                widened = true;
            }
            st.wide += 1;
        }
        mine.count.store(n + 1, Ordering::Relaxed);
        drop(st);
        fence(Ordering::SeqCst);
        if widened {
            stats.overflows += 1;
        }
        stats.registrations += 1;
        Some(n == 0)
    }

    /// Releases one structural read on `loc`. Returns `false` if `loc` was not registered.
    pub(crate) fn leave(&self, loc: RelFileLocator) -> bool {
        let Some(mine) = self.mine() else { return false };
        fence(Ordering::SeqCst);
        let mut st = mine.state.lock();
        if let Some(i) = st.index(loc) {
            st.slots[i].depth -= 1;
            if st.slots[i].depth != 0 {
                return true;
            }
            st.used -= 1;
            let last = st.used as usize;
            st.slots[i] = st.slots[last];
        } else if st.wide > 0 {
            st.wide -= 1;
        } else {
            return false;
        }
        let prev = mine.count.load(Ordering::Relaxed);
        mine.count.store(prev.saturating_sub(1), Ordering::Relaxed);
        true
    }

    /// Clears all structural reads registered by this backend (at transaction or process end).
    pub(crate) fn clear(&self) {
        let Some(mine) = self.mine() else { return };
        if mine.count.load(Ordering::Relaxed) != 0 {
            let mut st = mine.state.lock();
            st.used = 0;
            st.wide = 0;
            mine.count.store(0, Ordering::Relaxed);
        }
    }

    /// Advances the global structural epoch past `persisted` and returns the retired epoch.
    pub(crate) fn advance(&self, persisted: u64) -> u64 {
        let mut old = self.clock.load(Ordering::Relaxed);
        loop {
            let retire = old.max(persisted.wrapping_add(1));
            match self.clock.compare_exchange_weak(old, retire.wrapping_add(1), Ordering::SeqCst, Ordering::Relaxed) {
                Ok(_) => return retire,
                Err(actual) => old = actual,
            }
        }
    }

    /// Lowest epoch pinned by any backend reading `loc`, or `u64::MAX` if none.
    pub(crate) fn floor(&self, loc: RelFileLocator, stats: &mut CStructEpochStats) -> u64 {
        let mut floor = u64::MAX;
        stats.samples += 1;
        for reader in self.readers {
            if reader.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let st = reader.state.lock();
            let used = (st.used as usize).min(STRUCT_READERS);
            let slot = st.index(loc);
            if let Some(i) = slot {
                floor = floor.min(st.slots[i].epoch);
            }
            if st.wide > 0 {
                floor = floor.min(st.wide_epoch);
            }
            if slot.is_some() || st.wide > 0 {
                stats.conflicts += 1;
            }
            stats.checked += (slot.map_or(used, |i| i + 1).min(used)) as u64;
        }
        floor
    }
}

unsafe extern "C" fn epoch_exit_cb(_code: c_int, _arg: usize) {
    if let Some(table) = mapped_epoch_table() {
        table.clear();
    }
}

unsafe extern "C" fn epoch_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(ev, 0 | 1 | 2 | 3)
        && let Some(table) = mapped_epoch_table()
    {
        table.clear();
    }
}

/// Maps the shared structural-epoch table on first use. Returns `None` if shared memory has no room.
pub(crate) fn epoch_table() -> Result<Option<EpochTable>, SiftError> {
    EPOCH_TABLE.with(|mapped| {
        if let Some(value) = mapped.get() {
            return Ok(value);
        }
        mapped.set(Some(None));
        let Some(head) = segment::<EpochHead>(c"sift_struct_epoch_2")? else {
            return Ok(None);
        };
        // SAFETY: `epoch_exit_cb` is a static C callback valid for the life of the process.
        unsafe { shm_budget::before_exit(epoch_exit_cb, 0)? };
        let _ = sift_xact_callback(Some(epoch_xact_cb), ptr::null_mut());
        let readers_ptr = epoch_readers(head.as_ptr());
        // SAFETY: `EpochHead::init` initialized `head` and `max_backends()` reader rows, and the
        // segment stays mapped until process exit.
        let table =
            unsafe { EpochTable { clock: &head.as_ref().clock, readers: opt_slice(readers_ptr, max_backends()) } };
        mapped.set(Some(Some(table)));
        Ok(Some(table))
    })
}

/// The structural-epoch table if this backend has already mapped it.
pub(crate) fn mapped_epoch_table() -> Option<EpochTable> {
    EPOCH_TABLE.with(Cell::get).flatten()
}

/// Touches the current transaction after the first epoch entry.
pub(crate) fn touch_xact() {
    sift_xact_touch();
}
