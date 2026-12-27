//! Format 1 per-relation tombstone log cache & vacuum (`src/col/f1/tomblog.c` cutover).

use crate::abi::pg_req::{RootCache, RootCallbacks, RootStats};
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::SiftConnStampC;

use crate::conn::{SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG};
use crate::root::pg_callbacks::{
    ERRCODE_OBJ_NOT_IN_PREREQ, dir_read_snap, dir_version, mcxt_allocated, mcxt_switch, pg_error,
    rel_exists, rel_meta_info, snap_version,
};
use crate::root::supersede::tombs_flush_impl;
use crate::root::tombstone_vacuum::tl_vacuum_exec_rs;
use crate::track::{SIFT_TOMB_LOCK, SiftTombC};
use sift_maint::tomb_ops::{SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};

use crate::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
pub(crate) use crate::track::SiftTombChanC;
use crate::track::{SIFT_TOMB_COMPLETE, SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
use sift_abi::pg::FROZEN_XID;

use crate::abi::consts_shared::SIFT_COL_FORMAT_MAX_READ;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_log_max_read: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_no_log_reap: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
const fn xid_is_normal(xid: u32) -> bool {
    xid >= 3
}

#[inline]
pub(crate) fn xid_precedes(a: u32, b: u32) -> bool {
    if a < 3 {
        return b >= 3;
    }
    if b < 3 {
        return false;
    }
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
fn xid_state(xid: u32) -> u32 {
    // SAFETY: `sift_xid_state` is a direct Rust function.
    unsafe { crate::tomb::entry::sift_xid_state(xid) }
}

struct LogEntry {
    _relid: u32,
    hash: u32,
    stale: bool,
    relnumber: u32,
    has_seg: bool,
    cxt: *mut HostMemCtx,
    dir: *mut c_void,
    pins: c_int,
    pin_cx: *mut HostMemCtx,
    tick: u64,
    log: *mut c_void,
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

unsafe fn drop_entry(cxt: *mut HostMemCtx, log: *mut c_void) {
    if !log.is_null() {
        unsafe { crate::tomb::runtime::sift_tomb_forget(log.cast()) };
    }
    if !cxt.is_null() {
        unsafe { crate::host::sift_cache_delete_context(cxt) };
    }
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

pub(super) fn tl_oldest_impl() -> u64 {
    with_log_state(|st| match log_victim_key(st) {
        Some(k) => st.entries.get(&k).map_or(u64::MAX, |e| e.tick),
        None => u64::MAX,
    })
}

pub(super) fn tl_evict_one_impl() -> bool {
    let victim = with_log_state(|st| log_victim_key(st).and_then(|k| st.entries.remove(&k)));
    if let Some(e) = victim {
        unsafe { drop_entry(e.cxt, e.log) };
        return true;
    }
    false
}

pub(super) fn tl_evict_all_impl() {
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
        unsafe { drop_entry(cxt, log) };
    }
}

pub(super) fn tl_xact_impl(event: c_int) {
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
        if !log.is_null() {
            unsafe { crate::tomb::runtime::sift_tomb_xact_end(log.cast()) };
        }
    }
}

pub(super) fn tl_inval_impl(hashvalue: u32) {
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

pub(super) fn tl_unpin_impl(relid: u32) {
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
        let tick = crate::host::sift_cache_tick();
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
        if rel_exists(k) {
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
        unsafe { drop_entry(cxt, log) };
    }
}

unsafe fn refresh_dir_slot(
    index: *mut HostRel,
    cxt: *mut HostMemCtx,
    dir_slot: *mut *mut c_void,
) -> Result<(), SiftError> {
    let cur = unsafe { *dir_slot };
    let dv = unsafe { dir_version(index)? };
    if !cur.is_null() && unsafe { snap_version(cur.cast()) } == dv {
        return Ok(());
    }
    if !cur.is_null() {
        unsafe {
            crate::execution_kernels::sift_dir_free(cur);
            *dir_slot = ptr::null_mut();
        }
    }
    let old = unsafe { mcxt_switch(cxt) };
    let dr = unsafe { dir_read_snap(index, 3, false, true) };
    unsafe { mcxt_switch(old) };
    let (snap, _, _, _, _, _, _, _, _) = dr?;
    unsafe { *dir_slot = snap };
    Ok(())
}

fn log_ent_prepare(index: *mut HostRel) -> Result<u32, SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    let (relid, relnum, hash) = (meta.oid, meta.relnum, meta.syshash);

    if !with_log_state(|st| st.registered) {
        // SAFETY: caller upholds PG leaf call invariants.
        let _r_rg = unsafe { pg_leaf!(RootCallbacks; i32s_0: 1).try_run()? };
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
        unsafe { drop_entry(old_cxt, old_log) };
    }

    if need_new {
        // SAFETY: caller upholds PG leaf call invariants.
        let r_cr = unsafe { pg_leaf!(RootCache; i32s_0: 0).try_run()? };
        let cxt: *mut HostMemCtx = r_cr.p0.cast();
        let log = r_cr.p1;
        let dir_slot = r_cr.p2;
        let tick = crate::host::sift_cache_tick();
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
            unsafe { drop_entry(old.cxt, old.log) };
        }
    }

    let cur_cx = sift_pg_agg_exec::sift_host_current_mcxt();
    let need_pin = with_log_state(|st| {
        st.entries
            .get(&relid)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            })
            .map(|e| e.pin_cx != cur_cx)
    })?;
    if need_pin {
        // SAFETY: caller upholds PG leaf call invariants.
        let _r_pin = unsafe { pg_leaf!(RootCallbacks; i32s_0: 5, u32s_0: relid).try_run()? };
    }
    let tick = crate::host::sift_cache_tick();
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
    unsafe { refresh_dir_slot(index, cxt, dir_slot.cast())? };
    Ok(relid)
}

