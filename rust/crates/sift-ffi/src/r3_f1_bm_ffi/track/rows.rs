//! Format 1 change-tracking trigger entrypoints (`src/col/f1/track/rows.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::track::{
    INVALID_OID, TrackTriggerEventC, oid_is_valid, sift_r3_trk_index_close,
    sift_r3_trk_index_get_relation, sift_r3_trk_index_open, sift_r3_trk_table_close,
};

const ROW_EXCLUSIVE_LOCK: c_int = 3;

struct RowMemoState {
    trigger: u32,
    index: u32,
    index_hash: [u32; 2],
    live: bool,
    hooked: bool,
}

impl RowMemoState {
    const fn new() -> Self {
        Self {
            trigger: INVALID_OID,
            index: INVALID_OID,
            index_hash: [0, 0],
            live: false,
            hooked: false,
        }
    }
}

struct SyncCell(UnsafeCell<RowMemoState>);
// SAFETY: Postgres backend execution is single-threaded per process.
unsafe impl Sync for SyncCell {}

static ROW_MEMO: SyncCell = SyncCell(UnsafeCell::new(RowMemoState::new()));

unsafe extern "C" {
    fn sift_r3_rows_register_hooks(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_rows_test_no_track() -> bool;
    fn sift_r3_rows_test_no_supersede() -> bool;
    fn sift_r3_rows_trigger_index(
        tg_oid: u32,
        out_idx: *mut u32,
        out_h0: *mut u32,
        out_h1: *mut u32,
        out_live: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rows_orphan_fired(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_rows_index_live(
        indexoid: u32,
        out_live: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_col_ends_rows(heapoid: u32) -> bool;
    fn sift_r3_rows_quarantine_skips(index: *mut c_void) -> bool;
    fn sift_r3_rows_finish_row_trigger(
        index: *mut c_void,
        tg_rel: *mut c_void,
        tg_tuple: *mut c_void,
        hot: bool,
        trig_is_heap_only: bool,
        blk: u32,
        off: u16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rows_stmt_superseded(
        index: *mut c_void,
        heap: *mut c_void,
        old_rel: *mut c_void,
        updatedcols: *mut c_void,
        fired_by_update: bool,
        out_superseded: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rows_track_old_keys(
        index: *mut c_void,
        heap: *mut c_void,
        old_rel: *mut c_void,
        old_rows: *mut c_void,
        tombstone: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rows_table_open(
        oid: u32,
        lockmode: c_int,
        out_rel: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rows_trigger_protocol_err(eb: *mut SiftErrBuf) -> SiftStatus;
}

fn lookup_trigger_index(tg_oid: u32) -> Result<(u32, [u32; 2], bool), SiftError> {
    let mut idx = INVALID_OID;
    let mut h0 = 0u32;
    let mut h1 = 0u32;
    let mut live = false;
    crate::guard::host_try(|eb| {
        // SAFETY: valid out-pointers for PG catalog lookup.
        unsafe { sift_r3_rows_trigger_index(tg_oid, &mut idx, &mut h0, &mut h1, &mut live, eb) }
    })?;
    Ok((idx, [h0, h1], live))
}

/// Called from PG syscache invalidation callback for RELOID / INDEXRELID.
///
/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rows_memo_inval(is_indexrelid: bool, hashvalue: u32) {
    // SAFETY: single-threaded Postgres backend.
    let m = unsafe { &mut *ROW_MEMO.0.get() };
    let slot = usize::from(is_indexrelid);
    if hashvalue == 0 || hashvalue == m.index_hash[slot] {
        m.trigger = INVALID_OID;
    }
}

fn track_row_impl(ev: &TrackTriggerEventC) -> Result<(), SiftError> {
    // SAFETY: read-only testing flag helper.
    if unsafe { sift_r3_rows_test_no_track() } {
        return Ok(());
    }
    // SAFETY: single-threaded Postgres backend.
    let m = unsafe { &mut *ROW_MEMO.0.get() };
    if !m.hooked {
        // SAFETY: registers PG xact/syscache callbacks once.
        crate::guard::host_try(|eb| unsafe { sift_r3_rows_register_hooks(eb) })?;
        m.hooked = true;
    }
    if m.trigger != ev.tg_oid {
        let (idx, hash, live) = lookup_trigger_index(ev.tg_oid)?;
        m.index = idx;
        m.index_hash = hash;
        m.live = live;
        if !oid_is_valid(idx) {
            // SAFETY: asks orphan worker via PG hook.
            crate::guard::host_try(|eb2| unsafe { sift_r3_rows_orphan_fired(eb2) })?;
        }
        m.trigger = ev.tg_oid;
    }
    if !m.live {
        return Ok(());
    }
    let idx_oid = m.index;
    let mut index: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: opens index relation with RowExclusiveLock.
        unsafe { sift_r3_trk_index_open(idx_oid, ROW_EXCLUSIVE_LOCK, &mut index, eb) }
    })?;

    let body_res: Result<(), SiftError> = (|| {
        // SAFETY: `index` is open.
        if unsafe { sift_r3_rows_quarantine_skips(index) } {
            return Ok(());
        }
        crate::guard::host_try(|eb2| {
            // SAFETY: `index`, `tg_relation`, `tg_trigtuple` are valid.
            unsafe {
                sift_r3_rows_finish_row_trigger(
                    index,
                    ev.tg_relation,
                    ev.tg_trigtuple,
                    ev.hot_new,
                    ev.trig_is_heap_only,
                    ev.trig_blk,
                    ev.trig_off,
                    eb2,
                )
            }
        })
    })();

    let mut eb_c = SiftErrBuf::default();
    // SAFETY: closes previously opened `index` (NoLock = 0).
    let _ = unsafe { sift_r3_trk_index_close(index, 0, &mut eb_c) };
    body_res
}

/// # Safety
/// `ev`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_track_old_rows(
    ev: *const TrackTriggerEventC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `ev` is populated on stack by C trampoline.
        let ev = unsafe { &*ev };
        if ev.called_as_trigger && ev.fired_after && ev.fired_for_row && !ev.fired_by_insert {
            return track_row_impl(ev);
        }
        if !ev.called_as_trigger || !ev.fired_after || ev.fired_for_row || !ev.has_oldtable {
            let mut heb = SiftErrBuf::default();
            // SAFETY: raises ERRCODE_E_R_I_E_TRIGGER_PROTOCOL_VIOLATED via host hook.
            let st = unsafe { sift_r3_rows_trigger_protocol_err(&mut heb) };
            return check_host_st(st, &heb);
        }

        let (indexoid, _, _) = lookup_trigger_index(ev.tg_oid)?;
        if !oid_is_valid(indexoid) {
            // SAFETY: notifies orphan worker.
            crate::guard::host_try(|heb2| unsafe { sift_r3_rows_orphan_fired(heb2) })?;
        }
        let mut is_live = false;
        crate::guard::host_try(|heb3| {
            // SAFETY: valid out pointer.
            unsafe { sift_r3_rows_index_live(indexoid, &mut is_live, heb3) }
        })?;
        if !is_live {
            return Ok(());
        }

        let mut heapoid = INVALID_OID;
        crate::guard::host_try(|heb4| {
            // SAFETY: valid out pointer.
            unsafe { sift_r3_trk_index_get_relation(indexoid, &mut heapoid, heb4) }
        })?;
        // SAFETY: pure backend state query.
        if heapoid != ev.tg_relid && !unsafe { sift_col_ends_rows(heapoid) } {
            return Ok(());
        }

        let mut index: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|heb5| {
            // SAFETY: opens index with RowExclusiveLock.
            unsafe { sift_r3_trk_index_open(indexoid, ROW_EXCLUSIVE_LOCK, &mut index, heb5) }
        })?;

        let mut heap: *mut c_void = ptr::null_mut();
        let mut opened_heap = false;
        let body_res: Result<(), SiftError> = (|| {
            // SAFETY: `index` is open.
            if unsafe { sift_r3_rows_quarantine_skips(index) || sift_r3_rows_test_no_track() } {
                return Ok(());
            }
            if heapoid == ev.tg_relid {
                heap = ev.tg_relation;
            } else {
                crate::guard::host_try(|heb6| {
                    // SAFETY: opens heap with RowExclusiveLock.
                    unsafe { sift_r3_rows_table_open(heapoid, ROW_EXCLUSIVE_LOCK, &mut heap, heb6) }
                })?;
                opened_heap = true;
            }
            let mut superseded = false;
            crate::guard::host_try(|heb7| {
                // SAFETY: `index`, `heap`, `ev.tg_relation` are valid open Relations.
                unsafe {
                    sift_r3_rows_stmt_superseded(
                        index,
                        heap,
                        ev.tg_relation,
                        ev.tg_updatedcols,
                        ev.fired_by_update,
                        &mut superseded,
                        heb7,
                    )
                }
            })?;
            // SAFETY: read-only testing flag helper.
            if unsafe { sift_r3_rows_test_no_supersede() } {
                superseded = false;
            }
            // SAFETY: all relation/tuplestore pointers are valid.
            crate::guard::host_try(|heb8| unsafe {
                sift_r3_rows_track_old_keys(
                    index,
                    heap,
                    ev.tg_relation,
                    ev.tg_oldtable,
                    !superseded,
                    heb8,
                )
            })
        })();

        if opened_heap {
            let mut heb_c = SiftErrBuf::default();
            // SAFETY: closes previously opened heap (NoLock = 0).
            let _ = unsafe { sift_r3_trk_table_close(heap, 0, &mut heb_c) };
        }
        let mut heb_ic = SiftErrBuf::default();
        // SAFETY: closes previously opened index (NoLock = 0).
        let _ = unsafe { sift_r3_trk_index_close(index, 0, &mut heb_ic) };
        body_res
    })
}
