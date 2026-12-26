//! Format 1 change-tracking lifecycle & completeness (`src/col/f1/track/track.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1::common::corrupt_err;
use crate::f1::track::drop::clean_orphans_impl;
use crate::f1::track::{
    HearC, INVALID_OID, SIFT_TOMB_COMPLETE, SIFT_TOMB_CURRENT, SIFT_XID_ABORTED, SiftTombChanC,
    sift_col_track_ctid, sift_col_track_on, sift_r3_trk_async_maint_ok, sift_r3_trk_baseline,
    sift_r3_trk_can_reuse_origin, sift_r3_trk_catmemo_begin, sift_r3_trk_catmemo_slot,
    sift_r3_trk_catmemo_valid, sift_r3_trk_check_err, sift_r3_trk_check_rowkey_valid,
    sift_r3_trk_current_xid, sift_r3_trk_hear_channel, sift_r3_trk_hear_has_any,
    sift_r3_trk_index_heapoid, sift_r3_trk_index_is_valid, sift_r3_trk_index_ready,
    sift_r3_trk_install_triggers, sift_r3_trk_is_heap_am, sift_r3_trk_log_create,
    sift_r3_trk_log_get, sift_r3_trk_log_read_chan, sift_r3_trk_log_set_chan,
    sift_r3_trk_naptime_ms, sift_r3_trk_notice_concurrent_incomplete,
    sift_r3_trk_notice_ctid_queue, sift_r3_trk_now_us, sift_r3_trk_open_heap_briefly,
    sift_r3_trk_rearm_apply, sift_r3_trk_rearm_if_missing, sift_r3_trk_rearmable,
    sift_r3_trk_rechain_rel, sift_r3_trk_reconcile_remove, sift_r3_trk_recovery_in_progress,
    sift_r3_trk_rel_nblocks, sift_r3_trk_relid, sift_r3_trk_repack_witness,
    sift_r3_trk_request_rearm, sift_r3_trk_snap_check, sift_r3_trk_table_close,
    sift_r3_trk_test_hold_gate, sift_r3_trk_track_deaf, sift_r3_trk_xid_is_current,
    sift_r3_trk_xid_state, xid_is_normal,
};

use crate::abi::consts::ACCESS_EXCLUSIVE_LOCK;
use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;

const TRACK_MEMO_N: usize = 8;

#[unsafe(no_mangle)]
pub static sift_catalog_memo_hits: AtomicU64 = AtomicU64::new(0);

#[derive(Copy, Clone)]
struct TrackMemoEntry {
    heap: u32,
    index: u32,
    memo_gen: u64,
    trackable: bool,
    ok: [bool; 2],
    witness: [u32; 2],
}

impl TrackMemoEntry {
    const fn empty() -> Self {
        Self {
            heap: 0,
            index: 0,
            memo_gen: 0,
            trackable: false,
            ok: [false; 2],
            witness: [0; 2],
        }
    }
}

struct TrackGlobals {
    memo: [TrackMemoEntry; TRACK_MEMO_N],
    ring_buf: [u64; 4], // opaque backing for SiftCatMemo (16 bytes)
    asked: u32,
    asked_at: i64,
}

impl TrackGlobals {
    const fn new() -> Self {
        Self {
            memo: [TrackMemoEntry::empty(); TRACK_MEMO_N],
            ring_buf: [0; 4],
            asked: INVALID_OID,
            asked_at: 0,
        }
    }
}

