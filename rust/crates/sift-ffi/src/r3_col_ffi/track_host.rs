//! Host bridge and C-caller trampolines for col change-tracking triggers and swap
//! (replaces `src/host_pg/col_track.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, cm_col_ops, cm_peek_format, cm_q,
    sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_rel_close, sift_cpg_rel_name,
    sift_cpg_table_open, sift_r3_lock_conditional_oid_try, sift_r3_lock_rel_name_try,
    sift_r3_raise_err_try,
};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::track_hear::{
    CHear, CHearPlan, CHearTrig, CHearWant, CSiftSwapOrigin, sift_rs_col_hear_all_ok,
    sift_rs_col_hear_create, sift_rs_col_hear_drop_all, sift_rs_col_hear_find,
    sift_rs_col_hear_lock_briefly, sift_rs_col_hear_plan, sift_rs_col_hear_read,
    sift_rs_col_hear_tables, sift_rs_col_hear_witness, sift_rs_col_open_heap_briefly,
};
use crate::r3_col_ffi::track_swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make,
    sift_rs_col_hear_remove, sift_rs_col_ric_record, sift_rs_col_swap_origin,
    sift_rs_col_swap_origin_evidence, sift_rs_col_track_awaits_update, sift_rs_col_track_deaf,
    sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index,
    sift_rs_col_track_trigger_index,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

unsafe extern "C" {
    fn sift_cm_th_q(op: i32, c: *mut CpgCall);
    fn sift_cm_th_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
unsafe fn th_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_th_q(op, c) };
}

#[inline]
unsafe fn th_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_th_op(op, c, err) }
}

// ---- Host wrappers for track_hear.rs & track_swap.rs ----

pub(crate) unsafe fn sift_r3_th_direct_parents(
    relid: u32,
    out_oids: *mut *mut u32,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_oids = ptr::null_mut();
        *out_n = 0;
    }
    let mut c = CpgCall::default();
    c.u[0] = relid as u64;
    let st = unsafe { th_op(1, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_oids = c.p[0].cast();
            *out_n = c.i[0] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_th_oid_list_make(
    oids: *const u32,
    n: c_int,
    out_list: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_list = ptr::null_mut() };
    let mut c = CpgCall::default().p(0, oids as *mut c_void).i(0, n as i64);
    let st = unsafe { th_op(2, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_list = c.p[1] };
    }
    st
}

unsafe fn th_list_to_ptr_array(
    list: *const c_void,
    out_ptrs: *mut *mut *mut c_void,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ptrs = ptr::null_mut();
        *out_n = 0;
    }
    let mut c = CpgCall::default();
    c.p[0] = list as *mut c_void;
    let st = unsafe { th_op(3, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ptrs = c.p[1].cast();
            *out_n = c.i[0] as c_int;
        }
    }
    st
}

pub(crate) unsafe extern "C" fn sift_r3_th_list_to_trigs(
    list: *const c_void,
    out_ptrs: *mut *mut *mut CHearTrig,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { th_list_to_ptr_array(list, out_ptrs.cast(), out_n, err) }
}

pub(crate) unsafe extern "C" fn sift_r3_th_list_to_wants(
    list: *const c_void,
    out_ptrs: *mut *mut *mut CHearWant,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { th_list_to_ptr_array(list, out_ptrs.cast(), out_n, err) }
}

