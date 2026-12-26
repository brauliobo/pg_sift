//! Format 2 `track_changes` trigger, unchanged notes, witness/seal state machine,
//! readiness, and reconcile (replaces `src/host_pg/f2_root_pg_track.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_READY;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SERIALIZABLE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_STALE;
const SIFT_SCOPE_TRACKING_UNSEALED: c_int = 3;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SNAPSHOT;
const SIFT_SCOPE_STAGED: c_int = 5;

const SIFT_MSTEP_DONE: c_int = 0;
const SIFT_MSTEP_MORE: c_int = 1;
const SIFT_MSTEP_BUSY: c_int = 2;
const SIFT_MSTEP_GONE: c_int = 5;

use crate::f2::storage::abi::consts::SIFT_META_FLAG_DELETES_HEARD;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_QUARANTINED;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_TRACK_PROBED;
const UNCHANGED_NOTES_PER_KB: usize = 4;
const TRIGGER_MEMO_N: usize = 4;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTrackWitness {
    pub id: u32,
    pub xmin: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct UnchangedKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    tid: u64,
}

#[derive(Copy, Clone)]
struct UnchangedNote {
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

struct TrackGlobals {
    unchanged: HashMap<UnchangedKey, UnchangedNote>,
    unchanged_reg: bool,
    memo: [TriggerMemo; TRIGGER_MEMO_N],
    memo_next: usize,
    asked_oid: u32,
    asked_at: i64,
}

impl TrackGlobals {
    fn new() -> Self {
        Self {
            unchanged: HashMap::new(),
            unchanged_reg: false,
            memo: [TriggerMemo::default(); TRIGGER_MEMO_N],
            memo_next: 0,
            asked_oid: 0,
            asked_at: 0,
        }
    }
}

thread_local! {
    static TRACK: RefCell<TrackGlobals> = RefCell::new(TrackGlobals::new());
}

#[repr(C)]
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
    TRACK.with(|c| c.borrow_mut().unchanged.clear());
}

unsafe extern "C" fn unchanged_subxact_abort_cb(subid: u32) {
    TRACK.with(|c| c.borrow_mut().unchanged.retain(|_, v| v.subid < subid));
}

