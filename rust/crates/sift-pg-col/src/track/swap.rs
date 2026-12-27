use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_OID;
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::{
    track::hear::ACCESS_EXCLUSIVE_LOCK, track::hear::CHearPlan, track::hear::CSiftSwapOrigin,
    track::hear::HEAR_EVENT_0, track::hear::HEAR_EVENT_1, track::hear::HEAR_SWAP_REGISTERED,
    track::hear::HEAR_SWAPS, track::hear::HearSwapState, track::hear::REINDEX_PAIRS,
    track::hear::ReindexPair, track::hear::collect_hear_tables, track::hear::extract_trigs,
    track::hear::extract_wants, track::hear::find_trigs_list, track::hear::hear_read_impl,
    track::hear::heard_whole, track::hear::lock_all_other, track::hear::lock_briefly_impl,
    track::hear::lock_to_arm, track::hear::out_of_service, track::hear::ric_origin_oid,
    track::hear::sift_r3_th_cci, track::hear::sift_r3_th_close_rel_share,
    track::hear::sift_r3_th_create_trigger, track::hear::sift_r3_th_depend_index,
    track::hear::sift_r3_th_enable_trigger, track::hear::sift_r3_th_get_rel_name,
    track::hear::sift_r3_th_is_binary_upgrade, track::hear::sift_r3_th_list_free_deep,
    track::hear::sift_r3_th_lock_not_avail, track::hear::sift_r3_th_may_make_heap_check,
    track::hear::sift_r3_th_open_copy_origin, track::hear::sift_r3_th_register_swap_xact,
    track::hear::sift_r3_th_rel_name, track::hear::sift_r3_th_rel_oid,
    track::hear::sift_r3_th_repack_origin_oid, track::hear::sift_r3_th_ric_find_origin,
    track::hear::sift_r3_th_subscribed, track::hear::sift_r3_th_swap_pre_commit_one,
    track::hear::sift_r3_th_track_function, track::hear::sift_r3_th_unregister_swap_xact,
    track::hear::track_ctid, track::hear::tracks_addresses,
};

/// # Safety
/// `heap`, `index`, `plan` valid; `out` and `err` writable.
pub unsafe extern "C" fn sift_rs_col_hear_apply(
    heap: *mut HostRel,
    index: *mut HostRel,
    plan: *const CHearPlan,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let p = &*plan;
                let makes = extract_wants(p.make)?;
                let enables = extract_trigs(p.enable)?;
                let drops = extract_trigs(p.drop)?;
                for &wp in &makes {
                    if !lock_to_arm(heap, (*wp).relid)? {
                        *out = false;
                        return Ok(());
                    }
                }
                for &tp in &enables {
                    if !lock_to_arm(heap, (*tp).relid)? {
                        *out = false;
                        return Ok(());
                    }
                }
                for &tp in &drops {
                    if !lock_briefly_impl((*tp).relid, ACCESS_EXCLUSIVE_LOCK)? {
                        *out = false;
                        return Ok(());
                    }
                }
                for &wp in &makes {
                    let w = *wp;
                    host_result!(sift_r3_th_create_trigger(w.relid, index, w.events))?;
                }
                for &tp in &enables {
                    let t = &*tp;

                    sift_pg_base::host_result!(sift_r3_th_enable_trigger(
                        heap,
                        t.relid,
                        t.name.as_ptr().cast()
                    ))?;
                }
                crate::track::hear::drop_triggers_and_cci(index, &drops)?;
                *out = true;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `heap`, `index` valid; `out` and `err` writable.
pub unsafe fn sift_rs_col_hear_may_make(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !lock_all_other(heap, index)? {
            *out = false;
            return Ok(());
        }
        let ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_th_may_make_heap_check(heap, index, concurrent, output, eb)
        })?;
        *out = ok;
        Ok(())
    }
}

