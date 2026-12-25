//! Live C-ABI cutover for `src/col/track_hear.c` (`sift_col_hear_*`,
//! `sift_col_track_*`, `sift_col_ric_*`, `sift_col_swap_origin*`).
//!
//! All trigger set planning, witness hashing, hear-state evaluation, parent
//! inheritance traversal, lock retry loops, concurrent-reindex pair tracking,
//! deferred swap tracking, and swap-origin evidence computation live in Rust.

use crate::guard::host_try;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_OID;
use sift_abi::pg::NAMEDATALEN;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::ffi_guard;

pub(crate) const HEAR_EVENT_0: c_int = 1;
pub(crate) const HEAR_EVENT_1: c_int = 2;
const HEAR_BOTH: c_int = HEAR_EVENT_0 | HEAR_EVENT_1;
const PARENT_LOCK_TRIES: c_int = 20;
const PARENT_LOCK_NAP_US: i64 = 10_000;
const SHARE_ROW_EXCLUSIVE_LOCK: c_int = 6;
pub(crate) const ACCESS_EXCLUSIVE_LOCK: c_int = 8;

/// C-ABI mirror of `HearTrig` in `src/col/track_hear.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHearTrig {
    pub oid: u32,
    pub relid: u32,
    pub name: [u8; NAMEDATALEN],
    pub events: c_int,
    pub shape: bool,
    pub ok: bool,
    pub origin: bool,
    pub witness: u32,
    pub frozen: bool,
}

/// C-ABI mirror of `Hear` in `src/col/track_hear.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHear {
    pub n: c_int,
    pub whole: bool,
    pub ok: bool,
    pub origin: bool,
    pub witness: u32,
    pub frozen: bool,
}

/// C-ABI mirror of `HearWant` in `src/col/track_hear.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHearWant {
    pub relid: u32,
    pub events: c_int,
}

/// C-ABI mirror of `HearPlan` in `src/col/track_hear.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHearPlan {
    pub make: *mut c_void,
    pub enable: *mut c_void,
    pub drop: *mut c_void,
    pub bad: bool,
}

/// C-ABI mirror of `SiftSwapOrigin` in `src/col/track_hear.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSwapOrigin {
    pub origin: u32,
    pub ric: bool,
    pub in_service: bool,
    pub tracks_addresses: bool,
    pub ctid: bool,
    pub whole: bool,
    pub h: [CHear; 2],
    pub per_event_shape: bool,
    pub first_trigger: u32,
}

const _: () = assert!(core::mem::size_of::<CHearTrig>() == 88);
const _: () = assert!(core::mem::size_of::<CHear>() == 16);
const _: () = assert!(core::mem::size_of::<CHearWant>() == 8);
const _: () = assert!(core::mem::size_of::<CHearPlan>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftSwapOrigin>() == 52);