unsafe fn check_seg_fmt(
    index: *mut HostRel,
    dir_slot: *mut c_void,
    max_read: c_int,
) -> Result<Option<u64>, SiftError> {
    // SAFETY: `dir_slot` points to `*mut SiftDirSnapshot`.
    let dir = unsafe { *(dir_slot.cast::<*const c_void>()) };
    let seg = unsafe { crate::tomb::runtime::sift_tomb_find_seg(dir) };
    if seg.is_null() {
        return Ok(None);
    }
    let (fmt, seg_gen) = unsafe { ((*seg).format, (*seg).generation) };
    if c_int::from(fmt) > max_read {
        let meta = unsafe { rel_meta_info(index)? };
        let nm = unsafe { CStr::from_ptr(meta.name) }.to_str().unwrap_or("");
        unsafe {
            pg_error(
                ERRCODE_OBJ_NOT_IN_PREREQ,
                &format!(
                    "index \"{nm}\" has a tombstone log of column format 1.{fmt}, this build reads up to 1.{max_read}"
                ),
                None,
                Some("Use a newer pg_sift, or REINDEX."),
            )?;
        }
    }
    Ok(Some(seg_gen))
}

pub(crate) fn col_log_impl(index: *mut HostRel, entries: bool) -> Result<*mut c_void, SiftError> {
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
    let Some(seg_gen) = (unsafe { check_seg_fmt(index, dir_slot, log_max_read())? }) else {
        return Ok(ptr::null_mut());
    };
    let mut r_sy =
        pg_leaf!(RootCache; i32s_0: 1, p0: index, p1: cxt, p2: log, u64s_0: seg_gen, b0: entries);
    unsafe { r_sy.try_call()? };
    Ok(log)
}

fn check_prepared_seg_format(
    index: *mut HostRel,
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
    let found = unsafe { check_seg_fmt(index, dir_slot, max_read)? }.is_some();
    Ok((relid, found))
}

pub(crate) fn col_log_appender_impl(index: *mut HostRel) -> Result<*mut c_void, SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    if let Some(log) = with_log_state(|st| {
        if !st.inval_all
            && let Some(e) = st.entries.get(&meta.oid)
            && e.has_seg
            && !e.stale
            && e.relnumber == meta.relnum
        {
            Some(e.log)
        } else {
            None
        }
    }) {
        return Ok(log);
    }
    let max_read = log_max_read();
    let (relid, found) = check_prepared_seg_format(index, max_read)?;
    if !found {
        // SAFETY: caller upholds PG leaf call invariants.
        let _r_cs = unsafe { pg_leaf!(RootStats; i32s_0: 5, p0: index).try_run()? };
        let _ = check_prepared_seg_format(index, max_read)?;
    }
    with_log_state(|st| {
        let Some(e) = st.entries.get_mut(&relid) else {
            return Err(SiftError::InvalidParam {
                msg: "tomblog cache entry missing".into(),
            });
        };
        e.has_seg = true;
        Ok(e.log)
    })
}

pub(crate) fn col_log_create_impl(index: *mut HostRel) -> Result<(), SiftError> {
    let (_, found) = check_prepared_seg_format(index, SIFT_COL_FORMAT_MAX_READ)?;
    if found {
        return Ok(());
    }
    let mut r_cs = pg_leaf!(RootStats; i32s_0: 5, p0: index);
    unsafe { r_cs.try_call() }
}

