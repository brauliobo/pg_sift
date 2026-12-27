//! Live C-ABI table utility helpers (reindex build tracking, deferred derived queue,
//! tier-policy rebind, and concurrent validation build registry).
//!
//! Backed by `sift-table-am::utility::DeferredDerivedQueue`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_col_api::HostRelId;
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_am::utility::DeferredDerivedQueue;

use crate::am::util::rebind_one_leaf;
use crate::am::util::rebind_read_leaf;
use crate::am::util::refresh_deferred_one_leaf;
use crate::am::util::reindex_xid_ready_leaf;
use crate::am::util::val_alloc_leaf;
use crate::am::util::val_arm_leaf;
use crate::am::util::val_run_scan_leaf;
use crate::am::util::wake_built_index_leaf;
use crate::common::loc_eq;
use crate::common::{XACT_EVENT_PRE_COMMIT, tbl_pg_val, tbl_pg_void};
use crate::f2::leaf::{
    GetTopTransactionIdIfAny, Q_UTIL_REINDEX_CB, Q_UTIL_VAL_NOTE, sift_db_has_extension,
    sift_maint_here_available, tbl_q,
};

#[derive(Copy, Clone, Debug)]
struct ValidationEntry {
    handle: *mut c_void,
    portal: *mut c_void,
    heap: u32,
    index: u32,
    heap_file: RelFileLocator,
    index_file: RelFileLocator,
}

#[derive(Clone, Debug)]
pub struct RebuiltIndex {
    pub relid: u32,
    pub table: u32,
    pub nsp: u32,
    pub name: [u8; 64],
}

#[derive(Default, Debug)]
struct TblUtilityState {
    reindex_active: bool,
    reindex_oids: Vec<u32>,
    deferred: DeferredDerivedQueue,
    validations: Vec<ValidationEntry>,
}

thread_local! {
    static UTIL: RefCell<TblUtilityState> = RefCell::new(TblUtilityState::default());
}

/* ---- Concurrent REINDEX build tracking ---- */

pub fn sift_rs_util_reindex_begin() -> bool {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.reindex_active {
            return false;
        }
        st.reindex_active = true;
        st.reindex_oids.clear();
        true
    })
}

pub fn sift_rs_util_reindex_end() {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        st.reindex_active = false;
        st.reindex_oids.clear();
    });
}

pub fn sift_rs_util_reindex_track(oid: u32, concurrent: bool) {
    if !concurrent {
        return;
    }
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.reindex_active {
            st.reindex_oids.push(oid);
        }
    });
}

pub fn sift_rs_util_reindex_count() -> c_int {
    UTIL.with(|cell| cell.borrow().reindex_oids.len() as c_int)
}

/// Copies tracked concurrent reindex OIDs into `dst[0..cap]` and returns count copied.
///
/// # Safety
/// `dst` must have `cap` writable `u32` elements.
pub unsafe fn sift_rs_util_reindex_snapshot(dst: *mut u32, cap: c_int) -> c_int {
    if dst.is_null() || cap <= 0 {
        return 0;
    }
    UTIL.with(|cell| {
        let st = cell.borrow();
        let n = st.reindex_oids.len().min(cap as usize);
        // SAFETY: `dst` has at least `n` writable elements.
        unsafe { ptr::copy_nonoverlapping(st.reindex_oids.as_ptr(), dst, n) };
        n as c_int
    })
}

pub fn sift_rs_util_reindex_remove(oid: u32) {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(pos) = st.reindex_oids.iter().position(|&x| x == oid) {
            st.reindex_oids.remove(pos);
        }
    });
}

/* ---- Deferred derived index build queue ---- */

pub fn sift_rs_util_defer_begin() -> bool {
    UTIL.with(|cell| cell.borrow_mut().deferred.begin())
}

pub fn sift_rs_util_defer_add(oid: u32) -> bool {
    UTIL.with(|cell| cell.borrow_mut().deferred.defer(HostRelId(oid)))
}

pub fn sift_rs_util_defer_count() -> c_int {
    UTIL.with(|cell| cell.borrow().deferred.len() as c_int)
}

/// Drains deferred derived index OIDs into `dst[0..cap]` and ends the defer scope.
///
/// # Safety
/// `dst` may be null if `cap == 0`, otherwise must have `cap` writable `u32`s.
pub unsafe fn sift_rs_util_defer_end(dst: *mut u32, cap: c_int) -> c_int {
    UTIL.with(|cell| {
        let items = cell.borrow_mut().deferred.finish();
        let n = items.len().min(cap.max(0) as usize);
        if n > 0 && !dst.is_null() {
            for (i, id) in items.iter().take(n).enumerate() {
                // SAFETY: `dst` has at least `n` writable elements.
                unsafe { *dst.add(i) = id.0 };
            }
        }
        n as c_int
    })
}