#[derive(Clone, Debug)]
pub(crate) struct HearSwapState {
    pub(crate) origin: u32,
    pub(crate) copy: u32,
    pub(crate) triggers: Vec<u32>,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct ReindexPair {
    pub(crate) copy: u32,
    pub(crate) origin: u32,
}

thread_local! {
    pub(crate) static HEAR_SWAPS: RefCell<Vec<HearSwapState>> = const { RefCell::new(Vec::new()) };
    pub(crate) static HEAR_SWAP_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
    pub(crate) static REINDEX_PAIRS: RefCell<Vec<ReindexPair>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn pg_hash_combine(a: u32, b: u32) -> u32 {
    a ^ b
        .wrapping_add(0x9e37_79b9)
        .wrapping_add(a << 6)
        .wrapping_add(a >> 2)
}

#[inline]
fn hear_event(e: c_int) -> c_int {
    1 << e
}

unsafe extern "C" {
    fn sift_r3_th_direct_parents(
        relid: u32,
        out_oids: *mut *mut u32,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_oid_list_make(
        oids: *const u32,
        n: c_int,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_list_to_trigs(
        list: *const c_void,
        out_ptrs: *mut *mut *mut CHearTrig,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_list_to_wants(
        list: *const c_void,
        out_ptrs: *mut *mut *mut CHearWant,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_list_append_ptr(
        list: *mut c_void,
        ptr: *mut c_void,
        unique: bool,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_alloc_want(
        relid: u32,
        events: c_int,
        out_want: *mut *mut CHearWant,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_find_trigs(
        index: *mut c_void,
        row: bool,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_list_free_deep(list: *mut c_void);
    fn sift_r3_th_tracks_addresses(
        index: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_track_ctid(
        index: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_cond_lock_rel(
        relid: u32,
        mode: c_int,
        got_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_th_usleep(usec: i64);
    fn sift_r3_th_table_open_nolock(
        relid: u32,
        out_rel: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_create_trigger(
        relid: u32,
        index: *mut c_void,
        events: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_drop_trigger(
        index: *mut c_void,
        trig_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_cci(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_th_lock_to_arm_heap(
        heap: *mut c_void,
        relid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_enable_trigger(
        heap: *mut c_void,
        relid: u32,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_may_make_heap_check(
        heap: *mut c_void,
        index: *mut c_void,
        concurrent: bool,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_get_rel_name(
        relid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_register_swap_xact();
    pub(crate) fn sift_r3_th_unregister_swap_xact();
    pub(crate) fn sift_r3_th_swap_pre_commit_one(
        origin: u32,
        copy: u32,
        triggers: *const u32,
        ntriggers: c_int,
        done_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_track_function(
        missing_ok: bool,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_subscribed(
        relid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_is_binary_upgrade() -> bool;
    pub(crate) fn sift_r3_th_depend_index(
        trigger: u32,
        legacy: bool,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_ric_find_origin(
        copy: u32,
        am: u32,
        seen: *const u32,
        nseen: c_int,
        origin_out: *mut u32,
        register_cleanup: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_repack_origin_oid(
        index: *mut c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_open_copy_origin(
        heap: *mut c_void,
        index: *mut c_void,
        origin: u32,
        orig_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_close_rel_share(rel: *mut c_void);
    fn sift_r3_th_out_of_service(
        rel: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_th_lock_not_avail(
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) fn collect_hear_tables(heapoid: u32, row: bool) -> Result<Vec<u32>, SiftError> {
    let mut tables = vec![heapoid];
    if row {
        return Ok(tables);
    }
    let mut idx = 0usize;
    while idx < tables.len() {
        let cur = tables[idx];
        idx += 1;
        let mut raw: *mut u32 = ptr::null_mut();
        let mut n = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: reads direct inheritance parents of `cur` under `SIFT_HOST_TRY`.
            unsafe { sift_r3_th_direct_parents(cur, &mut raw, &mut n, eb) }
        })?;
        if n > 0 && !raw.is_null() {
            // SAFETY: `raw` holds `n` parent OIDs.
            let parents = unsafe { core::slice::from_raw_parts(raw, n as usize) };
            for &p in parents {
                if !tables.contains(&p) {
                    tables.push(p);
                }
            }
            // SAFETY: `raw` was palloc'd by hook.
            unsafe { sift_host_free(raw.cast()) };
        }
    }
    Ok(tables)
}

fn extract_ptr_vec<T>(
    list: *const c_void,
    fetch: unsafe extern "C" fn(
        *const c_void,
        *mut *mut *mut T,
        *mut c_int,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> Result<Vec<*mut T>, SiftError> {
    if list.is_null() {
        return Ok(Vec::new());
    }
    let mut raw: *mut *mut T = ptr::null_mut();
    let mut n = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: copies `List` element pointers into palloc'd array.
        unsafe { fetch(list, &mut raw, &mut n, eb) }
    })?;
    if n > 0 && !raw.is_null() {
        // SAFETY: `raw` holds `n` pointers.
        let s = unsafe { core::slice::from_raw_parts(raw, n as usize) }.to_vec();
        // SAFETY: frees temporary array.
        unsafe { sift_host_free(raw.cast()) };
        Ok(s)
    } else {
        Ok(Vec::new())
    }
}

pub(crate) fn extract_trigs(list: *const c_void) -> Result<Vec<*mut CHearTrig>, SiftError> {
    extract_ptr_vec(list, sift_r3_th_list_to_trigs)
}

pub(crate) fn extract_wants(list: *const c_void) -> Result<Vec<*mut CHearWant>, SiftError> {
    extract_ptr_vec(list, sift_r3_th_list_to_wants)
}

pub(crate) fn drop_triggers_and_cci(
    index: *mut c_void,
    trigs: &[*mut CHearTrig],
) -> Result<(), SiftError> {
    for &tp in trigs {
        crate::guard::host_try(|eb| {
            // SAFETY: drops trigger dependency and deletes trigger.
            unsafe { sift_r3_th_drop_trigger(index, (*tp).oid, eb) }
        })?;
    }
    crate::guard::host_try(|eb| {
        // SAFETY: calls `CommandCounterIncrement()`.
        unsafe { sift_r3_th_cci(eb) }
    })
}

fn plan_list_append(
    list: &mut *mut c_void,
    item: *mut c_void,
    unique: bool,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: appends `item` to PG `List`.
        unsafe { sift_r3_th_list_append_ptr(*list, item, unique, list, eb) }
    })
}

fn compute_witness(trigs: &[*mut CHearTrig], event: c_int) -> u32 {
    let mask = hear_event(event);
    let mut entries: Vec<(u32, u32, u32)> = trigs
        .iter()
        .filter_map(|&tp| {
            // SAFETY: each entry points to a valid `CHearTrig`.
            let t = unsafe { &*tp };
            ((t.events & mask) != 0).then_some((t.relid, t.oid, t.witness))
        })
        .collect();
    entries.sort_by_key(|&(relid, oid, _)| (relid, oid));
    let mut w = 0u32;
    let mut first = true;
    for (_, _, witness) in entries {
        w = if first {
            witness
        } else {
            pg_hash_combine(w, witness)
        };
        first = false;
    }
    w
}

pub(crate) fn tracks_addresses(index: *mut c_void) -> Result<bool, SiftError> {
    let mut out = false;
    crate::guard::host_try(|eb| {
        // SAFETY: queries `sift_col_ops(index)->tracks_addresses`.
        unsafe { sift_r3_th_tracks_addresses(index, &mut out, eb) }
    })?;
    Ok(out)
}

pub(crate) fn track_ctid(index: *mut c_void) -> Result<bool, SiftError> {
    let mut out = false;
    crate::guard::host_try(|eb| {
        // SAFETY: queries `sift_col_track_ctid(index)`.
        unsafe { sift_r3_th_track_ctid(index, &mut out, eb) }
    })?;
    Ok(out)
}

pub(crate) fn hear_read_impl(
    heapoid: u32,
    index: *mut c_void,
    trigs: &[*mut CHearTrig],
) -> Result<[CHear; 2], SiftError> {
    let row = track_ctid(index)?;
    let addrs = tracks_addresses(index)?;
    let tables = collect_hear_tables(heapoid, row)?;
    let mut h = [CHear::default(); 2];
    for e in 0..2 {
        let mask = hear_event(e);
        let want_ev = if addrs { HEAR_BOTH } else { mask };
        let mine: Vec<*mut CHearTrig> = trigs
            .iter()
            .copied()
            .filter(|&tp| {
                // SAFETY: `tp` is a valid `CHearTrig`.
                (unsafe { (*tp).events } & mask) != 0
            })
            .collect();
        let mut whole = mine.len() == tables.len();
        let mut frozen = !mine.is_empty();
        let mut ok = true;
        let mut enabled = true;
        let mut any_origin = false;
        for &tp in &mine {
            // SAFETY: `tp` is a valid `CHearTrig`.
            let t = unsafe { &*tp };
            whole &= tables.contains(&t.relid);
            frozen &= t.frozen;
            ok &= t.ok && t.events == want_ev;
            enabled &= t.ok || t.origin;
            any_origin |= t.origin;
        }
        for &tbl in &tables {
            let on = mine
                .iter()
                .filter(|&&tp| {
                    // SAFETY: `tp` is a valid `CHearTrig`.
                    unsafe { (*tp).relid == tbl }
                })
                .count();
            whole &= on == 1;
        }
        h[e as usize] = CHear {
            n: mine.len() as c_int,
            whole,
            ok: whole && ok,
            origin: whole && enabled && any_origin,
            witness: compute_witness(&mine, e),
            frozen,
        };
    }
    Ok(h)
}

pub(crate) fn lock_briefly_impl(relid: u32, mode: c_int) -> Result<bool, SiftError> {
    for tries in 0..=PARENT_LOCK_TRIES {
        let mut got = false;
        // SAFETY: calls `ConditionalLockRelationOid` under `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_th_cond_lock_rel(relid, mode, &mut got, eb) })?;
        if got {
            return Ok(true);
        }
        if tries == PARENT_LOCK_TRIES {
            return Ok(false);
        }
        // SAFETY: sleeps 10ms between conditional lock probes.
        unsafe { sift_r3_th_usleep(PARENT_LOCK_NAP_US) };
        // SAFETY: checks PG query cancel / die interrupts.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
    }
    Ok(false)
}

pub(crate) fn find_trigs_list(index: *mut c_void, row: bool) -> Result<*mut c_void, SiftError> {
    let mut list: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: scans `pg_depend` + `pg_trigger` under `SIFT_HOST_TRY`.
        unsafe { sift_r3_th_find_trigs(index, row, &mut list, eb) }
    })?;
    Ok(list)
}

pub(crate) fn lock_all_other(heap: *mut c_void, index: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: reads OID of `heap`.
    let heap_oid = unsafe { sift_r3_th_rel_oid(heap) };
    let tlist = find_trigs_list(index, false)?;
    let trigs = extract_trigs(tlist)?;
    for &tp in &trigs {
        // SAFETY: `tp` is a valid `CHearTrig`.
        let relid = unsafe { (*tp).relid };
        if relid != heap_oid && !lock_briefly_impl(relid, ACCESS_EXCLUSIVE_LOCK)? {
            return Ok(false);
        }
    }
    let tables = collect_hear_tables(heap_oid, track_ctid(index)?)?;
    for tbl in tables {
        if tbl != heap_oid && !lock_briefly_impl(tbl, SHARE_ROW_EXCLUSIVE_LOCK)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn lock_to_arm(heap: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    // SAFETY: reads OID of `heap`.
    let heap_oid = unsafe { sift_r3_th_rel_oid(heap) };
    if relid != heap_oid {
        return lock_briefly_impl(relid, SHARE_ROW_EXCLUSIVE_LOCK);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: drains writers and takes `ShareRowExclusiveLock` on `heap`.
        unsafe { sift_r3_th_lock_to_arm_heap(heap, relid, eb) }
    })?;
    Ok(true)
}

pub(crate) fn ric_origin_oid(index: *mut c_void) -> u32 {
    // SAFETY: reads OID of `index`.
    let copy_oid = unsafe { sift_r3_th_rel_oid(index) };
    REINDEX_PAIRS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|p| p.copy == copy_oid)
            .map_or(INVALID_OID, |p| p.origin)
    })
}

pub(crate) fn out_of_service(rel: *mut c_void) -> Result<bool, SiftError> {
    let mut out = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks quarantine and meta format peek under `SIFT_HOST_TRY`.
        unsafe { sift_r3_th_out_of_service(rel, &mut out, eb) }
    })?;
    Ok(out)
}

pub(crate) fn heard_whole(heap: *mut c_void, orig: *mut c_void) -> Result<bool, SiftError> {
    if out_of_service(orig)? {
        return Ok(false);
    }
    // SAFETY: reads OID of `heap`.
    let heap_oid = unsafe { sift_r3_th_rel_oid(heap) };
    let tlist = find_trigs_list(orig, track_ctid(orig)?)?;
    let trigs = extract_trigs(tlist)?;
    let res = hear_read_impl(heap_oid, orig, &trigs);
    // SAFETY: frees `tlist` and its `CHearTrig` items.
    unsafe { sift_r3_th_list_free_deep(tlist) };
    let h = res?;
    Ok(h[0].whole && h[1].whole)
}

// ---- C-ABI exports ----

/// # Safety
/// `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_tables(
    heapoid: u32,
    row: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tables = collect_hear_tables(heapoid, row)?;
        crate::guard::host_try(|eb| {
            // SAFETY: builds PG OID `List` from `tables`.
            unsafe { sift_r3_th_oid_list_make(tables.as_ptr(), tables.len() as c_int, out, eb) }
        })?;
        Ok(())
    })
}

/// # Safety
/// `index` valid; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_find(
    index: *mut c_void,
    row: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let list = find_trigs_list(index, row)?;
        // SAFETY: `out` is writable.
        unsafe { *out = list };
        Ok(())
    })
}

/// # Safety
/// `trigs` is a valid PG `List *` of `HearTrig *` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_witness(
    trigs: *const c_void,
    event: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vec = extract_trigs(trigs)?;
        // SAFETY: `out` is writable.
        unsafe { *out = compute_witness(&vec, event) };
        Ok(())
    })
}

/// # Safety
/// `trigs` is a valid PG `List *` of `HearTrig *` (or null); `witness`, `ok_out`, `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_all_ok(
    trigs: *const c_void,
    event: c_int,
    witness: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vec = extract_trigs(trigs)?;
        let mask = hear_event(event);
        let mut ok = true;
        for &tp in &vec {
            // SAFETY: `tp` is a valid `CHearTrig`.
            let t = unsafe { &*tp };
            ok &= (t.events & mask) == 0 || t.ok;
        }
        // SAFETY: output pointers are writable.
        unsafe {
            *witness = compute_witness(&vec, event);
            *ok_out = ok;
        }
        Ok(())
    })
}

/// # Safety
/// `index` valid; `trigs` valid PG `List *`; `h_out` holds 2 writable `CHear`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_read(
    heapoid: u32,
    index: *mut c_void,
    trigs: *const c_void,
    h_out: *mut CHear,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vec = extract_trigs(trigs)?;
        let h = hear_read_impl(heapoid, index, &vec)?;
        // SAFETY: `h_out` holds 2 writable `CHear` slots.
        unsafe {
            *h_out = h[0];
            *h_out.add(1) = h[1];
        }
        Ok(())
    })
}

/// # Safety
/// `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_lock_briefly(
    relid: u32,
    mode: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let got = lock_briefly_impl(relid, mode)?;
        // SAFETY: `out` is writable.
        unsafe { *out = got };
        Ok(())
    })
}

/// # Safety
/// `index` valid; `what` NUL-terminated C string; `out_rel` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_open_heap_briefly(
    index: *mut c_void,
    mode: c_int,
    what: *const c_char,
    out_rel: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `index->rd_index->indrelid`.
        let heapid = unsafe { sift_r3_th_index_heap_oid(index) };
        if !lock_briefly_impl(heapid, mode)? {
            // SAFETY: reads index name and `what` strings.
            let iname = unsafe { CStr::from_ptr(sift_r3_th_rel_name(index)) }.to_string_lossy();
            // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
            let what_s = unsafe { CStr::from_ptr(what) }.to_string_lossy();
            let msg = format!("could not lock the table of index \"{iname}\" to {what_s}\0");
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: raises ERRCODE_LOCK_NOT_AVAILABLE under SIFT_HOST_TRY to capture exact PG ErrorData.
            let st = unsafe {
                sift_r3_th_lock_not_avail(
                    msg.as_ptr().cast(),
                    c"A statement holds it, and this one holds the index, which that statement may be waiting for.".as_ptr(),
                    c"Run the statement again.".as_ptr(),
                    &mut eb,
                )
            };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: opens already-locked `heapid` with `NoLock`.
            unsafe { sift_r3_th_table_open_nolock(heapid, out_rel, eb) }
        })?;
        Ok(())
    })
}

