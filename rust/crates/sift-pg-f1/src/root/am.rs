//! Format 1 access method insert & statement batch tracking (`src/col/f1/am.c` cutover).

use crate::abi::pg_req::{RootCallbacks, RootFormat, RootOpen, RootQuery, RootWriteBuffer};
use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU64};
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_rs_call_out;
use sift_pg_base::pg_leaf;

use sift_host::SiftError;

use crate::root::pg_callbacks::{NO_LOCK, ROW_EXCLUSIVE_LOCK, list_free, list_member_oid, xid_op};
use crate::root::relation_access::{aminsert_exec_rs, load_in_copy_rs, stmt_note_pg_rs};
use crate::root::supersede::{tombs_discard_impl, tombs_end_impl, tombs_flush_impl};
use crate::track::INVALID_OID;

pub const SIFT_COL_FORMAT_MINOR: c_int = 15;

#[unsafe(no_mangle)]
pub static sift_col_format_minor: AtomicI32 = AtomicI32::new(SIFT_COL_FORMAT_MINOR);

#[unsafe(no_mangle)]
pub static am_leaf_plan: AtomicU64 = AtomicU64::new(0);

use crate::abi::consts::{
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE,
    XACT_EVENT_PREPARE,
};

const SUBXACT_EVENT_START_SUB: c_int = 0;
use crate::abi::consts::SUBXACT_EVENT_ABORT_SUB;

const STMT_SPECULATIVE: u32 = 1;
const STMT_UPDATING: u32 = 2;
const STMT_WRITING: u32 = 4;
const STMT_ENDING: u32 = 8;

