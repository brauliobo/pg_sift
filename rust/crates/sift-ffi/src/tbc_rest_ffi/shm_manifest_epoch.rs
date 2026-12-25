//! Live C-ABI cutover for `src/core/shm/manifest.c` and `src/core/shm/struct_epoch.c` (deleted).

pub(crate) use crate::r3_core_ffi::crt::shm_host::sift_shm_host_epoch_reader_view;
use crate::tbc_rest_ffi::shm_lease::sift_lease_invalidate;
use crate::tbc_rest_ffi::shm_lease::sift_lease_invalidate_db;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_shm::RelFileLocator;

// ============================================================================
// 1. Manifest Invalidation Listener Dispatch (`src/core/shm/manifest.c`)
// ============================================================================

const MAX_INVALIDATORS: usize = 8;

type InvalidateRelFn = unsafe extern "C" fn(*const RelFileLocator);
type InvalidateDbFn = unsafe extern "C" fn(u32);

#[derive(Copy, Clone, Default)]
struct InvalidatorEntry {
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
    drop_only: bool,
}

struct InvalidatorTable {
    entries: [InvalidatorEntry; MAX_INVALIDATORS],
    len: usize,
}

thread_local! {
    static INVALIDATORS: RefCell<InvalidatorTable> = RefCell::new(InvalidatorTable {
        entries: [InvalidatorEntry::default(); MAX_INVALIDATORS],
        len: 0,
    });
}