struct SyncGlobals(UnsafeCell<TrackGlobals>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncGlobals {}

static TRACK_G: SyncGlobals = SyncGlobals(UnsafeCell::new(TrackGlobals::new()));

fn channel_read(heap: *mut c_void, index: *mut c_void) -> Result<([bool; 2], [u32; 2]), SiftError> {
    let mut h = [HearC::default(); 2];
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` and `index` are valid Relations; `h` has 2 elements.
        unsafe { sift_r3_trk_hear_channel(heap, index, h.as_mut_ptr(), eb) }
    })?;
    Ok(([h[0].ok, h[1].ok], [h[0].witness, h[1].witness]))
}

fn channel_vouched(
    heap: *mut c_void,
    index: *mut c_void,
    log: *const c_void,
    chan: &SiftTombChanC,
) -> Result<bool, SiftError> {
    let (ok, witness) = channel_read(heap, index)?;
    Ok(ok[0]
        && ok[1]
        && !log.is_null()
        && (chan.flags & SIFT_TOMB_COMPLETE) != 0
        && chan.witness[0] == witness[0]
        && chan.witness[1] == witness[1])
}

fn channel_as_asked(
    heap: *mut c_void,
    index: *mut c_void,
    log: *const c_void,
    chan: &SiftTombChanC,
) -> Result<bool, SiftError> {
    Ok(channel_vouched(heap, index, log, chan)? && chan.flags == SIFT_TOMB_CURRENT)
}

fn trackable_impl(heap: *mut c_void, index: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: `index` is valid.
    if !unsafe { sift_col_track_on(index) } {
        return Ok(false);
    }
    let mut rk_ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` and `index` are valid.
        unsafe { sift_r3_trk_check_rowkey_valid(heap, index, &mut rk_ok, eb) }
    })?;
    if !rk_ok {
        return Ok(false);
    }
    let mut why: *const c_char = ptr::null();
    crate::guard::host_try(|eb2| {
        // SAFETY: `heap` is valid.
        unsafe { sift_r3_trk_track_deaf(heap, &mut why, eb2) }
    })?;
    Ok(why.is_null())
}

fn log_needs_rebaseline(chan: &SiftTombChanC, witness: [u32; 2]) -> Result<bool, SiftError> {
    if chan.flags != SIFT_TOMB_CURRENT
        || witness[0] != chan.witness[0]
        || witness[1] != chan.witness[1]
    {
        return Ok(true);
    }
    if xid_is_normal(chan.base_xid) {
        let mut xst: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: pure commit log lookup via host hook.
            unsafe { sift_r3_trk_xid_state(chan.base_xid, &mut xst, eb) }
        })?;
        if xst == SIFT_XID_ABORTED {
            return Ok(true);
        }
    }
    Ok(false)
}

