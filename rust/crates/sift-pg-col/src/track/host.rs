//! Host bridge and C-caller trampolines for col change-tracking triggers and swap
//! (replaces `src/host_pg/col_track.c`).

use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};

use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, cm_col_ops, cm_peek_format, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_rel_close, sift_cpg_rel_name, sift_cpg_table_open,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_rel_name_try, sift_r3_raise_err_try,
};

use crate::track::hear::{
    CHear, CHearPlan, CHearTrig, CHearWant, CSiftSwapOrigin, sift_rs_col_hear_create,
    sift_rs_col_hear_drop_all, sift_rs_col_hear_find, sift_rs_col_hear_lock_briefly,
    sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_open_heap_briefly,
};
use crate::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make,
    sift_rs_col_hear_remove, sift_rs_col_ric_record, sift_rs_col_swap_origin,
    sift_rs_col_swap_origin_evidence, sift_rs_col_track_awaits_update, sift_rs_col_track_deaf,
    sift_rs_col_track_trigger_index,
};
use crate::{pg_rs_call, pg_rs_call_out};

// ---- Host wrappers for track_hear.rs & track_swap.rs ----

pub unsafe fn sift_r3_th_direct_parents(
    relid: u32,
    out_oids: &mut *mut u32,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *out_oids = ptr::null_mut();
    *out_n = 0;
    let mut c_i0: i64 = 0;
    let mut c_p0 = ptr::null_mut();
    let st =
        unsafe { access::sift_cm_th_direct_parents(u64::from(relid), &mut c_p0, &mut c_i0, err) };
    if st == SiftStatus::Ok {
        (*out_oids, *out_n) = (c_p0.cast(), c_i0 as c_int);
    }
    st
}

unsafe fn th_list_to_ptr_array(
    list: *const c_void,
    out_ptrs: *mut *mut *mut c_void,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ptrs = ptr::null_mut();
        *out_n = 0;
    }
    let mut c_i0: i64 = 0;
    let mut c_p1 = ptr::null_mut();
    let st =
        unsafe { access::sift_cm_th_list_to_ptr_array(list.cast_mut(), &mut c_p1, &mut c_i0, err) };
    if st == SiftStatus::Ok {
        unsafe { (*out_ptrs, *out_n) = (c_p1.cast(), c_i0 as c_int) };
    }
    st
}

pub unsafe extern "C" fn sift_r3_th_list_to_trigs(
    list: *const c_void,
    out_ptrs: *mut *mut *mut CHearTrig,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { th_list_to_ptr_array(list, out_ptrs.cast(), &mut *(out_n), err) }
}

pub unsafe extern "C" fn sift_r3_th_list_to_wants(
    list: *const c_void,
    out_ptrs: *mut *mut *mut CHearWant,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { th_list_to_ptr_array(list, out_ptrs.cast(), &mut *(out_n), err) }
}

pub unsafe fn sift_r3_th_alloc_want(
    relid: u32,
    events: c_int,
    out_want: *mut *mut CHearWant,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_want = ptr::null_mut();
        let mut p = ptr::null_mut();
        let st = sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            core::mem::size_of::<CHearWant>(),
            false,
            &mut p,
            err,
        );
        if st == SiftStatus::Ok {
            *p.cast::<CHearWant>() = CHearWant { relid, events };
            *out_want = p.cast();
        }
        st
    }
}

pub unsafe fn sift_r3_th_tracks_addresses(
    index: *mut HostRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *out = false;
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };

    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    *out = format_flags.tracks_addresses;
    SiftStatus::Ok
}

pub unsafe fn sift_r3_th_track_ctid(
    index: *mut HostRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };

    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    let (rk_p, _) = unsafe { crate::am::relation_access::cm_opt_str_raw(index, 21) };
    let rk = if rk_p.is_null() {
        c"auto".as_ptr()
    } else {
        rk_p
    };
    unsafe { *out = crate::host::agg::sift_rs_col_track_ctid(format_flags.tracks_addresses, rk) };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_th_cond_lock_rel(
    relid: u32,
    mode: c_int,
    got_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_conditional_oid_try(relid, mode, got_out, err) }
}

pub unsafe fn sift_r3_th_table_open_nolock(
    relid: u32,
    out_rel: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_open(relid, NO_LOCK, out_rel, err) }
}

pub unsafe fn sift_r3_th_cci(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::ks_host::sift_ks_advance_command(err) }
}