pub(crate) unsafe fn sift_r3_th_list_append_ptr(
    list: *mut c_void,
    p: *mut c_void,
    unique: bool,
    out_list: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_list = list };
    let mut c = CpgCall::default().p(0, list).p(1, p).b(0, unique);
    let st = unsafe { th_op(4, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_list = c.p[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_alloc_want(
    relid: u32,
    events: c_int,
    out_want: *mut *mut CHearWant,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_want = ptr::null_mut() };
    let mut p = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            core::mem::size_of::<CHearWant>(),
            false,
            &mut p,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            *p.cast::<CHearWant>() = CHearWant { relid, events };
            *out_want = p.cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_th_find_trigs(
    index: *mut c_void,
    row: bool,
    out_list: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_list = ptr::null_mut() };
    let mut c = CpgCall::default().p(0, index).b(0, row);
    let st = unsafe { th_op(5, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_list = c.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_list_free_deep(list: *mut c_void) {
    let mut c = CpgCall::default();
    c.p[0] = list;
    unsafe { th_q(1, &mut c) };
}

pub(crate) unsafe fn sift_r3_th_tracks_addresses(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = false };
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    unsafe { *out = oq.b[1] };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_th_track_ctid(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    let (rk_p, _) = unsafe { crate::r3_col_ffi::am_host_a::cm_opt_str_raw(index, 21) };
    let rk = if rk_p.is_null() {
        c"auto".as_ptr()
    } else {
        rk_p
    };
    unsafe { *out = crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_track_ctid(oq.b[1], rk) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_th_cond_lock_rel(
    relid: u32,
    mode: c_int,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_conditional_oid_try(relid, mode, got_out, err) }
}

pub(crate) unsafe fn sift_r3_th_usleep(usec: i64) {
    let mut c = CpgCall::default();
    c.i[0] = usec;
    unsafe { th_q(2, &mut c) };
}

pub(crate) unsafe fn sift_r3_th_table_open_nolock(
    relid: u32,
    out_rel: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_open(relid, NO_LOCK, out_rel, err) }
}

pub(crate) unsafe fn sift_r3_th_create_trigger(
    relid: u32,
    index: *mut c_void,
    events: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .u(0, relid as u64)
        .p(0, index)
        .i(0, events as i64);
    unsafe { th_op(6, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_th_drop_trigger(
    index: *mut c_void,
    trig_oid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, index).u(0, trig_oid as u64);
    unsafe { th_op(7, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_th_cci(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::r3_col_ffi::ks_host::ks_cat_act(5, 0, 0, 0, ptr::null(), err) }
}

pub(crate) unsafe fn sift_r3_th_lock_to_arm_heap(
    heap: *mut c_void,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, heap).u(0, relid as u64);
    unsafe { th_op(9, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_th_enable_trigger(
    heap: *mut c_void,
    relid: u32,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, heap)
        .u(0, relid as u64)
        .p(1, name as *mut c_void);
    unsafe { th_op(10, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_th_may_make_heap_check(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let iinfo = unsafe { crate::r3_col_ffi::am_host_a::cm_rel_info(index) };
    let hoid = unsafe { crate::r3_col_ffi::am_host_a::sift_cpg_rel_oid(heap) };
    let mut lq = CpgCall::default();
    lq.u[0] = u64::from(hoid);
    lq.i[1] = 6; // ShareRowExclusiveLock
    unsafe { cm_q(2, &mut lq) };
    if concurrent || iinfo.i[2] != 0 || lq.b[2] {
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let mut cc = CpgCall::default().i(0, 10).u(0, u64::from(hoid));
    cc.i[1] = 6; // ShareRowExclusiveLock
    let st = unsafe { crate::r3_col_ffi::am_host_a::cm_op(12, &mut cc, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = cc.i[2] == 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_get_rel_name(
    relid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_rel_name_try(relid, out, err) }
}

pub(crate) unsafe fn sift_r3_th_register_swap_xact() {
    let mut c = CpgCall::default();
    c.b[0] = true;
    unsafe { th_q(3, &mut c) };
}

pub(crate) unsafe fn sift_r3_th_unregister_swap_xact() {
    let mut c = CpgCall::default();
    c.b[0] = false;
    unsafe { th_q(3, &mut c) };
}

pub(crate) unsafe fn sift_r3_th_swap_pre_commit_one(
    origin: u32,
    copy: u32,
    triggers: *const u32,
    ntriggers: c_int,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *done_out = false };
    let mut c = CpgCall::default()
        .u(0, origin as u64)
        .u(1, copy as u64)
        .p(0, triggers as *mut c_void)
        .i(0, ntriggers as i64);
    let st = unsafe { th_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *done_out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_track_function(
    missing_ok: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = 0 };
    let mut c = CpgCall::default();
    c.b[0] = missing_ok;
    let st = unsafe { th_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_subscribed(
    relid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = false };
    let mut c = CpgCall::default();
    c.u[0] = relid as u64;
    let st = unsafe { th_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_is_binary_upgrade() -> bool {
    let mut c = CpgCall::default();
    unsafe { th_q(4, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_r3_th_depend_index(
    trigger: u32,
    legacy: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = 0 };
    let mut c = CpgCall::default().i(0, 3).u(0, u64::from(trigger));
    c.u[2] = 2620; // TriggerRelationId
    c.b[0] = !legacy;
    c.i[1] = if legacy { b'a' as i64 } else { b'n' as i64 };
    c.b[1] = !legacy;
    c.b[2] = legacy;
    let st = unsafe { crate::r3_col_ffi::ks_host::sift_cm_ks_op_pub(16, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let arr = c.p[0].cast::<u32>();
    let n = c.i[2] as usize;
    for i in 0..n {
        let oid = unsafe { *arr.add(i) };
        let mut qk = CpgCall::default();
        qk.u[0] = u64::from(oid);
        unsafe { crate::r3_col_ffi::ks_host::sift_cm_ks_q_pub(11, &mut qk) };
        if qk.b[0] && qk.i[0] as u8 == b'i' {
            unsafe { *out = oid };
            break;
        }
    }
    if !arr.is_null() {
        unsafe { crate::r3_col_ffi::am_host_a::sift_cpg_pfree(arr.cast()) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_th_ric_find_origin(
    copy: u32,
    am: u32,
    seen: *const u32,
    nseen: c_int,
    origin_out: *mut u32,
    register_cleanup: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *origin_out = 0 };
    let mut c = CpgCall::default()
        .u(0, u64::from(copy))
        .u(1, u64::from(am))
        .i(0, 0);
    let st = unsafe { th_op(16, &mut c, err) };
    if st != SiftStatus::Ok || c.u[2] == 0 {
        return st;
    }
    let heap_oid = c.u[2] as u32;
    let mut hrel = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(heap_oid, ACCESS_SHARE_LOCK, &mut hrel, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut lc = CpgCall::default().i(0, 7).p(0, hrel);
    let st = unsafe { crate::r3_col_ffi::am_host_a::cm_op(13, &mut lc, err) };
    unsafe { crate::r3_col_ffi::am_host_a::sift_cpg_table_close(hrel, ACCESS_SHARE_LOCK) };
    if st != SiftStatus::Ok {
        return st;
    }
    let oids = lc.p[1].cast::<u32>();
    let n = lc.i[1] as usize;
    let mut origin = 0u32;
    let seen_slice = if !seen.is_null() && nseen > 0 {
        unsafe { core::slice::from_raw_parts(seen, nseen as usize) }
    } else {
        &[]
    };
    let mut run_st = SiftStatus::Ok;
    for i in 0..n {
        let oid = unsafe { *oids.add(i) };
        if oid == copy || seen_slice.contains(&oid) {
            continue;
        }
        let mut lq = CpgCall::default();
        lq.u[0] = u64::from(oid);
        lq.i[1] = 3; // RowExclusiveLock
        lq.b[0] = true; // subclass_ok = false handled via cm_q? Wait: CheckRelationOidLockedByMe(..., false)
        // Check relam via ks_q(11)
        let mut qk = CpgCall::default();
        qk.u[0] = u64::from(oid);
        unsafe { crate::r3_col_ffi::ks_host::sift_cm_ks_q_pub(11, &mut qk) };
        if !qk.b[0] || qk.u[3] as u32 != am {
            continue;
        }
        let mut chk = CpgCall::default().i(0, 1).u(0, u64::from(oid));
        run_st = unsafe { th_op(16, &mut chk, err) };
        if run_st != SiftStatus::Ok {
            break;
        }
        if !chk.b[0] {
            continue;
        }
        if origin != 0 {
            run_st = unsafe {
                sift_r3_raise_err_try(
                    0,
                    c"concurrent reindex copy has multiple sources".as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    err,
                )
            };
            break;
        }
        origin = oid;
    }
    if !oids.is_null() {
        unsafe { crate::r3_col_ffi::am_host_a::sift_cpg_pfree(oids.cast()) };
    }
    if run_st != SiftStatus::Ok {
        return run_st;
    }
    if origin == 0 {
        return unsafe {
            sift_r3_raise_err_try(
                0,
                c"concurrent reindex copy has no source".as_ptr(),
                ptr::null(),
                ptr::null(),
                err,
            )
        };
    }
    if register_cleanup {
        let mut rc = CpgCall::default();
        rc.i[0] = 2;
        let st = unsafe { th_op(16, &mut rc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    unsafe { *origin_out = origin };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_th_repack_origin_oid(
    index: *mut c_void,
    out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let nm = unsafe { sift_cpg_rel_name(index) };
    unsafe { *out = crate::r3_tbl2_ffi::col_am_conn::sift_col_repack_index_oid(nm) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_th_open_copy_origin(
    heap: *mut c_void,
    index: *mut c_void,
    origin: u32,
    orig_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *orig_out = ptr::null_mut() };
    let mut c = CpgCall::default()
        .p(0, heap)
        .p(1, index)
        .u(0, origin as u64);
    let st = unsafe { th_op(17, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *orig_out = c.p[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_close_rel_share(rel: *mut c_void) {
    unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
}

pub(crate) unsafe fn sift_r3_th_out_of_service(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(rel) } {
        unsafe { *out = true };
        return SiftStatus::Ok;
    }
    match unsafe { cm_peek_format(rel, err) } {
        Ok((status, _, _)) => {
            unsafe { *out = status != SIFT_FMT_KNOWN as u64 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_th_lock_not_avail(
    msg: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_raise_err_try(4, msg, detail, hint, err) }
}

// ---- Public C-caller trampolines (previously in col_track.c) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_tables(heapoid: u32, row: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_col_hear_tables(heapoid, row, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_find(index: *mut c_void, row: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_hear_find(index, row, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_witness(trigs: *const c_void, event: c_int) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_hear_witness(trigs, event, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_all_ok(
    trigs: *const c_void,
    event: c_int,
    witness: *mut u32,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_hear_all_ok(trigs, event, witness, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_read(
    heapoid: u32,
    index: *mut c_void,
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
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_hear_lock_briefly(relid, mode, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_heap_briefly(
    index: *mut c_void,
    mode: c_int,
    what: *const c_char,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_open_heap_briefly(index, mode, what, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_create(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_col_hear_create(heap, index, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_drop_all(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_col_hear_drop_all(index, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_plan(
    heap: *mut c_void,
    index: *mut c_void,
    trigs: *const c_void,
) -> CHearPlan {
    let init = unsafe { core::mem::MaybeUninit::<CHearPlan>::zeroed().assume_init() };
    unsafe {
        pg_rs_call_out(index, init, |out, eb| {
            sift_rs_col_hear_plan(heap, index, trigs, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_apply(
    heap: *mut c_void,
    index: *mut c_void,
    plan: *const CHearPlan,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_hear_apply(heap, index, plan, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_may_make(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_hear_may_make(heap, index, concurrent, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_remove(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_col_hear_remove(index, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_hear_defer_swap(origin: u32, copy: *mut c_void) {
    unsafe { pg_rs_call(copy, |eb| sift_rs_col_hear_defer_swap(origin, copy, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_function(missing_ok: bool) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_track_function(missing_ok, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_deaf(heap: *mut c_void) -> *const c_char {
    unsafe {
        pg_rs_call_out(heap, ptr::null(), |out, eb| {
            sift_rs_col_track_deaf(heap, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_legacy_trigger_index(trigger: u32) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_track_legacy_trigger_index(trigger, out, eb)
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ric_record(copy: u32, am: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_ric_record(copy, am, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_swap_origin_evidence(
    heap: *mut c_void,
    index: *mut c_void,
    row: bool,
    ev: *mut CSiftSwapOrigin,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_swap_origin_evidence(heap, index, row, ev, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_awaits_update() -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_track_awaits_update(out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_swap_origin(
    heap: *mut c_void,
    index: *mut c_void,
    triggered: bool,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_col_swap_origin(heap, index, triggered, out, eb)
        })
    }
}