pub fn defer_derived_drain() -> Vec<u32> {
    UTIL.with(|cell| {
        cell.borrow_mut()
            .deferred
            .finish()
            .into_iter()
            .map(|id| id.0)
            .collect()
    })
}

/* ---- Concurrent validation build registry ---- */

/// Registers an opaque C `BuildSnapshot *` handle in the backend's validation list.
///
/// # Safety
/// `heap_file` and `index_file` must be valid `RelFileLocator` pointers.
pub unsafe fn sift_rs_util_val_remember(
    handle: *mut c_void,
    portal: *mut c_void,
    heap: u32,
    index: u32,
    heap_file: *const RelFileLocator,
    index_file: *const RelFileLocator,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (Some(&hf), Some(&ixf)) = (heap_file.as_ref(), index_file.as_ref()) else {
            return;
        };
        UTIL.with(|cell| {
            cell.borrow_mut().validations.push(ValidationEntry {
                handle,
                portal,
                heap,
                index,
                heap_file: hf,
                index_file: ixf,
            });
        });
    }
}

/// Finds the newest registered validation snapshot matching `(portal, heap, index, locators)`.
///
/// # Safety
/// `heap_file` and `index_file` must be valid `RelFileLocator` pointers.
pub unsafe fn sift_rs_util_val_find(
    portal: *mut c_void,
    heap: u32,
    index: u32,
    heap_file: *const RelFileLocator,
    index_file: *const RelFileLocator,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (Some(&hf), Some(&ixf)) = (heap_file.as_ref(), index_file.as_ref()) else {
            return ptr::null_mut();
        };
        UTIL.with(|cell| {
            let st = cell.borrow();
            st.validations
                .iter()
                .rev()
                .find(|e| {
                    e.portal == portal
                        && e.heap == heap
                        && e.index == index
                        && loc_eq(e.heap_file, hf)
                        && loc_eq(e.index_file, ixf)
                })
                .map_or(ptr::null_mut(), |e| e.handle)
        })
    }
}

/// Removes `handle` from the validation build registry.
pub fn sift_rs_util_val_forget(handle: *mut c_void) {
    UTIL.with(|cell| {
        cell.borrow_mut().validations.retain(|e| e.handle != handle);
    });
}

/* ---- Rust-to-Rust orchestration helpers for `table_utility.rs` ---- */

pub fn wake_built_index(oid: u32) -> Result<(), SiftError> {
    wake_built_index_leaf(oid)
}

pub fn wake_reindex_begin() -> bool {
    if !(sift_db_has_extension() && sift_maint_here_available()) || !sift_rs_util_reindex_begin() {
        return false;
    }
    let _ = tbl_q(Q_UTIL_REINDEX_CB, ptr::null(), ptr::null(), 1);
    true
}

pub fn wake_reindex_end() {
    let _ = tbl_q(Q_UTIL_REINDEX_CB, ptr::null(), ptr::null(), 0);
    sift_rs_util_reindex_end();
}

pub fn defer_derived_begin() -> bool {
    if !sift_db_has_extension() {
        return false;
    }
    sift_rs_util_defer_begin()
}

pub fn refresh_deferred_derived(indexes: &[u32]) -> Result<(), SiftError> {
    if indexes.is_empty() {
        return Ok(());
    }
    crate::f2::pg::command_increment()?;
    for &oid in indexes {
        refresh_deferred_one_leaf(oid)?;
    }
    Ok(())
}

unsafe extern "C" fn rebind_push_cb(
    arg: *mut c_void,
    relid: u32,
    table: u32,
    nsp: u32,
    name: *const u8,
) {
    let mut nm = [0u8; 64];
    if !name.is_null() {
        // SAFETY: `name` points to a 64-byte `NameData`.
        unsafe { ptr::copy_nonoverlapping(name, nm.as_mut_ptr(), 64) };
    }
    // SAFETY: `arg` points to caller's `&mut Vec<RebuiltIndex>`.
    let out = unsafe { &mut *(arg.cast::<Vec<RebuiltIndex>>()) };
    out.push(RebuiltIndex {
        relid,
        table,
        nsp,
        name: nm,
    });
}

pub fn rebind_read(concurrent: bool) -> Result<Vec<RebuiltIndex>, SiftError> {
    let mut out = Vec::new();
    if !concurrent {
        return Ok(out);
    }
    let arg = (&raw mut out).cast::<c_void>();
    rebind_read_leaf(rebind_push_cb, arg)?;
    Ok(out)
}

pub fn rebind_rebuilt(items: &[RebuiltIndex]) -> Result<(), SiftError> {
    for b in items {
        rebind_one_leaf(b.relid, b.table, b.nsp, b.name.as_ptr())?;
    }
    Ok(())
}