fn track_state(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(bool, [bool; 2], [u32; 2]), SiftError> {
    // SAFETY: single-threaded Postgres backend.
    let g = unsafe { &mut *TRACK_G.0.get() };
    let ring = g.ring_buf.as_mut_ptr().cast::<c_void>();
    // SAFETY: `ring` points to 32-byte aligned static storage >= sizeof(SiftCatMemo).
    let memo_gen = unsafe { sift_r3_trk_catmemo_begin(ring) };
    // SAFETY: `heap` and `index` are valid Relations.
    let heap_oid = unsafe { sift_r3_trk_relid(heap) };
    // SAFETY: `index` is valid.
    let idx_oid = unsafe { sift_r3_trk_relid(index) };

    for e in &g.memo {
        if e.heap == heap_oid && e.index == idx_oid && e.memo_gen == memo_gen {
            sift_catalog_memo_hits.fetch_add(1, Ordering::Relaxed);
            return Ok((e.trackable, e.ok, e.witness));
        }
    }
    let trk = trackable_impl(heap, index)?;
    let (ok, witness) = if trk {
        channel_read(heap, index)?
    } else {
        ([false; 2], [0; 2])
    };
    // SAFETY: `ring` is the same SiftCatMemo passed to `begin`.
    if unsafe { sift_r3_trk_catmemo_valid(ring, memo_gen) } {
        // SAFETY: returns slot in `0..TRACK_MEMO_N`.
        let slot = unsafe { sift_r3_trk_catmemo_slot(ring, TRACK_MEMO_N as c_int) } as usize;
        g.memo[slot % TRACK_MEMO_N] = TrackMemoEntry {
            heap: heap_oid,
            index: idx_oid,
            memo_gen,
            trackable: trk,
            ok,
            witness,
        };
    }
    Ok((trk, ok, witness))
}

pub(crate) fn track_check_impl(heap: *mut c_void, index: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `index` and `heap` are valid Relations.
    if unsafe { sift_col_track_ctid(index) && !sift_r3_trk_is_heap_am(heap) } {
        // SAFETY: raises PG feature-not-supported error.
        return crate::guard::host_try(|eb| unsafe {
            sift_r3_trk_check_err(heap, true, ptr::null(), eb)
        });
    }
    // SAFETY: `index` is valid.
    if !unsafe { sift_col_track_on(index) } {
        return Ok(());
    }
    let mut why: *const c_char = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` is valid.
        unsafe { sift_r3_trk_track_deaf(heap, &mut why, eb) }
    })?;
    if why.is_null() {
        return Ok(());
    }
    // SAFETY: raises PG feature-not-supported error with `why`.
    crate::guard::host_try(|eb2| unsafe { sift_r3_trk_check_err(heap, false, why, eb2) })
}

pub(crate) fn track_install_impl(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) -> Result<(), SiftError> {
    let mut log: *mut c_void = ptr::null_mut();
    let mut cur_chan = SiftTombChanC::default();
    crate::guard::host_try(|eb| {
        // SAFETY: `index` is valid.
        unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut cur_chan, eb) }
    })?;
    if log.is_null() {
        // SAFETY: creates tombstone log segment on `index`.
        crate::guard::host_try(|eb2| unsafe { sift_r3_trk_log_create(index, eb2) })?;
        crate::guard::host_try(|eb3| {
            // SAFETY: reloads log after creation.
            unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut cur_chan, eb3) }
        })?;
    }
    // SAFETY: testing gate hold (no-op outside SIFT_TESTING).
    crate::guard::host_try(|eb_g| unsafe { sift_r3_trk_test_hold_gate(0, eb_g) })?;
    if channel_as_asked(heap, index, log, &cur_chan)? {
        return Ok(());
    }
    let (ok, _w) = channel_read(heap, index)?;
    let mut reuse = false;
    if concurrent {
        crate::guard::host_try(|eb_r| {
            // SAFETY: `heap` and `index` are valid.
            unsafe { sift_r3_trk_can_reuse_origin(heap, index, &mut reuse, eb_r) }
        })?;
    }
    if !(ok[0] && ok[1]) && (!concurrent || !reuse) {
        let mut made = false;
        crate::guard::host_try(|eb_i| {
            // SAFETY: handles may_make + decided gate + NOTICE + trigger creation.
            unsafe { sift_r3_trk_install_triggers(heap, index, concurrent, &mut made, eb_i) }
        })?;
        if !made {
            crate::guard::host_try(|eb_q| {
                // SAFETY: requests async maintenance rearm.
                unsafe { sift_r3_trk_request_rearm(index, eb_q) }
            })?;
            return Ok(());
        }
    }
    if concurrent {
        // SAFETY: emits NOTICE for incomplete concurrent build.
        return crate::guard::host_try(|eb_n| unsafe {
            sift_r3_trk_notice_concurrent_incomplete(index, eb_n)
        });
    }
    crate::guard::host_try(|eb_b| {
        // SAFETY: scans heap and writes baseline tombstones.
        unsafe { sift_r3_trk_baseline(index, heap, log, eb_b) }
    })?;
    let (ok2, mut witness) = channel_read(heap, index)?;
    if !(ok2[0] && ok2[1]) {
        // SAFETY: `index` is valid.
        let relid = unsafe { sift_r3_trk_relid(index) };
        return Err(corrupt_err(format!(
            "the triggers of index {relid} were not created"
        )));
    }
    crate::guard::host_try(|eb_rw| {
        // SAFETY: adjusts witness if pg_repack copy.
        unsafe { sift_r3_trk_repack_witness(heap, index, witness.as_mut_ptr(), eb_rw) }
    })?;
    // SAFETY: `index` and `log` are valid per caller contract.
    unsafe { set_log_chan_current(index, log, witness) }
}

unsafe fn set_log_chan_current(
    index: *mut c_void,
    log: *mut c_void,
    witness: [u32; 2],
) -> Result<(), SiftError> {
    let mut xid = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: obtains current transaction id.
        unsafe { sift_r3_trk_current_xid(&mut xid, eb) }
    })?;
    let chan = SiftTombChanC {
        flags: SIFT_TOMB_CURRENT,
        base_xid: xid,
        witness,
    };
    // SAFETY: persists completeness header in tombstone log.
    crate::guard::host_try(|eb| unsafe { sift_r3_trk_log_set_chan(index, log, &chan, eb) })
}

/// # Safety
/// `heap`, `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_check(
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { track_check_impl(heap, index) })
}

/// # Safety
/// `heap`, `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_install(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { track_install_impl(heap, index, concurrent) })
}

