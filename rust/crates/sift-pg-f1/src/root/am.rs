use crate::abi::consts::{
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE,
};
use crate::abi::pg_req::{RootCallbacks, RootFormat, RootQuery, RootWriteBuffer};
use crate::root::pg_callbacks::xid_op;
use crate::root::relation_access::{aminsert_exec_rs, load_in_copy_rs, stmt_note_pg_rs};
use crate::root::supersede::{tombs_discard_impl, tombs_end_impl, tombs_flush_impl};
use crate::track::INVALID_OID;
use core::ffi::c_int;
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
pub use sift_pg_col::settings::{SIFT_COL_FORMAT_MINOR, sift_col_format_minor};
const SUBXACT_EVENT_START_SUB: c_int = sift_pg_sys::pg::SubXactEvent::SUBXACT_EVENT_START_SUB.0 as c_int;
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
    estate: Option<core::ptr::NonNull<sift_abi::PgExecutorState>>,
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
static BATCH: PgBackendRaw<BatchState> = PgBackendRaw::new(BatchState::new());
pub fn batch_hook_impl() -> Result<(), SiftError> {
    unsafe {
        crate::host::sift_xact_touch();
        let b = &mut *BATCH.as_ptr();
        if !b.hooked {
            let _r = pg_leaf!(RootCallbacks; i32s_0: 2).try_run()?;
            b.hooked = true;
        }
        Ok(())
    }
}
pub(crate) fn flush_held_impl() -> Result<(), SiftError> {
    unsafe {
        tombs_flush_impl()?;
        loop {
            let r_p = pg_leaf!(RootWriteBuffer; i32s_0: 0).try_run()?;
            if !r_p.b0 {
                break;
            }
            let oid = r_p.u32s_0;
            let idx =
                sift_pg_base::pg::OpenRel::<sift_abi::HostRel>::open(oid, sift_pg_base::pg::LockMode::ROW_EXCLUSIVE)?
                    .locked_to_commit();
            let qres = {
                let mut r_q = pg_leaf!(RootWriteBuffer; i32s_0: 1, p0: idx.as_ptr(), p1: idx.as_ptr(), i32s_2: 0);
                r_q.try_call().map(|()| r_q.b0)
            };
            drop(idx);
            if !qres? {
                crate::wbuf::pending::sift_cwbuf_discard(oid);
            }
        }
        Ok(())
    }
}
pub(super) fn batch_xact_impl(event: c_int) -> Result<(), SiftError> {
    unsafe {
        if event == XACT_EVENT_PRE_PREPARE || event == XACT_EVENT_PRE_COMMIT {
            flush_held_impl()?;
        } else if event == XACT_EVENT_ABORT {
            crate::wbuf::pending::sift_cwbuf_discard(0);
            tombs_discard_impl();
            let b = &mut *BATCH.as_ptr();
            b.inserting = false;
            b.cid_set = false;
        }
        if event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT {
            tombs_end_impl();
            let b = &mut *BATCH.as_ptr();
            b.seen = false;
            b.blind = false;
            b.blind_copy = false;
            b.blind_wrote = false;
        }
        Ok(())
    }
}
pub(super) fn batch_subxact_impl(event: c_int) -> Result<(), SiftError> {
    if event == SUBXACT_EVENT_START_SUB {
        flush_held_impl()?;
    } else if event == SUBXACT_EVENT_ABORT_SUB {
        crate::wbuf::pending::sift_cwbuf_discard(0);
        tombs_discard_impl();
        let b = unsafe { &mut *BATCH.as_ptr() };
        b.inserting = false;
    }
    Ok(())
}
pub(super) fn stmt_done_impl(id: u64) {
    let b = unsafe { &mut *BATCH.as_ptr() };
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
pub(super) fn stmt_is_open_impl(estate: Option<PgRef<'_, sift_abi::PgExecutorState>>) -> bool {
    let estate = estate.and_then(|p| core::ptr::NonNull::new(p.as_ptr()));
    let b = unsafe { &*BATCH.as_ptr() };
    b.open.iter().any(|e| e.estate == estate)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn stmt_note_impl(
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    speculative: bool,
    updating: bool,
    writing: bool,
    ending: bool,
    rels: &[u32],
    roots: &[u32],
) -> Result<(), SiftError> {
    unsafe {
        if !(speculative || updating || writing || ending) {
            return Ok(());
        }
        let estate = estate.and_then(|p| core::ptr::NonNull::new(p.as_ptr()));
        let b = &mut *BATCH.as_ptr();
        let id = b.next_id;
        b.next_id += 1;
        let what = (if speculative { STMT_SPECULATIVE } else { 0 })
            | (if updating { STMT_UPDATING } else { 0 })
            | (if writing { STMT_WRITING } else { 0 })
            | (if ending { STMT_ENDING } else { 0 });
        let rels = rels.to_vec();
        let roots = roots.to_vec();
        let _r_cb = pg_leaf!(RootCallbacks; i32s_0: 4, p0: estate.map_or(core::ptr::null_mut(),core::ptr::NonNull::as_ptr), u64s_0: id).try_run()?;
        let (prev_cid, prev_set) = (b.cid, b.cid_set);
        b.open.push(StmtEntry { id, what, prev_cid, prev_set, estate, rels, roots });
        if writing {
            b.cid = xid_op(0)?;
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
}
pub(crate) fn stmt_cid_impl() -> Result<u32, SiftError> {
    let b = unsafe { &*BATCH.as_ptr() };
    if b.cid_set {
        return Ok(b.cid);
    }
    xid_op(0)
}
pub(crate) fn ends_rows_impl(heapoid: u32) -> Result<bool, SiftError> {
    unsafe {
        let b = &*BATCH.as_ptr();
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
                let r_an = pg_leaf!(RootFormat; i32s_0: 9, u32s_0: heapoid).try_run()?;
                let (above, mut hit) = (r_an.p1, false);
                for &root in &st.roots {
                    if crate::pg::externs::list_member_oid(above.cast(), root) {
                        hit = true;
                        break;
                    }
                }
                crate::pg::ast::list_free(above.cast());
                if hit {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
fn aminsert_impl(
    index: &sift_abi::HostRel,
    values: PgRef<'_, usize>,
    isnull: PgRef<'_, bool>,
    heap_tid: &sift_pg_base::abi::CItemPointerData,
    heap: &sift_abi::HostRel,
) -> Result<(), SiftError> {
    unsafe {
        let (seen, stmts, updates, blind, blind_copy) = {
            let b = &*BATCH.as_ptr();
            (b.seen, b.stmts, b.updates, b.blind, b.blind_copy)
        };
        {
            let b = &mut *BATCH.as_ptr();
            b.inserting = true;
            b.blind_wrote |= b.blind;
        }
        let did = aminsert_exec_rs(index, values, isnull, heap_tid, heap, seen, stmts, updates, blind, blind_copy)?;
        let b = &mut *BATCH.as_ptr();
        if did {
            b.seen = true;
        }
        b.inserting = false;
        Ok(())
    }
}
pub extern "C" fn sift_col_f1_flush_held() {
    unsafe { pg_global::result(|| flush_held_impl()) };
}
pub extern "C" fn sift_col_stmt_loaded() {
    unsafe {
        pg_global::result(|| {
            let (active, in_copy) = load_in_copy_rs()?;
            if active {
                let b = &mut *BATCH.as_ptr();
                b.blind = true;
                b.blind_copy = in_copy;
                batch_hook_impl()?;
            }
            Ok(())
        });
    }
}
pub extern "C" fn sift_col_stmt_start(qd: Option<PgRef<'_, sift_pg_base::sys::pg::QueryDesc>>) {
    unsafe {
        pg_global::result(|| {
            let Some(qd) = qd.and_then(|p| PgRef::from_raw(p.as_ptr().cast())) else {
                return Ok(());
            };
            stmt_note_pg_rs(qd, false)
        });
    }
}
pub extern "C" fn sift_col_stmt_finish(qd: Option<PgRef<'_, sift_pg_base::sys::pg::QueryDesc>>) {
    unsafe {
        pg_global::result(|| {
            let Some(qd) = qd else {
                return Ok(());
            };
            let Some(qd_ref) = PgRef::from_raw(qd.as_ptr().cast()) else {
                return Ok(());
            };
            let r_qd = pg_leaf!(RootQuery; i32s_0: 0, p0: qd.as_ptr()).try_run()?;
            if r_qd.b0 && !stmt_is_open_impl(PgRef::from_raw(r_qd.p1.cast())) {
                stmt_note_pg_rs(qd_ref, true)?;
            }
            Ok(())
        });
    }
}
pub fn sift_col_stmt_cid() -> u32 {
    let mut cid = 0u32;
    unsafe {
        pg_global::result(|| {
            cid = stmt_cid_impl()?;
            Ok(())
        });
    }
    cid
}
pub fn sift_col_ends_rows(heapoid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = ends_rows_impl(heapoid)?;
            Ok(())
        })
    }
}
pub fn sift_col_writing() -> bool {
    let b = unsafe { &*BATCH.as_ptr() };
    b.inserting || b.writes > 0 || b.updates > 0 || b.stmts > 0
}
pub extern "C" fn sift_col_updates_supersede() -> bool {
    unsafe { (*BATCH.as_ptr()).updates > 0 }
}
pub extern "C" fn sift_col_aminsert(
    index: &sift_abi::HostRel,
    values: Option<PgRef<'_, usize>>,
    isnull: Option<PgRef<'_, bool>>,
    heap_tid: &sift_pg_base::abi::CItemPointerData,
    heap: &sift_abi::HostRel,
    _check_unique: c_int,
    _index_unchanged: bool,
    _index_info: Option<&sift_abi::PgIndexInfo>,
) -> bool {
    unsafe {
        pg_global::result(|| {
            let values = values.ok_or_else(|| SiftError::invariant("missing aminsert values"))?;
            let isnull = isnull.ok_or_else(|| SiftError::invariant("missing aminsert isnull"))?;
            aminsert_impl(index, values, isnull, heap_tid, heap)
        });
    }
    false
}