pub(crate) unsafe fn drop_keep_entry_impl(
    t: *mut SiftTombC,
    frozen: u32,
    aged: u32,
    tid_removed: bool,
    changed: &mut u64,
) -> bool {
    let e = unsafe { &mut *t };
    if e.kind == u16::from(SIFT_TOMB_DVEC) || e.kind == u16::from(SIFT_TOMB_DVEC_BODY) {
        return true;
    }
    if e.kind == u16::from(SIFT_TOMB_KEYCHG) || e.kind == u16::from(SIFT_TOMB_KEYADD) {
        let keep = !xid_precedes(e.xid, aged)
            && (!xid_is_normal(e.xid) || xid_state(e.xid) != SIFT_XID_ABORTED);
        if !keep {
            *changed += 1;
        }
        return keep;
    }
    if tid_removed {
        *changed += 1;
        return false;
    }
    if !xid_is_normal(e.xid) {
        return true;
    }
    match xid_state(e.xid) {
        SIFT_XID_ABORTED => {
            *changed += 1;
            false
        }
        SIFT_XID_COMMITTED => {
            if e.kind != SIFT_TOMB_LOCK && xid_precedes(e.xid, frozen) {
                e.xid = FROZEN_XID;
                *changed += 1;
            }
            true
        }
        _ => true,
    }
}

pub(crate) unsafe fn fold_stamp_horizon_impl(
    stamps: *const SiftConnStampC,
    nj: c_int,
    lineage: u64,
    min_xmin: &mut u32,
    found: &mut bool,
) -> bool {
    let slice = unsafe { crate::guard::opt_slice(stamps, nj as usize) };
    for s in slice {
        if s.lineage == lineage {
            if !xid_is_normal(s.xmin) {
                return false;
            }
            let is_found = *found;
            if !is_found || xid_precedes(s.xmin, *min_xmin) {
                *min_xmin = s.xmin;
                *found = true;
            }
        } else if s.lineage == 0 {
            return false;
        }
    }
    true
}

pub(crate) fn should_freeze_chan_impl(c: &SiftTombChanC, frozen: u32) -> bool {
    (c.flags & SIFT_TOMB_COMPLETE) != 0
        && xid_is_normal(c.base_xid)
        && xid_precedes(c.base_xid, frozen)
        && xid_state(c.base_xid) == SIFT_XID_COMMITTED
}

pub(crate) unsafe fn maint_bulkdelete_tomb_impl(
    index: *mut HostRel,
    cb: *const c_void,
    cb_state: *mut c_void,
    stats: *mut c_void,
) -> Result<(), SiftError> {
    let log = col_log_impl(index, true)?;
    if log.is_null() {
        return Ok(());
    }
    unsafe { tl_vacuum_exec_rs(index, log, cb, cb_state, stats) }
}

/* ---- Rust-internal wrappers still used by `col_ffi::test_f1_sql_b_exec` ---- */

pub unsafe fn sift_rs_col_log(
    index: *mut HostRel,
    entries: bool,
    out_log: *mut *mut sift_abi::HostF1Log,
) -> Result<(), SiftError> {
    let log = col_log_impl(index, entries)?;
    unsafe { *out_log = log.cast() };
    Ok(())
}

pub unsafe fn sift_rs_col_log_create(index: *mut HostRel, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(eb, || col_log_create_impl(index)) }
}

pub unsafe fn sift_rs_col_log_cache_stats(entries_out: *mut i64, bytes_out: *mut i64) {
    let cxts: Vec<*mut HostMemCtx> =
        with_log_state(|st| st.entries.values().map(|e| e.cxt).collect());
    let n = cxts.len() as i64;
    let mut bytes: i64 = 0;
    for cxt in cxts {
        bytes += unsafe { mcxt_allocated(cxt, true) };
    }
    unsafe {
        *entries_out = n;
        *bytes_out = bytes;
    }
}

/* ---- Direct PostgreSQL C-ABI entrypoints ---- */

/// Public C entrypoint `sift_col_log`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_log(index: *mut HostRel) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = col_log_impl(index, true)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_col_log_header`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_log_header(index: *mut HostRel) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = col_log_impl(index, false)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_col_log_appender`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_log_appender(index: *mut HostRel) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = col_log_appender_impl(index)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_col_log_create`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_log_create(index: *mut HostRel) {
    unsafe { pg_result(ptr::null_mut(), || col_log_create_impl(index)) };
}

/// Public C entrypoint `maint_bulkdelete_tomb`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn maint_bulkdelete_tomb(
    index: *mut HostRel,
    _e: *const c_void,
    cb: *const c_void,
    cb_state: *mut c_void,
    stats: *mut c_void,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            maint_bulkdelete_tomb_impl(index, cb, cb_state, stats)
        });
    }
}

/// Public C entrypoint `maint_vacuum_log`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn maint_vacuum_log(info: *mut c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let r_v = pg_leaf!(RootCache; i32s_0: 4, p0: info).try_run()?;
            maint_bulkdelete_tomb_impl(r_v.p1.cast(), ptr::null(), ptr::null_mut(), ptr::null_mut())
        });
    }
}
