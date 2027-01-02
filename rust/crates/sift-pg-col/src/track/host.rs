use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, SIFT_FMT_KNOWN, cm_col_ops, cm_peek_format, sift_r3_raise_err_try,
};
use crate::leaves::access;
use crate::pg_rs_call_out;
use crate::track::hear::{
    CHear, CHearPlan, CHearTrig, CHearWant, CSiftSwapOrigin, HearPlan, lock_briefly_impl, sift_rs_col_hear_create,
    sift_rs_col_hear_drop_all, sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_open_heap_briefly,
};
use crate::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_may_make, sift_rs_col_hear_remove, sift_rs_col_ric_record,
    sift_rs_col_swap_origin, sift_rs_col_swap_origin_evidence, sift_rs_col_track_awaits_update, sift_rs_col_track_deaf,
    sift_rs_col_track_trigger_index,
};
use core::ffi::CStr;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::table_open;
use sift_pg_sys::pg::pfree;
pub fn th_tracks_addresses(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let ops = cm_col_ops(index)?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).tracks_addresses)
    }
}
pub fn th_track_ctid(index: &HostRel) -> Result<bool, SiftError> {
    {
        let addrs = th_tracks_addresses(index)?;
        let rk = crate::am::relation_access::option_text(index, 21).0.unwrap_or(c"auto");
        Ok(crate::host::agg::sift_rs_col_track_ctid(addrs, rk))
    }
}
pub use crate::ks::sift_ks_advance_command as sift_r3_th_cci;
pub fn th_may_make_heap_check(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<bool, SiftError> {
    unsafe {
        let iinfo = crate::am::relation_access::rel_info(index);
        let hoid = heap.oid();
        if concurrent || iinfo.created_in_xact || access::sift_cm_lock_held(hoid, 6) {
            return Ok(true);
        }
        let (mut cc_i2, mut cc_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(u64::from(hoid), 6, &mut cc_p0, &mut cc_i2))?;
        Ok(cc_i2 == 0)
    }
}
pub fn sift_r3_th_register_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(true) };
}
pub fn sift_r3_th_unregister_swap_xact() {
    unsafe { access::sift_cm_th_register_swap_xact(false) };
}
pub fn th_depend_index(trigger: u32, legacy: bool) -> Result<u32, SiftError> {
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
            for &oid in sift_pg_base::view::slice_i32(arr, n) {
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
            pfree(arr.cast());
        }
        res.map(|()| found)
    }
}
pub fn th_ric_find_origin(copy: u32, am: u32, seen: &[u32], register_cleanup: bool) -> Result<u32, SiftError> {
    unsafe {
        let c_res = host_out(0u64, |out, eb| access::sift_cm_reindex_heap(u64::from(copy), u64::from(am), out, eb))?;
        if c_res == 0 {
            return Ok(0);
        }
        let hrel = guard(|| table_open(c_res as u32, ACCESS_SHARE_LOCK))?;
        let res = crate::common::rel_index_oids(&*hrel);
        table_close(hrel, ACCESS_SHARE_LOCK);
        let oids = res?;
        let mut origin = 0u32;
        let loop_res = (|| -> Result<(), SiftError> {
            for oid in oids {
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
pub fn th_out_of_service(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        if crate::host::agg::sift_index_quarantined(rel.as_ptr()) {
            return Ok(true);
        }
        let (status, _, _) = cm_peek_format(rel)?;
        Ok(status != SIFT_FMT_KNOWN as u64)
    }
}
pub fn th_lock_not_avail(msg: &CStr, detail: &CStr, hint: &CStr) -> Result<(), SiftError> {
    unsafe { host_result!(sift_r3_raise_err_try(4, msg.as_ptr(), detail.as_ptr(), hint.as_ptr())) }
}
pub extern "C" fn sift_col_hear_find(index: Option<&HostRel>, row: bool) -> *mut PgList {
    let Some(index) = index else { return ptr::null_mut() };
    let raw = index.as_ptr();
    unsafe { pg_rs_call_out(raw, ptr::null_mut(), |out, eb| sift_r3_th_find_trigs(raw, row, out, eb)) }
}
pub extern "C" fn sift_col_hear_read(
    heapoid: u32,
    index: Option<&HostRel>,
    trigs: Option<&PgList>,
    h: Option<&mut [CHear; 2]>,
) {
    let (Some(index), Some(h)) = (index, h) else { return };
    let trigs = trigs.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        pg_result(index.as_ptr(), || {
            let values: Vec<_> = sift_pg_base::pg::list_iter::<CHearTrig>(trigs).map(|t| *t).collect();
            *h = sift_rs_col_hear_read(heapoid, index, &values)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_hear_lock_briefly(relid: u32, mode: c_int) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = lock_briefly_impl(relid, mode)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_open_heap_briefly(
    index: *mut HostRel,
    mode: c_int,
    what: *const c_char,
) -> *mut HostRel {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            *out =
                sift_rs_col_open_heap_briefly(&*index, mode, if what.is_null() { c"" } else { CStr::from_ptr(what) })?
                    .into_raw();
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_hear_create(heap: Option<&HostRel>, index: Option<&HostRel>) {
    let (Some(heap), Some(index)) = (heap, index) else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(index.as_ptr(), || sift_rs_col_hear_create(heap, index)) };
}
pub extern "C" fn sift_col_hear_drop_all(index: Option<&HostRel>) {
    let Some(index) = index else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(index.as_ptr(), || sift_rs_col_hear_drop_all(index)) };
}
pub extern "C" fn sift_col_hear_plan(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    trigs: Option<&sift_abi::PgList>,
) -> CHearPlan {
    let (Some(heap), Some(index)) = (heap, index) else { return CHearPlan::default() };
    let trigs = trigs.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        pg_result_out(index.as_ptr(), CHearPlan::default(), |out| {
            let values: Vec<_> = sift_pg_base::pg::list_iter::<CHearTrig>(trigs).map(|t| *t).collect();
            let plan = sift_rs_col_hear_plan(heap, index, &values)?;
            out.bad = plan.bad;
            for w in plan.make {
                let p = crate::common::palloc_array::<CHearWant>(1, false)?;
                p.write(w);
                host_result!(sift_r3_th_list_append_ptr(out.make, p.cast(), false, &mut out.make))?;
            }
            for (list, items) in [(&mut out.enable, plan.enable), (&mut out.drop, plan.drop)] {
                for t in items {
                    let item = crate::common::palloc_array::<CHearTrig>(1, false)?;
                    item.write(t);
                    host_result!(sift_r3_th_list_append_ptr(*list, item.cast(), false, list))?;
                }
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_hear_apply(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    plan: Option<&CHearPlan>,
) -> bool {
    let (Some(heap), Some(index), Some(p)) = (heap, index, plan) else { return false };
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            let actions = HearPlan {
                make: sift_pg_base::pg::list_iter::<CHearWant>(p.make).map(|w| *w).collect(),
                enable: sift_pg_base::pg::list_iter::<CHearTrig>(p.enable).map(|t| *t).collect(),
                drop: sift_pg_base::pg::list_iter::<CHearTrig>(p.drop).map(|t| *t).collect(),
                bad: p.bad,
            };
            *out = sift_rs_col_hear_apply(heap, index, &actions)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_hear_may_make(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    concurrent: bool,
) -> bool {
    let (Some(heap), Some(index)) = (heap, index) else { return false };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), false, |out| {
            *out = sift_rs_col_hear_may_make(heap, index, concurrent)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_hear_remove(index: Option<&HostRel>) {
    let Some(index) = index else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(index.as_ptr(), || sift_rs_col_hear_remove(index)) };
}
pub extern "C" fn sift_col_track_deaf(heap: Option<&HostRel>) -> *const c_char {
    let Some(heap) = heap else { return ptr::null() };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap.as_ptr(), ptr::null(), |out| {
            *out = sift_rs_col_track_deaf(heap)?.map_or(ptr::null(), CStr::as_ptr);
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_track_trigger_index(trigger: u32) -> u32 {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_rs_col_track_trigger_index(trigger)?;
            Ok(())
        })
    }
}
pub fn sift_col_ric_record(copy: u32, am: u32) {
    unsafe { pg_global::result(|| sift_rs_col_ric_record(copy, am)) };
}
pub extern "C" fn sift_col_swap_origin_evidence(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    row: bool,
    ev: Option<&mut CSiftSwapOrigin>,
) -> bool {
    let (Some(heap), Some(index), Some(ev)) = (heap, index, ev) else { return false };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), false, |out| {
            let origin = sift_rs_col_swap_origin_evidence(heap, index, row)?;
            *out = origin.is_some();
            *ev = origin.unwrap_or_default();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_track_awaits_update() -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_col_track_awaits_update()?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_swap_origin(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    triggered: bool,
) -> u32 {
    let (Some(heap), Some(index)) = (heap, index) else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0, |out| {
            *out = sift_rs_col_swap_origin(heap, index, triggered)?;
            Ok(())
        })
    }
}
#[inline]
pub fn sift_r3_th_usleep(usec: i64) {
    unsafe { sift_pg_base::pg::externs::pg_usleep(usec as core::ffi::c_long) }
}
sift_pg_base::pg_status! {
    pub fn sift_r3_th_drop_trigger(index: *mut HostRel, trig_oid: u32);
    pub fn sift_r3_th_lock_to_arm_heap(heap: *mut HostRel, relid: u32);
}
use sift_pg_sys::pg::IsBinaryUpgrade;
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