pub unsafe fn sift_r3_th_may_make_heap_check(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let iinfo = unsafe { crate::am::relation_access::cm_rel_info(index) };
    let hoid = unsafe { crate::am::relation_access::sift_cpg_rel_oid(heap) };

    // ShareRowExclusiveLock
    let lq_b2 = unsafe { access::sift_cm_lock_held(hoid, 6) };
    if concurrent || iinfo.created_in_xact || lq_b2 {
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let mut cc_i2: i64 = 0;
    let mut cc_p0 = ptr::null_mut();
    // ShareRowExclusiveLock
    let st =
        unsafe { access::sift_cm_lock_conflicts(u64::from(hoid), 6, &mut cc_p0, &mut cc_i2, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = cc_i2 == 0 };
    }
    st
}

pub unsafe fn sift_r3_th_get_rel_name(
    relid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_rel_name_try(relid, out, err) }
}

pub unsafe fn sift_r3_th_register_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(true) };
}

pub unsafe fn sift_r3_th_unregister_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(false) };
}

pub unsafe fn sift_r3_th_depend_index(
    trigger: u32,
    legacy: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out = 0;
        let mut arr = ptr::null_mut();
        let mut n = 0;
        crate::try_status!(crate::ks_host::sift_ks_scan_dependencies(
            2620,
            trigger,
            !legacy,
            if legacy { b'a' } else { b'n' },
            !legacy,
            legacy,
            &mut arr,
            &mut n,
            err,
        ));
        for &oid in sift_pg_base::guard::opt_slice(arr, n as usize) {
            let mut qk = crate::ks_host::KsRelation::default();
            crate::try_status!(crate::ks_host::sift_ks_relation(oid, &mut qk, err));
            if qk.found && qk.kind == b'i' {
                *out = oid;
                break;
            }
        }
        if !arr.is_null() {
            crate::am::relation_access::sift_cpg_pfree(arr.cast());
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_th_ric_find_origin(
    copy: u32,
    am: u32,
    seen: *const u32,
    nseen: c_int,
    origin_out: &mut u32,
    register_cleanup: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *origin_out = 0;
        let mut c_res: u64 = 0;
        let st = access::sift_cm_reindex_heap(u64::from(copy), u64::from(am), &mut c_res, err);
        if st != SiftStatus::Ok || c_res == 0 {
            return st;
        }
        let heap_oid = c_res as u32;
        let mut hrel = ptr::null_mut();
        let st = sift_cpg_table_open(heap_oid, ACCESS_SHARE_LOCK, &mut hrel, err);
        sift_pg_base::try_status!(st);
        let res = crate::common::rel_index_oids(hrel, err);
        crate::am::relation_access::sift_cpg_table_close(hrel, ACCESS_SHARE_LOCK);
        let (oids, n) = match res {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut origin = 0u32;
        let seen_slice = if !seen.is_null() && nseen > 0 {
            core::slice::from_raw_parts(seen, nseen as usize)
        } else {
            &[]
        };
        let mut run_st = SiftStatus::Ok;
        for &oid in sift_pg_base::guard::opt_slice(oids, n) {
            if oid == copy || seen_slice.contains(&oid) {
                continue;
            }
            let mut qk = crate::ks_host::KsRelation::default();
            crate::try_status!(crate::ks_host::sift_ks_relation(oid, &mut qk, err));
            if !qk.found || qk.am != am {
                continue;
            }
            if !access::sift_cm_writer_lock(u64::from(oid)) {
                continue;
            }
            if origin != 0 {
                run_st = sift_r3_raise_err_try(
                    0,
                    c"concurrent reindex copy has multiple sources".as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    err,
                );
                break;
            }
            origin = oid;
        }
        if !oids.is_null() {
            crate::am::relation_access::sift_cpg_pfree(oids.cast());
        }
        sift_pg_base::try_status!(run_st);
        if origin == 0 {
            return sift_r3_raise_err_try(
                0,
                c"concurrent reindex copy has no source".as_ptr(),
                ptr::null(),
                ptr::null(),
                err,
            );
        }
        if register_cleanup {
            crate::try_status!(access::sift_cm_register_reset(err));
        }
        *origin_out = origin;
        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_th_repack_origin_oid(index: *mut HostRel, out: *mut u32) {
    let nm = unsafe { sift_cpg_rel_name(index) };
    unsafe { *out = crate::host::table::sift_col_repack_index_oid(nm) };
}

pub unsafe fn sift_r3_th_close_rel_share(rel: *mut HostRel) {
    unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
}

pub unsafe fn sift_r3_th_out_of_service(
    rel: *mut HostRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { crate::host::agg::sift_index_quarantined(rel) } {
        *out = true;
        return SiftStatus::Ok;
    }
    match unsafe { cm_peek_format(rel, err) } {
        Ok((status, _, _)) => {
            *out = status != SIFT_FMT_KNOWN as u64;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub unsafe fn sift_r3_th_lock_not_avail(
    msg: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_raise_err_try(4, msg, detail, hint, err) }
}

// ---- Public C-caller trampolines (previously in col_track.c) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_find(index: *mut HostRel, row: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_hear_find(index, row, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_read(
    heapoid: u32,
    index: *mut HostRel,
    trigs: *const c_void,
    h: *mut CHear,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_col_hear_read(heapoid, index, trigs, h, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_lock_briefly(relid: u32, mode: c_int) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_col_hear_lock_briefly(relid, mode, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_heap_briefly(
    index: *mut HostRel,
    mode: c_int,
    what: *const c_char,
) -> *mut HostRel {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_col_open_heap_briefly(index, mode, what, out)
        })
    }
}
pub unsafe extern "C" fn sift_col_hear_create(heap: *mut HostRel, index: *mut HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_col_hear_create(heap, index)) };
}
pub unsafe extern "C" fn sift_col_hear_drop_all(index: *mut HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_col_hear_drop_all(index)) };
}
pub unsafe extern "C" fn sift_col_hear_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    trigs: *const c_void,
) -> CHearPlan {
    let init = unsafe { core::mem::MaybeUninit::<CHearPlan>::zeroed().assume_init() };
    unsafe {
        pg_rs_call_out(index, init, |out, eb| {
            sift_rs_col_hear_plan(heap, index, trigs, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_hear_apply(
    heap: *mut HostRel,
    index: *mut HostRel,
    plan: *const CHearPlan,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_hear_apply(heap, index, plan, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_hear_may_make(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            sift_rs_col_hear_may_make(heap, index, concurrent, out)
        })
    }
}
pub unsafe extern "C" fn sift_col_hear_remove(index: *mut HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_col_hear_remove(index)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_defer_swap(origin: u32, copy: *mut c_void) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(copy.cast(), || {
            sift_rs_col_hear_defer_swap(origin, copy)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_deaf(heap: *mut HostRel) -> *const c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap, ptr::null(), |out| {
            sift_rs_col_track_deaf(heap, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_trigger_index(trigger: u32) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_track_trigger_index(trigger, out, eb)
        })
    }
}
pub unsafe fn sift_col_ric_record(copy: u32, am: u32) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_col_ric_record(copy, am)) };
}
pub unsafe extern "C" fn sift_col_swap_origin_evidence(
    heap: *mut HostRel,
    index: *mut HostRel,
    row: bool,
    ev: *mut CSiftSwapOrigin,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            sift_rs_col_swap_origin_evidence(heap, index, row, ev, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_awaits_update() -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_col_track_awaits_update(out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_swap_origin(
    heap: *mut HostRel,
    index: *mut HostRel,
    triggered: bool,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_col_swap_origin(heap, index, triggered, out, eb)
        })
    }
}

unsafe extern "C" {
    pub fn sift_r3_th_list_free_deep(list: *mut PgList);
    pub fn sift_r3_th_usleep(usec: i64);
    pub fn sift_r3_th_drop_trigger(
        index: *mut HostRel,
        trig_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_lock_to_arm_heap(
        heap: *mut HostRel,
        relid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_r3_th_oid_list_make(
        oids: *const u32,
        n: c_int,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_list_append_ptr(
        list: *mut PgList,
        p: *mut c_void,
        unique: bool,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_find_trigs(
        index: *mut HostRel,
        row: bool,
        out_list: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_create_trigger(
        relid: u32,
        index: *mut HostRel,
        events: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_enable_trigger(
        heap: *mut HostRel,
        relid: u32,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_swap_pre_commit_one(
        origin: u32,
        copy: u32,
        triggers: *const u32,
        ntriggers: c_int,
        done_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_track_function(
        missing_ok: bool,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_th_subscribed(relid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_th_is_binary_upgrade() -> bool;
    pub fn sift_r3_th_open_copy_origin(
        heap: *mut HostRel,
        index: *mut HostRel,
        origin: u32,
        orig_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl8C([*const core::ffi::c_void; 7]);
unsafe impl Sync for SiftFnTbl8C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_8_host: SiftFnTbl8C = SiftFnTbl8C([
    sift_col_hear_create as *const core::ffi::c_void,
    sift_col_hear_drop_all as *const core::ffi::c_void,
    sift_col_hear_plan as *const core::ffi::c_void,
    sift_col_hear_apply as *const core::ffi::c_void,
    sift_col_hear_may_make as *const core::ffi::c_void,
    sift_col_hear_remove as *const core::ffi::c_void,
    sift_col_swap_origin_evidence as *const core::ffi::c_void,
]);
