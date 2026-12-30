use crate::abi::consts::ROW_EXCLUSIVE_LOCK;
use crate::track::{
    INVALID_OID, TrackTriggerEventC, oid_is_valid, sift_r3_trk_index_close,
    sift_r3_trk_index_get_relation, sift_r3_trk_index_open, sift_r3_trk_table_close,
};
use core::cell::UnsafeCell;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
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
    sift_r3_rows_trigger_index, sift_r3_rows_trigger_protocol_err,
};
use crate::root::am::sift_col_ends_rows;
unsafe extern "C" {
    fn sift_col_f1_unpack_trigger(fcinfo: *mut core::ffi::c_void, ev: *mut TrackTriggerEventC);
}
pub unsafe extern "C" fn sift_col_f1_track_old_rows(fcinfo: *mut core::ffi::c_void) -> u64 {
    unsafe {
        let mut ev = TrackTriggerEventC::default();
        sift_col_f1_unpack_trigger(fcinfo, &raw mut ev);
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_f1_track_old_rows(&raw const ev, eb)
        });
    }
    0
}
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
            sift_r3_rows_register_hooks()?;
            m.hooked = true;
        }
        if m.trigger != ev.tg_oid {
            let (idx, hash, live) = sift_r3_rows_trigger_index(ev.tg_oid)?;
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
        let index = sift_r3_trk_index_open(m.index, ROW_EXCLUSIVE_LOCK)?;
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
        sift_r3_trk_index_close(index, 0);
        body_res
    }
}
pub unsafe fn sift_rs_col_f1_track_old_rows(
    ev: *const TrackTriggerEventC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            let ev = &*ev;
            if ev.called_as_trigger && ev.fired_after && ev.fired_for_row && !ev.fired_by_insert {
                return track_row_impl(ev);
            }
            if !ev.called_as_trigger || !ev.fired_after || ev.fired_for_row || !ev.has_oldtable {
                return sift_r3_rows_trigger_protocol_err();
            }
            let (indexoid, _, _) = sift_r3_rows_trigger_index(ev.tg_oid)?;
            if !oid_is_valid(indexoid) {
                sift_r3_rows_orphan_fired()?;
            }
            if !sift_r3_rows_index_live(indexoid)? {
                return Ok(());
            }
            let heapoid = sift_r3_trk_index_get_relation(indexoid)?;
            if heapoid != ev.tg_relid && !sift_col_ends_rows(heapoid) {
                return Ok(());
            }
            let index = sift_r3_trk_index_open(indexoid, ROW_EXCLUSIVE_LOCK)?;
            let (mut heap, mut opened_heap) = (ptr::null_mut(), false);
            let body_res: Result<(), SiftError> = (|| {
                if sift_r3_rows_quarantine_skips(index) || sift_r3_rows_test_no_track() {
                    return Ok(());
                }
                if heapoid == ev.tg_relid {
                    heap = ev.tg_relation.cast();
                } else {
                    heap = sift_r3_rows_table_open(heapoid, ROW_EXCLUSIVE_LOCK)?;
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
                crate::leaf::pg::col_track_old_keys(
                    index.cast(),
                    heap.cast(),
                    ev.tg_relation.cast(),
                    ev.tg_oldtable.cast(),
                    !superseded,
                )
            })();
            if opened_heap {
                sift_r3_trk_table_close(heap, 0);
            }
            sift_r3_trk_index_close(index, 0);
            body_res
        })
    }
}
