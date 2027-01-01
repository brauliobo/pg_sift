use crate::c::sift_host_free;
use crate::{
    track::hear::ACCESS_EXCLUSIVE_LOCK, track::hear::CSiftSwapOrigin, track::hear::HEAR_EVENT_0,
    track::hear::HEAR_EVENT_1, track::hear::HEAR_SWAP_REGISTERED, track::hear::HEAR_SWAPS, track::hear::HearPlan,
    track::hear::HearSwapState, track::hear::REINDEX_PAIRS, track::hear::ReindexPair, track::hear::collect_hear_tables,
    track::hear::heard_whole, track::hear::lock_all_other, track::hear::lock_briefly_impl, track::hear::lock_to_arm,
    track::hear::out_of_service, track::hear::ric_origin_oid, track::hear::sift_r3_th_cci,
    track::hear::sift_r3_th_close_rel_share, track::hear::sift_r3_th_create_trigger,
    track::hear::sift_r3_th_enable_trigger, track::hear::sift_r3_th_is_binary_upgrade,
    track::hear::sift_r3_th_open_copy_origin, track::hear::sift_r3_th_register_swap_xact,
    track::hear::sift_r3_th_repack_origin_oid, track::hear::sift_r3_th_subscribed,
    track::hear::sift_r3_th_swap_pre_commit_one, track::hear::sift_r3_th_track_function,
    track::hear::sift_r3_th_unregister_swap_xact, track::hear::sift_rs_col_hear_find,
    track::hear::sift_rs_col_hear_read, track::hear::th_depend_index, track::hear::th_lock_not_avail,
    track::hear::th_may_make_heap_check, track::hear::th_ric_find_origin, track::hear::track_ctid,
    track::hear::tracks_addresses,
};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::pg::INVALID_OID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
pub fn sift_rs_col_hear_apply(heap: &HostRel, index: &HostRel, plan: &HearPlan) -> Result<bool, SiftError> {
    for relid in plan.make.iter().map(|w| w.relid).chain(plan.enable.iter().map(|t| t.relid)) {
        if !lock_to_arm(heap, relid)? {
            return Ok(false);
        }
    }
    for t in &plan.drop {
        if !lock_briefly_impl(t.relid, ACCESS_EXCLUSIVE_LOCK)? {
            return Ok(false);
        }
    }
    unsafe {
        for w in &plan.make {
            host_result!(sift_r3_th_create_trigger(w.relid, index.as_ptr(), w.events))?;
        }
        for t in &plan.enable {
            let name = CStr::from_bytes_until_nul(&t.name).map_err(|_| SiftError::invariant("invalid trigger name"))?;
            host_result!(sift_r3_th_enable_trigger(heap.as_ptr(), t.relid, name.as_ptr()))?;
        }
    }
    crate::track::hear::drop_triggers_and_cci(index, &plan.drop)?;
    Ok(true)
}
pub fn sift_rs_col_hear_may_make(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<bool, SiftError> {
    Ok(lock_all_other(heap, index)? && unsafe { th_may_make_heap_check(heap, index, concurrent) }?)
}
pub unsafe fn sift_rs_col_hear_remove(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let trigs = sift_rs_col_hear_find(index, false)?;
        for &tp in &trigs {
            let relid = tp.relid;
            if !lock_briefly_impl(relid, ACCESS_EXCLUSIVE_LOCK)? {
                let tname_raw = crate::am::relation_access::sift_r3_lock_rel_name_try(relid).unwrap_or(ptr::null_mut());
                let tname = if tname_raw.is_null() {
                    String::from("(unknown)")
                } else {
                    let s = CStr::from_ptr(tname_raw).to_string_lossy().into_owned();
                    sift_host_free(tname_raw);
                    s
                };
                let iname = index.name();
                let msg = sift_pg_base::cstr::cstring_lossy(format!(
                    "could not lock table \"{tname}\" to remove the track_changes triggers of index \"{iname}\""
                ));
                th_lock_not_avail(
                    &msg,
                    c"A statement holds it, and this one holds the table of the index, which that statement may be waiting for.",
                    c"Run the statement again.",
                )?;
                return Ok(());
            }
        }
        crate::track::hear::drop_triggers_and_cci(index, &trigs)
    }
}
pub unsafe fn sift_rs_col_hear_defer_swap(origin: u32, copy: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let oids: Vec<u32> = sift_rs_col_hear_find(copy, false)?.iter().map(|t| t.oid).collect();
        if oids.is_empty() {
            return Ok(());
        }
        if HEAR_SWAP_REGISTERED.with(|reg| !*reg.borrow()) {
            sift_r3_th_register_swap_xact();
            HEAR_SWAP_REGISTERED.with(|reg| *reg.borrow_mut() = true);
        }
        let copy_oid = copy.oid();
        HEAR_SWAPS.with(|swaps| {
            swaps.borrow_mut().push(HearSwapState { origin, copy: copy_oid, triggers: oids });
        });
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_col_hear_swap_xact(
    is_pre_commit: bool,
    is_abort: bool,
    has_xid: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if is_pre_commit && has_xid {
                sift_r3_th_cci()?;
                let pending = HEAR_SWAPS.with(|s| core::mem::take(&mut *s.borrow_mut()));
                let mut keep = Vec::new();
                for (idx, sw) in pending.iter().enumerate() {
                    let done = match sift_pg_base::guard::host_out(false, |o, eb| {
                        sift_r3_th_swap_pre_commit_one(
                            sw.origin,
                            sw.copy,
                            sw.triggers.as_ptr(),
                            sw.triggers.len() as i32,
                            o,
                            eb,
                        )
                    }) {
                        Ok(d) => d,
                        Err(e) => {
                            keep.extend_from_slice(&pending[idx..]);
                            HEAR_SWAPS.with(|s| *s.borrow_mut() = keep);
                            return Err(e);
                        }
                    };
                    if !done {
                        keep.push(sw.clone());
                    }
                }
                HEAR_SWAPS.with(|s| *s.borrow_mut() = keep);
            }
            let empty = HEAR_SWAPS.with(|s| {
                if is_abort {
                    s.borrow_mut().clear();
                }
                s.borrow().is_empty()
            });
            if (is_abort || empty) && HEAR_SWAP_REGISTERED.with(|reg| *reg.borrow()) {
                sift_r3_th_unregister_swap_xact();
                HEAR_SWAP_REGISTERED.with(|reg| *reg.borrow_mut() = false);
            }
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_col_track_function(missing_ok: bool, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_th_track_function(missing_ok, out, eb)) }
}
pub unsafe fn sift_rs_col_track_deaf(heap: &HostRel, out: *mut *const c_char) -> Result<(), sift_host::SiftError> {
    unsafe {
        let funcoid =
            sift_pg_base::guard::host_out(INVALID_OID, |output, eb| sift_r3_th_track_function(true, output, eb))?;
        if funcoid == INVALID_OID {
            *out = c"the extension is not updated to the release that has sift.col_track_old_rows(): run ALTER EXTENSION pg_sift UPDATE".as_ptr();
            return Ok(());
        }
        let heap_oid = heap.oid();
        let tables = collect_hear_tables(heap_oid, false)?;
        for tbl in tables {
            let sub = sift_pg_base::guard::host_out(false, |output, eb| sift_r3_th_subscribed(tbl, output, eb))?;
            if sub {
                *out = c"the table is the target of a logical replication subscription, or its parent is, and the apply worker fires no statement trigger".as_ptr();
                return Ok(());
            }
        }
        *out = ptr::null();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_track_awaits_update(out: *mut bool) -> Result<(), SiftError> {
    unsafe {
        if !sift_r3_th_is_binary_upgrade() {
            *out = false;
            return Ok(());
        }
        let funcoid =
            sift_pg_base::guard::host_out(INVALID_OID, |output, eb| sift_r3_th_track_function(true, output, eb))?;
        *out = funcoid == INVALID_OID;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_track_legacy_trigger_index(trigger: u32, out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            *out = th_depend_index(trigger, true)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_col_track_trigger_index(trigger: u32, out: *mut u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let mut idx = th_depend_index(trigger, false)?;
            if idx == INVALID_OID {
                idx = th_depend_index(trigger, true)?;
            }
            *out = idx;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_col_ric_clear() {
    REINDEX_PAIRS.with(|p| p.borrow_mut().clear());
}
pub fn sift_rs_col_ric_record(copy: u32, am: u32) -> Result<(), SiftError> {
    let (seen, need_cb) = REINDEX_PAIRS.with(|cell| {
        let v = cell.borrow();
        (v.iter().map(|p| p.origin).collect::<Vec<u32>>(), v.is_empty())
    });
    let origin = unsafe { th_ric_find_origin(copy, am, &seen, need_cb) }?;
    if origin != INVALID_OID {
        REINDEX_PAIRS.with(|cell| cell.borrow_mut().push(ReindexPair { copy, origin }));
    }
    Ok(())
}
pub unsafe extern "C" fn sift_col_ric_origin(index: *mut HostRel) -> u32 {
    ric_origin_oid(unsafe { &*index })
}
pub unsafe fn sift_rs_col_swap_origin_evidence(
    heap: &HostRel,
    index: &HostRel,
    row: bool,
    out: *mut CSiftSwapOrigin,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        let ric = ric_origin_oid(index);
        let origin = if ric != INVALID_OID {
            ric
        } else {
            let mut rep = INVALID_OID;
            sift_r3_th_repack_origin_oid(index, &mut rep);
            rep
        };
        let orig = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_th_open_copy_origin(heap.as_ptr(), index.as_ptr(), origin, output, eb)
        })?;
        if orig.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let in_service = !out_of_service(&*orig.cast::<sift_abi::HostRel>())?;
            let o = &mut *out;
            o.origin = origin;
            o.ric = ric != INVALID_OID;
            o.in_service = in_service;
            if in_service {
                o.tracks_addresses = tracks_addresses(&*orig.cast())?;
                o.ctid = track_ctid(&*orig.cast::<sift_abi::HostRel>())?;
                let trigs = sift_rs_col_hear_find(&*orig.cast(), row)?;
                if let Some(&first) = trigs.first() {
                    o.first_trigger = first.oid;
                }
                let heap_oid = heap.oid();
                o.h = sift_rs_col_hear_read(heap_oid, index, &trigs)?;
                o.per_event_shape = o.h[0].whole && o.h[1].whole;
                for t in &trigs {
                    o.per_event_shape &= t.shape && (t.events == HEAR_EVENT_0 || t.events == HEAR_EVENT_1);
                }
                let own = if o.ctid == row {
                    sift_rs_col_hear_read(heap_oid, &*orig.cast::<sift_abi::HostRel>(), &trigs)?
                } else {
                    let own_trigs = sift_rs_col_hear_find(&*orig.cast(), o.ctid)?;
                    sift_rs_col_hear_read(heap_oid, &*orig.cast(), &own_trigs)?
                };
                o.whole = own[0].whole && own[1].whole;
            }
            Ok(())
        })();
        sift_r3_th_close_rel_share(&*orig.cast::<sift_abi::HostRel>());
        res?;
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_swap_origin(
    heap: &HostRel,
    index: &HostRel,
    triggered: bool,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut origin = ric_origin_oid(index);
            if origin == INVALID_OID {
                sift_r3_th_repack_origin_oid(index, &mut origin);
            }
            let orig = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_th_open_copy_origin(heap.as_ptr(), index.as_ptr(), origin, output, eb)
            })?;
            if orig.is_null() {
                *out = INVALID_OID;
                return Ok(());
            }
            let ok = if triggered { heard_whole(heap, &*orig.cast::<sift_abi::HostRel>()) } else { Ok(true) };
            sift_r3_th_close_rel_share(&*orig.cast::<sift_abi::HostRel>());
            *out = if ok? { origin } else { INVALID_OID };
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
