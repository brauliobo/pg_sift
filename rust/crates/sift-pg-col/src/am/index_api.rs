use crate::am::relation_access::attribute_info;
use crate::leaves::access;
use crate::leaves::granules;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::am::index_options::{CSiftColIndexMeta, CSiftColRel};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, cm_col_ops, cm_rel_info, sift_cpg_index_close, sift_cpg_index_open,
    sift_cpg_mcxt_create, sift_r3_raise_err_try,
};
use crate::host::table::{
    sift_rs_col_build_rel, sift_rs_col_eq_pred, sift_rs_col_handed_sel, sift_rs_col_key_preds,
    sift_rs_col_key_value, sift_rs_col_oid_format, sift_rs_col_or_consts,
    sift_rs_col_plan_cache_memo, sift_rs_col_plan_end, sift_rs_col_plan_rel, sift_rs_col_rekey,
    sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_jrnl_changed,
    sift_rs_jrnl_covers_rows, sift_rs_jrnl_inserted_rows, sift_rs_jrnl_on, sift_rs_jrnl_take,
    sift_rs_jrnl_unchanged, sift_rs_jrnl_vouches, sift_rs_scope_journal_read_stamp,
};
use crate::host::types::{CColKeys, CSiftConnParent, CSiftConnSpec, CSiftConnSpecs};