fn register_invalidator(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
    drop_only: bool,
) {
    INVALIDATORS.with(|cell| {
        let mut tbl = cell.borrow_mut();
        for e in &tbl.entries[..tbl.len] {
            let same_rel = e.on_rel.map(|f| f as usize) == on_rel.map(|f| f as usize);
            let same_db = e.on_db.map(|f| f as usize) == on_db.map(|f| f as usize);
            if same_rel && same_db && e.drop_only == drop_only {
                return;
            }
        }
        if tbl.len < MAX_INVALIDATORS {
            let idx = tbl.len;
            tbl.entries[idx] = InvalidatorEntry {
                on_rel,
                on_db,
                drop_only,
            };
            tbl.len += 1;
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_manifest_register_invalidator(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
) {
    register_invalidator(on_rel, on_db, false);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_manifest_register_drop(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
) {
    register_invalidator(on_rel, on_db, true);
}

unsafe fn dispatch_rel(locator: *const RelFileLocator, committed_drop: bool) {
    // SAFETY: calls lease invalidation then each registered listener callback.
    unsafe { sift_lease_invalidate(locator) };
    let snapshot = INVALIDATORS.with(|cell| {
        let tbl = cell.borrow();
        (tbl.entries, tbl.len)
    });
    for e in &snapshot.0[..snapshot.1] {
        if (!e.drop_only || committed_drop)
            && let Some(f) = e.on_rel
        {
            // SAFETY: listener was registered with a valid function pointer.
            unsafe { f(locator) };
        }
    }
}

/// # Safety
/// `locator` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_manifest_invalidate(locator: *const RelFileLocator) {
    // SAFETY: caller passes valid `locator`.
    unsafe { dispatch_rel(locator, false) };
}

/// # Safety
/// `locator` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_manifest_drop_rel(locator: *const RelFileLocator) {
    // SAFETY: caller passes valid `locator`.
    unsafe { dispatch_rel(locator, true) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_manifest_invalidate_db(db: u32) {
    sift_lease_invalidate_db(db);
    let snapshot = INVALIDATORS.with(|cell| {
        let tbl = cell.borrow();
        (tbl.entries, tbl.len)
    });
    for e in &snapshot.0[..snapshot.1] {
        if let Some(f) = e.on_db {
            // SAFETY: listener was registered with a valid function pointer.
            unsafe { f(db) };
        }
    }
}

// ============================================================================
// 2. Structural Reader Epoch Registry (`src/core/shm/struct_epoch.c`)
// ============================================================================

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

/// Pointer view of one backend's `BackendReaders` slot (immune to `slock_t` size).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBackendReaderView {
    pub lock: *mut c_void,
    pub count: *mut AtomicU32,
    pub used: *mut u32,
    pub wide: *mut u32,
    pub wide_epoch: *mut u64,
    pub slots: *mut CStructReader,
}

#[inline]
fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

unsafe fn reader_index(slots: *const CStructReader, count: u32, loc: RelFileLocator) -> u32 {
    // SAFETY: `count <= STRUCT_READERS` and `slots` points to `STRUCT_READERS` entries.
    let s = unsafe { slice::from_raw_parts(slots, (count as usize).min(STRUCT_READERS)) };
    for (i, r) in s.iter().enumerate() {
        if loc_eq(r.locator, loc) {
            return i as u32;
        }
    }
    count
}

/// # Safety
/// `mine` must point to a valid `CBackendReaderView`.
pub(crate) unsafe extern "C" fn sift_rs_struct_epoch_clear(mine: *const CBackendReaderView) {
    if mine.is_null() {
        return;
    }
    // SAFETY: acquires spinlock before resetting reader counters.
    unsafe {
        let m = &*mine;
        if (*m.count).load(Ordering::Relaxed) != 0 {
            sift_shm_host_spin_lock(m.lock);
            *m.used = 0;
            *m.wide = 0;
            (*m.count).store(0, Ordering::Relaxed);
            sift_shm_host_spin_unlock(m.lock);
        }
    }
}

/// Returns `true` if the first registration (caller should touch xact callback), `false` otherwise.
///
/// # Safety
/// `mine`, `clock`, `stats`, and `loc` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_struct_epoch_enter(
    mine: *const CBackendReaderView,
    clock: *const AtomicU64,
    stats: *mut CStructEpochStats,
    loc: *const RelFileLocator,
    out_touch_xact: *mut bool,
) -> bool {
    // SAFETY: caller verified attached SHM and valid pointers.
    unsafe {
        let m = &*mine;
        let l = *loc;
        *out_touch_xact = false;
        let used = *m.used;
        let i = reader_index(m.slots, used, l);
        if i < used {
            (*m.slots.add(i as usize)).depth += 1;
            return true;
        }
        let n = (*m.count).load(Ordering::Relaxed);
        if n == 0 {
            *out_touch_xact = true;
        }
        let epoch = (*clock).load(Ordering::Relaxed);
        let mut widened = false;
        sift_shm_host_spin_lock(m.lock);
        let cur_used = *m.used;
        if (cur_used as usize) < STRUCT_READERS {
            *m.slots.add(cur_used as usize) = CStructReader {
                locator: l,
                depth: 1,
                epoch,
            };
            *m.used = cur_used + 1;
        } else {
            let cur_wide = *m.wide;
            *m.wide = cur_wide + 1;
            if cur_wide == 0 {
                *m.wide_epoch = epoch;
                widened = true;
            }
        }
        (*m.count).store(n + 1, Ordering::Relaxed);
        sift_shm_host_spin_unlock(m.lock);
        fence(Ordering::SeqCst);
        if widened {
            (*stats).overflows += 1;
        }
        (*stats).registrations += 1;
        true
    }
}

/// Returns `false` if the invariant `i < used || wide > 0` was violated (caller raises `SIFT_INVARIANT`).
///
/// # Safety
/// `mine` and `loc` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_struct_epoch_leave(
    mine: *const CBackendReaderView,
    loc: *const RelFileLocator,
) -> bool {
    // SAFETY: caller holds valid `mine` view for current backend.
    unsafe {
        let m = &*mine;
        let l = *loc;
        let used = *m.used;
        let i = reader_index(m.slots, used, l);
        if i < used {
            let slot = &mut *m.slots.add(i as usize);
            slot.depth -= 1;
            if slot.depth != 0 {
                return true;
            }
        }
        if i >= used && *m.wide == 0 {
            return false;
        }
        fence(Ordering::SeqCst);
        sift_shm_host_spin_lock(m.lock);
        if i < *m.used {
            let last = *m.used - 1;
            *m.used = last;
            *m.slots.add(i as usize) = *m.slots.add(last as usize);
        } else {
            *m.wide -= 1;
        }
        let prev = (*m.count).load(Ordering::Relaxed);
        (*m.count).store(prev.saturating_sub(1), Ordering::Relaxed);
        sift_shm_host_spin_unlock(m.lock);
        true
    }
}

/// # Safety
/// `clock` must point to a valid `AtomicU64`.
pub(crate) unsafe extern "C" fn sift_rs_struct_epoch_advance(
    clock: *const AtomicU64,
    persisted: u64,
) -> u64 {
    // SAFETY: CAS loop on shared atomic epoch clock.
    let c = unsafe { &*clock };
    let mut old = c.load(Ordering::Relaxed);
    loop {
        let retire = old.max(persisted.wrapping_add(1));
        match c.compare_exchange_weak(
            old,
            retire.wrapping_add(1),
            Ordering::SeqCst,
            Ordering::Relaxed,
        ) {
            Ok(_) => return retire,
            Err(actual) => old = actual,
        }
    }
}

/// # Safety
/// `epochs_raw` and `stats` and `loc` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_struct_epoch_floor(
    epochs_raw: *mut c_void,
    max_backends: i32,
    loc: *const RelFileLocator,
    stats: *mut CStructEpochStats,
) -> u64 {
    if epochs_raw.is_null() {
        return 0;
    }
    let mut floor = u64::MAX;
    // SAFETY: iterates over `0..max_backends` reader slots via `sift_shm_host_epoch_reader_view`.
    unsafe {
        let l = *loc;
        (*stats).samples += 1;
        for i in 0..max_backends {
            let mut rv = core::mem::MaybeUninit::<CBackendReaderView>::zeroed();
            sift_shm_host_epoch_reader_view(epochs_raw, i, rv.as_mut_ptr());
            let b = rv.assume_init();
            if (*b.count).load(Ordering::Relaxed) == 0 {
                continue;
            }
            sift_shm_host_spin_lock(b.lock);
            let used = *b.used;
            let slot = reader_index(b.slots, used, l);
            if slot < used {
                floor = floor.min((*b.slots.add(slot as usize)).epoch);
            }
            if *b.wide > 0 {
                floor = floor.min(*b.wide_epoch);
            }
            if slot < used || *b.wide > 0 {
                (*stats).conflicts += 1;
            }
            (*stats).checked += u64::from((slot + 1).min(used));
            sift_shm_host_spin_unlock(b.lock);
        }
    }
    floor
}

unsafe extern "C" {
    fn sift_shm_host_spin_lock(lock: *mut c_void);
    fn sift_shm_host_spin_unlock(lock: *mut c_void);
}
