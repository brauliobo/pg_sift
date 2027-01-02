use crate::am::index_options::{CSiftColIndexMeta, CSiftColRel};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, attribute_info, cm_col_ops, cm_rel_info, sift_cpg_mcxt_create, sift_r3_raise_err_try,
};
use crate::host::table::{
    sift_rs_col_build_rel, sift_rs_col_eq_pred, sift_rs_col_handed_sel, sift_rs_col_key_preds, sift_rs_col_key_value,
    sift_rs_col_oid_format, sift_rs_col_plan_cache_memo, sift_rs_col_plan_end, sift_rs_col_plan_rel,
    sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_jrnl_changed, sift_rs_jrnl_covers_rows,
    sift_rs_jrnl_inserted_rows, sift_rs_jrnl_on, sift_rs_jrnl_take, sift_rs_jrnl_unchanged, sift_rs_jrnl_vouches,
    sift_rs_scope_journal_read_stamp,
};
use crate::host::types::{CColKeys, CSiftConnParent, CSiftConnSpec, CSiftConnSpecs};
use crate::leaves::access;
use crate::pg_rs_call_out;
use crate::scope::journal::{SiftConnKeysC, SiftConnStampC};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
use sift_abi::{HostSnap, ffi::CSiftConnStamp};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::index_open;
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValue};
pub extern "C" fn sift_col_am_oid() -> u32 {
    let c_res = unsafe { access::sift_cm_am_oid() };
    c_res as u32
}
pub unsafe extern "C" fn sift_col_is_index(idx: *mut HostRel) -> bool {
    let info = unsafe { cm_rel_info(idx) };
    info.is_col
}
pub unsafe extern "C" fn sift_col_is_index_oid(oid: u32) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            let oc_oc: *mut c_void;
            let (mut oc_res, oc_child) = (ptr::null_mut(), oid as u64);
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
pub unsafe extern "C" fn sift_col_rel(idx: *mut HostRel) -> *mut c_void {
    unsafe {
        let Some(idx_ref) = idx.as_ref() else {
            return ptr::null_mut();
        };
        if let Some(cache) = idx_ref.am_cache() {
            return cache.as_ptr().cast();
        }
        let info = cm_rel_info(idx);
        let r = pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_build_rel(idx_ref, &*info.index_context, out, eb)
        });
        access::sift_cm_set_cache(idx.cast(), r);
        r
    }
}
pub extern "C" fn sift_col_rel_built(idx: Option<&HostRel>) -> *const c_void {
    idx.and_then(RelFields::am_cache).map_or(ptr::null(), |p| p.as_ptr().cast())
}
pub extern "C" fn sift_col_ops(idx: Option<&HostRel>) -> *const c_void {
    let Some(idx) = idx else { return ptr::null() };
    let raw = idx.as_ptr();
    unsafe {
        if let Some(cache) = RelFields::am_cache(idx) {
            return *(cache.as_ptr().cast::<*const c_void>());
        }
        pg_result_out(raw, ptr::null(), |out| {
            *out = cm_col_ops(idx)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_format_major(idx: Option<&HostRel>) -> u16 {
    let ops = sift_col_ops(idx);
    if ops.is_null() {
        return 0;
    }
    let format_flags = unsafe { access::sift_cm_format_flags((ops as *mut u8).cast()) };
    format_flags.major as u16
}
pub unsafe extern "C" fn sift_col_index_oid_engine(oid: u32) -> u16 {
    unsafe { pg_global::result_out(0, |out| sift_rs_col_oid_format(oid, true, out)) }
}

pub unsafe extern "C" fn sift_col_index_stale(oid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let idx = guard(|| index_open(oid, ACCESS_SHARE_LOCK))?;
            let res = (|| -> Result<bool, SiftError> {
                if !sift_col_is_index(idx) {
                    return Ok(false);
                }
                let info = cm_rel_info(idx);
                let mut rel = info.cache;
                if rel.is_null() {
                    rel = host_out(ptr::null_mut(), |o, eb| sift_rs_col_build_rel(&*idx, &*info.index_context, o, eb))?;
                    access::sift_cm_set_cache(idx.cast(), rel);
                }
                Ok((*(rel.cast::<CSiftColRel>())).stale)
            })();
            index_close(idx, ACCESS_SHARE_LOCK);
            *out = res?;
            Ok(())
        })
    }
}
pub fn sift_col_rel_file_view(idx: &HostRel, loc: &sift_abi::ffi::CRelFileLocator) -> *mut sift_abi::HostRel {
    unsafe {
        pg_rs_call_out(idx.as_ptr(), ptr::null_mut(), |out, eb| {
            let mut c_res = ptr::null_mut();
            let st = access::sift_cm_file_view(idx.as_ptr().cast(), loc, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res.cast();
            }
            st
        })
    }
}
pub unsafe fn sift_col_rel_file_view_close(v: &sift_abi::HostRel) {
    unsafe { pg_global::call(|eb| access::sift_cm_free_view(v.as_ptr().cast(), eb)) };
}
pub extern "C" fn sift_col_rel_rowcxt(r_ptr: Option<&mut CSiftColRel>) -> *mut HostMemCtx {
    let Some(r) = r_ptr else { return ptr::null_mut() };
    unsafe {
        if r.rowcxt.is_null() {
            let parent = sift_pg_sys::pg::GetMemoryChunkContext(ptr::from_mut(r).cast());
            r.rowcxt = pg_global::call_out(ptr::null_mut(), |out, eb| {
                sift_cpg_mcxt_create(
                    parent.cast::<sift_abi::HostMemCtx>().as_ref(),
                    c"sift cache col insert".as_ptr(),
                    true,
                    out,
                    eb,
                )
            });
        }
        r.rowcxt
    }
}
pub unsafe extern "C" fn sift_col_rel_private(idx: *mut HostRel, cx: *mut HostMemCtx) -> *mut c_void {
    unsafe {
        let (Some(idx_ref), Some(cx_ref)) = (idx.as_ref(), cx.as_ref()) else {
            return ptr::null_mut();
        };
        let r = pg_rs_call_out(idx, ptr::null_mut(), |out, eb| sift_rs_col_build_rel(idx_ref, cx_ref, out, eb));
        #[cfg(feature = "testing")]
        crate::pg_prim::sift_col_test_inval(idx_ref);
        r
    }
}
pub extern "C" fn sift_col_peer_open(oid: u32) -> *mut sift_abi::HostRel {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let rel = host_out(ptr::null_mut(), |o, eb| access::sift_cm_get_relation(oid as u64, o, eb))?;
            if rel.is_null() {
                let msg = std::ffi::CString::new(std::format!("sift: index {oid} of a locked table does not exist"))
                    .unwrap_or_default();
                return host_result!(sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null()));
            }
            *out = rel.cast();
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_peer_close(p: Option<&HostRel>) {
    let Some(p) = p else { return };
    unsafe { pg_global::call(|eb| access::sift_cm_close_relation(p.as_ptr().cast(), eb)) };
}
pub unsafe extern "C" fn sift_col_index_defs(idx: *mut HostRel) -> *const CSiftColIndexMeta {
    unsafe {
        let r = &mut *(sift_col_rel(idx).cast::<CSiftColRel>());
        let info = cm_rel_info(idx);
        let pq_b0 = access::sift_cm_partial(idx.cast());
        r.meta.valid = info.valid && info.ready_and_live;
        r.meta.partial = pq_b0;
        &r.meta
    }
}
pub extern "C" fn sift_col_leaf_name(idx: Option<&HostRel>, def: Option<&SiftColDef>) -> *const c_char {
    let (Some(idx), Some(d)) = (idx, def) else { return ptr::null() };
    unsafe {
        if let Some(path) = d.path().filter(|p| !p.is_empty()) {
            return path.as_ptr();
        }
        let info = cm_rel_info(idx.as_ptr());
        let aq = attribute_info(info.desc, d.attno);
        aq.name
    }
}
pub fn sift_col_att_expr(idx: &HostRel, attno: c_int) -> *mut sift_abi::PgNode {
    let info = crate::am::relation_access::rel_info(idx);
    let indkeys = info.keys;
    let ha = unsafe { *indkeys.add((attno - 1) as usize) };
    #[cfg(feature = "testing")]
    unsafe {
        crate::pg_prim::sift_col_test_inval(idx)
    };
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
        c_idx = idx.as_ptr().cast();
        c_i1 = k;
    }
    unsafe {
        pg_rs_call_out(idx.as_ptr(), ptr::null_mut(), |out, eb| {
            let st = access::sift_cm_attribute_expr(c_b0, c_i1, c_aq, c_i2, c_u1, c_idx, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res.cast();
            }
            st
        })
    }
}
pub extern "C" fn sift_col_plan_end(started: bool) {
    unsafe { pg_global::result(|| sift_rs_col_plan_end(started)) };
}
pub fn sift_col_plan_cache_memo() -> u64 {
    unsafe { pg_global::call_out(0, |epoch, eb| sift_rs_col_plan_cache_memo(epoch, &mut ptr::null_mut(), eb)) }
}
pub unsafe extern "C" fn sift_col_plan_rel(idx: *mut HostRel) -> *const c_void {
    unsafe { sift_pg_base::pg::frame::pg_result_out(idx, ptr::null(), |out| sift_rs_col_plan_rel(&*idx, out)) }
}
pub unsafe extern "C" fn key_value(at: u32, tm: i32, d: usize, v: *mut SiftColValue) {
    unsafe { pg_global::call(|eb| sift_rs_col_key_value(at, tm, d, v, eb)) };
}
pub extern "C" fn sift_col_or_consts(
    q: Option<&sift_abi::PgNode>,
    opno: Option<&mut u32>,
    vals: Option<&mut *mut usize>,
    nvals: Option<&mut c_int>,
) -> *const sift_pg_base::sys::pg::Var {
    let (Some(q), Some(opno), Some(vals), Some(nvals)) = (q, opno, vals, nvals) else {
        return ptr::null();
    };
    unsafe {
        pg_global::call_out(ptr::null(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                if let Some(found) = super::predicate_values::or_constants(q)? {
                    *out = found.var;
                    *opno = found.opno;
                    *nvals = found.values.as_deref().unwrap_or_default().len() as c_int;
                    *vals = found.values.map_or(ptr::null_mut(), |v| v.into_raw().cast());
                }
                Ok(())
            })
        })
    }
}
pub extern "C" fn sift_col_handed_sel(
    root: Option<&mut sift_abi::HostPlannerInfo>,
    path: Option<&sift_pg_base::sys::pg::IndexPath>,
    infix: bool,
) -> f64 {
    let (Some(root), Some(path)) = (root, path) else { return 1.0 };
    unsafe {
        pg_global::call_out(1.0, |out, eb| {
            sift_rs_col_handed_sel(ptr::from_mut(root).cast(), ptr::from_ref(path).cast(), infix, out, eb)
        })
    }
}
pub fn sift_col_eq_pred(
    leaf: c_int,
    eq: &sift_pg_base::sys::pg::OpExpr,
    p: &mut core::mem::MaybeUninit<SiftColPred>,
    v: &mut core::mem::MaybeUninit<SiftColValue>,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_col_eq_pred(leaf, ptr::from_ref(eq).cast(), p.as_mut_ptr().cast(), v.as_mut_ptr(), out)
        })
    }
}
pub unsafe extern "C" fn sift_col_key_preds(
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    unsafe { pg_global::call_out(false, |out, eb| sift_rs_col_key_preds(keys, nkeys, k, preds.cast(), out, eb)) }
}
pub unsafe extern "C" fn scan_preds(
    scan: *mut sift_abi::HostIndexScan,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    unsafe {
        let scan_keys = access::sift_cm_scan_keys(scan.cast());
        sift_col_key_preds(scan_keys.keys.cast(), scan_keys.count as c_int, k, preds)
    }
}
pub fn sift_jrnl_on(idx: &HostRel) -> bool {
    unsafe { sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), false, |out| sift_rs_jrnl_on(idx, out)) }
}
pub unsafe extern "C" fn sift_jrnl_covers_rows(h: *mut sift_abi::HostRel, idx: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, false, |out| sift_rs_jrnl_covers_rows(&*h.cast(), &*idx, out))
    }
}
pub extern "C" fn sift_jrnl_take(
    h: Option<&HostRel>,
    idx: Option<&HostRel>,
    s: Option<&HostSnap>,
    st: Option<&mut core::mem::MaybeUninit<CSiftConnStamp>>,
) -> c_int {
    let (Some(h), Some(idx), Some(st)) = (h, idx, st) else { return 0 };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), 0, |out| {
            sift_rs_jrnl_take(h, idx, s, ptr::from_mut(st).cast(), out)
        })
    }
}
pub fn sift_jrnl_vouches(h: &HostRel, idx: &HostRel, st: Option<&CSiftConnStamp>, s: Option<&HostSnap>) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), 0, |out| {
            sift_rs_jrnl_vouches(h, idx, st.map_or(ptr::null(), ptr::from_ref), s, out)
        })
    }
}
pub extern "C" fn sift_scope_journal_read_stamp(
    rel: Option<&HostRel>,
    st: Option<&SiftConnStampC>,
    s: Option<&HostSnap>,
) -> SiftConnStampC {
    let (Some(rel), Some(st)) = (rel, st) else { return SiftConnStampC::default() };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), SiftConnStampC::default(), |out| {
            sift_rs_scope_journal_read_stamp(rel, ptr::from_ref(st).cast(), s, ptr::from_mut(out).cast())
        })
    }
}
pub fn sift_jrnl_inserted_rows(h: &HostRel, idx: &HostRel, st: Option<&CSiftConnStamp>, s: Option<&HostSnap>) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), 0, |out| {
            sift_rs_jrnl_inserted_rows(h, idx, st.map_or(ptr::null(), ptr::from_ref), s, out)
        })
    }
}
pub fn sift_jrnl_changed(
    h: &HostRel,
    idx: &HostRel,
    st: Option<&CSiftConnStamp>,
    s: Option<&HostSnap>,
    cap: u32,
    hr: bool,
    keys: Option<&mut core::mem::MaybeUninit<SiftConnKeysC>>,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), 0, |out| {
            sift_rs_jrnl_changed(
                h,
                idx,
                st.map_or(ptr::null(), ptr::from_ref),
                s,
                cap,
                hr,
                keys.map_or(ptr::null_mut(), |k| k.as_mut_ptr().cast()),
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_jrnl_unchanged(
    h: *mut sift_abi::HostRel,
    idx: *mut HostRel,
    st: *const SiftConnStampC,
    s: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        let (Some(h_ref), Some(idx_ref)) = (h.cast::<HostRel>().as_ref(), idx.as_ref()) else {
            return false;
        };
        sift_pg_base::pg::frame::pg_result_out(idx, false, |out| {
            sift_rs_jrnl_unchanged(h_ref, idx_ref, st.cast(), s.as_ref(), out)
        })
    }
}
pub unsafe extern "C" fn sift_conn_parents(
    h: *mut sift_abi::HostRel,
    idx: *mut HostRel,
    sp: *const CSiftConnSpecs,
    out_arr: *mut CSiftConnParent,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx, 0, |out| sift_rs_conn_parents(&*h.cast(), &*idx, sp, out_arr, out))
    }
}
pub extern "C" fn sift_conn_route_serving(
    h: Option<&HostRel>,
    idx: Option<&HostRel>,
    s: Option<&CSiftConnSpec>,
    p: Option<&mut *mut HostRel>,
) -> u32 {
    let (Some(h), Some(idx), Some(s), Some(p)) = (h, idx, s, p) else { return 0 };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.as_ptr(), 0, |out| {
            sift_rs_conn_route_serving(h, idx, ptr::from_ref(s), ptr::from_mut(p).cast(), out)
        })
    }
}
