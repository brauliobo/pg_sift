//! C-ABI FFI exports for `sift-quarantine`:
//! - Thin raw-pointer boundary over safe `#![forbid(unsafe_code)]` slice algorithms
//!   in `sift_quarantine::shm_ops`, `sift_quarantine::fsm`, and `sift_quarantine::types`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::collections::HashSet;

use sift_quarantine::fsm::{
    QuarGuardDecision, QuarPersistAction, evaluate_guard, evaluate_persistence,
};
use sift_quarantine::shm_ops::{
    QuarBackendState, QuarSlot, local_find_reason, local_has_confirmed, local_is_persisted,
    quarantine_cost_estimate, reap_local_slice, shm_alloc_slot, shm_find, shm_find_raw,
    shm_unindex, slot_for_slice, spill_has, spill_try_add, spill_try_del, take_entry_slot,
};
use sift_quarantine::types::{
    QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_LOCAL, QUAR_SPILL, QuarEntry as RsQuarEntry,
    QuarKey as RsQuarKey, QuarSkip,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// Matches `SIFT_MAINT_ERRMSG_LEN` / `QUAR_REASON_LEN` in `src/core/sift.h` & `quarantine/int.h`.
pub const C_QUAR_REASON_LEN: usize = 192;
const WARN_INTERVAL_US: i64 = 60 * 1_000_000;

// ============================================================================
// 1. C-ABI Mirrors (`src/core/quarantine/int.h`)
// ============================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CQuarKey {
    pub db: u32,
    pub spc: u32,
    pub rel: u32,
}

impl CQuarKey {
    #[inline]
    pub const fn to_rs(self) -> RsQuarKey {
        RsQuarKey::new(self.db, self.spc, self.rel)
    }