struct StmtEntry {
    id: u64,
    what: u32,
    prev_cid: u32,
    prev_set: bool,
    estate: *mut sift_abi::PgExecutorState,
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

pub fn batch_hook_impl() -> Result<(), SiftError> {
    crate::host::sift_xact_touch();
    // SAFETY: single-threaded backend state.
    let b = unsafe { &mut *BATCH.0.get() };
    if !b.hooked {
        let mut r = pg_leaf!(RootCallbacks; i32s_0: 2);
        // SAFETY: registers PG xact & subxact callbacks once.
        unsafe { r.try_call()? };
        b.hooked = true;
    }
    Ok(())
}

pub(crate) fn flush_held_impl() -> Result<(), SiftError> {
    tombs_flush_impl()?;
    loop {
        let mut r_p = pg_leaf!(RootWriteBuffer; i32s_0: 0);
        unsafe { r_p.try_call()? };
        if !r_p.b0 {
            break;
        }
        let oid = r_p.u32s_0;
        let mut r_op = pg_leaf!(RootOpen; i32s_0: 1, u32s_0: oid, i32s_2: ROW_EXCLUSIVE_LOCK);
        unsafe { r_op.try_call()? };
        let idx = r_op.p0;
        let qres = {
            let mut r_q = pg_leaf!(RootWriteBuffer; i32s_0: 1, p0: idx, p1: idx, i32s_2: 0);
            unsafe { r_q.try_call() }.map(|()| r_q.b0)
        };
        let mut r_cl = pg_leaf!(RootOpen; i32s_0: 5, p0: idx, i32s_2: NO_LOCK);
        unsafe {
            let _ = r_cl.try_call();
        };
        if !qres? {
            crate::wbuf::pending::sift_cwbuf_discard(oid);
        }
    }
    Ok(())
}

pub(super) fn batch_xact_impl(event: c_int) -> Result<(), SiftError> {
    if event == XACT_EVENT_PRE_PREPARE || event == XACT_EVENT_PRE_COMMIT {
        flush_held_impl()?;
    } else if event == XACT_EVENT_ABORT {
        crate::wbuf::pending::sift_cwbuf_discard(0);
        tombs_discard_impl();
        let b = unsafe { &mut *BATCH.0.get() };
        b.inserting = false;
        b.cid_set = false;
    }
    if event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT {
        tombs_end_impl();
        let b = unsafe { &mut *BATCH.0.get() };
        b.seen = false;
        b.blind = false;
        b.blind_copy = false;
        b.blind_wrote = false;
    }
    Ok(())
}

pub(super) fn batch_subxact_impl(event: c_int) -> Result<(), SiftError> {
    if event == SUBXACT_EVENT_START_SUB {
        flush_held_impl()?;
    } else if event == SUBXACT_EVENT_ABORT_SUB {
        crate::wbuf::pending::sift_cwbuf_discard(0);
        tombs_discard_impl();
        let b = unsafe { &mut *BATCH.0.get() };
        b.inserting = false;
    }
    Ok(())
}

pub(super) fn stmt_done_impl(id: u64) {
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

pub(super) fn stmt_is_open_impl(estate: *mut sift_abi::PgExecutorState) -> bool {
    let b = unsafe { &*BATCH.0.get() };
    b.open.iter().any(|e| e.estate == estate)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stmt_note_impl(
    estate: *mut sift_abi::PgExecutorState,
    speculative: bool,
    updating: bool,
    writing: bool,
    ending: bool,
    rels_ptr: *const u32,
    nrels: c_int,
    roots_ptr: *const u32,
    nroots: c_int,
) -> Result<(), SiftError> {
    if !(speculative || updating || writing || ending) {
        return Ok(());
    }
    let b = unsafe { &mut *BATCH.0.get() };
    let id = b.next_id;
    b.next_id += 1;
    let what = (if speculative { STMT_SPECULATIVE } else { 0 })
        | (if updating { STMT_UPDATING } else { 0 })
        | (if writing { STMT_WRITING } else { 0 })
        | (if ending { STMT_ENDING } else { 0 });
    let rels = if nrels > 0 && !rels_ptr.is_null() {
        unsafe { core::slice::from_raw_parts(rels_ptr, nrels as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let roots = if nroots > 0 && !roots_ptr.is_null() {
        unsafe { core::slice::from_raw_parts(roots_ptr, nroots as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let mut r_cb = pg_leaf!(RootCallbacks; i32s_0: 4, p0: estate, u64s_0: id);
    unsafe { r_cb.try_call()? };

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
        b.cid = unsafe { xid_op(0)? };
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
}

pub(crate) fn stmt_cid_impl() -> Result<u32, SiftError> {
    let b = unsafe { &*BATCH.0.get() };
    if b.cid_set {
        return Ok(b.cid);
    }
    unsafe { xid_op(0) }
}

fn ends_rows_impl(heapoid: u32) -> Result<bool, SiftError> {
    let b = unsafe { &*BATCH.0.get() };
    if b.blind_wrote {
        return Ok(true);
    }
    if heapoid == INVALID_OID {
        return Ok(false);
    }
    for st in b.open.iter().rev() {
        if st.rels.contains(&heapoid) {
            return Ok(true);
        }
        if !st.roots.is_empty() {
            let mut r_an = pg_leaf!(RootFormat; i32s_0: 9, u32s_0: heapoid);
            unsafe { r_an.try_call()? };
            let above = r_an.p1;
            let mut hit = false;
            for &root in &st.roots {
                if unsafe { list_member_oid(above.cast(), root) } {
                    hit = true;
                    break;
                }
            }
            unsafe { list_free(above.cast()) };
            if hit {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

unsafe fn aminsert_impl(
    index: *mut sift_abi::HostRel,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    let (seen, stmts, updates, blind, blind_copy) = {
        let b = unsafe { &*BATCH.0.get() };
        (b.seen, b.stmts, b.updates, b.blind, b.blind_copy)
    };
    {
        let b = unsafe { &mut *BATCH.0.get() };
        b.inserting = true;
        b.blind_wrote |= b.blind;
    }
    let did = unsafe {
        aminsert_exec_rs(
            index, values, isnull, heap_tid, heap, seen, stmts, updates, blind, blind_copy,
        )?
    };
    let b = unsafe { &mut *BATCH.0.get() };
    if did {
        b.seen = true;
    }
    b.inserting = false;
    Ok(())
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_batch_hook() {
    unsafe {
        pg_result(ptr::null_mut(), || batch_hook_impl());
    }
}

/// Public C entrypoint `sift_col_f1_flush_held`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_flush_held() {
    unsafe {
        pg_result(ptr::null_mut(), || flush_held_impl());
    }
}

/// Public C entrypoint `sift_col_stmt_loaded`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_loaded() {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let (active, in_copy) = load_in_copy_rs()?;
            if active {
                let b = &mut *BATCH.0.get();
                b.blind = true;
                b.blind_copy = in_copy;
                batch_hook_impl()?;
            }
            Ok(())
        });
    }
}

/// Public C entrypoint `sift_col_stmt_start`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_start(qd: *mut c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || stmt_note_pg_rs(qd, false));
    }
}

/// Public C entrypoint `sift_col_stmt_finish`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_finish(qd: *mut c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut r_qd = pg_leaf!(RootQuery; i32s_0: 0, p0: qd);
            r_qd.try_call()?;
            if r_qd.b0 && !stmt_is_open_impl(r_qd.p1.cast()) {
                stmt_note_pg_rs(qd, true)?;
            }
            Ok(())
        });
    }
}

/// Public C entrypoint `sift_col_stmt_cid`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_cid() -> u32 {
    let mut cid = 0u32;
    unsafe {
        pg_result(ptr::null_mut(), || {
            cid = stmt_cid_impl()?;
            Ok(())
        });
    }
    cid
}

pub(crate) unsafe fn sift_rs_col_ends_rows(
    heapoid: u32,
    out: *mut bool,
    eb: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: caller provides a valid out pointer.
        unsafe { *out = ends_rows_impl(heapoid)? };
        Ok(())
    })
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_ends_rows(heapoid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |yes, eb| {
            sift_rs_col_ends_rows(heapoid, yes, eb)
        })
    }
}

/// # Safety
/// Safe to call from single-threaded PG backend.
pub unsafe fn sift_col_writing() -> bool {
    let b = unsafe { &*BATCH.0.get() };
    b.inserting || b.writes > 0 || b.updates > 0 || b.stmts > 0
}

/// Public C entrypoint `sift_col_updates_supersede`.
///
/// # Safety
/// Safe to call from single-threaded PG backend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_updates_supersede() -> bool {
    unsafe { (*BATCH.0.get()).updates > 0 }
}

/// Public C entrypoint `sift_col_aminsert`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_aminsert(
    index: *mut sift_abi::HostRel,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut sift_abi::HostRel,
    _check_unique: c_int,
    _index_unchanged: bool,
    _index_info: *mut c_void,
) -> bool {
    unsafe {
        pg_result(ptr::null_mut(), || {
            aminsert_impl(index, values, isnull, heap_tid, heap)
        });
    }
    false
}
