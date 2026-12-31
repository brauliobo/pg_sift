//! The damaged indexes: the table that all sessions share, and what this session knows itself.

use core::cell::RefCell;
use core::ffi::c_int;
use core::sync::atomic::Ordering;
use std::collections::HashSet;

use sift_pg_base::pg::shmem::{ShmGuard, ShmLock, ShmReadGuard};
pub use sift_quarantine::c_entry::{C_QUAR_REASON_LEN, CQuarEntry};
use sift_quarantine::fsm::{QuarGuardDecision, evaluate_guard};
use sift_quarantine::shm::{
    PersistAskItem, QuarBackendState, QuarSlot, local_find_reason, local_has_confirmed, local_is_persisted,
    reap_local_slice, slot_for_slice, take_entry_slot,
};
use sift_quarantine::table::{QuarCounters, QuarTable};
pub use sift_quarantine::types::QuarKey;
use sift_quarantine::types::{QUAR_LOCAL, QuarSkip};

const WARN_INTERVAL_US: i64 = 60 * 1_000_000;

#[derive(Debug, Default)]
struct OutOfService {
    generation: u64,
    keys: HashSet<QuarKey>,
}

sift_pg_base::pg_backend_local! {
    static OUT_OF_SERVICE: RefCell<OutOfService> = RefCell::default();
    static LOCAL: RefCell<[CQuarEntry; QUAR_LOCAL]> = const { RefCell::new([CQuarEntry::EMPTY; QUAR_LOCAL]) };
    static WARN_SEEN: RefCell<[(u32, i64); QUAR_LOCAL]> = const { RefCell::new([(0, 0); QUAR_LOCAL]) };
    static BACKEND_STATE: RefCell<QuarBackendState> = const { RefCell::new(QuarBackendState::new()) };
}

/// The shared table. `limit` is the number of entries that this server may use.
#[derive(Debug)]
pub struct QuarShm {
    pub counters: QuarCounters,
    pub tranche: c_int,
    table: ShmLock<QuarTable>,
}

impl QuarShm {
    /// # Safety
    /// `at` must point to zeroed memory for this type that no other process uses yet.
    pub unsafe fn init(at: *mut Self, tranche: c_int) {
        // SAFETY: the caller passes memory of its own, and zero bytes are an empty table.
        unsafe {
            (*at).counters.generation.store(1, Ordering::Relaxed);
            (*at).tranche = tranche;
            ShmLock::init(&raw mut (*at).table, tranche, |_| ());
        }
    }

    pub fn read(&self) -> ShmReadGuard<'_, QuarTable> {
        self.table.read()
    }

    pub fn write(&self) -> ShmGuard<'_, QuarTable> {
        self.table.lock()
    }

    /// Whether a scan must not use the index. Reads the table only when it has changed.
    pub fn is_out_of_service(&self, key: QuarKey, limit: impl FnOnce() -> i32) -> bool {
        !self.counters.is_empty()
            && OUT_OF_SERVICE.with(|known| {
                let mut known = known.borrow_mut();
                if known.generation != self.counters.generation.load(Ordering::Relaxed) {
                    let (limit, table) = (limit(), self.read());
                    known.keys.clear();
                    known.keys.extend(table.out_of_service(limit));
                    known.generation = self.counters.generation.load(Ordering::Acquire);
                }
                known.keys.contains(&key)
            })
    }

    /// Adds what this session noted. What finds no room stays noted.
    pub fn publish_local(&self, recovery: bool, limit: i32) {
        let stays = LOCAL.with(|local| self.write().publish(&mut *local.borrow_mut(), recovery, limit, &self.counters));
        sift_rs_quar_unpublished_set(stays);
    }
}

/// What makes a kept plan or relation stale.
#[derive(Copy, Clone, Debug, Default)]
pub struct QuarState {
    /// This session noted damage itself.
    pub local: bool,
    /// Some index may be out of service.
    pub active: bool,
    pub generation: u64,
}

impl QuarState {
    pub fn of(shared: Option<&QuarShm>) -> Self {
        let local = LOCAL.with(|local| local.borrow().iter().any(|entry| entry.used));
        let Some(shared) = shared else { return Self { local, active: local, generation: 0 } };
        let generation = shared.counters.generation.load(Ordering::Relaxed);
        Self { local, active: local || !shared.counters.is_empty(), generation }
    }
}

/// Forgets the indexes whose files are gone, here and in the shared table.
pub fn quar_reap(shared: Option<&QuarShm>, gone: &[CQuarEntry]) {
    LOCAL.with(|local| reap_local_slice(&mut *local.borrow_mut(), gone));
    if let Some(shared) = shared {
        shared.write().reap(gone, &shared.counters);
    }
}