/// # Safety
/// `index`, `heap`, `out_ran`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_rebaseline(
    index: *mut c_void,
    heap: *mut c_void,
    out_ran: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `out_ran` is non-null.
        unsafe { *out_ran = false };
        // SAFETY: `index` and `heap` are valid Relations.
        let basic_ok = unsafe {
            !sift_r3_trk_recovery_in_progress()
                && sift_r3_trk_index_ready(index)
                && sift_r3_trk_index_is_valid(index)
                && sift_r3_trk_index_heapoid(index) == sift_r3_trk_relid(heap)
        };
        if !basic_ok || !trackable_impl(heap, index)? {
            return Ok(());
        }
        let mut log: *mut c_void = ptr::null_mut();
        let mut cur_chan = SiftTombChanC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut cur_chan, heb) }
        })?;
        if log.is_null() {
            return Ok(());
        }
        // SAFETY: `heap` is valid.
        let heapoid = unsafe { sift_r3_trk_relid(heap) };
        let orphans_clean = clean_orphans_impl(heapoid)?;
        let (ok, witness) = channel_read(heap, index)?;
        if !ok[0] || !ok[1] {
            let mut needed = false;
            crate::guard::host_try(|heb2| {
                // SAFETY: checks whether missing triggers need async rearm.
                unsafe { sift_r3_trk_rearm_if_missing(index, heap, &mut needed, heb2) }
            })?;
            if needed || !orphans_clean {
                crate::guard::host_try(|heb3| {
                    // SAFETY: requests async rearm.
                    unsafe { sift_r3_trk_request_rearm(index, heb3) }
                })?;
            }
            return Ok(());
        }
        if !orphans_clean {
            crate::guard::host_try(|heb3| {
                // SAFETY: requests async rearm.
                unsafe { sift_r3_trk_request_rearm(index, heb3) }
            })?;
        }
        if !log_needs_rebaseline(&cur_chan, witness)? {
            return Ok(());
        }
        crate::guard::host_try(|heb_b| {
            // SAFETY: scans heap and writes baseline tombstones.
            unsafe { sift_r3_trk_baseline(index, heap, log, heb_b) }
        })?;
        // SAFETY: `index` and `log` are valid per caller contract.
        unsafe { set_log_chan_current(index, log, witness)? };
        // SAFETY: `out_ran` is valid.
        unsafe { *out_ran = true };
        Ok(())
    })
}

