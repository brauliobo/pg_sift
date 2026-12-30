use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, cm_col_ops, cm_peek_format, sift_cpg_rel_close,
    sift_cpg_rel_name, sift_cpg_table_open, sift_r3_raise_err_try,
};
use crate::leaves::access;
use crate::track::hear::{
    CHear, CHearPlan, CHearWant, CSiftSwapOrigin, sift_rs_col_hear_create,
    sift_rs_col_hear_drop_all, sift_rs_col_hear_find, sift_rs_col_hear_lock_briefly,
    sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_open_heap_briefly,
};
use crate::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_may_make, sift_rs_col_hear_remove,
    sift_rs_col_ric_record, sift_rs_col_swap_origin, sift_rs_col_swap_origin_evidence,
    sift_rs_col_track_awaits_update, sift_rs_col_track_deaf, sift_rs_col_track_trigger_index,
};
use crate::{pg_rs_call, pg_rs_call_out};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe fn th_direct_parents(relid: u32) -> Result<(*mut u32, c_int), SiftError> {
    let (mut c_i0, mut c_p0) = (0i64, ptr::null_mut());
    unsafe {
        host_result!(access::sift_cm_th_direct_parents(
            u64::from(relid),
            &mut c_p0,
            &mut c_i0
        ))?;
    }
    Ok((c_p0.cast(), c_i0 as c_int))
}
pub unsafe fn th_list_to_ptr_array<T>(
    list: *const sift_abi::PgList,
) -> Result<(*mut *mut T, c_int), SiftError> {
    let (mut c_i0, mut c_p1) = (0i64, ptr::null_mut());
    unsafe {
        host_result!(access::sift_cm_th_list_to_ptr_array(
            list.cast_mut().cast(),
            &mut c_p1,
            &mut c_i0
        ))?;
    }
    Ok((c_p1.cast(), c_i0 as c_int))
}
pub unsafe fn th_alloc_want(relid: u32, events: c_int) -> Result<*mut CHearWant, SiftError> {
    unsafe {
        let p = crate::pg_prim::palloc_cur_res::<CHearWant>(1, false)?;
        *p = CHearWant { relid, events };
        Ok(p)
    }
}
pub unsafe fn th_tracks_addresses(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let ops = host_out(ptr::null(), |out, eb| match cm_col_ops(index, eb) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        })?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).tracks_addresses)
    }
}
pub unsafe fn th_track_ctid(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let addrs = th_tracks_addresses(index)?;
        let (rk_p, _) = crate::am::relation_access::cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        Ok(crate::host::agg::sift_rs_col_track_ctid(addrs, rk))
    }
}
pub unsafe fn th_table_open_nolock(relid: u32) -> Result<*mut HostRel, SiftError> {
    host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_cpg_table_open(relid, NO_LOCK, out, eb)
    })
}
pub use crate::ks::sift_ks_advance_command as sift_r3_th_cci;
pub unsafe fn th_may_make_heap_check(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let iinfo = crate::am::relation_access::cm_rel_info(index);
        let hoid = crate::am::relation_access::sift_cpg_rel_oid(heap);
        if concurrent || iinfo.created_in_xact || access::sift_cm_lock_held(hoid, 6) {
            return Ok(true);
        }
        let (mut cc_i2, mut cc_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(
            u64::from(hoid),
            6,
            &mut cc_p0,
            &mut cc_i2
        ))?;
        Ok(cc_i2 == 0)
    }
}
pub unsafe fn sift_r3_th_register_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(true) };
}
pub unsafe fn sift_r3_th_unregister_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(false) };
}
pub unsafe fn th_depend_index(trigger: u32, legacy: bool) -> Result<u32, SiftError> {
    unsafe {
        let (mut arr, mut n) = (ptr::null_mut(), 0);
        host_result!(crate::ks::sift_ks_scan_dependencies(
            2620,
            trigger,
            !legacy,
            if legacy { b'a' } else { b'n' },
            !legacy,
            legacy,
            &mut arr,
            &mut n
        ))?;
        let mut found = 0u32;
        let res = (|| -> Result<(), SiftError> {
            for &oid in opt_slice(arr, n.max(0) as usize) {
                let mut qk = crate::ks::KsRelation::default();
                host_result!(crate::ks::sift_ks_relation(oid, &mut qk))?;
                if qk.found && qk.kind == b'i' {
                    found = oid;
                    break;
                }
            }
            Ok(())
        })();
        if !arr.is_null() {
            crate::am::relation_access::sift_cpg_pfree(arr.cast());
        }
        res.map(|()| found)
    }
}
pub unsafe fn th_ric_find_origin(
    copy: u32,
    am: u32,
    seen: &[u32],
    register_cleanup: bool,
) -> Result<u32, SiftError> {
    unsafe {
        let c_res = host_out(0u64, |out, eb| {
            access::sift_cm_reindex_heap(u64::from(copy), u64::from(am), out, eb)
        })?;
        if c_res == 0 {
            return Ok(0);
        }
        let hrel = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_table_open(c_res as u32, ACCESS_SHARE_LOCK, out, eb)
        })?;
        let mut eb = SiftErrBuf::default();
        let res = crate::common::rel_index_oids(hrel, &mut eb);
        crate::am::relation_access::sift_cpg_table_close(hrel, ACCESS_SHARE_LOCK);
        let (oids, n) = res.map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let mut origin = 0u32;
        let loop_res = (|| -> Result<(), SiftError> {
            for &oid in opt_slice(oids, n) {
                if oid == copy || seen.contains(&oid) {
                    continue;
                }
                let mut qk = crate::ks::KsRelation::default();
                host_result!(crate::ks::sift_ks_relation(oid, &mut qk))?;
                if !qk.found || qk.am != am || !access::sift_cm_writer_lock(u64::from(oid)) {
                    continue;
                }
                if origin != 0 {
                    return host_result!(sift_r3_raise_err_try(
                        0,
                        c"concurrent reindex copy has multiple sources".as_ptr(),
                        ptr::null(),
                        ptr::null()
                    ));
                }
                origin = oid;
            }
            Ok(())
        })();
        if !oids.is_null() {
            crate::am::relation_access::sift_cpg_pfree(oids.cast());
        }
        loop_res?;
        if origin == 0 {
            host_result!(sift_r3_raise_err_try(
                0,
                c"concurrent reindex copy has no source".as_ptr(),
                ptr::null(),
                ptr::null()
            ))?;
        }
        if register_cleanup {
            host_result!(access::sift_cm_register_reset())?;
        }
        Ok(origin)
    }
}
pub unsafe fn sift_r3_th_repack_origin_oid(index: *mut HostRel, out: &mut u32) {
    unsafe {
        let nm = sift_cpg_rel_name(index);
        *out = crate::host::table::sift_col_repack_index_oid(nm);
    }
}
pub unsafe fn sift_r3_th_close_rel_share(rel: *mut HostRel) {
    unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
}
pub unsafe fn th_out_of_service(rel: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        if crate::host::agg::sift_index_quarantined(rel) {
            return Ok(true);
        }
        let mut eb = SiftErrBuf::default();
        let (status, _, _) =
            cm_peek_format(rel, &mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))?;
        Ok(status != SIFT_FMT_KNOWN as u64)
    }
}
pub unsafe fn th_lock_not_avail(
    msg: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_r3_raise_err_try(4, msg, detail, hint)) }
}
pub unsafe extern "C" fn sift_col_hear_find(
    index: *mut HostRel,
    row: bool,
) -> *mut sift_abi::PgList {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_hear_find(index, row, core::ptr::from_mut(out).cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_hear_read(
    heapoid: u32,
    index: *mut HostRel,
    trigs: *const sift_abi::PgList,
    h: *mut CHear,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_col_hear_read(heapoid, index, trigs.cast(), h, eb)
        })
    };
}
pub unsafe extern "C" fn sift_col_hear_lock_briefly(relid: u32, mode: c_int) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_col_hear_lock_briefly(relid, mode, out)) }
}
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
    trigs: *const sift_abi::PgList,
) -> CHearPlan {
    unsafe {
        pg_rs_call_out(index, CHearPlan::default(), |out, eb| {
            sift_rs_col_hear_plan(heap, index, trigs.cast(), out, eb)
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
pub unsafe extern "C" fn sift_col_track_deaf(heap: *mut HostRel) -> *const c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap, ptr::null(), |out| {
            sift_rs_col_track_deaf(heap, out)
        })
    }
}
pub unsafe extern "C" fn sift_col_track_trigger_index(trigger: u32) -> u32 {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            sift_rs_col_track_trigger_index(trigger, out, eb)
        })
    }
}
pub unsafe fn sift_col_ric_record(copy: u32, am: u32) {
    unsafe { pg_global::result(|| sift_rs_col_ric_record(copy, am)) };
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
pub unsafe extern "C" fn sift_col_track_awaits_update() -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_col_track_awaits_update(out)) }
}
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
#[inline]
pub unsafe fn sift_r3_th_list_free_deep(list: *mut PgList) {
    unsafe { sift_pg_base::pg::externs::list_free_deep(list.cast()) }
}
#[inline]
pub unsafe fn sift_r3_th_usleep(usec: i64) {
    unsafe { sift_pg_base::pg::externs::pg_usleep(usec as core::ffi::c_long) }
}
sift_pg_base::pg_status! {
    pub fn sift_r3_th_drop_trigger(index: *mut HostRel, trig_oid: u32);
    pub fn sift_r3_th_lock_to_arm_heap(heap: *mut HostRel, relid: u32);
}
unsafe extern "C" {
    static IsBinaryUpgrade: bool;
}
sift_pg_base::pg_plain_fns! {
    pub sift_r3_th_is_binary_upgrade() -> bool => IsBinaryUpgrade;
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_th_oid_list_make(oids: *const u32, n: c_int, out_list: *mut *mut sift_abi::PgList) => {
        *out_list = ptr::null_mut();
        let mut l = ptr::null_mut();
        for k in 0..n.max(0) as usize {
            l = sift_pg_base::pg::server::lappend_oid(l, *oids.add(k));
        }
        *out_list = l;
    };
}
sift_pg_base::pg_status! {
    pub fn sift_r3_th_list_append_ptr(list: *mut PgList, p: *mut u8, unique: bool, out_list: *mut *mut sift_abi::PgList);
    pub fn sift_r3_th_find_trigs(index: *mut HostRel, row: bool, out_list: *mut *mut sift_abi::PgList);
    pub fn sift_r3_th_create_trigger(relid: u32, index: *mut HostRel, events: c_int);
    pub fn sift_r3_th_enable_trigger(heap: *mut HostRel, relid: u32, name: *const c_char);
    pub fn sift_r3_th_swap_pre_commit_one(
        origin: u32,
        copy: u32,
        triggers: *const u32,
        ntriggers: c_int,
        done_out: *mut bool,
    );
    pub fn sift_r3_th_track_function(missing_ok: bool, out: *mut u32);
    pub fn sift_r3_th_subscribed(relid: u32, out: *mut bool);
}
sift_pg_base::pg_status! {
    pub fn sift_r3_th_open_copy_origin(
        heap: *mut HostRel,
        index: *mut HostRel,
        origin: u32,
        orig_out: *mut *mut sift_abi::HostRel,
    );
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_8_host: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    sift_col_hear_create as *const (),
    sift_col_hear_drop_all as *const (),
    sift_col_hear_plan as *const (),
    sift_col_hear_apply as *const (),
    sift_col_hear_may_make as *const (),
    sift_col_hear_remove as *const (),
    sift_col_swap_origin_evidence as *const (),
]);