/// The entries that this session noted.
pub fn with_quar_local<R>(f: impl FnOnce(&[CQuarEntry]) -> R) -> R {
    LOCAL.with(|local| f(&*local.borrow()))
}

pub fn quar_local_confirmed(key: QuarKey) -> bool {
    with_quar_local(|local| local_has_confirmed(local, key))
}

pub fn quar_local_persisted(key: QuarKey) -> bool {
    with_quar_local(|local| local_is_persisted(local, key))
}

/// The cause of the damage as text that ends with a zero byte.
pub fn quar_local_reason(key: QuarKey) -> Option<[u8; C_QUAR_REASON_LEN]> {
    with_quar_local(|local| local_find_reason(local, key).and_then(|reason| reason.try_into().ok()))
}

pub fn sift_rs_quar_record_local(mut damage: CQuarEntry, recovery: bool) {
    LOCAL.with(|local| {
        let local = &mut *local.borrow_mut();
        if let Some(at) = slot_for_slice(local, damage.key(), true) {
            take_entry_slot(&mut local[at], &mut damage, recovery, &mut false);
        }
    });
}

/// Counts an operation that left out the index. True when this session did not know the index yet.
pub fn quar_skip_local(key: QuarKey, indexoid: u32, now_us: i64, kind: QuarSkip, persisted: bool) -> bool {
    LOCAL.with(|local| {
        let local = &mut *local.borrow_mut();
        let Some(at) = slot_for_slice(local, key, true) else { return false };
        let entry = &mut local[at];
        let is_new = !entry.same_file(key);
        if is_new {
            *entry = CQuarEntry::confirmed(key, indexoid, now_us);
        }
        entry.persisted |= persisted;
        match kind {
            QuarSkip::Write => entry.skipped_writes += 1,
            QuarSkip::Vacuum => entry.skipped_vacuums += 1,
            QuarSkip::Scan => entry.refused_scans += 1,
        }
        is_new
    })
}

/// Notes the cause that the index itself holds.
pub fn quar_describe_local(key: QuarKey, code: i32, reason: [u8; C_QUAR_REASON_LEN]) {
    LOCAL.with(|local| {
        if let Some(entry) = local.borrow_mut().iter_mut().find(|entry| entry.same_file(key)) {
            entry.sqlerrcode = code;
            entry.reason = reason;
        }
    });
}

pub fn sift_rs_quar_guard_decision(known_out: bool, meta_flagged: bool, kind: u32) -> u8 {
    match evaluate_guard(known_out, meta_flagged, QuarSkip::from_code(kind)) {
        QuarGuardDecision::Proceed => 0,
        QuarGuardDecision::SkipOperation(_) => 1,
        QuarGuardDecision::RefuseScanRetry40001 => 2,
    }
}

pub fn sift_rs_quar_warn_due(relid: u32, now_us: i64) -> bool {
    WARN_SEEN.with(|seen| crate::guard::warn_due_in_slots(&mut *seen.borrow_mut(), relid, now_us, WARN_INTERVAL_US))
}

pub fn sift_rs_quar_unpublished_get() -> bool {
    BACKEND_STATE.with(|state| state.borrow().unpublished)
}

pub fn sift_rs_quar_unpublished_set(unpublished: bool) {
    BACKEND_STATE.with(|state| state.borrow_mut().unpublished = unpublished);
}

pub fn sift_rs_quar_persisting_get() -> bool {
    BACKEND_STATE.with(|state| state.borrow().persisting)
}

pub fn sift_rs_quar_persisting_set(persisting: bool) {
    BACKEND_STATE.with(|state| state.borrow_mut().persisting = persisting);
}

pub fn sift_rs_quar_note_damage(sqlerrcode: i32) {
    BACKEND_STATE.with(|state| state.borrow_mut().note_damage(sqlerrcode));
}

pub fn sift_rs_quar_is_damaged(sqlerrcode: i32) -> bool {
    BACKEND_STATE.with(|state| state.borrow().is_damaged(sqlerrcode))
}

pub fn sift_rs_quar_consume_damage(sqlerrcode: i32) -> bool {
    BACKEND_STATE.with(|state| state.borrow_mut().consume_damage_caught(sqlerrcode))
}

pub fn quar_enqueue_ask(indexoid: u32, key: QuarKey, subject: String) -> bool {
    BACKEND_STATE.with(|state| state.borrow_mut().enqueue_ask(indexoid, key, subject))
}

pub fn sift_rs_quar_drain_asks() -> Vec<PersistAskItem> {
    BACKEND_STATE.with(|state| state.borrow_mut().drain_asks())
}