/// # Safety
/// `heap` and `index` valid; `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_create(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads OID of `heap`.
        let heap_oid = unsafe { sift_r3_th_rel_oid(heap) };
        let tables = collect_hear_tables(heap_oid, track_ctid(index)?)?;
        let addrs = tracks_addresses(index)?;
        let nslots = if addrs { 1 } else { 2 };
        for tbl in tables {
            for slot in 0..nslots {
                let ev = if addrs { HEAR_BOTH } else { hear_event(slot) };
                // SAFETY: creates trigger and NORMAL dependency.
                host_try(|eb| unsafe { sift_r3_th_create_trigger(tbl, index, ev, eb) })?;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `index` valid; `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_drop_all(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tlist = find_trigs_list(index, false)?;
        let trigs = extract_trigs(tlist)?;
        drop_triggers_and_cci(index, &trigs)
    })
}

/// # Safety
/// `heap`, `index`, `trigs` valid; `out_plan` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_plan(
    heap: *mut c_void,
    index: *mut c_void,
    trigs: *const c_void,
    out_plan: *mut CHearPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads OID of `heap`.
        let heap_oid = unsafe { sift_r3_th_rel_oid(heap) };
        let tables = collect_hear_tables(heap_oid, track_ctid(index)?)?;
        let addrs = tracks_addresses(index)?;
        let nslots = if addrs { 1 } else { 2 };
        let trig_vec = extract_trigs(trigs)?;
        let mut plan = CHearPlan {
            make: ptr::null_mut(),
            enable: ptr::null_mut(),
            drop: ptr::null_mut(),
            bad: false,
        };
        for &tbl in &tables {
            for slot in 0..nslots {
                let mut on = 0;
                let want = if addrs { HEAR_BOTH } else { hear_event(slot) };
                for &tp in &trig_vec {
                    // SAFETY: `tp` is a valid `CHearTrig`.
                    let t = unsafe { &*tp };
                    if t.relid == tbl && (t.events & want) != 0 && (!t.shape || t.events != want) {
                        plan_list_append(&mut plan.drop, tp.cast(), true)?;
                    } else if t.relid == tbl && (t.events & want) != 0 {
                        on += 1;
                        plan.bad |= t.events != want;
                        if t.origin {
                            plan_list_append(&mut plan.enable, tp.cast(), false)?;
                        } else {
                            plan.bad |= !t.ok;
                        }
                    }
                }
                if on == 0 {
                    let mut w: *mut CHearWant = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        // SAFETY: allocates `HearWant` in `CurrentMemoryContext`.
                        unsafe { sift_r3_th_alloc_want(tbl, want, &mut w, eb) }
                    })?;
                    plan_list_append(&mut plan.make, w.cast(), false)?;
                }
                plan.bad |= on > 1;
            }
        }
        for &tp in &trig_vec {
            // SAFETY: `tp` is a valid `CHearTrig`.
            if !tables.contains(&unsafe { (*tp).relid }) {
                plan_list_append(&mut plan.drop, tp.cast(), false)?;
            }
        }
        // SAFETY: `out_plan` is writable.
        unsafe { *out_plan = plan };
        Ok(())
    })
}

/// # Safety
/// `plan` must be a valid `CHearPlan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_plan_empty(plan: *const CHearPlan) -> bool {
    if plan.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid `plan`.
    let p = unsafe { &*plan };
    p.make.is_null() && p.enable.is_null() && p.drop.is_null()
}

pub(crate) use crate::r3_col_ffi::pg_prim::{
    sift_cpg_rel_indrelid as sift_r3_th_index_heap_oid, sift_cpg_rel_name as sift_r3_th_rel_name,
    sift_cpg_rel_oid as sift_r3_th_rel_oid,
};
