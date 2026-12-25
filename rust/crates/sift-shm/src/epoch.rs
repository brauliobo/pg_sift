//! Structural epoch reader guards preventing extent reuse while readers inspect metadata
//! (`src/core/shm/struct_epoch.c`).

use core::fmt;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::Mutex;

use crate::RelFileLocator;

/// Number of inline per-relation reader slots per backend before widening.
pub const STRUCT_READERS: usize = 8;

/// Diagnostic counters mirroring `SiftStructEpochStats`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StructEpochStats {
    pub samples: u64,
    pub checked: u64,
    pub conflicts: u64,
    pub registrations: u64,
    pub overflows: u64,
}

#[derive(Copy, Clone, Debug, Default)]
struct StructReader {
    locator: RelFileLocator,
    depth: u32,
    epoch: u64,
}

#[derive(Debug)]
struct BackendReadersInner {
    used: usize,
    wide: u32,
    wide_epoch: u64,
    slots: [StructReader; STRUCT_READERS],
}

impl BackendReadersInner {
    const fn new() -> Self {
        Self {
            used: 0,
            wide: 0,
            wide_epoch: 0,
            slots: [StructReader {
                locator: RelFileLocator {
                    spc_oid: 0,
                    db_oid: 0,
                    rel_number: 0,
                },
                depth: 0,
                epoch: 0,
            }; STRUCT_READERS],
        }
    }

    fn find(&self, loc: RelFileLocator) -> Option<usize> {
        (0..self.used).find(|&i| self.slots[i].locator == loc)
    }
}

#[repr(C, align(64))]
#[derive(Debug)]
struct BackendReaders {
    count: AtomicU32,
    inner: Mutex<BackendReadersInner>,
}

impl BackendReaders {
    fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
            inner: Mutex::new(BackendReadersInner::new()),
        }
    }
}

/// Shared structural epoch clock and per-backend active reader registry.
#[derive(Debug)]
pub struct StructEpochTable {
    clock: AtomicU64,
    readers: Vec<BackendReaders>,
    samples: AtomicU64,
    checked: AtomicU64,
    conflicts: AtomicU64,
    registrations: AtomicU64,
    overflows: AtomicU64,
}

