use crate::abi::consts::ROW_EXCLUSIVE_LOCK;
use crate::common::check_host_st;
use crate::common::host_out;
use crate::track::{
    INVALID_OID, TrackTriggerEventC, oid_is_valid, sift_r3_trk_index_close,
    sift_r3_trk_index_get_relation, sift_r3_trk_index_open, sift_r3_trk_table_close,
};
use core::cell::UnsafeCell;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
        Self {
            trigger: INVALID_OID,
            index: INVALID_OID,
            index_hash: [0, 0],
            live: false,
            hooked: false,
        }
    }
}
struct RowMemoCell(UnsafeCell<RowMemoState>);
unsafe impl Sync for RowMemoCell {}
static ROW_MEMO: RowMemoCell = RowMemoCell(UnsafeCell::new(RowMemoState::new()));
use super::transaction_hooks::{
    sift_r3_rows_finish_row_trigger, sift_r3_rows_index_live, sift_r3_rows_orphan_fired,
    sift_r3_rows_quarantine_skips, sift_r3_rows_register_hooks, sift_r3_rows_stmt_superseded,
    sift_r3_rows_table_open, sift_r3_rows_test_no_supersede, sift_r3_rows_test_no_track,
    sift_r3_rows_track_old_keys, sift_r3_rows_trigger_index, sift_r3_rows_trigger_protocol_err,
};
use crate::root::am::sift_col_ends_rows;
fn lookup_trigger_index(tg_oid: u32) -> Result<(u32, [u32; 2], bool), SiftError> {
    let mut idx = INVALID_OID;
    let (mut h0, mut h1) = (0u32, 0u32);
    let live = host_out(false, |output, err| unsafe {
        sift_r3_rows_trigger_index(tg_oid, &mut idx, &mut h0, &mut h1, output, err)
    })?;
    Ok((idx, [h0, h1], live))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rows_memo_inval(is_indexrelid: bool, hashvalue: u32) {
    let m = unsafe { &mut *ROW_MEMO.0.get() };
    let slot = usize::from(is_indexrelid);
    if hashvalue == 0 || hashvalue == m.index_hash[slot] {
        m.trigger = INVALID_OID;
    }
}
fn track_row_impl(ev: &TrackTriggerEventC) -> Result<(), SiftError> {
    unsafe {
        if sift_r3_rows_test_no_track() {
            return Ok(());
        }
        let m = &mut *ROW_MEMO.0.get();
        if !m.hooked {
            sift_pg_base::host_result!(sift_r3_rows_register_hooks())?;
            m.hooked = true;
        }
        if m.trigger != ev.tg_oid {
            let (idx, hash, live) = lookup_trigger_index(ev.tg_oid)?;
            m.index = idx;
            m.index_hash = hash;
            m.live = live;
            if !oid_is_valid(idx) {
                sift_r3_rows_orphan_fired()?;
            }
            m.trigger = ev.tg_oid;
        }
        if !m.live {
            return Ok(());
        }
        let idx_oid = m.index;
        let index: *mut HostRel = host_out(ptr::null_mut(), |output, err| {
            sift_r3_trk_index_open(idx_oid, ROW_EXCLUSIVE_LOCK, output, err)
        })?;
        let body_res: Result<(), SiftError> = (|| {
            if sift_r3_rows_quarantine_skips(index) {
                return Ok(());
            }
            sift_r3_rows_finish_row_trigger(
                index,
                ev.tg_relation,
                ev.tg_trigtuple,
                ev.hot_new,
                ev.trig_is_heap_only,
                ev.trig_blk,
                ev.trig_off,
            )
        })();
        let mut eb_c = SiftErrBuf::default();
        let _ = sift_r3_trk_index_close(index, 0, &mut eb_c);
        body_res
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_track_old_rows(
    ev: *const TrackTriggerEventC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let ev = &*ev;
            if ev.called_as_trigger && ev.fired_after && ev.fired_for_row && !ev.fired_by_insert {
                return track_row_impl(ev);
            }
            if !ev.called_as_trigger || !ev.fired_after || ev.fired_for_row || !ev.has_oldtable {
                let mut heb = SiftErrBuf::default();
                let st = sift_r3_rows_trigger_protocol_err(&mut heb);
                return check_host_st(st, &heb);
            }
            let (indexoid, _, _) = lookup_trigger_index(ev.tg_oid)?;
            if !oid_is_valid(indexoid) {
                sift_r3_rows_orphan_fired()?;
            }
            let is_live = sift_r3_rows_index_live(indexoid)?;
            if !is_live {
                return Ok(());
            }
            let heapoid = sift_r3_trk_index_get_relation(indexoid)?;
            if heapoid != ev.tg_relid && !sift_col_ends_rows(heapoid) {
                return Ok(());
            }
            let index: *mut HostRel = host_out(ptr::null_mut(), |output, err| {
                sift_r3_trk_index_open(indexoid, ROW_EXCLUSIVE_LOCK, output, err)
            })?;
            let (mut heap, mut opened_heap) = (ptr::null_mut(), false);
            let body_res: Result<(), SiftError> = (|| {
                if sift_r3_rows_quarantine_skips(index) || sift_r3_rows_test_no_track() {
                    return Ok(());
                }
                if heapoid == ev.tg_relid {
                    heap = ev.tg_relation.cast();
                } else {
                    sift_pg_base::host_result!(sift_r3_rows_table_open(
                        heapoid,
                        ROW_EXCLUSIVE_LOCK,
                        &mut heap
                    ))?;
                    opened_heap = true;
                }
                let mut superseded = sift_r3_rows_stmt_superseded(
                    index,
                    heap,
                    ev.tg_relation,
                    ev.tg_updatedcols,
                    ev.fired_by_update,
                )?;
                if sift_r3_rows_test_no_supersede() {
                    superseded = false;
                }
                sift_r3_rows_track_old_keys(
                    index,
                    heap,
                    ev.tg_relation,
                    ev.tg_oldtable,
                    !superseded,
                )
            })();
            if opened_heap {
                let mut heb_c = SiftErrBuf::default();
                let _ = sift_r3_trk_table_close(heap, 0, &mut heb_c);
            }
            let mut heb_ic = SiftErrBuf::default();
            let _ = sift_r3_trk_index_close(index, 0, &mut heb_ic);
            body_res
        };
        crate::guard::run_ffi(eb, _f)
    }
}