/* ---- Direct C-ABI exports for external `src/col/` and PG callbacks ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_track_reindex_build(oid: u32, concurrent: bool) {
    sift_rs_util_reindex_track(oid, concurrent);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_defer_derived_build(oid: u32) -> bool {
    sift_rs_util_defer_add(oid)
}

/// XactCallback entrypoint for waking concurrently reindexed indexes on PRE_COMMIT.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_wake_reindexed_cb(event: c_int) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let xid = GetTopTransactionIdIfAny();
            if event != XACT_EVENT_PRE_COMMIT || xid == 0 {
                return Ok(());
            }
            let oids: Vec<u32> = UTIL.with(|c| c.borrow().reindex_oids.clone());
            if oids.is_empty() {
                return Ok(());
            }
            let mut ready = Vec::new();
            for oid in oids {
                if reindex_xid_ready_leaf(oid, xid)? {
                    ready.push(oid);
                    sift_rs_util_reindex_remove(oid);
                }
            }
            for oid in ready {
                wake_built_index(oid)?;
            }
            Ok(())
        })
    };
}

type ValKey = (*mut c_void, u32, u32, RelFileLocator, RelFileLocator);

/// # Safety
/// `heap` and `index` must be valid PG `Relation`s.
unsafe fn fetch_val_key(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> Option<ValKey> {
    let (key, valid) = unsafe { validation_key(heap, index) };
    valid.then_some(key)
}
unsafe fn validation_key(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> (ValKey, bool) {
    use crate::types::rd_at;
    use sift_pg_base::sys::pg_layout;
    unsafe extern "C" {
        static ActivePortal: *mut c_void;
        fn GetHeapamTableAmRoutine() -> *const c_void;
    }
    unsafe {
        let l = pg_layout();
        let locator = |r| RelFileLocator {
            spc_oid: rd_at(r, l.relation_spc),
            db_oid: rd_at(r, l.relation_db),
            rel_number: rd_at(r, l.relation_number),
        };
        let am: *const c_void = rd_at(heap, l.relation_am);
        (
            (
                ActivePortal,
                rd_at(heap, l.relation_id),
                rd_at(index, l.relation_id),
                locator(heap),
                locator(index),
            ),
            !ActivePortal.is_null() && am == GetHeapamTableAmRoutine(),
        )
    }
}

/// Direct C-ABI entrypoint `sift_concurrent_validation_remember`.
///
/// # Safety
/// `heap`, `index`, and optional `scan` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_concurrent_validation_remember(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    scan: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(heap, || {
            let Some((portal, h_oid, i_oid, hf, ixf)) = fetch_val_key(heap, index) else {
                return Ok(());
            };
            let handle = val_alloc_leaf(scan)?;
            sift_rs_util_val_remember(handle, portal, h_oid, i_oid, &hf, &ixf);
            Ok(())
        })
    };
}

/// Direct C-ABI entrypoint `sift_concurrent_validation_start`.
///
/// # Safety
/// `heap` and `index` must be valid PG `Relation`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_concurrent_validation_start(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(heap, || {
            let Some((portal, h_oid, i_oid, hf, ixf)) = fetch_val_key(heap, index) else {
                return Ok(false);
            };
            let handle = sift_rs_util_val_find(portal, h_oid, i_oid, &hf, &ixf);
            if handle.is_null() {
                return Ok(false);
            }
            #[cfg(feature = "testing")]
            let blks = crate::host::sift_f2_validation_heap_blocks(heap) as i64;
            #[cfg(not(feature = "testing"))]
            let blks = 0i64;
            let _ = tbl_q(Q_UTIL_VAL_NOTE, heap.cast(), handle, blks);
            Ok(true)
        })
    }
}

/// Direct C-ABI entrypoint `sift_concurrent_validation_arm`.
///
/// # Safety
/// `heap` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_concurrent_validation_arm(heap: *mut sift_abi::HostRel) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_void(heap, || val_arm_leaf(heap)) };
}

/// MemoryContext reset callback for validation build snapshots.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_val_forget_cb(handle: *mut c_void) {
    sift_rs_util_val_forget(handle);
}

/// Validation scan hook invoked via temporary `validation_am.index_validate_scan`.
///
/// # Safety
/// All PostgreSQL `index_validate_scan` arguments must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_val_validate_scan(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut c_void,
    snapshot: *mut sift_abi::HostSnap,
    state: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(heap, || {
            let ((portal, h_oid, i_oid, hf, ixf), _) = validation_key(heap, index);
            let handle = sift_rs_util_val_find(portal, h_oid, i_oid, &hf, &ixf);
            val_run_scan_leaf(heap, index, info, snapshot, state, handle)
        })
    };
}
