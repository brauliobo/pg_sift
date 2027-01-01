use super::drop::clean_orphans_impl;
use super::row_changes::{
    trk_catmemo_begin, trk_catmemo_slot, trk_catmemo_valid, trk_check_err, trk_hear_has_any, trk_open_heap_briefly,
    trk_rechain_rel, trk_reconcile_remove, trk_snap_check, trk_test_hold_gate,
};
use super::transaction_hooks::{
    sift_r3_trk_naptime_ms, sift_r3_trk_now_us, sift_r3_trk_recovery_in_progress, sift_r3_trk_xid_is_current,
    trk_async_maint_ok, trk_baseline, trk_can_reuse_origin, trk_check_rowkey_valid, trk_hear_channel,
    trk_index_is_valid, trk_index_ready, trk_install_triggers, trk_is_heap_am, trk_log_get, trk_log_read_chan,
    trk_log_set_chan, trk_notice_concurrent_incomplete, trk_notice_ctid_queue, trk_rearm_apply, trk_rearm_if_missing,
    trk_rearmable, trk_repack_witness, trk_request_rearm, trk_track_deaf, trk_track_deaf_msg, trk_xid_state,
};
use crate::abi::consts::{ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK};
use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::common::{corrupt_err, host_out};
use crate::track::{
    INVALID_OID, SIFT_TOMB_COMPLETE, SIFT_TOMB_CURRENT, SIFT_XID_ABORTED, SiftTombChanC, sift_col_track_ctid,
    sift_col_track_on, sift_r3_trk_index_heapoid, sift_r3_trk_relid, xid_is_normal,
};
use core::cell::RefCell;
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_col::settings::SIFT_CATALOG_MEMO_HITS;
const TRACKED_RELATION_SLOTS: usize = 8;
#[derive(Copy, Clone)]
struct RelationTrackMemo {
    heap: u32,
    index: u32,
    memo_gen: u64,
    trackable: bool,
    ok: [bool; 2],
    witness: [u32; 2],
}
impl RelationTrackMemo {
    const fn empty() -> Self {
        Self { heap: 0, index: 0, memo_gen: 0, trackable: false, ok: [false; 2], witness: [0; 2] }
    }
}
struct BackendTrackingState {
    memo: [RelationTrackMemo; TRACKED_RELATION_SLOTS],
    asked: u32,
    asked_at: i64,
}
impl BackendTrackingState {
    const fn new() -> Self {
        Self { memo: [RelationTrackMemo::empty(); TRACKED_RELATION_SLOTS], asked: INVALID_OID, asked_at: 0 }
    }
}
sift_pg_base::pg_backend_local! {
    static TRACK_G: RefCell<BackendTrackingState> = const { RefCell::new(BackendTrackingState::new()) };
}
fn rel_oid(rel: &HostRel) -> u32 {
    unsafe { sift_r3_trk_relid(rel.as_ptr()) }
}
fn track_on(index: &HostRel) -> bool {
    unsafe { sift_col_track_on(index.as_ptr()) }
}
fn track_ctid(index: &HostRel) -> bool {
    unsafe { sift_col_track_ctid(index.as_ptr()) }
}
fn channel_read(heap: &HostRel, index: &HostRel) -> Result<([bool; 2], [u32; 2]), SiftError> {
    let h = trk_hear_channel(heap, index)?;
    Ok(([h[0].ok, h[1].ok], [h[0].witness, h[1].witness]))
}
fn channel_vouched(heap: &HostRel, index: &HostRel, has_log: bool, chan: &SiftTombChanC) -> Result<bool, SiftError> {
    let (ok, witness) = channel_read(heap, index)?;
    Ok(ok[0]
        && ok[1]
        && has_log
        && (chan.flags & SIFT_TOMB_COMPLETE) != 0
        && chan.witness[0] == witness[0]
        && chan.witness[1] == witness[1])
}
fn channel_as_asked(heap: &HostRel, index: &HostRel, has_log: bool, chan: &SiftTombChanC) -> Result<bool, SiftError> {
    Ok(channel_vouched(heap, index, has_log, chan)? && chan.flags == SIFT_TOMB_CURRENT)
}
fn trackable_ref(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    if !track_on(index) || !trk_check_rowkey_valid(heap, index)? {
        return Ok(false);
    }
    Ok(trk_track_deaf(heap)?.is_none())
}
fn log_needs_rebaseline(chan: &SiftTombChanC, witness: [u32; 2]) -> bool {
    if chan.flags != SIFT_TOMB_CURRENT || witness[0] != chan.witness[0] || witness[1] != chan.witness[1] {
        return true;
    }
    xid_is_normal(chan.base_xid) && trk_xid_state(chan.base_xid) == SIFT_XID_ABORTED as i32
}
fn track_state(heap: &HostRel, index: &HostRel) -> Result<(bool, [bool; 2], [u32; 2]), SiftError> {
    let memo_gen = trk_catmemo_begin();
    let (heap_oid, idx_oid) = (rel_oid(heap), rel_oid(index));
    let hit = TRACK_G.with(|cell| {
        let g = cell.borrow();
        g.memo.iter().find(|e| e.heap == heap_oid && e.index == idx_oid && e.memo_gen == memo_gen).copied()
    });
    if let Some(e) = hit {
        SIFT_CATALOG_MEMO_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok((e.trackable, e.ok, e.witness));
    }
    let trk = trackable_ref(heap, index)?;
    let (ok, witness) = if trk { channel_read(heap, index)? } else { ([false; 2], [0; 2]) };
    if trk_catmemo_valid(memo_gen) {
        let slot = trk_catmemo_slot() % TRACKED_RELATION_SLOTS;
        TRACK_G.with(|cell| {
            cell.borrow_mut().memo[slot] =
                RelationTrackMemo { heap: heap_oid, index: idx_oid, memo_gen, trackable: trk, ok, witness };
        });
    }
    Ok((trk, ok, witness))
}
fn track_check_ref(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    if track_ctid(index) && !trk_is_heap_am(heap) {
        return trk_check_err(heap, true, None);
    }
    if !track_on(index) {
        return Ok(());
    }
    if let Some(why) = trk_track_deaf_msg(heap)? {
        return trk_check_err(heap, false, Some(&why));
    }
    Ok(())
}
fn set_log_chan_current(index: &HostRel, log: &HostF1Log, witness: [u32; 2]) -> Result<(), SiftError> {
    let xid = host_out(0u32, |output, eb| unsafe { crate::col::pg_prim::sift_cpg_cur_xid(output, eb) })?;
    let chan = SiftTombChanC { flags: SIFT_TOMB_CURRENT, base_xid: xid, witness };
    trk_log_set_chan(index, log, &chan)
}
fn track_install_ref(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<(), SiftError> {
    let (log_p, cur_chan) = match trk_log_get(index, false)? {
        Some(v) => v,
        None => {
            unsafe { crate::leaf::pg::col_log_create(index.as_ptr().cast())? };
            trk_log_get(index, false)?.ok_or_else(|| SiftError::invariant("col_log_create left no log"))?
        }
    };
    let log = unsafe { &*log_p };
    trk_test_hold_gate(0)?;
    if channel_as_asked(heap, index, true, &cur_chan)? {
        return Ok(());
    }
    let (ok, _) = channel_read(heap, index)?;
    let reuse = concurrent && trk_can_reuse_origin(heap, index)?;
    if !(ok[0] && ok[1]) && (!concurrent || !reuse) && !trk_install_triggers(heap, index, concurrent)? {
        trk_request_rearm(index)?;
        return Ok(());
    }
    if concurrent {
        return trk_notice_concurrent_incomplete(index);
    }
    trk_baseline(index, heap, log)?;
    let (ok2, mut witness) = channel_read(heap, index)?;
    if !(ok2[0] && ok2[1]) {
        return Err(corrupt_err(format!("the triggers of index {} were not created", rel_oid(index))));
    }
    trk_repack_witness(heap, index, &mut witness)?;
    set_log_chan_current(index, log, witness)
}
pub unsafe fn sift_rs_col_track_check(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    match unsafe { (heap.as_ref(), index.as_ref()) } {
        (Some(h), Some(i)) => track_check_ref(h, i),
        _ => Err(SiftError::invalid("null relation")),
    }
}
pub unsafe fn sift_rs_col_track_install(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> Result<(), SiftError> {
    let h = unsafe { heap.as_ref() }.ok_or_else(|| SiftError::invalid("null heap"))?;
    let i = unsafe { index.as_ref() }.ok_or_else(|| SiftError::invalid("null index"))?;
    track_install_ref(h, i, concurrent)
}
fn track_rebaseline_ref(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    let basic_ok = !sift_r3_trk_recovery_in_progress()
        && trk_index_ready(index)
        && trk_index_is_valid(index)
        && unsafe { sift_r3_trk_index_heapoid(index.as_ptr()) } == rel_oid(heap);
    if !basic_ok || !trackable_ref(heap, index)? {
        return Ok(false);
    }
    let Some((log_p, cur_chan)) = trk_log_get(index, false)? else {
        return Ok(false);
    };
    let orphans_clean = clean_orphans_impl(rel_oid(heap))?;
    let (ok, witness) = channel_read(heap, index)?;
    if !ok[0] || !ok[1] {
        if trk_rearm_if_missing(index, heap)? || !orphans_clean {
            trk_request_rearm(index)?;
        }
        return Ok(false);
    }
    if !orphans_clean {
        trk_request_rearm(index)?;
    }
    if !log_needs_rebaseline(&cur_chan, witness) {
        return Ok(false);
    }
    let log = unsafe { &*log_p };
    trk_baseline(index, heap, log)?;
    set_log_chan_current(index, log, witness)?;
    Ok(true)
}
pub unsafe fn sift_rs_col_track_rebaseline(
    index: *mut HostRel,
    heap: *mut HostRel,
    out_ran: *mut bool,
) -> Result<(), SiftError> {
    let (i, h, out) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
            out_ran.as_mut().ok_or_else(|| SiftError::invalid("null out_ran"))?,
        )
    };
    *out = false;
    *out = track_rebaseline_ref(i, h)?;
    Ok(())
}
pub unsafe fn sift_rs_col_track_rearmable(
    index: *mut HostRel,
    heap: *mut HostRel,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    let (i, h) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
        )
    };
    *out_ok = trk_rearmable(i, h)?;
    Ok(())
}
fn track_rearm_ref(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    if sift_r3_trk_recovery_in_progress() || !trackable_ref(heap, index)? || !trk_rearmable(index, heap)? {
        return Ok(false);
    }
    let ok = trk_rearm_apply(index, heap)?;
    if ok {
        let _ = clean_orphans_impl(rel_oid(heap))?;
    }
    Ok(ok)
}
pub unsafe fn sift_rs_col_track_rearm(
    index: *mut HostRel,
    heap: *mut HostRel,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    *out_ok = false;
    let (i, h) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
        )
    };
    *out_ok = track_rearm_ref(i, h)?;
    Ok(())
}
fn track_ask_ref(index: &HostRel, heap: &HostRel) -> Result<(), SiftError> {
    if !trk_async_maint_ok(index) {
        return Ok(());
    }
    let now = sift_r3_trk_now_us();
    let nap_us = i64::from(sift_r3_trk_naptime_ms()) * 1000;
    let relid = rel_oid(index);
    let throttled = TRACK_G.with(|cell| {
        let mut g = cell.borrow_mut();
        if g.asked == relid && now.saturating_sub(g.asked_at) < nap_us {
            return true;
        }
        g.asked = relid;
        g.asked_at = now;
        false
    });
    if throttled {
        return Ok(());
    }
    let Some((_, cur_chan)) = trk_log_get(index, false)? else {
        return Ok(());
    };
    let (ok, witness) = channel_read(heap, index)?;
    let due = ok[0] && ok[1] && log_needs_rebaseline(&cur_chan, witness);
    if due || trk_rearmable(index, heap)? {
        trk_request_rearm(index)?;
    }
    Ok(())
}
pub unsafe fn sift_rs_col_track_ask(index: *mut HostRel, heap: *mut HostRel, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            let (i, h) = (
                index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
                heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
            );
            track_ask_ref(i, h)
        })
    }
}
pub fn sift_rs_col_track_rechain(relid: u32) -> Result<(), SiftError> {
    if relid == INVALID_OID {
        return Ok(());
    }
    trk_rechain_rel(relid)
}
fn track_reconcile_ref(index: &HostRel) -> Result<(), SiftError> {
    if track_on(index) {
        let nblocks = host_out(0u32, |output, err| unsafe {
            crate::col::pg_prim::sift_cpg_rel_nblocks(index.as_ptr(), output, err)
        })?;
        if nblocks == 0 {
            return Ok(());
        }
        let already_ok = {
            let heap =
                trk_open_heap_briefly(index, ACCESS_SHARE_LOCK, ACCESS_SHARE_LOCK, c"read its track_changes triggers")?;
            let log_opt = trk_log_get(index, false)?;
            log_opt.is_some_and(|(_, chan)| channel_as_asked(heap.rel(), index, true, &chan).unwrap_or(false))
        };
        if already_ok {
            return Ok(());
        }
        {
            let heap2 =
                trk_open_heap_briefly(index, SHARE_ROW_EXCLUSIVE_LOCK, 0, c"change its track_changes triggers")?;
            track_check_ref(heap2.rel(), index)?;
            track_install_ref(heap2.rel(), index, false)?;
        }
        if track_ctid(index) {
            trk_notice_ctid_queue(index)?;
        }
        return Ok(());
    }
    if !trk_hear_has_any(index)? {
        return Ok(());
    }
    let _heap = trk_open_heap_briefly(index, ACCESS_EXCLUSIVE_LOCK, 0, c"change its track_changes triggers")?;
    trk_reconcile_remove(index)
}
pub unsafe fn sift_rs_col_f1_track_reconcile(index: *mut HostRel) -> Result<(), SiftError> {
    let i = unsafe { index.as_ref() }.ok_or_else(|| SiftError::invalid("null index"))?;
    track_reconcile_ref(i)
}
pub unsafe fn sift_rs_col_track_own(log: *const HostF1Log) -> bool {
    let Some(log_r) = (unsafe { log.as_ref() }) else {
        return false;
    };
    let chan = trk_log_read_chan(log_r);
    chan.flags == SIFT_TOMB_CURRENT && sift_r3_trk_xid_is_current(chan.base_xid)
}
fn track_ok_log_ref(
    index: &HostRel,
    heap: &HostRel,
    snap: Option<&HostSnap>,
    log: Option<&HostF1Log>,
) -> Result<bool, SiftError> {
    let (trk, ok, witness) = track_state(heap, index)?;
    let Some(log_r) = log else {
        return Ok(false);
    };
    if !trk {
        return Ok(false);
    }
    let chan = trk_log_read_chan(log_r);
    if chan.flags != SIFT_TOMB_CURRENT
        || !ok[0]
        || !ok[1]
        || witness[0] != chan.witness[0]
        || witness[1] != chan.witness[1]
    {
        return Ok(false);
    }
    let Some(snap_r) = snap else {
        return Ok(true);
    };
    let own = chan.flags == SIFT_TOMB_CURRENT && sift_r3_trk_xid_is_current(chan.base_xid);
    trk_snap_check(rel_oid(index), rel_oid(heap), snap_r, chan.base_xid, own)
}
pub unsafe fn sift_rs_col_track_ok_log(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    log: *const HostF1Log,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    let (i, h, s, l) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
            snap.as_ref(),
            log.as_ref(),
        )
    };
    *out_ok = track_ok_log_ref(i, h, s, l)?;
    Ok(())
}
pub unsafe fn sift_rs_col_track_ok(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    out_ok: &mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            let (i, h, s) = (
                index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
                heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
                snap.as_ref(),
            );
            let log_opt = trk_log_get(i, true)?;
            let log_r = log_opt.and_then(|(p, _)| p.as_ref());
            *out_ok = track_ok_log_ref(i, h, s, log_r)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_col_track_incomplete(index: *mut HostRel, out_inc: *mut bool) -> Result<(), SiftError> {
    let (i, out) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            out_inc.as_mut().ok_or_else(|| SiftError::invalid("null out_inc"))?,
        )
    };
    *out = false;
    if !track_on(i) {
        return Ok(());
    }
    *out = trk_log_get(i, true)?.is_some_and(|(_, chan)| (chan.flags & SIFT_TOMB_COMPLETE) == 0);
    Ok(())
}
pub(super) fn f1_tracking_ref(index: &HostRel, heap: &HostRel) -> Result<[bool; 4], SiftError> {
    let on = track_on(index);
    let log_opt = if on { trk_log_get(index, true)? } else { None };
    let (log_r, chan) = match log_opt {
        Some((p, c)) => (unsafe { p.as_ref() }, c),
        None => (None, SiftTombChanC::default()),
    };
    let has_log = log_r.is_some();
    let vouched = has_log && channel_vouched(heap, index, true, &chan)?;
    let complete = has_log && (chan.flags & SIFT_TOMB_COMPLETE) != 0;
    let ok = track_ok_log_ref(index, heap, None, log_r)?;
    Ok([on, vouched, complete, ok])
}