/// # Safety
/// `index` valid; `err` writable.
pub unsafe fn sift_rs_col_hear_remove(index: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tlist = find_trigs_list(index, false)?;
        let trigs = extract_trigs(tlist)?;
        let mut eb = SiftErrBuf::zeroed();
        for &tp in &trigs {
            let relid = (*tp).relid;
            if !lock_briefly_impl(relid, ACCESS_EXCLUSIVE_LOCK)? {
                let mut tname_raw = ptr::null_mut();
                let _ = sift_r3_th_get_rel_name(relid, &mut tname_raw, &mut eb);
                let tname = if tname_raw.is_null() {
                    String::from("(unknown)")
                } else {
                    let s = CStr::from_ptr(tname_raw).to_string_lossy().into_owned();
                    sift_host_free(tname_raw);
                    s
                };
                let iname = CStr::from_ptr(sift_r3_th_rel_name(index)).to_string_lossy();
                let msg = format!(
                    "could not lock table \"{tname}\" to remove the track_changes triggers of index \"{iname}\"\0"
                );
                let st =
                sift_r3_th_lock_not_avail(
                        msg.as_ptr().cast(),
                        c"A statement holds it, and this one holds the table of the index, which that statement may be waiting for.".as_ptr(),
                        c"Run the statement again.".as_ptr(),
                        &mut eb,
                    )
            ;
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        crate::track::hear::drop_triggers_and_cci(index, &trigs)
    }
}

/// # Safety
/// `copy` valid; `err` writable.
pub unsafe fn sift_rs_col_hear_defer_swap(origin: u32, copy: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tlist = find_trigs_list(copy.cast(), false)?;
        let trigs = extract_trigs(tlist)?;
        let oids: Vec<u32> = trigs.iter().map(|&tp| (*tp).oid).collect();
        sift_r3_th_list_free_deep(tlist.cast());
        if oids.is_empty() {
            return Ok(());
        }
        HEAR_SWAP_REGISTERED.with(|reg| {
            let mut r = reg.borrow_mut();
            if !*r {
                sift_r3_th_register_swap_xact();
                *r = true;
            }
        });
        let copy_oid = sift_r3_th_rel_oid(copy.cast());
        HEAR_SWAPS.with(|swaps| {
            swaps.borrow_mut().push(HearSwapState {
                origin,
                copy: copy_oid,
                triggers: oids,
            });
        });
        Ok(())
    }
}

/// Invoked from PG `XactCallback` in `col_pg.c` on PRE_COMMIT / ABORT.
///
/// # Safety
/// `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hear_swap_xact(
    is_pre_commit: bool,
    is_abort: bool,
    has_xid: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                if is_pre_commit && has_xid {
                    let mut eb = SiftErrBuf::zeroed();
                    host_result!(sift_r3_th_cci())?;
                    let pending = HEAR_SWAPS.with(|s| core::mem::take(&mut *s.borrow_mut()));
                    let mut keep = Vec::new();
                    let mut idx = 0usize;
                    while idx < pending.len() {
                        let sw = &pending[idx];
                        let mut done = false;
                        let st = sift_r3_th_swap_pre_commit_one(
                            sw.origin,
                            sw.copy,
                            sw.triggers.as_ptr(),
                            sw.triggers.len() as c_int,
                            &mut done,
                            &mut eb,
                        );
                        if !st.is_ok() {
                            keep.extend_from_slice(&pending[idx..]);
                            HEAR_SWAPS.with(|s| *s.borrow_mut() = keep);
                            return Err(SiftError::from_err_buf(st, &eb));
                        }
                        if !done {
                            keep.push(sw.clone());
                        }
                        idx += 1;
                    }
                    HEAR_SWAPS.with(|s| *s.borrow_mut() = keep);
                }
                let empty = HEAR_SWAPS.with(|s| {
                    if is_abort {
                        s.borrow_mut().clear();
                    }
                    s.borrow().is_empty()
                });
                if is_abort || empty {
                    HEAR_SWAP_REGISTERED.with(|reg| {
                        let mut r = reg.borrow_mut();
                        if *r {
                            sift_r3_th_unregister_swap_xact();
                            *r = false;
                        }
                    });
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `out` and `err` writable.
pub unsafe fn sift_rs_col_track_function(
    missing_ok: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up `sift.col_track_old_rows()` in `pg_proc`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_th_track_function(missing_ok, out, eb)) }
}

/// # Safety
/// `heap` valid; `out` and `err` writable.
pub unsafe fn sift_rs_col_track_deaf(
    heap: *mut HostRel,
    out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let funcoid = sift_pg_base::guard::host_out(INVALID_OID, |output, eb| {
            sift_r3_th_track_function(true, output, eb)
        })?;
        if funcoid == INVALID_OID {
            *out = c"the extension is not updated to the release that has sift.col_track_old_rows(): run ALTER EXTENSION pg_sift UPDATE".as_ptr();

            return Ok(());
        }
        let heap_oid = sift_r3_th_rel_oid(heap);
        let tables = collect_hear_tables(heap_oid, false)?;
        for tbl in tables {
            let sub = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_th_subscribed(tbl, output, eb)
            })?;
            if sub {
                *out = c"the table is the target of a logical replication subscription, or its parent is, and the apply worker fires no statement trigger".as_ptr();

                return Ok(());
            }
        }
        *out = ptr::null();
        Ok(())
    }
}

/// # Safety
/// `out` writable.
pub unsafe fn sift_rs_col_track_awaits_update(out: *mut bool) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !sift_r3_th_is_binary_upgrade() {
            *out = false;
            return Ok(());
        }
        let funcoid = sift_pg_base::guard::host_out(INVALID_OID, |output, eb| {
            sift_r3_th_track_function(true, output, eb)
        })?;
        *out = funcoid == INVALID_OID;
        Ok(())
    }
}

/// # Safety
/// `out` and `err` writable.
pub unsafe fn sift_rs_col_track_legacy_trigger_index(
    trigger: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: scans legacy AUTO dependency edges.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_th_depend_index(trigger, true, out, eb)) }
}

