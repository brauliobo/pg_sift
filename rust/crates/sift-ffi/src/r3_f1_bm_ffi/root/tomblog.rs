//! Format 1 per-relation tombstone log cache & vacuum (`src/col/f1/tomblog.c` cutover).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::abi::SiftConnStampC;
use crate::r3_f1_bm_ffi::root::supersede::tombs_flush_impl;
use crate::r3_f1_bm_ffi::track::{
    SIFT_TOMB_COMPLETE, SIFT_TOMB_LOCK, SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SiftTombC,
    SiftTombChanC, xid_is_normal,
};

const SIFT_COL_FORMAT_MAX_READ: c_int = 55;
const SIFT_TOMB_KEYCHG: u16 = 4;
const SIFT_TOMB_KEYADD: u16 = 5;
const SIFT_TOMB_DVEC: u16 = 6;
const SIFT_TOMB_DVEC_BODY: u16 = 7;
use sift_abi::pg::FROZEN_XID;

const XACT_EVENT_COMMIT: c_int = 0;
const XACT_EVENT_ABORT: c_int = 2;
const XACT_EVENT_PREPARE: c_int = 4;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_no_log_reap: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_no_log_hide: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_log_hidden_count: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_log_max_read: AtomicI32 = AtomicI32::new(0);

struct LogEntry {
    _relid: u32,
    hash: u32,
    stale: bool,
    relnumber: u32,
    has_seg: bool,
    cxt: *mut HostMemCtx,
    dir: *mut c_void,
    pins: i32,
    pin_cx: *mut HostMemCtx,
    tick: u64,
    log: *mut c_void, // SiftTombLog allocated in `cxt`
}

struct LogCacheState {
    registered: bool,
    inval_all: bool,
    entries: HashMap<u32, LogEntry>,
}

impl LogCacheState {
    fn new() -> Self {
        Self {
            registered: false,
            inval_all: false,
            entries: HashMap::new(),
        }
    }
}

thread_local! {
    static LOG_CACHE: RefCell<LogCacheState> = RefCell::new(LogCacheState::new());
}

fn with_log_state<R>(f: impl FnOnce(&mut LogCacheState) -> R) -> R {
    LOG_CACHE.with(|cell| f(&mut cell.borrow_mut()))
}

