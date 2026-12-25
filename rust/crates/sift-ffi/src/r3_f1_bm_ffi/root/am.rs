//! Format 1 access method insert & statement batch tracking (`src/col/f1/am.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, AtomicU64};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::root::supersede::tombs_flush_impl;
use crate::r3_f1_bm_ffi::track::INVALID_OID;

pub const SIFT_COL_FORMAT_MINOR: c_int = 15;

#[unsafe(no_mangle)]
pub static sift_col_format_minor: AtomicI32 = AtomicI32::new(SIFT_COL_FORMAT_MINOR);

#[unsafe(no_mangle)]
pub static am_leaf_plan: AtomicU64 = AtomicU64::new(0);

const XACT_EVENT_COMMIT: c_int = 0;
const XACT_EVENT_ABORT: c_int = 2;
const XACT_EVENT_PREPARE: c_int = 4;
const XACT_EVENT_PRE_COMMIT: c_int = 5;
const XACT_EVENT_PRE_PREPARE: c_int = 7;

const SUBXACT_EVENT_START_SUB: c_int = 0;
const SUBXACT_EVENT_ABORT_SUB: c_int = 2;

const STMT_SPECULATIVE: u32 = 1;
const STMT_UPDATING: u32 = 2;
const STMT_WRITING: u32 = 4;
const STMT_ENDING: u32 = 8;

struct StmtEntry {
    id: u64,
    what: u32,
    prev_cid: u32,
    prev_set: bool,
    estate: *mut c_void,
    rels: Vec<u32>,
    roots: Vec<u32>,
}

struct BatchState {
    hooked: bool,
    seen: bool,
    stmts: i32,
    blind: bool,
    blind_copy: bool,
    blind_wrote: bool,
    writes: i32,
    cid: u32,
    cid_set: bool,
    inserting: bool,
    updates: i32,
    next_id: u64,
    open: Vec<StmtEntry>,
}

impl BatchState {
    const fn new() -> Self {
        Self {
            hooked: false,
            seen: false,
            stmts: 0,
            blind: false,
            blind_copy: false,
            blind_wrote: false,
            writes: 0,
            cid: 0,
            cid_set: false,
            inserting: false,
            updates: 0,
            next_id: 1,
            open: Vec::new(),
        }
    }
}