impl StructEpochTable {
    /// Construct a structural epoch table for up to `max_backends` concurrent backends.
    pub fn new(max_backends: usize) -> Self {
        let cap = max_backends.max(1);
        let mut readers = Vec::with_capacity(cap);
        for _ in 0..cap {
            readers.push(BackendReaders::new());
        }
        Self {
            clock: AtomicU64::new(1),
            readers,
            samples: AtomicU64::new(0),
            checked: AtomicU64::new(0),
            conflicts: AtomicU64::new(0),
            registrations: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn current_clock(&self) -> u64 {
        self.clock.load(Ordering::Acquire)
    }

    /// Monotonically advance the global clock past `persisted`, returning the retirement epoch.
    pub fn advance(&self, persisted: u64) -> u64 {
        let mut old = self.clock.load(Ordering::Acquire);
        loop {
            let retire = old.max(persisted.saturating_add(1));
            match self.clock.compare_exchange_weak(
                old,
                retire.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return retire,
                Err(actual) => old = actual,
            }
        }
    }

    /// Enter a structural read on `locator` for backend `procno`, returning an RAII guard
    /// that automatically leaves on `Drop`.
    pub fn enter(&self, procno: u32, locator: RelFileLocator) -> Option<StructEpochGuard<'_>> {
        let b = self.readers.get(procno as usize)?;
        let mut inner = b.inner.lock().ok()?;
        if let Some(idx) = inner.find(locator) {
            inner.slots[idx].depth = inner.slots[idx].depth.saturating_add(1);
            return Some(StructEpochGuard {
                table: self,
                procno,
                locator,
            });
        }
        let epoch = self.clock.load(Ordering::Acquire);
        let widened = if inner.used < STRUCT_READERS {
            let pos = inner.used;
            inner.slots[pos] = StructReader {
                locator,
                depth: 1,
                epoch,
            };
            inner.used += 1;
            false
        } else {
            let first = inner.wide == 0;
            inner.wide = inner.wide.saturating_add(1);
            if first {
                inner.wide_epoch = epoch;
            }
            first
        };
        let n = b.count.load(Ordering::Relaxed);
        b.count.store(n.saturating_add(1), Ordering::Release);
        drop(inner);
        fence(Ordering::SeqCst);
        if widened {
            self.overflows.fetch_add(1, Ordering::Relaxed);
        }
        self.registrations.fetch_add(1, Ordering::Relaxed);
        Some(StructEpochGuard {
            table: self,
            procno,
            locator,
        })
    }

    fn leave(&self, procno: u32, locator: RelFileLocator) {
        let Some(b) = self.readers.get(procno as usize) else {
            return;
        };
        fence(Ordering::SeqCst);
        let Ok(mut inner) = b.inner.lock() else {
            return;
        };
        if let Some(idx) = inner.find(locator) {
            if inner.slots[idx].depth > 1 {
                inner.slots[idx].depth -= 1;
                return;
            }
            inner.used -= 1;
            inner.slots[idx] = inner.slots[inner.used];
            let n = b.count.load(Ordering::Relaxed);
            b.count.store(n.saturating_sub(1), Ordering::Release);
        } else if inner.wide > 0 {
            inner.wide -= 1;
            let n = b.count.load(Ordering::Relaxed);
            b.count.store(n.saturating_sub(1), Ordering::Release);
        }
    }

    /// Clear all pins held by `procno` (e.g., on transaction end or backend exit).
    pub fn clear_backend(&self, procno: u32) {
        let Some(b) = self.readers.get(procno as usize) else {
            return;
        };
        if b.count.load(Ordering::Acquire) == 0 {
            return;
        }
        if let Ok(mut inner) = b.inner.lock() {
            inner.used = 0;
            inner.wide = 0;
            b.count.store(0, Ordering::Release);
        }
    }

    /// Lowest epoch pinned by any active reader of `locator` (or `u64::MAX` if none).
    pub fn floor(&self, locator: RelFileLocator) -> u64 {
        let mut floor = u64::MAX;
        self.samples.fetch_add(1, Ordering::Relaxed);
        for b in &self.readers {
            if b.count.load(Ordering::Acquire) == 0 {
                continue;
            }
            let Ok(inner) = b.inner.lock() else {
                continue;
            };
            let slot = inner.find(locator);
            if let Some(idx) = slot {
                floor = floor.min(inner.slots[idx].epoch);
            }
            if inner.wide > 0 {
                floor = floor.min(inner.wide_epoch);
            }
            if slot.is_some() || inner.wide > 0 {
                self.conflicts.fetch_add(1, Ordering::Relaxed);
            }
            let inspected = slot.map_or(inner.used, |idx| (idx + 1).min(inner.used));
            self.checked.fetch_add(inspected as u64, Ordering::Relaxed);
        }
        floor
    }

    /// Number of active reader registrations currently held by `procno`.
    pub fn active_count(&self, procno: u32) -> u32 {
        self.readers
            .get(procno as usize)
            .map_or(0, |b| b.count.load(Ordering::Acquire))
    }

    /// Snapshot of diagnostic statistics.
    pub fn stats(&self) -> StructEpochStats {
        StructEpochStats {
            samples: self.samples.load(Ordering::Relaxed),
            checked: self.checked.load(Ordering::Relaxed),
            conflicts: self.conflicts.load(Ordering::Relaxed),
            registrations: self.registrations.load(Ordering::Relaxed),
            overflows: self.overflows.load(Ordering::Relaxed),
        }
    }
}

/// RAII guard pinning a backend's structural read epoch on one relation.
pub struct StructEpochGuard<'a> {
    table: &'a StructEpochTable,
    procno: u32,
    locator: RelFileLocator,
}

impl StructEpochGuard<'_> {
    #[inline]
    pub const fn locator(&self) -> RelFileLocator {
        self.locator
    }
}

impl Drop for StructEpochGuard<'_> {
    fn drop(&mut self) {
        self.table.leave(self.procno, self.locator);
    }
}

impl fmt::Debug for StructEpochGuard<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StructEpochGuard")
            .field("procno", &self.procno)
            .field("locator", &self.locator)
            .finish()
    }
}