    #[inline]
    pub const fn from_rs(k: RsQuarKey) -> Self {
        Self {
            db: k.db,
            spc: k.spc,
            rel: k.rel,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CQuarEntry {
    pub used: bool,
    pub confirmed: bool,
    pub persisted: bool,
    pub unflaggable: bool,
    pub file: CQuarKey,
    pub indexoid: u32,
    pub detected_at: i64,
    pub asked_at: i64,
    pub sqlerrcode: i32,
    pub reason: [u8; C_QUAR_REASON_LEN],
    pub detections: u32,
    pub skipped_writes: u64,
    pub skipped_vacuums: u64,
    pub refused_scans: u64,
}

impl Default for CQuarEntry {
    fn default() -> Self {
        Self {
            used: false,
            confirmed: false,
            persisted: false,
            unflaggable: false,
            file: CQuarKey::default(),
            indexoid: 0,
            detected_at: 0,
            asked_at: 0,
            sqlerrcode: 0,
            reason: [0u8; C_QUAR_REASON_LEN],
            detections: 0,
            skipped_writes: 0,
            skipped_vacuums: 0,
            refused_scans: 0,
        }
    }
}

impl QuarSlot for CQuarEntry {
    #[inline]
    fn is_used(&self) -> bool {
        self.used
    }
    #[inline]
    fn is_confirmed(&self) -> bool {
        self.confirmed
    }
    #[inline]
    fn set_confirmed(&mut self, v: bool) {
        self.confirmed = v;
    }
    #[inline]
    fn is_persisted(&self) -> bool {
        self.persisted
    }
    #[inline]
    fn set_persisted(&mut self, v: bool) {
        self.persisted = v;
    }
    #[inline]
    fn is_unflaggable(&self) -> bool {
        self.unflaggable
    }
    #[inline]
    fn key(&self) -> RsQuarKey {
        self.file.to_rs()
    }
    #[inline]
    fn index_oid(&self) -> u32 {
        self.indexoid
    }
    #[inline]
    fn detected_at(&self) -> i64 {
        self.detected_at
    }
    #[inline]
    fn sqlerrcode(&self) -> i32 {
        self.sqlerrcode
    }
    #[inline]
    fn set_sqlerrcode(&mut self, v: i32) {
        self.sqlerrcode = v;
    }
    #[inline]
    fn reason_bytes(&self) -> &[u8] {
        &self.reason
    }
    #[inline]
    fn set_reason_from(&mut self, other: &Self) {
        self.reason = other.reason;
    }
    #[inline]
    fn detections(&self) -> u32 {
        self.detections
    }
    #[inline]
    fn set_detections(&mut self, v: u32) {
        self.detections = v;
    }
    #[inline]
    fn skipped_writes(&self) -> u64 {
        self.skipped_writes
    }
    #[inline]
    fn set_skipped_writes(&mut self, v: u64) {
        self.skipped_writes = v;
    }
    #[inline]
    fn skipped_vacuums(&self) -> u64 {
        self.skipped_vacuums
    }
    #[inline]
    fn set_skipped_vacuums(&mut self, v: u64) {
        self.skipped_vacuums = v;
    }
    #[inline]
    fn refused_scans(&self) -> u64 {
        self.refused_scans
    }
    #[inline]
    fn set_refused_scans(&mut self, v: u64) {
        self.refused_scans = v;
    }
    fn as_fsm_entry(&self) -> RsQuarEntry {
        RsQuarEntry {
            used: self.used,
            confirmed: self.confirmed,
            persisted: self.persisted,
            unflaggable: self.unflaggable,
            file: self.file.to_rs(),
            index_oid: self.indexoid,
            detected_at: self.detected_at,
            asked_at: self.asked_at,
            sqlerrcode: self.sqlerrcode,
            reason: String::new(),
            detections: self.detections,
            skipped_writes: self.skipped_writes,
            skipped_vacuums: self.skipped_vacuums,
            refused_scans: self.refused_scans,
        }
    }
}

/// Zero-copy pointer view into `QuarShm` (immune to PG `LWLock` size variation).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CQuarShmView {
    pub index: *mut u16,
    pub nused: *mut u16,
    pub active_count: *mut u32,
    pub overflowed: *mut u32,
    pub generation: *mut u64,
    pub nspill: *mut u32,
    pub spill: *mut CQuarKey,
    pub entry: *mut CQuarEntry,
    pub max_entries: i32,
}

impl CQuarShmView {
    #[inline]
    fn spill_keys(&self, n: usize) -> Vec<RsQuarKey> {
        let len = n.min(QUAR_SPILL);
        // SAFETY: caller holds `q->lock`; `self.spill` holds `QUAR_SPILL` keys.
        let raw = unsafe { opt_slice(self.spill, len) };
        raw.iter().map(|k| k.to_rs()).collect()
    }

    #[inline]
    fn load_nspill(&self) -> usize {
        // SAFETY: `self.nspill` points to an aligned PG `pg_atomic_uint32`.
        (unsafe { &*self.nspill.cast::<AtomicU32>() }.load(Ordering::Acquire) as usize)
            .min(QUAR_SPILL)
    }

    #[inline]
    fn bump_changed(&self, delta: i32) {
        // SAFETY: caller holds `q->lock` exclusively; atomics are aligned PG atomics.
        unsafe {
            let active = &*self.active_count.cast::<AtomicU32>();
            if delta > 0 {
                active.fetch_add(delta as u32, Ordering::AcqRel);
            } else if delta < 0 {
                active.fetch_sub(delta.unsigned_abs(), Ordering::AcqRel);
            }
            fence(Ordering::Release);
            (*self.generation.cast::<AtomicU64>()).fetch_add(1, Ordering::AcqRel);
        }
    }

    fn spill_add(&self, key: RsQuarKey) {
        let cur_n = self.load_nspill();
        let mut keys = [RsQuarKey::default(); QUAR_SPILL];
        // SAFETY: caller holds `q->lock` exclusively; `self.spill` holds `QUAR_SPILL` slots.
        let raw = unsafe { slice::from_raw_parts_mut(self.spill, QUAR_SPILL) };
        for i in 0..cur_n {
            keys[i] = raw[i].to_rs();
        }
        if let Some(new_n) = spill_try_add(&mut keys, cur_n, key) {
            raw[cur_n] = CQuarKey::from_rs(keys[cur_n]);
            fence(Ordering::Release);
            // SAFETY: aligned PG atomics under exclusive lock.
            unsafe {
                (*self.nspill.cast::<AtomicU32>()).store(new_n as u32, Ordering::Release);
                fence(Ordering::Release);
                (*self.generation.cast::<AtomicU64>()).fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    fn spill_del(&self, key: RsQuarKey) -> bool {
        let cur_n = self.load_nspill();
        let mut keys = [RsQuarKey::default(); QUAR_SPILL];
        // SAFETY: caller holds `q->lock` exclusively; `self.spill` holds `QUAR_SPILL` slots.
        let raw = unsafe { slice::from_raw_parts_mut(self.spill, QUAR_SPILL) };
        for i in 0..cur_n {
            keys[i] = raw[i].to_rs();
        }
        if let Some(new_n) = spill_try_del(&mut keys, cur_n, key) {
            for i in 0..new_n {
                raw[i] = CQuarKey::from_rs(keys[i]);
            }
            fence(Ordering::Release);
            // SAFETY: aligned PG atomics under exclusive lock.
            unsafe {
                (*self.nspill.cast::<AtomicU32>()).store(new_n as u32, Ordering::Release);
                fence(Ordering::Release);
                (*self.generation.cast::<AtomicU64>()).fetch_add(1, Ordering::AcqRel);
            }
            return true;
        }
        false
    }
}

// ============================================================================
// 2. QuarShm FFI Entrypoints
// ============================================================================

/// # Safety
/// `v` and `key` must be valid pointers; caller holds `q->lock` (shared or exclusive).
pub unsafe extern "C" fn sift_rs_quar_spill_has(
    v: *const CQuarShmView,
    key: *const CQuarKey,
) -> bool {
    // SAFETY: validated non-null pointers under caller's lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return false;
    };
    let keys = view.spill_keys(view.load_nspill());
    spill_has(&keys, k.to_rs())
}

/// Find entry index in `QuarShm`, or `-1` if absent.
///
/// # Safety
/// `v` and `key` must be valid pointers; caller holds `q->lock`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_find(v: *const CQuarShmView, key: *const CQuarKey) -> i32 {
    // SAFETY: validated non-null pointers under caller's lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return -1;
    };
    // SAFETY: `index`, `entry`, `nused` belong to `QuarShm` under lock.
    let (index, entries, nused) = unsafe {
        (
            slice::from_raw_parts(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts(view.entry, QUAR_ENTRIES),
            usize::from(*view.nused),
        )
    };
    shm_find(index, entries, nused, view.max_entries, k.to_rs()).map_or(-1, |idx| idx as i32)
}

/// Publish `local[QUAR_LOCAL]` entries into `QuarShm`. Returns `true` if any remain unpublished.
///
/// # Safety
/// `v` and `local` (`QUAR_LOCAL` entries) must be valid; caller holds `q->lock` exclusively.
pub unsafe extern "C" fn sift_rs_quar_publish(
    v: *const CQuarShmView,
    local: *mut CQuarEntry,
    recovery: bool,
) -> bool {
    if v.is_null() || local.is_null() {
        return false;
    }
    // SAFETY: caller holds `q->lock` exclusively; slices cover `QuarShm` and `local`.
    let (view, index, entries, nused, loc_slice) = unsafe {
        let view = &*v;
        (
            view,
            slice::from_raw_parts_mut(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts_mut(view.entry, QUAR_ENTRIES),
            &mut *view.nused,
            slice::from_raw_parts_mut(local, QUAR_LOCAL),
        )
    };
    let mut changed = false;
    let mut any_unpub = false;
    let mut delta = 0i32;

    for slot_loc in loc_slice.iter_mut() {
        if !slot_loc.has_counts() {
            continue;
        }
        let mut copy = *slot_loc;
        let k = copy.key();
        let Some(idx) = shm_alloc_slot(index, entries, nused, view.max_entries, k) else {
            // SAFETY: `view.overflowed` is an aligned PG atomic under exclusive lock.
            unsafe { (*view.overflowed.cast::<AtomicU32>()).fetch_add(1, Ordering::AcqRel) };
            if copy.confirmed || !recovery {
                view.spill_add(k);
            }
            any_unpub = true;
            continue;
        };
        let e = &mut entries[idx];
        let before = i32::from(e.confirmed);
        let _ = view.spill_del(k);
        let after = i32::from(take_entry_slot(e, &mut copy, recovery, &mut changed));
        delta += after - before;
        slot_loc.clear_counts();
    }
    if changed {
        view.bump_changed(delta);
    }
    any_unpub
}

/// Reap dropped/reindexed entries from `local[QUAR_LOCAL]` and (optionally) `QuarShm`.
///
/// # Safety
/// `local` has `QUAR_LOCAL` entries; `gone` has `n` entries; if `v` is non-null, caller holds `q->lock` exclusively.
pub unsafe extern "C" fn sift_rs_quar_reap(
    v: *const CQuarShmView,
    local: *mut CQuarEntry,
    gone: *const CQuarEntry,
    n: i32,
) {
    if local.is_null() || gone.is_null() || n <= 0 {
        return;
    }
    // SAFETY: pointers validated; `local` has `QUAR_LOCAL`, `gone` has `n` entries.
    let (loc_slice, gone_slice) = unsafe {
        (
            opt_slice_mut(local, QUAR_LOCAL),
            opt_slice(gone, n as usize),
        )
    };
    reap_local_slice(loc_slice, gone_slice);
    // SAFETY: `v` is null or valid under exclusive lock.
    let Some(view) = (unsafe { v.as_ref() }) else {
        return;
    };
    // SAFETY: caller holds `q->lock` exclusively; slices cover `QuarShm`.
    let (index, entries, nused) = unsafe {
        (
            slice::from_raw_parts_mut(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts_mut(view.entry, QUAR_ENTRIES),
            usize::from(*view.nused),
        )
    };
    let mut delta = 0i32;
    let mut reaped = false;
    for g in gone_slice {
        let gk = g.key();
        reaped |= view.spill_del(gk);
        let Some(idx) = shm_find_raw(index, entries, nused, gk) else {
            continue;
        };
        if entries[idx].indexoid != g.indexoid {
            continue;
        }
        delta -= i32::from(entries[idx].confirmed);
        let old_key = entries[idx].key();
        shm_unindex(index, entries, old_key);
        entries[idx] = CQuarEntry::default();
        reaped = true;
    }
    if reaped {
        view.bump_changed(delta);
    }
}

/// Record a local sighting into `local[QUAR_LOCAL]` using `sift_quarantine` disambiguation.
///
/// # Safety
/// `local` (`QUAR_LOCAL` entries) and `rec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_record_local(
    local: *mut CQuarEntry,
    rec: *mut CQuarEntry,
    recovery: bool,
) {
    if local.is_null() || rec.is_null() {
        return;
    }
    // SAFETY: pointers validated.
    let (loc_slice, incoming) = unsafe { (opt_slice_mut(local, QUAR_LOCAL), &mut *rec) };
    if let Some(idx) = slot_for_slice(loc_slice, incoming.key(), true) {
        let mut changed = false;
        let _ = take_entry_slot(&mut loc_slice[idx], incoming, recovery, &mut changed);
    }
}

/// Update `local[QUAR_LOCAL]` for a skipped operation (`0=write, 1=vacuum, 2=scan`).
/// Returns `true` if a new local slot was initialized (caller should populate meta info & ask persist).
///
/// # Safety
/// `local` (`QUAR_LOCAL` entries), `key`, and `out_slot` must be valid.
pub unsafe extern "C" fn sift_rs_quar_skip_local(
    local: *mut CQuarEntry,
    key: *const CQuarKey,
    indexoid: u32,
    now_us: i64,
    kind: u32,
    persisted: bool,
    out_slot: *mut i32,
) -> bool {
    if local.is_null() || key.is_null() {
        return false;
    }
    // SAFETY: pointers validated.
    let (loc_slice, k) = unsafe { (opt_slice_mut(local, QUAR_LOCAL), *key) };
    let Some(idx) = slot_for_slice(loc_slice, k.to_rs(), true) else {
        return false;
    };
    let e = &mut loc_slice[idx];
    let is_new = !e.same_file(k.to_rs());
    if is_new {
        *e = CQuarEntry {
            used: true,
            confirmed: true,
            file: k,
            indexoid,
            detected_at: now_us,
            ..CQuarEntry::default()
        };
    }
    e.persisted |= persisted;
    match kind {
        0 => e.skipped_writes += 1,
        1 => e.skipped_vacuums += 1,
        _ => e.refused_scans += 1,
    }
    if !out_slot.is_null() {
        // SAFETY: `out_slot` is writable.
        unsafe { *out_slot = idx as i32 };
    }
    is_new
}

/// Mark an entry persisted in `QuarShm`, creating/evicting a slot if absent.
///
/// # Safety
/// `v` and `key` must be valid; `reason` is null or NUL-terminated; caller holds `q->lock` exclusively.
pub unsafe extern "C" fn sift_rs_quar_mark_persisted(
    v: *const CQuarShmView,
    key: *const CQuarKey,
    indexoid: u32,
    now_us: i64,
    has_info: bool,
    sqlerrcode: i32,
    reason: *const u8,
) {
    // SAFETY: validated non-null pointers under caller's exclusive lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return;
    };
    let rk = k.to_rs();
    let _ = view.spill_del(rk);
    // SAFETY: caller holds `q->lock` exclusively; slices cover `QuarShm`.
    let (index, entries, nused) = unsafe {
        (
            slice::from_raw_parts_mut(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts_mut(view.entry, QUAR_ENTRIES),
            &mut *view.nused,
        )
    };
    let Some(idx) = shm_alloc_slot(index, entries, nused, view.max_entries, rk) else {
        return;
    };
    let e = &mut entries[idx];
    if !e.same_file(rk) {
        let delta = i32::from(!e.confirmed);
        *e = CQuarEntry {
            used: true,
            confirmed: true,
            file: *k,
            indexoid,
            detected_at: now_us,
            ..CQuarEntry::default()
        };
        view.bump_changed(delta);
    }
    if has_info && e.sqlerrcode == 0 && e.reason[0] == 0 {
        e.sqlerrcode = sqlerrcode;
        if !reason.is_null() {
            // SAFETY: `reason` is a valid NUL-terminated C string.
            let bytes = unsafe { CStr::from_ptr(reason.cast::<c_char>()) }.to_bytes();
            copy_bytes_cstr(&mut e.reason, bytes);
        }
    }
    e.persisted = true;
}

/// Mark an entry unflaggable in `QuarShm`.
///
/// # Safety
/// `v` and `key` must be valid; caller holds `q->lock` exclusively.
pub unsafe extern "C" fn sift_rs_quar_mark_unflaggable(
    v: *const CQuarShmView,
    key: *const CQuarKey,
) {
    // SAFETY: validated non-null pointers under caller's exclusive lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return;
    };
    // SAFETY: caller holds `q->lock` exclusively; slices cover `QuarShm`.
    let (index, entries, nused) = unsafe {
        (
            slice::from_raw_parts(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts_mut(view.entry, QUAR_ENTRIES),
            usize::from(*view.nused),
        )
    };
    if let Some(idx) = shm_find(index, entries, nused, view.max_entries, k.to_rs()) {
        entries[idx].unflaggable = true;
    }
}

fn eval_mark_due(view: &CQuarShmView, rk: RsQuarKey, now_us: i64, stamp_asked: bool) -> bool {
    // SAFETY: caller holds `q->lock` (exclusive when `stamp_asked`, shared otherwise).
    let (index, entries, nused) = unsafe {
        (
            slice::from_raw_parts(view.index, QUAR_HASH_SLOTS),
            slice::from_raw_parts_mut(view.entry, QUAR_ENTRIES),
            usize::from(*view.nused),
        )
    };
    let idx = shm_find(index, entries, nused, view.max_entries, rk);
    let rs_entry = idx.map(|i| entries[i].as_fsm_entry());
    let in_spill = idx.is_none() && spill_has(&view.spill_keys(view.load_nspill()), rk);
    let (_, action) = evaluate_persistence(rs_entry.as_ref(), in_spill, false, false, now_us);
    let due = matches!(
        action,
        QuarPersistAction::ScheduleMark | QuarPersistAction::RetryMark
    );
    if stamp_asked
        && due
        && let Some(i) = idx
    {
        entries[i].asked_at = now_us;
    }
    due
}

/// Evaluate whether a quarantine mark worker ask is due using `sift_quarantine::fsm::evaluate_persistence`.
/// Updates `e.asked_at = now_us` when due.
///
/// # Safety
/// `v` and `key` must be valid; caller holds `q->lock` exclusively.
pub unsafe extern "C" fn sift_rs_quar_ask_due(
    v: *const CQuarShmView,
    key: *const CQuarKey,
    now_us: i64,
) -> bool {
    // SAFETY: validated non-null pointers under caller's exclusive lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return true;
    };
    eval_mark_due(view, k.to_rs(), now_us, true)
}

/// Check if `key` is confirmed and still needs a `SIFT_MK_QUARANTINE_MARK` (read-only).
///
/// # Safety
/// `v` and `key` must be valid; caller holds `q->lock` shared.
pub unsafe extern "C" fn sift_rs_quar_needs_mark(
    v: *const CQuarShmView,
    key: *const CQuarKey,
) -> bool {
    // SAFETY: validated non-null pointers under caller's shared lock.
    let (Some(view), Some(k)) = (unsafe { v.as_ref() }, unsafe { key.as_ref() }) else {
        return false;
    };
    eval_mark_due(view, k.to_rs(), i64::MAX, false)
}

/// Evaluate guard action (`0 = Proceed, 1 = SkipOperation, 2 = RefuseScanRetry40001`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_guard_decision(
    known_out: bool,
    meta_flagged: bool,
    kind: u32,
) -> u8 {
    let skip = match kind {
        0 => QuarSkip::Write,
        1 => QuarSkip::Vacuum,
        _ => QuarSkip::Scan,
    };
    match evaluate_guard(known_out, meta_flagged, skip) {
        QuarGuardDecision::Proceed => 0,
        QuarGuardDecision::SkipOperation(_) => 1,
        QuarGuardDecision::RefuseScanRetry40001 => 2,
    }
}

// ============================================================================
// 3. Backend-Local Confirmed Cache, Warning Rate-Limiter & Backend State
// ============================================================================

struct ConfirmedCache {
    generation: u64,
    keys: HashSet<CQuarKey>,
}

thread_local! {
    static CONFIRMED_CACHE: RefCell<ConfirmedCache> = RefCell::new(ConfirmedCache {
        generation: 0,
        keys: HashSet::new(),
    });
    static WARN_SEEN: RefCell<[(u32, i64); QUAR_LOCAL]> = const { RefCell::new([(0, 0); QUAR_LOCAL]) };
    static BACKEND_STATE: RefCell<QuarBackendState> = const { RefCell::new(QuarBackendState::new()) };
}

pub extern "C" fn sift_rs_quar_cache_gen() -> u64 {
    CONFIRMED_CACHE.with(|c| c.borrow().generation)
}

/// Refresh backend-local confirmed key set from `QuarShm` under caller's shared lock.
///
/// # Safety
/// `v` must be valid and caller must hold `q->lock` shared.
pub unsafe extern "C" fn sift_rs_quar_cache_refresh(v: *const CQuarShmView) {
    // SAFETY: validated non-null pointer under caller's shared lock.
    let Some(view) = (unsafe { v.as_ref() }) else {
        return;
    };
    // SAFETY: caller holds `q->lock` shared; `generation`, `entry`, and `spill` are valid.
    let (cur_gen, entries, spill) = unsafe {
        let cur_gen = (*view.generation.cast::<AtomicU64>()).load(Ordering::Acquire);
        let limit =
            usize::from(*view.nused).min(view.max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
        let ns = view.load_nspill();
        (
            cur_gen,
            opt_slice(view.entry, limit),
            opt_slice(view.spill, ns),
        )
    };
    CONFIRMED_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.keys.clear();
        for e in entries {
            if e.used && e.confirmed {
                cache.keys.insert(e.file);
            }
        }
        cache.keys.extend(spill.iter().copied());
        cache.generation = cur_gen;
    });
}

/// # Safety
/// `key` must be valid.
pub unsafe extern "C" fn sift_rs_quar_cache_has(key: *const CQuarKey) -> bool {
    // SAFETY: pointer validated.
    let Some(k) = (unsafe { key.as_ref() }) else {
        return false;
    };
    CONFIRMED_CACHE.with(|c| c.borrow().keys.contains(k))
}

pub extern "C" fn sift_rs_quar_warn_due(relid: u32, now_us: i64) -> bool {
    WARN_SEEN.with(|cell| {
        crate::guard::warn_due_in_slots(&mut *cell.borrow_mut(), relid, now_us, WARN_INTERVAL_US)
    })
}

/// Checks if `local[QUAR_LOCAL]` has a confirmed entry for `key`.
///
/// # Safety
/// `local` has `QUAR_LOCAL` entries and `key` is valid.
pub unsafe extern "C" fn sift_rs_quar_local_confirmed(
    local: *const CQuarEntry,
    key: *const CQuarKey,
) -> bool {
    // SAFETY: validated pointers.
    let Some(k) = (unsafe { key.as_ref() }) else {
        return false;
    };
    // SAFETY: `local` has `QUAR_LOCAL` readable entries when non-null.
    local_has_confirmed(unsafe { opt_slice(local, QUAR_LOCAL) }, k.to_rs())
}

/// Checks if `local[QUAR_LOCAL]` has a persisted entry for `key`.
///
/// # Safety
/// `local` has `QUAR_LOCAL` entries and `key` is valid.
pub unsafe extern "C" fn sift_rs_quar_local_persisted(
    local: *const CQuarEntry,
    key: *const CQuarKey,
) -> bool {
    // SAFETY: validated pointers.
    let Some(k) = (unsafe { key.as_ref() }) else {
        return false;
    };
    // SAFETY: `local` has `QUAR_LOCAL` readable entries when non-null.
    local_is_persisted(unsafe { opt_slice(local, QUAR_LOCAL) }, k.to_rs())
}

/// Copies the reason string of `key` from `local[QUAR_LOCAL]` into `out[..cap]`; returns true if found.
///
/// # Safety
/// `local` has `QUAR_LOCAL` entries; `key` is valid; `out` is writable for `cap` bytes.
pub unsafe extern "C" fn sift_rs_quar_local_reason(
    local: *const CQuarEntry,
    key: *const CQuarKey,
    out: *mut u8,
    cap: usize,
) -> bool {
    // SAFETY: validated pointers.
    let Some(k) = (unsafe { key.as_ref() }) else {
        return false;
    };
    // SAFETY: `local` has `QUAR_LOCAL` readable entries when non-null.
    let Some(src) = local_find_reason(unsafe { opt_slice(local, QUAR_LOCAL) }, k.to_rs()) else {
        return false;
    };
    // SAFETY: `out` is writable for `cap` bytes.
    let dst = unsafe { opt_slice_mut(out, cap) };
    let end = src.iter().position(|&b| b == 0).unwrap_or(src.len());
    copy_bytes_cstr(dst, &src[..end]);
    end > 0
}

pub extern "C" fn sift_rs_quar_unpublished_get() -> bool {
    BACKEND_STATE.with(|s| s.borrow().unpublished)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_unpublished_set(val: bool) {
    BACKEND_STATE.with(|s| s.borrow_mut().unpublished = val);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_persisting_get() -> bool {
    BACKEND_STATE.with(|s| s.borrow().persisting)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_persisting_set(val: bool) {
    BACKEND_STATE.with(|s| s.borrow_mut().persisting = val);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_note_damage(sqlerrcode: i32) {
    BACKEND_STATE.with(|s| s.borrow_mut().note_damage(sqlerrcode));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_is_damaged(sqlerrcode: i32) -> bool {
    BACKEND_STATE.with(|s| s.borrow().is_damaged(sqlerrcode))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_quar_consume_damage(sqlerrcode: i32) -> bool {
    BACKEND_STATE.with(|s| s.borrow_mut().consume_damage_caught(sqlerrcode))
}

/// Enqueues a per-transaction persistence ask; returns true if added.
///
/// # Safety
/// `key` must be valid; `subject` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_enqueue_ask(
    index_oid: u32,
    key: *const CQuarKey,
    subject: *const c_char,
) -> bool {
    // SAFETY: validated `key`.
    let Some(k) = (unsafe { key.as_ref() }) else {
        return false;
    };
    let subj = if subject.is_null() {
        String::new()
    } else {
        // SAFETY: `subject` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(subject) }
            .to_string_lossy()
            .into_owned()
    };
    BACKEND_STATE.with(|s| s.borrow_mut().enqueue_ask(index_oid, k.to_rs(), subj))
}

/// Drains queued persistence asks via `cb(index_oid, &key, subject_cstr)`.
///
/// # Safety
/// `cb` must be a valid C callback that does not re-enter `BACKEND_STATE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_quar_drain_asks(
    cb: Option<unsafe extern "C" fn(u32, *const CQuarKey, *const c_char)>,
) {
    let items = BACKEND_STATE.with(|s| s.borrow_mut().drain_asks());
    let Some(f) = cb else {
        return;
    };
    for item in items {
        let key = CQuarKey::from_rs(item.file);
        let mut buf = item.subject.into_bytes();
        buf.push(0);
        // SAFETY: `key` and NUL-terminated `buf` live across the synchronous callback.
        unsafe { f(item.index_oid, &key, buf.as_ptr().cast::<c_char>()) };
    }
}

/// Writes planner cost estimates for a quarantined index (`sift_quarantine_cost`).
///
/// # Safety
/// All non-null out pointers must be writable.
pub unsafe extern "C" fn sift_rs_quar_cost_estimate(
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
) {
    let (st, tot, sel, corr, pgs) = quarantine_cost_estimate(index_pages);
    // SAFETY: caller provides valid writable out pointers when non-null.
    unsafe {
        if !startup.is_null() {
            *startup = st;
        }
        if !total.is_null() {
            *total = tot;
        }
        if !selectivity.is_null() {
            *selectivity = sel;
        }
        if !correlation.is_null() {
            *correlation = corr;
        }
        if !pages.is_null() {
            *pages = pgs;
        }
    }
}

fn copy_bytes_cstr(dst: &mut [u8], src: &[u8]) {
    if dst.is_empty() {
        return;
    }
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src[..n]);
    dst[n] = 0;
}