/// # Safety
/// `out` and `err` writable.
pub unsafe fn sift_rs_col_track_trigger_index(
    trigger: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let mut idx = sift_pg_base::guard::host_out(INVALID_OID, |output, eb| {
                    sift_r3_th_depend_index(trigger, false, output, eb)
                })?;
                if idx == INVALID_OID {
                    host_result!(sift_r3_th_depend_index(trigger, true, &mut idx))?;
                }
                *out = idx;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_ric_clear() {
    REINDEX_PAIRS.with(|p| p.borrow_mut().clear());
}

/// # Safety
/// `err` writable.
pub unsafe fn sift_rs_col_ric_record(copy: u32, am: u32) -> Result<(), SiftError> {
    let (seen, need_cb) = REINDEX_PAIRS.with(|cell| {
        let v = cell.borrow();
        (
            v.iter().map(|p| p.origin).collect::<Vec<u32>>(),
            v.is_empty(),
        )
    });
    let origin = sift_pg_base::guard::host_out(INVALID_OID, |output, eb| {
        // SAFETY: scans `pg_index` for locked source index and registers portal cleanup if `need_cb`.
        unsafe {
            sift_r3_th_ric_find_origin(
                copy,
                am,
                seen.as_ptr(),
                seen.len() as c_int,
                output,
                need_cb,
                eb,
            )
        }
    })?;
    if origin != INVALID_OID {
        REINDEX_PAIRS.with(|cell| cell.borrow_mut().push(ReindexPair { copy, origin }));
    }
    Ok(())
}

/// # Safety
/// `index` is a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ric_origin(index: *mut HostRel) -> u32 {
    ric_origin_oid(index)
}

/// # Safety
/// `heap`, `index`, `out`, `ok_out`, `err` valid.
pub unsafe fn sift_rs_col_swap_origin_evidence(
    heap: *mut HostRel,
    index: *mut HostRel,
    row: bool,
    out: *mut CSiftSwapOrigin,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let ric = ric_origin_oid(index);
        let origin = if ric != INVALID_OID {
            ric
        } else {
            let mut rep = INVALID_OID;
            sift_r3_th_repack_origin_oid(index, &mut rep);
            rep
        };
        let orig = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_th_open_copy_origin(heap, index, origin, output, eb)
        })?;
        if orig.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let in_service = !out_of_service(orig.cast())?;
            let o = &mut *out;
            o.origin = origin;
            o.ric = ric != INVALID_OID;
            o.in_service = in_service;
            if in_service {
                o.tracks_addresses = tracks_addresses(orig.cast())?;
                o.ctid = track_ctid(orig.cast())?;
                let tlist = find_trigs_list(orig.cast(), row)?;
                let trigs = extract_trigs(tlist)?;
                let body = (|| -> Result<(), SiftError> {
                    if let Some(&first) = trigs.first() {
                        o.first_trigger = (*first).oid;
                    }
                    let heap_oid = sift_r3_th_rel_oid(heap);
                    o.h = hear_read_impl(heap_oid, index, &trigs)?;
                    o.per_event_shape = o.h[0].whole && o.h[1].whole;
                    for &tp in &trigs {
                        let t = &*tp;
                        o.per_event_shape &=
                            t.shape && (t.events == HEAR_EVENT_0 || t.events == HEAR_EVENT_1);
                    }
                    let own = if o.ctid == row {
                        hear_read_impl(heap_oid, orig.cast(), &trigs)?
                    } else {
                        let own_list = find_trigs_list(orig.cast(), o.ctid)?;
                        let own_trigs = extract_trigs(own_list)?;
                        let own_res = hear_read_impl(heap_oid, orig.cast(), &own_trigs);
                        sift_r3_th_list_free_deep(own_list.cast());
                        own_res?
                    };
                    o.whole = own[0].whole && own[1].whole;
                    Ok(())
                })();
                sift_r3_th_list_free_deep(tlist.cast());
                body?;
            }
            Ok(())
        })();
        sift_r3_th_close_rel_share(orig.cast());
        res?;
        *ok_out = true;
        Ok(())
    }
}

/// # Safety
/// `heap`, `index`, `out`, `err` valid.
pub unsafe fn sift_rs_col_swap_origin(
    heap: *mut HostRel,
    index: *mut HostRel,
    triggered: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let mut origin = ric_origin_oid(index);
                if origin == INVALID_OID {
                    sift_r3_th_repack_origin_oid(index, &mut origin);
                }
                let orig = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_th_open_copy_origin(heap, index, origin, output, eb)
                })?;
                if orig.is_null() {
                    *out = INVALID_OID;
                    return Ok(());
                }
                let ok = if triggered {
                    heard_whole(heap, orig)
                } else {
                    Ok(true)
                };
                sift_r3_th_close_rel_share(orig.cast());
                *out = if ok? { origin } else { INVALID_OID };
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