use crate::scope::journal::SiftConnStampC;
use crate::{pg_rs_call, pg_rs_call_out};
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValue};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_am_oid() -> u32 {
    let c_res = unsafe { access::sift_cm_am_oid() };
    c_res as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_index(idx: *mut HostRel) -> bool {
    let info = unsafe { cm_rel_info(idx) };
    info.is_col
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_index_oid(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let oc_oc: *mut c_void;
            let mut oc_res = ptr::null_mut();
            let oc_child = oid as u64;
            let st = access::sift_cm_get_relation(oc_child, &mut oc_res, eb);
            if st != SiftStatus::Ok || oc_res.is_null() {
                return st;
            }
            let rinfo = cm_rel_info(oc_res.cast());
            *out = rinfo.am != rinfo.sift_am && rinfo.is_col;
            oc_oc = oc_res;
            access::sift_cm_close_relation(oc_oc, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel(idx: *mut HostRel) -> *mut c_void {
    let info = unsafe { cm_rel_info(idx) };
    if !info.cache.is_null() {
        return info.cache;
    }
    let r = unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_build_rel(idx, info.index_context, out, eb)
        })
    };

    unsafe { access::sift_cm_set_cache(idx.cast(), r) };
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_built(idx: *mut HostRel) -> *const c_void {
    unsafe { cm_rel_info(idx) }.cache
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ops(idx: *mut HostRel) -> *const c_void {
    let info = unsafe { cm_rel_info(idx) };
    if !info.cache.is_null() {
        return unsafe { *(info.cache.cast::<*const c_void>()) };
    }
    unsafe {
        pg_rs_call_out(idx, ptr::null(), |out, eb| match cm_col_ops(idx, eb) {
            Ok(o) => {
                *out = o;
                SiftStatus::Ok
            }
            Err(st) => st,
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_format_major(idx: *mut HostRel) -> u16 {
    let ops = unsafe { sift_col_ops(idx) };

    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    format_flags.major as u16
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_oid_engine(oid: u32) -> u16 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), 0, |out| {
            sift_rs_col_oid_format(oid, true, out)
        })
    }
}
pub unsafe fn sift_col_rekey(
    idx: *mut HostRel,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, false, |out| {
            sift_rs_col_rekey(idx, attno, from, to, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_stale(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut idx = ptr::null_mut();
            crate::try_status!(sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, &mut idx, eb));
            if sift_col_is_index(idx) {
                let info = cm_rel_info(idx);
                let mut rel = info.cache;
                if rel.is_null() {
                    let st = sift_rs_col_build_rel(idx, info.index_context, &mut rel, eb);
                    if st != SiftStatus::Ok {
                        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                        return st;
                    }

                    access::sift_cm_set_cache(idx.cast(), rel);
                }
                *out = (*(rel.cast::<CSiftColRel>())).stale;
            }
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_file_view(
    idx: *mut HostRel,
    loc: *const c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            let mut c_res = ptr::null_mut();
            let st = access::sift_cm_file_view(idx.cast(), loc as *mut c_void, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res;
            }
            st
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_file_view_close(v: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| access::sift_cm_free_view(v, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_rowcxt(r_ptr: *mut c_void) -> *mut HostMemCtx {
    let r = unsafe { &mut *(r_ptr.cast::<CSiftColRel>()) };
    if r.rowcxt.is_null() {
        let parent = unsafe { granules::sift_cm_col_rel_rowcxt(r_ptr) };
        r.rowcxt = unsafe {
            pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
                sift_cpg_mcxt_create(
                    parent.cast(),
                    c"sift cache col insert".as_ptr(),
                    true,
                    out,
                    eb,
                )
            })
        };
    }
    r.rowcxt
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_private(
    idx: *mut HostRel,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let r = unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_build_rel(idx, cx, out, eb)
        })
    };
    #[cfg(feature = "testing")]
    unsafe {
        crate::pg_prim::sift_col_test_inval(idx);
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_peer_open(oid: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut oc_res = ptr::null_mut();
            crate::try_status!(access::sift_cm_get_relation(oid as u64, &mut oc_res, eb));
            if oc_res.is_null() {
                let msg = std::ffi::CString::new(std::format!(
                    "sift: index {oid} of a locked table does not exist"
                ))
                .unwrap();
                return sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null(), eb);
            }
            *out = oc_res;
            SiftStatus::Ok
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_peer_close(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| access::sift_cm_close_relation(p, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_defs(idx: *mut HostRel) -> *const CSiftColIndexMeta {
    let r = unsafe { &mut *(sift_col_rel(idx).cast::<CSiftColRel>()) };
    let info = unsafe { cm_rel_info(idx) };

    let pq_b0 = unsafe { access::sift_cm_partial(idx.cast()) };
    r.meta.valid = info.valid && info.ready_and_live;
    r.meta.partial = pq_b0;
    &r.meta
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_name(
    idx: *mut HostRel,
    def: *const SiftColDef,
) -> *const c_char {
    let d = unsafe { &*def };
    if !d.path.is_null() && unsafe { *d.path } != 0 {
        return d.path;
    }
    let info = unsafe { cm_rel_info(idx) };
    let aq = unsafe { attribute_info(info.desc, d.attno) };
    aq.name
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_att_expr(idx: *mut HostRel, attno: c_int) -> *mut c_void {
    let info = unsafe { cm_rel_info(idx) };
    let indkeys = info.keys;
    let ha = unsafe { *indkeys.add((attno - 1) as usize) };
    #[cfg(feature = "testing")]
    unsafe {
        crate::pg_prim::sift_col_test_inval(idx);
    }
    let c_b0: bool;
    let c_i1: i64;
    let mut c_i2: i64 = 0;
    let mut c_idx: *mut c_void = ptr::null_mut();
    let mut c_res = ptr::null_mut();
    let mut c_aq: u64 = 0;
    let mut c_u1: u64 = 0;
    if ha != 0 {
        let aq = unsafe { attribute_info(info.desc, attno as i16) };
        c_b0 = true;
        c_i1 = ha as i64;
        c_aq = u64::from(aq.type_oid);
        c_i2 = i64::from(aq.typmod);
        c_u1 = u64::from(aq.collation);
    } else {
        let mut k = 0i64;
        for i in 0..(attno - 1) as usize {
            if unsafe { *indkeys.add(i) } == 0 {
                k += 1;
            }
        }
        c_b0 = false;
        c_idx = idx.cast();
        c_i1 = k;
    }
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            let st =
                access::sift_cm_attribute_expr(c_b0, c_i1, c_aq, c_i2, c_u1, c_idx, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res;
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_end(started: bool) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_col_plan_end(started))
    };
}
pub unsafe extern "C" fn sift_col_plan_cache_memo(epoch: *mut u64) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut cx = ptr::null_mut();
            let st = sift_rs_col_plan_cache_memo(epoch, &mut cx, eb);
            if st == SiftStatus::Ok {
                *out = cx.cast();
            }
            st
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_rel(idx: *mut HostRel) -> *const c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, ptr::null(), |out| {
            sift_rs_col_plan_rel(idx, out)
        })
    }
}

// ---- Predicates & connections trampolines ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_value(at: u32, tm: i32, d: usize, v: *mut SiftColValue) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_key_value(at, tm, d, v, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_or_consts(
    q: *const c_void,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
) -> *const c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_col_or_consts(q, opno, vals, nvals, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_handed_sel(
    root: *mut c_void,
    path: *const c_void,
    infix: bool,
) -> f64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 1.0, |out, eb| {
            sift_rs_col_handed_sel(root, path, infix, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_eq_pred(
    leaf: c_int,
    eq: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_col_eq_pred(leaf, eq, p.cast(), v, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_preds(
    keys: *const c_void,
    nkeys: c_int,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_key_preds(keys, nkeys, k, preds.cast(), out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn scan_preds(
    scan: *mut c_void,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    let scan_keys = unsafe { access::sift_cm_scan_keys(scan) };
    unsafe { sift_col_key_preds(scan_keys.keys, scan_keys.count as c_int, k, preds) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_on(idx: *mut HostRel) -> bool {
    unsafe { sift_pg_base::pg::frame::pg_result_out(idx, false, |out| sift_rs_jrnl_on(idx, out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_covers_rows(h: *mut c_void, idx: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, false, |out| {
            sift_rs_jrnl_covers_rows(h.cast(), idx, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_take(
    h: *mut c_void,
    idx: *mut HostRel,
    s: *mut c_void,
    st: *mut SiftConnStampC,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_jrnl_take(h.cast(), idx, s.cast(), st.cast(), out)
        })
    }
}
pub unsafe extern "C" fn sift_jrnl_vouches(
    h: *mut c_void,
    idx: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_jrnl_vouches(h.cast(), idx, st.cast(), s.cast(), out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_read_stamp(
    rel: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> SiftConnStampC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, SiftConnStampC::default(), |out| {
            sift_rs_scope_journal_read_stamp(rel, st.cast(), s.cast(), ptr::from_mut(out).cast())
        })
    }
}
pub unsafe extern "C" fn sift_jrnl_inserted_rows(
    h: *mut c_void,
    idx: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_jrnl_inserted_rows(h.cast(), idx, st.cast(), s.cast(), out)
        })
    }
}
pub unsafe extern "C" fn sift_jrnl_changed(
    h: *mut c_void,
    idx: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut c_void,
    cap: u32,
    hr: bool,
    keys: *mut c_void,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_jrnl_changed(h.cast(), idx, st.cast(), s.cast(), cap, hr, keys, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_unchanged(
    h: *mut c_void,
    idx: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, false, |out| {
            sift_rs_jrnl_unchanged(h.cast(), idx, st.cast(), s.cast(), out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_parents(
    h: *mut c_void,
    idx: *mut HostRel,
    sp: *const CSiftConnSpecs,
    out_arr: *mut CSiftConnParent,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_conn_parents(h.cast(), idx, sp, out_arr, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_serving(
    h: *mut c_void,
    idx: *mut HostRel,
    s: *const CSiftConnSpec,
    p: *mut *mut c_void,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| {
            sift_rs_conn_route_serving(h.cast(), idx, s, p, out)
        })
    }
}
