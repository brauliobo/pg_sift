use crate::f2::consts::{SIFT_SCOPE_READY, SIFT_SCOPE_SERIALIZABLE, SIFT_SCOPE_STALE};
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::common::{check_eb, err_from_buf, pg_rs_call, pg_rs_call_out};
use crate::guard::run_ffi;
use crate::host::pg_hash::PgHash;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_SCOPE_TRACKING_UNSEALED: c_int = 3;
use crate::f2::consts::SIFT_SCOPE_SNAPSHOT;
const SIFT_SCOPE_STAGED: c_int = 5;
use crate::f2::consts::{MAINT_STEP_GONE, SIFT_MSTEP_BUSY, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE};
use crate::f2::storage::abi::consts::{
    SIFT_META_FLAG_DELETES_HEARD, SIFT_META_FLAG_QUARANTINED, SIFT_META_FLAG_TRACK_PROBED,
};
const UNCHANGED_NOTES_PER_KB: usize = 4;
const TRIGGER_MEMO_N: usize = 4;
#[derive(Copy, Clone, Default, Debug)]
pub struct CTrackWitness {
    pub id: u32,
    pub xmin: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct UnchangedKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    tid: [u32; 2],
}
#[repr(C)]
struct UnchangedNote {
    key: UnchangedKey,
    subid: u32,
    cid: u32,
}
#[derive(Copy, Clone, Default)]
struct TriggerMemo {
    heap: u32,
    index: u32,
    r#gen: u64,
    whole: bool,
    witness: CTrackWitness,
}
struct DmlTrackState {
    unchanged: PgHash,
    unchanged_reg: bool,
    memo: [TriggerMemo; TRIGGER_MEMO_N],
    memo_next: u32,
    asked_oid: u32,
    asked_at: i64,
}
impl DmlTrackState {
    fn new() -> Self {
        Self {
            unchanged: PgHash::default(),
            unchanged_reg: false,
            memo: [TriggerMemo::default(); TRIGGER_MEMO_N],
            memo_next: 0,
            asked_oid: 0,
            asked_at: 0,
        }
    }
}
thread_local! {
    static TRACK: RefCell<DmlTrackState> = RefCell::new(DmlTrackState::new());
}
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct CTrackReadinessInfo {
    pub(super) serializable: bool,
    pub(super) snap_mvcc: bool,
    pub(super) meta_ok: bool,
    pub(super) manifest_version: u64,
    pub(super) state_flags: u32,
    pub(super) track_witness: u32,
    pub(super) track_xid: u32,
    pub(super) indisvalid: bool,
    pub(super) inline_seal: bool,
    pub(super) can_inline_try: bool,
    pub(super) index_out: bool,
    pub(super) xid_ended_before: bool,
    pub(super) after_trig_pending: bool,
}
use super::track_prims::{
    sift_f2s3_trk_catmemo_begin, sift_f2s3_trk_catmemo_valid, sift_f2s3_trk_close_heap,
    sift_f2s3_trk_inline_seal_try, sift_f2s3_trk_install_try, sift_f2s3_trk_note_info,
    sift_f2s3_trk_readiness_info_try, sift_f2s3_trk_reconcile_try, sift_f2s3_trk_reg_xact_cbs,
    sift_f2s3_trk_seal_ask_try, sift_f2s3_trk_seal_step_try, sift_f2s3_trk_seal_try,
    sift_f2s3_trk_state_try, sift_f2s3_trk_swap_witness_try, sift_f2s3_trk_take_info,
    sift_f2s3_trk_trigger_try, sift_f2s3_trk_trigger_whole_try,
};
unsafe extern "C" fn unchanged_xact_end_cb() {
    TRACK.with(|c| c.borrow_mut().unchanged = PgHash::default());
}
unsafe extern "C" fn unchanged_subxact_abort_cb(subid: u32) {
    let table = TRACK.with(|c| c.borrow().unchanged);
    if table.initialized() {
        unsafe {
            table.visit(|entry| {
                let note = entry.cast::<UnchangedNote>();
                if (*note).subid >= subid {
                    table.remove(&(*note).key);
                }
            });
        }
    }
}
pub(crate) unsafe fn sift_f2s3_trk_unchanged_take_rs(
    index: *mut HostRel,
    new_tid: *const c_void,
) -> bool {
    unsafe {
        let mut loc = CRelFileLocator::default();
        let (mut tid, mut cid) = (0u64, 0u32);
        sift_f2s3_trk_take_info(index, new_tid, &mut loc, &mut tid, &mut cid);
        let key = UnchangedKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            tid: [tid as u32, (tid >> 32) as u32],
        };
        let table = TRACK.with(|c| c.borrow().unchanged);
        if !table.initialized() {
            return false;
        }
        {
            let note = table.find(&key).cast::<UnchangedNote>();
            if note.is_null() {
                return false;
            }
            let matches = (*note).cid == cid;
            table.remove(&key);
            matches
        }
    }
}
pub unsafe extern "C" fn sift_f2_track_note_unchanged(index: *mut HostRel, new_tid: *const c_void) {
    unsafe {
        let (mut on, mut loc) = (false, CRelFileLocator::default());
        let (mut tid, mut subid, mut cid, mut work_mem_kb) = (0u64, 0u32, 0u32, 0usize);
        sift_f2s3_trk_note_info(
            index,
            new_tid,
            &mut on,
            &mut loc,
            &mut tid,
            &mut subid,
            &mut cid,
            &mut work_mem_kb,
        );
        if !on {
            return;
        }
        let (mut table, registered) = TRACK.with(|c| {
            let st = c.borrow();
            (st.unchanged, st.unchanged_reg)
        });
        if !registered {
            sift_f2s3_trk_reg_xact_cbs(unchanged_xact_end_cb, unchanged_subxact_abort_cb);
            TRACK.with(|c| c.borrow_mut().unchanged_reg = true);
        }
        if !table.initialized() {
            table = PgHash::create::<UnchangedKey, UnchangedNote>(
                sift_pg_base::pg::externs::TopTransactionContext,
                c"sift_col indexUnchanged notes",
            );
            TRACK.with(|c| c.borrow_mut().unchanged = table);
        }
        if table.len() >= work_mem_kb.saturating_mul(UNCHANGED_NOTES_PER_KB) {
            return;
        }
        let key = UnchangedKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            tid: [tid as u32, (tid >> 32) as u32],
        };
        let note = table.enter(&key).cast::<UnchangedNote>();
        (*note).cid = cid;
        (*note).subid = subid;
    }
}
pub unsafe extern "C" fn sift_f2_track_trigger(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            sift_f2s3_trk_trigger_try(fcinfo, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_f2_track_install(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_trk_install_try(heap, index, concurrent, eb)
        })
    };
}
pub unsafe extern "C" fn sift_f2_track_swap_witness(
    heap: *mut HostRel,
    index: *mut HostRel,
    witness: *mut u32,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let (mut w0, mut w1) = (0u32, 0u32);
                let mut ceb = SiftErrBuf::zeroed();
                let st =
                    sift_f2s3_trk_swap_witness_try(heap, index, &mut w0, &mut w1, out, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if !witness.is_null() {
                    *witness = w0;
                    *witness.add(1) = w1;
                }
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_track_seal(heap: *mut HostRel, index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| sift_f2s3_trk_seal_try(heap, index, eb)) };
}
pub unsafe fn sift_f2_track_seal_step(
    index: *mut HostRel,
    allow_rearm: bool,
    allow_probe: bool,
    enqueued_at: i64,
) -> c_int {
    let _ = (
        SIFT_MSTEP_DONE,
        SIFT_MSTEP_MORE,
        SIFT_MSTEP_BUSY,
        MAINT_STEP_GONE,
    );
    unsafe {
        pg_rs_call_out(index, SIFT_MSTEP_DONE, |out, eb| {
            sift_f2s3_trk_seal_step_try(index, allow_rearm, allow_probe, enqueued_at, out, eb)
        })
    }
}
unsafe fn trigger_state(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(bool, CTrackWitness), SiftError> {
    unsafe {
        let (mut heap_oid, mut index_oid) = (0u32, 0u32);
        let g = sift_f2s3_trk_catmemo_begin(heap, index, &mut heap_oid, &mut index_oid);
        let hit = TRACK.with(|c| {
            let st = c.borrow();
            st.memo
                .iter()
                .find(|m| m.heap == heap_oid && m.index == index_oid && m.r#gen == g)
                .map(|m| (m.whole, m.witness))
        });
        if let Some(res) = hit {
            return Ok(res);
        }
        let (mut witness, mut whole) = (CTrackWitness::default(), false);
        let mut eb = SiftErrBuf::zeroed();
        let st =
            sift_f2s3_trk_trigger_whole_try(heap, index, true, &mut witness, &mut whole, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if sift_f2s3_trk_catmemo_valid(g) {
            TRACK.with(|c| {
                let mut st = c.borrow_mut();
                let slot = sift_pg_col::datum_cache::memo_slot(
                    &mut st.memo_next,
                    TRIGGER_MEMO_N,
                    c"trigger_memo_ring",
                );
                st.memo[slot] = TriggerMemo {
                    heap: heap_oid,
                    index: index_oid,
                    r#gen: g,
                    whole,
                    witness,
                };
            });
        }
        Ok((whole, witness))
    }
}
unsafe fn track_seal_ask(index: *mut HostRel, heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let (mut idx_oid, mut now, mut nap_us, mut eligible) = (0u32, 0i64, 0i64, false);
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2s3_trk_seal_ask_try(
            index,
            heap,
            &mut idx_oid,
            &mut now,
            &mut nap_us,
            &mut eligible,
            false,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !eligible {
            return Ok(());
        }
        let skip = TRACK.with(|c| {
            let mut st = c.borrow_mut();
            if st.asked_oid == idx_oid && now - st.asked_at < nap_us {
                true
            } else {
                st.asked_oid = idx_oid;
                st.asked_at = now;
                false
            }
        });
        if skip {
            return Ok(());
        }
        let st = sift_f2s3_trk_seal_ask_try(
            index,
            heap,
            &mut idx_oid,
            &mut now,
            &mut nap_us,
            &mut eligible,
            true,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}
pub(crate) unsafe fn track_readiness_ver(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    manifest_ver: *mut u64,
    have_ver: *mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut info = CTrackReadinessInfo::default();
        sift_f2s3_trk_readiness_info_try(index, heap, snap, &mut info)?;
        if info.serializable {
            return Ok(SIFT_SCOPE_SERIALIZABLE);
        }
        if !info.snap_mvcc {
            return Ok(SIFT_SCOPE_SNAPSHOT);
        }
        if !info.meta_ok {
            return Ok(SIFT_SCOPE_TRACKING_UNSEALED);
        }
        if !manifest_ver.is_null() {
            *manifest_ver = info.manifest_version;
            *have_ver = true;
        }
        let (whole, witness) = if info.indisvalid {
            trigger_state(heap, index)?
        } else {
            (false, CTrackWitness::default())
        };
        if !info.indisvalid || !whole || witness.id != info.track_witness {
            track_seal_ask(index, heap)?;
            return Ok(SIFT_SCOPE_TRACKING_UNSEALED);
        }
        let _ = SIFT_META_FLAG_QUARANTINED;
        if (info.state_flags & SIFT_META_FLAG_DELETES_HEARD) == 0 {
            if info.inline_seal
                && (info.state_flags & SIFT_META_FLAG_TRACK_PROBED) != 0
                && info.can_inline_try
                && info.xid_ended_before
                && !info.after_trig_pending
                && !info.index_out
            {
                let mut ok = false;
                sift_f2s3_trk_inline_seal_try(index, heap, witness, info.track_xid, &mut ok)?;
                return Ok(if ok {
                    SIFT_SCOPE_READY
                } else {
                    SIFT_SCOPE_TRACKING_UNSEALED
                });
            }
            track_seal_ask(index, heap)?;
            return Ok(SIFT_SCOPE_TRACKING_UNSEALED);
        }
        if info.index_out {
            return Ok(SIFT_SCOPE_STALE);
        }
        if !info.xid_ended_before {
            return Ok(SIFT_SCOPE_SNAPSHOT);
        }
        Ok(if info.after_trig_pending {
            SIFT_SCOPE_STAGED
        } else {
            SIFT_SCOPE_READY
        })
    }
}
pub unsafe extern "C" fn sift_f2_track_readiness(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, SIFT_SCOPE_TRACKING_UNSEALED, |out, eb| {
            run_ffi(eb, || {
                *out = track_readiness_ver(index, heap, snap, ptr::null_mut(), ptr::null_mut())?;
                Ok(())
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_deletes_heard_ver(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    manifest_ver: *mut u64,
    have_ver: *mut bool,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let r = track_readiness_ver(index, heap, snap, manifest_ver, have_ver)?;
                *out = r == SIFT_SCOPE_READY;
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_deletes_heard(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
) -> bool {
    unsafe { sift_f2_track_readiness(index, heap, snap) == SIFT_SCOPE_READY }
}
unsafe fn read_track_state(
    index: *mut HostRel,
) -> Result<(*mut c_void, bool, u32, u32), SiftError> {
    let (mut heap, mut valid, mut state_flags) = (ptr::null_mut(), false, 0u32);
    let mut track_witness = 0u32;
    let mut ceb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_trk_state_try(
            index,
            &mut heap,
            &mut valid,
            &mut state_flags,
            &mut track_witness,
            &mut ceb,
        )
    };
    check_eb(st, &ceb)?;
    Ok((heap.cast(), valid, state_flags, track_witness))
}
pub unsafe extern "C" fn sift_f2_track_state(
    index: *mut HostRel,
    triggers: *mut bool,
    heard: *mut bool,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let (heap, valid, state_flags, track_witness) = read_track_state(index)?;
                let res = trigger_state(heap.cast(), index);
                sift_f2s3_trk_close_heap(heap.cast());
                let (whole, witness) = res?;
                *triggers = whole;
                *heard = valid
                    && whole
                    && (state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0
                    && witness.id == track_witness;
                Ok(())
            })
        });
    }
}
pub unsafe extern "C" fn sift_f2_track_reconcile(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| sift_f2s3_trk_reconcile_try(index, eb)) };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_dml_track: sift_pg_base::FnTable<8> =
    sift_pg_base::FnTable([
        sift_f2_deletes_heard as *const ::core::ffi::c_void,
        sift_f2_deletes_heard_ver as *const ::core::ffi::c_void,
        sift_f2_track_install as *const ::core::ffi::c_void,
        sift_f2_track_note_unchanged as *const ::core::ffi::c_void,
        sift_f2_track_readiness as *const ::core::ffi::c_void,
        sift_f2_track_seal as *const ::core::ffi::c_void,
        sift_f2_track_state as *const ::core::ffi::c_void,
        sift_f2_track_swap_witness as *const ::core::ffi::c_void,
    ]);
