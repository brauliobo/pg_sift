//! Format 1 access method insert & statement batch tracking (`src/col/f1/am.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU64};

use sift_host::SiftError;

use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    NO_LOCK, ROW_EXCLUSIVE_LOCK, call3, call3_infallible, list_free, list_member_oid, xid_op,
};
use crate::r3_f1_bm_ffi::root::a3_rel_am::{aminsert_exec_rs, load_in_copy_rs, stmt_note_pg_rs};
use crate::r3_f1_bm_ffi::root::supersede::{tombs_discard_impl, tombs_end_impl, tombs_flush_impl};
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

pub fn batch_hook_impl() -> Result<(), SiftError> {
    crate::r3_core_ffi::dispatch::sift_xact_touch();
    // SAFETY: single-threaded backend state.
    let b = unsafe { &mut *BATCH.0.get() };
    if !b.hooked {
        let mut r = SiftF1APgReq::sub(2);
        // SAFETY: registers PG xact & subxact callbacks once.
        unsafe { call3(9, &mut r)? };
        b.hooked = true;
    }
    Ok(())
}

pub(crate) fn flush_held_impl() -> Result<(), SiftError> {
    tombs_flush_impl()?;
    loop {
        let mut r_p = SiftF1APgReq::sub(0);
        unsafe { call3(15, &mut r_p)? };
        if !r_p.b[0] {
            break;
        }
        let oid = r_p.u32s[0];
        let mut r_op = SiftF1APgReq::sub(1).u(0, oid).i(2, ROW_EXCLUSIVE_LOCK);
        unsafe { call3(8, &mut r_op)? };
        let idx = r_op.p[0];
        let qres = {
            let mut r_q = SiftF1APgReq::sub(1).p(0, idx).p(1, idx).i(2, 0);
            unsafe { call3(15, &mut r_q) }.map(|()| r_q.b[0])
        };
        let mut r_cl = SiftF1APgReq::sub(5).p(0, idx).i(2, NO_LOCK);
        unsafe { call3_infallible(8, &mut r_cl) };
        if !qres? {
            crate::r3_f1_ws_ffi::wbuf::pending::sift_cwbuf_discard(oid);
        }
    }
    Ok(())
}

pub(super) fn batch_xact_impl(event: c_int) -> Result<(), SiftError> {
    if event == XACT_EVENT_PRE_PREPARE || event == XACT_EVENT_PRE_COMMIT {
        flush_held_impl()?;
    } else if event == XACT_EVENT_ABORT {
        crate::r3_f1_ws_ffi::wbuf::pending::sift_cwbuf_discard(0);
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
        crate::r3_f1_ws_ffi::wbuf::pending::sift_cwbuf_discard(0);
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

pub(super) fn stmt_is_open_impl(estate: *mut c_void) -> bool {
    let b = unsafe { &*BATCH.0.get() };
    b.open.iter().any(|e| e.estate == estate)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stmt_note_impl(
    estate: *mut c_void,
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
    let mut r_cb = SiftF1APgReq::sub(4).p(0, estate).u64v(0, id);
    unsafe { call3(9, &mut r_cb)? };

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
            let mut r_an = SiftF1APgReq::sub(9).u(0, heapoid);
            unsafe { call3(2, &mut r_an)? };
            let above = r_an.p[1];
            let mut hit = false;
            for &root in &st.roots {
                if unsafe { list_member_oid(above, root) } {
                    hit = true;
                    break;
                }
            }
            unsafe { list_free(above) };
            if hit {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

unsafe fn aminsert_impl(
    index: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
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

/// Public C entrypoint `sift_col_batch_hook`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_batch_hook() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { batch_hook_impl() })
        });
    }
}

/// Public C entrypoint `sift_col_f1_flush_held`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_flush_held() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { flush_held_impl() })
        });
    }
}

/// Public C entrypoint `sift_col_stmt_loaded`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_loaded() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (active, in_copy) = load_in_copy_rs()?;
                if active {
                    let b = &mut *BATCH.0.get();
                    b.blind = true;
                    b.blind_copy = in_copy;
                    batch_hook_impl()?;
                }
                Ok(())
            })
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { stmt_note_pg_rs(qd, false) })
        });
    }
}

/// Public C entrypoint `sift_col_stmt_finish`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stmt_finish(qd: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r_qd = SiftF1APgReq::sub(0).p(0, qd);
                call3(16, &mut r_qd)?;
                if r_qd.b[0] && !stmt_is_open_impl(r_qd.p[1]) {
                    stmt_note_pg_rs(qd, true)?;
                }
                Ok(())
            })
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                cid = stmt_cid_impl()?;
                Ok(())
            })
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

/// Public C entrypoint `sift_col_ends_rows`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ends_rows(heapoid: u32) -> bool {
    let mut yes = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_ends_rows(heapoid, &mut yes, eb)
        })
    };
    yes
}

/// Public C entrypoint `sift_col_writing`.
///
/// # Safety
/// Safe to call from single-threaded PG backend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_writing() -> bool {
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
    index: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    _check_unique: c_int,
    _index_unchanged: bool,
    _index_info: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { aminsert_impl(index, values, isnull, heap_tid, heap) })
        });
    }
    false
}