unsafe extern "C" {
    fn sift_r3_tl_register(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_tl_rel_exists(oid: u32) -> bool;
    fn sift_r3_tl_rel_info(
        index: *mut c_void,
        out_oid: *mut u32,
        out_relnum: *mut u32,
        out_hash: *mut u32,
    );
    fn sift_r3_tl_create_entry(
        out_cxt: *mut *mut HostMemCtx,
        out_log: *mut *mut c_void,
        dir_slot: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_tl_drop_entry(cxt: *mut HostMemCtx, log: *mut c_void);
    fn sift_r3_tl_xact_end(log: *mut c_void);
    fn sift_r3_tl_register_pin(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_tl_refresh_dir(
        index: *mut c_void,
        cxt: *mut HostMemCtx,
        dir_slot: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_tl_sync(
        index: *mut c_void,
        cxt: *mut HostMemCtx,
        dir: *mut c_void,
        log: *mut c_void,
        entries: bool,
        max_read: c_int,
        out_has_seg: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_tl_check_seg_format(
        index: *mut c_void,
        dir: *mut c_void,
        max_read: c_int,
        out_found: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_tl_create_seg(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_tl_cxt_allocated(cxt: *mut HostMemCtx) -> i64;
    fn sift_r3_tl_xid_precedes(a: u32, b: u32) -> bool;
    fn sift_r3_tl_xid_state(xid: u32) -> c_int;
    fn sift_r3_tl_vacuum_exec(
        index: *mut c_void,
        log: *mut c_void,
        cb: *const c_void,
        cb_state: *mut c_void,
        stats: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_tl_maint_vacuum_log(info: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
}

fn log_max_read() -> c_int {
    #[cfg(feature = "testing")]
    {
        let m = sift_test_col_log_max_read.load(Ordering::Relaxed);
        if m > 0 {
            return m;
        }
    }
    SIFT_COL_FORMAT_MAX_READ
}

fn log_victim_key(st: &LogCacheState) -> Option<u32> {
    let mut best: Option<(u32, u64)> = None;
    for (&k, e) in &st.entries {
        if e.pins > 0 {
            continue;
        }
        if best.is_none_or(|(_, t)| e.tick < t) {
            best = Some((k, e.tick));
        }
    }
    best.map(|(k, _)| k)
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_oldest() -> u64 {
    with_log_state(|st| match log_victim_key(st) {
        Some(k) => st.entries.get(&k).map_or(u64::MAX, |e| e.tick),
        None => u64::MAX,
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_evict_one() -> bool {
    let victim = with_log_state(|st| log_victim_key(st).and_then(|k| st.entries.remove(&k)));
    if let Some(e) = victim {
        // SAFETY: drops log and deletes its PG memory context outside borrow.
        unsafe { sift_r3_tl_drop_entry(e.cxt, e.log) };
        return true;
    }
    false
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_evict_all() {
    let dropped: Vec<(*mut HostMemCtx, *mut c_void)> = with_log_state(|st| {
        let keys: Vec<u32> = st
            .entries
            .iter()
            .filter(|(_, e)| e.pins == 0)
            .map(|(&k, _)| k)
            .collect();
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(e) = st.entries.remove(&k) {
                out.push((e.cxt, e.log));
            }
        }
        out
    });
    for (cxt, log) in dropped {
        // SAFETY: drops log and deletes its PG memory context outside borrow.
        unsafe { sift_r3_tl_drop_entry(cxt, log) };
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_xact(event: c_int) {
    if event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE {
        return;
    }
    let logs: Vec<*mut c_void> = with_log_state(|st| {
        st.entries
            .values()
            .filter(|e| e.pins == 0)
            .map(|e| e.log)
            .collect()
    });
    for log in logs {
        // SAFETY: releases temp runs on xact end outside borrow.
        unsafe { sift_r3_tl_xact_end(log) };
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_inval(hashvalue: u32) {
    with_log_state(|st| {
        if hashvalue == 0 {
            st.inval_all = true;
            return;
        }
        for e in st.entries.values_mut() {
            if e.hash == hashvalue {
                e.stale = true;
            }
        }
    });
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_unpin(relid: u32) {
    let hit_zero = with_log_state(|st| {
        if let Some(e) = st.entries.get_mut(&relid) {
            e.pins -= 1;
            e.pin_cx = ptr::null_mut();
            if e.pins <= 0 {
                e.pins = 0;
                return true;
            }
        }
        false
    });
    if hit_zero {
        let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
        with_log_state(|st| {
            if let Some(e) = st.entries.get_mut(&relid)
                && e.pins == 0
            {
                e.tick = tick;
            }
        });
    }
}

fn reap_stale(keep: u32) {
    #[cfg(feature = "testing")]
    if sift_test_no_log_reap.load(Ordering::Relaxed) {
        return;
    }
    let candidates: Vec<u32> = with_log_state(|st| {
        if st.inval_all {
            for e in st.entries.values_mut() {
                e.stale = true;
            }
            st.inval_all = false;
        }
        st.entries
            .iter()
            .filter(|&(&k, e)| e.stale && k != keep && e.pins == 0)
            .map(|(&k, _)| k)
            .collect()
    });
    if candidates.is_empty() {
        return;
    }
    let mut alive = Vec::new();
    let mut dead = Vec::new();
    for k in candidates {
        // SAFETY: syscache check outside borrow.
        if unsafe { sift_r3_tl_rel_exists(k) } {
            alive.push(k);
        } else {
            dead.push(k);
        }
    }
    let dropped: Vec<(*mut HostMemCtx, *mut c_void)> = with_log_state(|st| {
        for k in alive {
            if let Some(e) = st.entries.get_mut(&k) {
                e.stale = false;
            }
        }
        let mut out = Vec::new();
        for k in dead {
            let can_drop = st.entries.get(&k).is_some_and(|e| e.pins == 0);
            if can_drop && let Some(e) = st.entries.remove(&k) {
                out.push((e.cxt, e.log));
            }
        }
        out
    });
    for (cxt, log) in dropped {
        // SAFETY: drops log and deletes its PG memory context outside borrow.
        unsafe { sift_r3_tl_drop_entry(cxt, log) };
    }
}

fn log_ent_prepare(index: *mut c_void) -> Result<u32, SiftError> {
    let mut relid = 0u32;
    let mut relnum = 0u32;
    let mut hash = 0u32;
    // SAFETY: `index` is valid.
    unsafe { sift_r3_tl_rel_info(index, &mut relid, &mut relnum, &mut hash) };

    if !with_log_state(|st| st.registered) {
        // SAFETY: registers syscache/xact/cache callbacks once outside borrow.
        crate::guard::host_try(|eb| unsafe { sift_r3_tl_register(eb) })?;
        with_log_state(|st| st.registered = true);
    }
    reap_stale(relid);

    let (need_new, stale_drop) = with_log_state(|st| match st.entries.get(&relid) {
        Some(e) if e.relnumber == relnum => (false, None),
        Some(_) => (
            true,
            st.entries.remove(&relid).map(|old| (old.cxt, old.log)),
        ),
        None => (true, None),
    });
    if let Some((old_cxt, old_log)) = stale_drop {
        // SAFETY: drops stale relnumber entry outside borrow.
        unsafe { sift_r3_tl_drop_entry(old_cxt, old_log) };
    }

    if need_new {
        let mut cxt: *mut HostMemCtx = ptr::null_mut();
        let mut log: *mut c_void = ptr::null_mut();
        let mut dir_slot: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: creates PG cache context, `SiftTombLog`, and stable `SiftDirSnapshot *` slot in `cxt`.
            unsafe { sift_r3_tl_create_entry(&mut cxt, &mut log, &mut dir_slot, eb) }
        })?;
        let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
        let replaced = with_log_state(|st| {
            st.entries.insert(
                relid,
                LogEntry {
                    _relid: relid,
                    hash,
                    stale: false,
                    relnumber: relnum,
                    has_seg: false,
                    cxt,
                    dir: dir_slot,
                    pins: 0,
                    pin_cx: ptr::null_mut(),
                    tick,
                    log,
                },
            )
        });
        if let Some(old) = replaced {
            // SAFETY: drops replaced entry outside borrow.
            unsafe { sift_r3_tl_drop_entry(old.cxt, old.log) };
        }
    }

    // SAFETY: reads CurrentMemoryContext outside borrow.
    let cur_cx = unsafe { crate::flip5_agg_exec::sift_host_current_mcxt() };
    let need_pin = with_log_state(|st| {
        st.entries
            .get(&relid)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            })
            .map(|e| e.pin_cx != cur_cx)
    })?;
    if need_pin {
        // SAFETY: registers pin reset callback on `CurrentMemoryContext` outside borrow.
        crate::guard::host_try(|eb_p| unsafe { sift_r3_tl_register_pin(relid, eb_p) })?;
    }
    let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
    let (cxt, dir_slot) = with_log_state(|st| {
        let Some(e) = st.entries.get_mut(&relid) else {
            return Err(SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            });
        };
        if need_pin {
            e.pins += 1;
            e.pin_cx = cur_cx;
        }
        e.tick = tick;
        Ok((e.cxt, e.dir))
    })?;
    crate::guard::host_try(|eb_d| {
        // SAFETY: refreshes directory snapshot if version changed outside borrow.
        unsafe { sift_r3_tl_refresh_dir(index, cxt, dir_slot.cast(), eb_d) }
    })?;
    Ok(relid)
}

fn log_synced_impl(index: *mut c_void, entries: bool) -> Result<*mut c_void, SiftError> {
    tombs_flush_impl()?;
    let relid = log_ent_prepare(index)?;
    let (cxt, dir_slot, log) = with_log_state(|st| {
        st.entries
            .get(&relid)
            .map(|e| (e.cxt, e.dir, e.log))
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            })
    })?;
    let mut has_seg = false;
    crate::guard::host_try(|eb| {
        // SAFETY: syncs tombstone log entries or header.
        unsafe {
            sift_r3_tl_sync(
                index,
                cxt,
                dir_slot,
                log,
                entries,
                log_max_read(),
                &mut has_seg,
                eb,
            )
        }
    })?;
    Ok(if has_seg { log } else { ptr::null_mut() })
}

/// # Safety
/// `index`, `out_log`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_log(
    index: *mut c_void,
    entries: bool,
    out_log: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let log = log_synced_impl(index, entries)?;
        // SAFETY: `out_log` is non-null.
        unsafe { *out_log = log };
        Ok(())
    })
}

fn check_prepared_seg_format(
    index: *mut c_void,
    max_read: c_int,
) -> Result<(u32, bool), SiftError> {
    let relid = log_ent_prepare(index)?;
    let dir_slot = with_log_state(|st| {
        st.entries
            .get(&relid)
            .map(|e| e.dir)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            })
    })?;
    let mut found = false;
    crate::guard::host_try(|heb| {
        // SAFETY: checks whether tombstone segment exists and validates format.
        unsafe { sift_r3_tl_check_seg_format(index, dir_slot, max_read, &mut found, heb) }
    })?;
    Ok((relid, found))
}

/// # Safety
/// `index`, `out_log`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_log_appender(
    index: *mut c_void,
    out_log: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut relid = 0u32;
        let mut relnum = 0u32;
        let mut hash = 0u32;
        // SAFETY: `index` is valid.
        unsafe { sift_r3_tl_rel_info(index, &mut relid, &mut relnum, &mut hash) };
        if let Some(log) = with_log_state(|st| {
            if !st.inval_all
                && let Some(e) = st.entries.get(&relid)
                && e.has_seg
                && !e.stale
                && e.relnumber == relnum
            {
                Some(e.log)
            } else {
                None
            }
        }) {
            // SAFETY: `out_log` is non-null.
            unsafe { *out_log = log };
            return Ok(());
        }
        let max_read = log_max_read();
        let (relid, found) = check_prepared_seg_format(index, max_read)?;
        if !found {
            // SAFETY: creates tombstone log segment.
            crate::guard::host_try(|heb_c| unsafe { sift_r3_tl_create_seg(index, heb_c) })?;
            let _ = check_prepared_seg_format(index, max_read)?;
        }
        let log = with_log_state(|st| {
            let Some(e) = st.entries.get_mut(&relid) else {
                return Err(SiftError::InvalidParam {
                    msg: "tomblog cache entry missing".into(),
                });
            };
            e.has_seg = true;
            Ok(e.log)
        })?;
        // SAFETY: `out_log` is non-null.
        unsafe { *out_log = log };
        Ok(())
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_log_create(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let (_, found) = check_prepared_seg_format(index, SIFT_COL_FORMAT_MAX_READ)?;
        if found {
            return Ok(());
        }
        // SAFETY: creates tombstone log segment and updates directory.
        crate::guard::host_try(|heb_c| unsafe { sift_r3_tl_create_seg(index, heb_c) })
    })
}

/// Pure decision logic for `drop_keep` (called from C `sift_tomb_rewrite_dv` / `log_changes`).
///
/// # Safety
/// `t`, `changed` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_drop_keep_entry(
    t: *mut SiftTombC,
    frozen: u32,
    aged: u32,
    tid_removed: bool,
    changed: *mut u64,
) -> bool {
    // SAFETY: `t` and `changed` are valid non-null pointers.
    let e = unsafe { &mut *t };
    if e.kind == SIFT_TOMB_DVEC || e.kind == SIFT_TOMB_DVEC_BODY {
        return true;
    }
    if e.kind == SIFT_TOMB_KEYCHG || e.kind == SIFT_TOMB_KEYADD {
        // SAFETY: pure xid helpers.
        let keep = unsafe {
            !sift_r3_tl_xid_precedes(e.xid, aged)
                && (!xid_is_normal(e.xid) || sift_r3_tl_xid_state(e.xid) != SIFT_XID_ABORTED)
        };
        if !keep {
            // SAFETY: `changed` is valid.
            unsafe { *changed += 1 };
        }
        return keep;
    }
    if tid_removed {
        // SAFETY: `changed` is valid.
        unsafe { *changed += 1 };
        return false;
    }
    if !xid_is_normal(e.xid) {
        return true;
    }
    // SAFETY: pure xid commit-log lookup.
    match unsafe { sift_r3_tl_xid_state(e.xid) } {
        SIFT_XID_ABORTED => {
            // SAFETY: `changed` is valid.
            unsafe { *changed += 1 };
            false
        }
        SIFT_XID_COMMITTED => {
            // SAFETY: pure xid comparison.
            if e.kind != SIFT_TOMB_LOCK && unsafe { sift_r3_tl_xid_precedes(e.xid, frozen) } {
                e.xid = FROZEN_XID;
                // SAFETY: `changed` is valid.
                unsafe { *changed += 1 };
            }
            true
        }
        _ => true,
    }
}

/// Pure helper for `fold_stamp_horizon`.
///
/// # Safety
/// `stamps`, `min_xmin`, `found` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_fold_stamp_horizon(
    stamps: *const SiftConnStampC,
    nj: c_int,
    lineage: u64,
    min_xmin: *mut u32,
    found: *mut bool,
) -> bool {
    // SAFETY: caller guarantees `stamps` holds `nj as usize` readable elements when non-null.
    let slice = unsafe { crate::guard::opt_slice(stamps, nj as usize) };
    for s in slice {
        if s.lineage == lineage {
            if !xid_is_normal(s.xmin) {
                return false;
            }
            // SAFETY: `min_xmin` and `found` are non-null.
            let is_found = unsafe { *found };
            // SAFETY: `min_xmin` is valid and `xid_precedes` is pure.
            if !is_found || unsafe { sift_r3_tl_xid_precedes(s.xmin, *min_xmin) } {
                // SAFETY: `min_xmin` and `found` are valid.
                unsafe {
                    *min_xmin = s.xmin;
                    *found = true;
                }
            }
        } else if s.lineage == 0 {
            return false;
        }
    }
    true
}

/// Pure check for whether `chan.base_xid` should be frozen after vacuum.
///
/// # Safety
/// `chan` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tl_should_freeze_chan(
    chan: *const SiftTombChanC,
    frozen: u32,
) -> bool {
    // SAFETY: `chan` is valid.
    let c = unsafe { &*chan };
    (c.flags & SIFT_TOMB_COMPLETE) != 0
        && xid_is_normal(c.base_xid)
        // SAFETY: pure xid helpers.
        && unsafe {
            sift_r3_tl_xid_precedes(c.base_xid, frozen)
                && sift_r3_tl_xid_state(c.base_xid) == SIFT_XID_COMMITTED
        }
}

/// # Safety
/// `index`, `cb`, `cb_state`, `stats`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_bulkdelete_tomb(
    index: *mut c_void,
    cb: *const c_void,
    cb_state: *mut c_void,
    stats: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let log = log_synced_impl(index, true)?;
        if log.is_null() {
            return Ok(());
        }
        // SAFETY: executes vacuum pass on tombstone log.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_tl_vacuum_exec(index, log, cb, cb_state, stats, heb)
        })
    })
}

/// # Safety
/// `info`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_vacuum_log(
    info: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: runs vacuum rebaseline + log vacuum.
        crate::guard::host_try(|heb| unsafe { sift_r3_tl_maint_vacuum_log(info, heb) })
    })
}

/// # Safety
/// `entries_out`, `bytes_out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_log_cache_stats(entries_out: *mut i64, bytes_out: *mut i64) {
    let cxts: Vec<*mut HostMemCtx> =
        with_log_state(|st| st.entries.values().map(|e| e.cxt).collect());
    let n = cxts.len() as i64;
    let mut bytes: i64 = 0;
    for cxt in cxts {
        // SAFETY: `cxt` is an active PG MemoryContext.
        bytes += unsafe { sift_r3_tl_cxt_allocated(cxt) };
    }
    // SAFETY: `entries_out` and `bytes_out` are non-null.
    unsafe {
        *entries_out = n;
        *bytes_out = bytes;
    }
}