/// Called from C trigger delta staging to consume an unchanged note.
pub(crate) unsafe fn sift_f2s3_trk_unchanged_take_rs(
    index: *mut c_void,
    new_tid: *const c_void,
) -> bool {
    let mut loc: CRelFileLocator = unsafe { zeroed() };
    let mut tid = 0u64;
    let mut cid = 0u32;
    unsafe { sift_f2s3_trk_take_info(index, new_tid, &mut loc, &mut tid, &mut cid) };
    let key = UnchangedKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        tid,
    };
    TRACK.with(|c| {
        c.borrow_mut()
            .unchanged
            .remove(&key)
            .is_some_and(|n| n.cid == cid)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_note_unchanged(index: *mut c_void, new_tid: *const c_void) {
    let mut on = false;
    let mut loc: CRelFileLocator = unsafe { zeroed() };
    let mut tid = 0u64;
    let mut subid = 0u32;
    let mut cid = 0u32;
    let mut work_mem_kb = 0usize;
    unsafe {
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
    }
    if !on {
        return;
    }
    TRACK.with(|c| {
        let mut st = c.borrow_mut();
        if !st.unchanged_reg {
            unsafe {
                sift_f2s3_trk_reg_xact_cbs(unchanged_xact_end_cb, unchanged_subxact_abort_cb)
            };
            st.unchanged_reg = true;
        }
        if st.unchanged.len() >= work_mem_kb.saturating_mul(UNCHANGED_NOTES_PER_KB) {
            return;
        }
        let key = UnchangedKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            tid,
        };
        st.unchanged.insert(key, UnchangedNote { subid, cid });
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_trigger(fcinfo: *mut c_void) -> usize {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            sift_f2s3_trk_trigger_try(fcinfo, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_install(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_trk_install_try(heap, index, concurrent, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_swap_witness(
    heap: *mut c_void,
    index: *mut c_void,
    witness: *mut u32,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut w0 = 0u32;
                let mut w1 = 0u32;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_trigger_witness(
    heap: *mut c_void,
    index: *mut c_void,
    witness: *mut CTrackWitness,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_f2s3_trk_trigger_whole_try(heap, index, true, witness, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_seal(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_f2s3_trk_seal_try(heap, index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_seal_step(
    index: *mut c_void,
    allow_rearm: bool,
    allow_probe: bool,
    enqueued_at: i64,
) -> c_int {
    let _ = (
        SIFT_MSTEP_DONE,
        SIFT_MSTEP_MORE,
        SIFT_MSTEP_BUSY,
        SIFT_MSTEP_GONE,
    );
    unsafe {
        pg_rs_call_out(index, SIFT_MSTEP_DONE, |out, eb| {
            sift_f2s3_trk_seal_step_try(index, allow_rearm, allow_probe, enqueued_at, out, eb)
        })
    }
}

unsafe fn trigger_state(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(bool, CTrackWitness), SiftError> {
    let mut heap_oid = 0u32;
    let mut index_oid = 0u32;
    let g = unsafe { sift_f2s3_trk_catmemo_begin(heap, index, &mut heap_oid, &mut index_oid) };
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
    let mut witness = CTrackWitness::default();
    let mut whole = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_trk_trigger_whole_try(heap, index, true, &mut witness, &mut whole, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if unsafe { sift_f2s3_trk_catmemo_valid(g) } {
        TRACK.with(|c| {
            let mut st = c.borrow_mut();
            let slot = st.memo_next % TRIGGER_MEMO_N;
            st.memo_next = st.memo_next.wrapping_add(1);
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

unsafe fn track_seal_ask(index: *mut c_void, heap: *mut c_void) -> Result<(), SiftError> {
    let mut idx_oid = 0u32;
    let mut now = 0i64;
    let mut nap_us = 0i64;
    let mut eligible = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_trk_seal_ask_try(
            index,
            heap,
            &mut idx_oid,
            &mut now,
            &mut nap_us,
            &mut eligible,
            false,
            &mut eb,
        )
    };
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
    let st = unsafe {
        sift_f2s3_trk_seal_ask_try(
            index,
            heap,
            &mut idx_oid,
            &mut now,
            &mut nap_us,
            &mut eligible,
            true,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

pub(super) unsafe fn track_readiness_ver(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    manifest_ver: *mut u64,
    have_ver: *mut bool,
) -> Result<c_int, SiftError> {
    let mut info = CTrackReadinessInfo::default();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_trk_readiness_info_try(index, heap, snap, &mut info, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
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
        unsafe {
            *manifest_ver = info.manifest_version;
            *have_ver = true;
        }
    }
    let (whole, witness) = if info.indisvalid {
        unsafe { trigger_state(heap, index)? }
    } else {
        (false, CTrackWitness::default())
    };
    if !info.indisvalid || !whole || witness.id != info.track_witness {
        unsafe { track_seal_ask(index, heap)? };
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
            let st = unsafe {
                sift_f2s3_trk_inline_seal_try(
                    index,
                    heap,
                    witness,
                    info.track_xid,
                    &mut ok,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(if ok {
                SIFT_SCOPE_READY
            } else {
                SIFT_SCOPE_TRACKING_UNSEALED
            });
        }
        unsafe { track_seal_ask(index, heap)? };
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_readiness(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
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
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_deletes_heard(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
) -> bool {
    unsafe { sift_f2_track_readiness(index, heap, snap) == SIFT_SCOPE_READY }
}

unsafe fn read_track_state(index: *mut c_void) -> Result<(*mut c_void, bool, u32, u32), SiftError> {
    let mut heap = ptr::null_mut();
    let mut valid = false;
    let mut state_flags = 0u32;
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
    Ok((heap, valid, state_flags, track_witness))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_state(
    index: *mut c_void,
    triggers: *mut bool,
    heard: *mut bool,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let (heap, valid, state_flags, track_witness) = read_track_state(index)?;
                let res = trigger_state(heap, index);
                sift_f2s3_trk_close_heap(heap);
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_reconcile(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_f2s3_trk_reconcile_try(index, eb)) };
}
