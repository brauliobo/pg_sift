use super::row_changes::{
    rows_finish_row_trigger, rows_index_live, rows_orphan_fired, rows_quarantine_skips, rows_register_hooks,
    rows_stmt_superseded, rows_table_open, rows_test_no_supersede, rows_test_no_track, rows_trigger_index,
    rows_trigger_protocol_err, trk_index_open,
};
use super::transaction_hooks::sift_r3_trk_index_get_relation;
use crate::abi::consts::ROW_EXCLUSIVE_LOCK;
use crate::root::am::sift_col_ends_rows;
use crate::track::{INVALID_OID, TrackTriggerEventC, oid_is_valid};
use core::cell::RefCell;
use core::ptr;
use sift_abi::HostCallInfo;
use sift_host::SiftError;
struct RowMemoState {
    trigger: u32,
    index: u32,
    index_hash: [u32; 2],
    live: bool,
    hooked: bool,
}
impl RowMemoState {
    const fn new() -> Self {
        Self { trigger: INVALID_OID, index: INVALID_OID, index_hash: [0, 0], live: false, hooked: false }
    }
}
sift_pg_base::pg_backend_local! {
    static ROW_MEMO: RefCell<RowMemoState> = const { RefCell::new(RowMemoState::new()) };
}
pub extern "C" fn sift_rs_col_rows_memo_inval(is_indexrelid: bool, hashvalue: u32) {
    ROW_MEMO.with(|cell| {
        let mut m = cell.borrow_mut();
        let slot = usize::from(is_indexrelid);
        if hashvalue == 0 || hashvalue == m.index_hash[slot] {
            m.trigger = INVALID_OID;
        }
    });
}
fn tg_rel(ev: &TrackTriggerEventC) -> Result<&sift_abi::HostRel, SiftError> {
    ev.tg_relation().ok_or_else(|| SiftError::invalid("null trigger relation"))
}
fn track_row_impl(ev: &TrackTriggerEventC) -> Result<(), SiftError> {
    if rows_test_no_track() {
        return Ok(());
    }
    let (hooked, cur_trigger) = ROW_MEMO.with(|cell| {
        let m = cell.borrow();
        (m.hooked, m.trigger)
    });
    if !hooked {
        rows_register_hooks()?;
        ROW_MEMO.with(|cell| cell.borrow_mut().hooked = true);
    }
    if cur_trigger != ev.tg_oid {
        let (idx, hash, live) = rows_trigger_index(ev.tg_oid)?;
        if !oid_is_valid(idx) {
            rows_orphan_fired()?;
        }
        ROW_MEMO.with(|cell| {
            let mut m = cell.borrow_mut();
            m.index = idx;
            m.index_hash = hash;
            m.live = live;
            m.trigger = ev.tg_oid;
        });
    }
    let (live, index_oid) = ROW_MEMO.with(|cell| {
        let m = cell.borrow();
        (m.live, m.index)
    });
    if !live {
        return Ok(());
    }
    let index = trk_index_open(index_oid, ROW_EXCLUSIVE_LOCK)?;
    if rows_quarantine_skips(index.rel()) {
        return Ok(());
    }
    let tg_rel = tg_rel(ev)?;
    rows_finish_row_trigger(
        index.rel(),
        tg_rel,
        ev.tg_trigtuple(),
        ev.hot_new,
        ev.trig_is_heap_only,
        ev.trig_blk,
        ev.trig_off,
    )
}
fn track_old_rows_impl(ev: &TrackTriggerEventC) -> Result<(), SiftError> {
    if ev.called_as_trigger && ev.fired_after && ev.fired_for_row && !ev.fired_by_insert {
        return track_row_impl(ev);
    }
    if !ev.called_as_trigger || !ev.fired_after || ev.fired_for_row || !ev.has_oldtable {
        return rows_trigger_protocol_err();
    }
    let (indexoid, _, _) = rows_trigger_index(ev.tg_oid)?;
    if !oid_is_valid(indexoid) {
        rows_orphan_fired()?;
    }
    if !rows_index_live(indexoid)? {
        return Ok(());
    }
    let heapoid = sift_r3_trk_index_get_relation(indexoid)?;
    if heapoid != ev.tg_relid && !unsafe { sift_col_ends_rows(heapoid) } {
        return Ok(());
    }
    let index = trk_index_open(indexoid, ROW_EXCLUSIVE_LOCK)?;
    if rows_quarantine_skips(index.rel()) || rows_test_no_track() {
        return Ok(());
    }
    let tg_rel = tg_rel(ev)?;
    let opened_heap = if heapoid == ev.tg_relid { None } else { Some(rows_table_open(heapoid, ROW_EXCLUSIVE_LOCK)?) };
    let heap = opened_heap.as_ref().map_or(tg_rel, |h| h.rel());
    let mut superseded = rows_stmt_superseded(index.rel(), heap, tg_rel, ev.tg_updatedcols(), ev.fired_by_update)?;
    if rows_test_no_supersede() {
        superseded = false;
    }
    unsafe {
        crate::root::rowkey::sift_col_track_old_keys(
            index.rel(),
            heap,
            tg_rel,
            sift_pg_base::pg::borrow::PgRef::from_raw(ev.tg_oldtable().cast()),
            !superseded,
        )
    }
}
pub unsafe extern "C" fn sift_col_f1_track_old_rows(fcinfo: *mut HostCallInfo) -> u64 {
    unsafe {
        let ev = TrackTriggerEventC::unpack(fcinfo);
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || track_old_rows_impl(&ev))
        });
    }
    0
}