/// # Safety
/// `index`, `heap`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_rearmable(
    index: *mut c_void,
    heap: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut ok = false;
        crate::guard::host_try(|heb| {
            // SAFETY: `index` and `heap` are valid.
            unsafe { sift_r3_trk_rearmable(index, heap, &mut ok, heb) }
        })?;
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// `index`, `heap`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_rearm(
    index: *mut c_void,
    heap: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = false };
        // SAFETY: recovery check.
        if unsafe { sift_r3_trk_recovery_in_progress() } || !trackable_impl(heap, index)? {
            return Ok(());
        }
        let mut rearmable = false;
        crate::guard::host_try(|heb| {
            // SAFETY: `index` and `heap` are valid.
            unsafe { sift_r3_trk_rearmable(index, heap, &mut rearmable, heb) }
        })?;
        if !rearmable {
            return Ok(());
        }
        let mut ok = false;
        crate::guard::host_try(|heb2| {
            // SAFETY: applies HearPlan.
            unsafe { sift_r3_trk_rearm_apply(index, heap, &mut ok, heb2) }
        })?;
        if ok {
            // SAFETY: `heap` is valid.
            let heapoid = unsafe { sift_r3_trk_relid(heap) };
            let _ = clean_orphans_impl(heapoid)?;
        }
        // SAFETY: `out_ok` is valid.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// `index`, `heap`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_ask(
    index: *mut c_void,
    heap: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` is valid.
        if !unsafe { sift_r3_trk_async_maint_ok(index) } {
            return Ok(());
        }
        // SAFETY: reads current timestamp and naptime GUC.
        let now = unsafe { sift_r3_trk_now_us() };
        // SAFETY: reads naptime GUC.
        let nap_us = i64::from(unsafe { sift_r3_trk_naptime_ms() }) * 1000;
        // SAFETY: `index` is valid.
        let relid = unsafe { sift_r3_trk_relid(index) };
        // SAFETY: single-threaded backend state.
        let g = unsafe { &mut *TRACK_G.0.get() };
        if g.asked == relid && now.saturating_sub(g.asked_at) < nap_us {
            return Ok(());
        }
        g.asked = relid;
        g.asked_at = now;

        let mut log: *mut c_void = ptr::null_mut();
        let mut cur_chan = SiftTombChanC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut cur_chan, heb) }
        })?;
        if log.is_null() {
            return Ok(());
        }
        let (ok, witness) = channel_read(heap, index)?;
        let due = ok[0] && ok[1] && log_needs_rebaseline(&cur_chan, witness)?;
        let rearm = if due {
            true
        } else {
            let mut r = false;
            crate::guard::host_try(|heb2| {
                // SAFETY: `index` and `heap` are valid.
                unsafe { sift_r3_trk_rearmable(index, heap, &mut r, heb2) }
            })?;
            r
        };
        if rearm {
            crate::guard::host_try(|heb3| {
                // SAFETY: enqueues maintenance track rearm request.
                unsafe { sift_r3_trk_request_rearm(index, heb3) }
            })?;
        }
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_rechain(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if relid == INVALID_OID {
            return Ok(());
        }
        // SAFETY: walks inheritors and rechains F1 tracked indexes.
        crate::guard::host_try(|heb| unsafe { sift_r3_trk_rechain_rel(relid, heb) })
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_track_reconcile(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        fn with_brief_heap<T>(
            index: *mut c_void,
            open_lock: c_int,
            close_lock: c_int,
            reason: &'static core::ffi::CStr,
            f: impl FnOnce(*mut c_void) -> Result<T, SiftError>,
        ) -> Result<T, SiftError> {
            let mut heap: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|heb| {
                // SAFETY: opens heap with requested lock and static reason string.
                unsafe {
                    sift_r3_trk_open_heap_briefly(index, open_lock, reason.as_ptr(), &mut heap, heb)
                }
            })?;
            let res = f(heap);
            let mut heb_c = SiftErrBuf::default();
            // SAFETY: closes heap opened above with caller's close lock mode.
            let _ = unsafe { sift_r3_trk_table_close(heap, close_lock, &mut heb_c) };
            res
        }
        // SAFETY: `index` is valid.
        if unsafe { sift_col_track_on(index) } {
            let mut nblocks = 0u32;
            crate::guard::host_try(|heb| {
                // SAFETY: `index` is valid.
                unsafe { sift_r3_trk_rel_nblocks(index, &mut nblocks, heb) }
            })?;
            if nblocks == 0 {
                return Ok(());
            }
            let already_ok = with_brief_heap(
                index,
                ACCESS_SHARE_LOCK,
                ACCESS_SHARE_LOCK,
                c"read its track_changes triggers",
                |heap| {
                    let mut log: *mut c_void = ptr::null_mut();
                    let mut chan = SiftTombChanC::default();
                    crate::guard::host_try(|heb3| {
                        // SAFETY: `index` is valid.
                        unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut chan, heb3) }
                    })?;
                    channel_as_asked(heap, index, log, &chan)
                },
            )?;
            if already_ok {
                return Ok(());
            }
            with_brief_heap(
                index,
                SHARE_ROW_EXCLUSIVE_LOCK,
                0,
                c"change its track_changes triggers",
                |heap2| {
                    track_check_impl(heap2, index)?;
                    track_install_impl(heap2, index, false)
                },
            )?;
            // SAFETY: `index` is valid.
            if unsafe { sift_col_track_ctid(index) } {
                crate::guard::host_try(|heb_n| {
                    // SAFETY: emits ctid queue NOTICE.
                    unsafe { sift_r3_trk_notice_ctid_queue(index, heb_n) }
                })?;
            }
            return Ok(());
        }
        let mut has_any = false;
        crate::guard::host_try(|heb| {
            // SAFETY: checks whether any tracking triggers remain.
            unsafe { sift_r3_trk_hear_has_any(index, &mut has_any, heb) }
        })?;
        if !has_any {
            return Ok(());
        }
        with_brief_heap(
            index,
            ACCESS_EXCLUSIVE_LOCK,
            0,
            c"change its track_changes triggers",
            |_| {
                // SAFETY: removes triggers and clears log completeness.
                crate::guard::host_try(|heb3| unsafe { sift_r3_trk_reconcile_remove(index, heb3) })
            },
        )
    })
}

/// # Safety
/// `log` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_own(log: *const c_void) -> bool {
    if log.is_null() {
        return false;
    }
    let mut chan = SiftTombChanC::default();
    // SAFETY: `log` is a valid `SiftTombLog *`.
    unsafe { sift_r3_trk_log_read_chan(log, &mut chan) };
    // SAFETY: checks current transaction id.
    chan.flags == SIFT_TOMB_CURRENT && unsafe { sift_r3_trk_xid_is_current(chan.base_xid) }
}

pub(crate) fn track_ok_log_impl(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    log: *const c_void,
) -> Result<bool, SiftError> {
    let (trk, ok, witness) = track_state(heap, index)?;
    if !trk || log.is_null() {
        return Ok(false);
    }
    let mut chan = SiftTombChanC::default();
    // SAFETY: `log` is non-null `SiftTombLog *`.
    unsafe { sift_r3_trk_log_read_chan(log, &mut chan) };
    if chan.flags != SIFT_TOMB_CURRENT
        || !ok[0]
        || !ok[1]
        || witness[0] != chan.witness[0]
        || witness[1] != chan.witness[1]
    {
        return Ok(false);
    }
    if snap.is_null() {
        return Ok(true);
    }
    // SAFETY: `index` and `heap` are valid Relations.
    let idx_oid = unsafe { sift_r3_trk_relid(index) };
    // SAFETY: `heap` is valid.
    let heap_oid = unsafe { sift_r3_trk_relid(heap) };
    // SAFETY: checks current transaction id.
    let own =
        chan.flags == SIFT_TOMB_CURRENT && unsafe { sift_r3_trk_xid_is_current(chan.base_xid) };
    let mut snap_ok = false;
    crate::guard::host_try(|heb| {
        // SAFETY: evaluates snapshot MVCC + ends_rows + made_before + XidInMVCCSnapshot.
        unsafe {
            sift_r3_trk_snap_check(
                idx_oid,
                heap_oid,
                snap,
                chan.base_xid,
                own,
                &mut snap_ok,
                heb,
            )
        }
    })?;
    Ok(snap_ok)
}

/// # Safety
/// `index`, `heap`, `snap`, `log`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_ok_log(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    log: *const c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let ok = track_ok_log_impl(index, heap, snap, log)?;
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// `index`, `heap`, `snap`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_ok(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut log: *mut c_void = ptr::null_mut();
        let mut chan = SiftTombChanC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_trk_log_get(index, true, &mut log, &mut chan, heb) }
        })?;
        let ok = track_ok_log_impl(index, heap, snap, log)?;
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// `index`, `out_inc`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_incomplete(
    index: *mut c_void,
    out_inc: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `out_inc` is non-null.
        unsafe { *out_inc = false };
        // SAFETY: `index` is valid.
        if !unsafe { sift_col_track_on(index) } {
            return Ok(());
        }
        let mut log: *mut c_void = ptr::null_mut();
        let mut chan = SiftTombChanC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_trk_log_get(index, true, &mut log, &mut chan, heb) }
        })?;
        // SAFETY: `out_inc` is valid.
        unsafe { *out_inc = !log.is_null() && (chan.flags & SIFT_TOMB_COMPLETE) == 0 };
        Ok(())
    })
}

/// # Safety
/// `index`, `heap`, `out_vals`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_tracking(
    index: *mut c_void,
    heap: *mut c_void,
    out_vals: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` is valid.
        let track_on = unsafe { sift_col_track_on(index) };
        let mut log: *mut c_void = ptr::null_mut();
        let mut chan = SiftTombChanC::default();
        if track_on {
            crate::guard::host_try(|heb| {
                // SAFETY: `index` is valid.
                unsafe { sift_r3_trk_log_get(index, true, &mut log, &mut chan, heb) }
            })?;
        }
        let vouched = !log.is_null() && channel_vouched(heap, index, log, &chan)?;
        let complete = !log.is_null() && (chan.flags & SIFT_TOMB_COMPLETE) != 0;
        let ok = track_ok_log_impl(index, heap, ptr::null_mut(), log)?;
        // SAFETY: `out_vals` points to `bool[4]`.
        let out = unsafe { core::slice::from_raw_parts_mut(out_vals, 4) };
        out[0] = track_on;
        out[1] = vouched;
        out[2] = complete;
        out[3] = ok;
        Ok(())
    })
}