struct SyncBatch(UnsafeCell<BatchState>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncBatch {}

static BATCH: SyncBatch = SyncBatch(UnsafeCell::new(BatchState::new()));

unsafe extern "C" {
    fn sift_r3_am_register_batch_hooks(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_am_flush_wbuf_all(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_am_cur_cid(out_cid: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_am_register_stmt_cb(estate: *mut c_void, id: u64, eb: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_r3_am_is_partition_ancestor(
        heapoid: u32,
        roots: *const u32,
        nroots: c_int,
        out_yes: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_am_aminsert_exec(
        index: *mut c_void,
        values: *mut usize,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut c_void,
        batch_seen: bool,
        batch_stmts: c_int,
        batch_updates: c_int,
        batch_blind: bool,
        batch_blind_copy: bool,
        out_did_insert: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub fn batch_hook_impl() -> Result<(), SiftError> {
    crate::r3_core_ffi::dispatch::sift_xact_touch();
    // SAFETY: single-threaded backend state.
    let b = unsafe { &mut *BATCH.0.get() };
    if !b.hooked {
        // SAFETY: registers PG xact & subxact callbacks once.
        crate::guard::host_try(|eb| unsafe { sift_r3_am_register_batch_hooks(eb) })?;
        b.hooked = true;
    }
    Ok(())
}

pub fn flush_held_impl() -> Result<(), SiftError> {
    tombs_flush_impl()?;
    // SAFETY: flushes pending write buffers under quarantine.
    crate::guard::host_try(|eb| unsafe { sift_r3_am_flush_wbuf_all(eb) })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_batch_hook(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, { batch_hook_impl() })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_flush_held(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, { flush_held_impl() })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_batch_xact(event: c_int, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if event == XACT_EVENT_PRE_PREPARE || event == XACT_EVENT_PRE_COMMIT {
            flush_held_impl()?;
        } else if event == XACT_EVENT_ABORT {
            crate::r3_f1_ws_ffi::wbuf::pending::sift_cwbuf_discard(0);
            // SAFETY: discards held tombstones.
            unsafe { crate::r3_f1_bm_ffi::root::supersede::sift_rs_col_tombs_discard() };
            // SAFETY: single-threaded backend state.
            let b = unsafe { &mut *BATCH.0.get() };
            b.inserting = false;
            b.cid_set = false;
        }
        if event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT {
            // SAFETY: clears held tombstone slots.
            unsafe { crate::r3_f1_bm_ffi::root::supersede::sift_rs_col_tombs_end() };
            // SAFETY: single-threaded backend state.
            let b = unsafe { &mut *BATCH.0.get() };
            b.seen = false;
            b.blind = false;
            b.blind_copy = false;
            b.blind_wrote = false;
        }
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_batch_subxact(
    event: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if event == SUBXACT_EVENT_START_SUB {
            flush_held_impl()?;
        } else if event == SUBXACT_EVENT_ABORT_SUB {
            crate::r3_f1_ws_ffi::wbuf::pending::sift_cwbuf_discard(0);
            // SAFETY: discards held tombstones.
            unsafe { crate::r3_f1_bm_ffi::root::supersede::sift_rs_col_tombs_discard() };
            // SAFETY: single-threaded backend state.
            let b = unsafe { &mut *BATCH.0.get() };
            b.inserting = false;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stmt_done(id: u64) {
    // SAFETY: single-threaded backend state.
    let b = unsafe { &mut *BATCH.0.get() };
    if let Some(pos) = b.open.iter().rposition(|e| e.id == id) {
        let st = b.open.remove(pos);
        b.cid = st.prev_cid;
        b.cid_set = st.prev_set;
        if (st.what & STMT_SPECULATIVE) != 0 {
            b.stmts -= 1;
        }
        if (st.what & STMT_UPDATING) != 0 {
            b.updates -= 1;
        }
        if (st.what & STMT_WRITING) != 0 {
            b.writes -= 1;
        }
    }
}

/// # Safety
/// `estate` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stmt_is_open(estate: *mut c_void) -> bool {
    // SAFETY: single-threaded backend state.
    let b = unsafe { &*BATCH.0.get() };
    b.open.iter().any(|e| e.estate == estate)
}

/// # Safety
/// `estate`, `rels_ptr`, `roots_ptr`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stmt_note(
    estate: *mut c_void,
    speculative: bool,
    updating: bool,
    writing: bool,
    ending: bool,
    rels_ptr: *const u32,
    nrels: c_int,
    roots_ptr: *const u32,
    nroots: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if !(speculative || updating || writing || ending) {
            return Ok(());
        }
        // SAFETY: single-threaded backend state.
        let b = unsafe { &mut *BATCH.0.get() };
        let id = b.next_id;
        b.next_id += 1;
        let what = (if speculative { STMT_SPECULATIVE } else { 0 })
            | (if updating { STMT_UPDATING } else { 0 })
            | (if writing { STMT_WRITING } else { 0 })
            | (if ending { STMT_ENDING } else { 0 });
        let rels = if nrels > 0 && !rels_ptr.is_null() {
            // SAFETY: `rels_ptr` has `nrels` valid Oids.
            unsafe { core::slice::from_raw_parts(rels_ptr, nrels as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let roots = if nroots > 0 && !roots_ptr.is_null() {
            // SAFETY: `roots_ptr` has `nroots` valid Oids.
            unsafe { core::slice::from_raw_parts(roots_ptr, nroots as usize) }.to_vec()
        } else {
            Vec::new()
        };
        crate::guard::host_try(|heb| {
            // SAFETY: registers MemoryContext reset callback for `id`.
            unsafe { sift_r3_am_register_stmt_cb(estate, id, heb) }
        })?;

        let prev_cid = b.cid;
        let prev_set = b.cid_set;
        b.open.push(StmtEntry {
            id,
            what,
            prev_cid,
            prev_set,
            estate,
            rels,
            roots,
        });
        if writing {
            let mut cid = 0u32;
            // SAFETY: gets current command id.
            crate::guard::host_try(|heb_c| unsafe { sift_r3_am_cur_cid(&mut cid, heb_c) })?;
            b.cid = cid;
            b.cid_set = true;
        }
        if speculative {
            b.stmts += 1;
        }
        if updating {
            b.updates += 1;
        }
        if writing {
            b.writes += 1;
        }
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stmt_loaded(in_copy: bool, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let b = unsafe { &mut *BATCH.0.get() };
        b.blind = true;
        b.blind_copy = in_copy;
        batch_hook_impl()
    })
}

/// # Safety
/// `out_cid`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stmt_cid(
    out_cid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let b = unsafe { &*BATCH.0.get() };
        if b.cid_set {
            // SAFETY: `out_cid` is non-null.
            unsafe { *out_cid = b.cid };
            return Ok(());
        }
        // SAFETY: `out_cid` is valid.
        crate::guard::host_try(|heb| unsafe { sift_r3_am_cur_cid(out_cid, heb) })
    })
}

/// # Safety
/// `out_yes`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ends_rows(
    heapoid: u32,
    out_yes: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let b = unsafe { &*BATCH.0.get() };
        if b.blind_wrote {
            // SAFETY: `out_yes` is non-null.
            unsafe { *out_yes = true };
            return Ok(());
        }
        if heapoid == INVALID_OID {
            // SAFETY: `out_yes` is non-null.
            unsafe { *out_yes = false };
            return Ok(());
        }
        for st in b.open.iter().rev() {
            if st.rels.contains(&heapoid) {
                // SAFETY: `out_yes` is non-null.
                unsafe { *out_yes = true };
                return Ok(());
            }
            if !st.roots.is_empty() {
                let mut yes = false;
                crate::guard::host_try(|heb| {
                    // SAFETY: checks partition ancestors against `st.roots`.
                    unsafe {
                        sift_r3_am_is_partition_ancestor(
                            heapoid,
                            st.roots.as_ptr(),
                            st.roots.len() as c_int,
                            &mut yes,
                            heb,
                        )
                    }
                })?;
                if yes {
                    // SAFETY: `out_yes` is non-null.
                    unsafe { *out_yes = true };
                    return Ok(());
                }
            }
        }
        // SAFETY: `out_yes` is non-null.
        unsafe { *out_yes = false };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_writing() -> bool {
    // SAFETY: single-threaded backend state.
    let b = unsafe { &*BATCH.0.get() };
    b.inserting || b.writes > 0 || b.updates > 0 || b.stmts > 0
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_updates_supersede() -> bool {
    // SAFETY: single-threaded backend state.
    unsafe { (*BATCH.0.get()).updates > 0 }
}

/// # Safety
/// `index`, `values`, `isnull`, `heap_tid`, `heap`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_aminsert(
    index: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let (seen, stmts, updates, blind, blind_copy) = {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get`.
            let b = unsafe { &*BATCH.0.get() };
            (b.seen, b.stmts, b.updates, b.blind, b.blind_copy)
        };
        // SAFETY: single-threaded backend state.
        {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get`.
            let b = unsafe { &mut *BATCH.0.get() };
            b.inserting = true;
            b.blind_wrote |= b.blind;
        }
        let mut did_insert = false;
        let mut heb = SiftErrBuf::default();
        // SAFETY: executes PG row build, wbuf append, supersede/conn_added_row, and maint_tick.
        let st = unsafe {
            sift_r3_am_aminsert_exec(
                index,
                values,
                isnull,
                heap_tid,
                heap,
                seen,
                stmts,
                updates,
                blind,
                blind_copy,
                &mut did_insert,
                &mut heb,
            )
        };
        let res = check_host_st(st, &heb);
        if res.is_ok() {
            // SAFETY: single-threaded backend state.
            let b = unsafe { &mut *BATCH.0.get() };
            if did_insert {
                b.seen = true;
            }
            b.inserting = false;
        }
        res
    })
}
