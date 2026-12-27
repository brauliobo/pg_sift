use crate::host::f1::sift_rs_ks_intern;
use crate::ks::{
    vs_false_2, vs_false_3, vs_false_5, vs_noop_3, vs_noop_6, vs_refuse_1, vs_refuse_4,
    vs_refuse_5, vs_refuse_6, vs_refuse_6i, vs_refuse_ibld,
};
use crate::leaves::access;
use crate::pg_prim::sift_cpg_get_attname;
use crate::{
    am::relation_access::ACCESS_SHARE_LOCK, am::relation_access::NO_LOCK,
    am::relation_access::sift_cpg_mcxt_current, am::relation_access::sift_cpg_palloc,
    am::relation_access::sift_cpg_pfree, am::relation_access::sift_cpg_rel_name,
    am::relation_access::sift_cpg_rel_oid, am::relation_access::sift_cpg_table_close,
    am::relation_access::sift_cpg_table_open,
};
use crate::{
    host::f1::sift_rs_ks_close, host::f1::sift_rs_ks_find_code, host::f1::sift_rs_ks_open_epoch,
    host::f1::sift_rs_ks_refresh, host::f1::sift_rs_ks_string, host::f1::sift_rs_ks_word_codes,
};
use crate::{
    host::f1::sift_rs_ks_ensure_all, host::f1::sift_rs_ks_find, host::f1::sift_rs_ks_finish_drops,
    host::f1::sift_rs_ks_finish_layout, host::f1::sift_rs_ks_follow_names,
    host::f1::sift_rs_ks_follow_owner, host::f1::sift_rs_ks_note_drop, host::types::CKeystoreNeed,
};
use crate::{pg_rs_call, pg_rs_call_out};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
const KS_TAM_FNS: [*const c_void; 14] = [
    vs_noop_6 as *const c_void,
    vs_noop_3 as *const c_void,
    vs_false_2 as *const c_void,
    vs_false_5 as *const c_void,
    vs_false_2 as *const c_void,
    vs_false_3 as *const c_void,
    vs_false_2 as *const c_void,
    vs_false_5 as *const c_void,
    vs_refuse_5 as *const c_void,
    vs_refuse_6 as *const c_void,
    vs_refuse_4 as *const c_void,
    vs_refuse_6i as *const c_void,
    vs_refuse_1 as *const c_void,
    vs_refuse_ibld as *const c_void,
];
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_tam_fns(fns: *mut *mut c_void) {
    unsafe { crate::common::write_fn_table(fns, &KS_TAM_FNS) };
}
pub unsafe fn ks_dep_scan(
    oid: u32,
    rev: bool,
    deptype: u8,
    zsub: bool,
    zrsub: bool,
    err: *mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let mut arr = ptr::null_mut();
    let mut n = 0;
    let st = unsafe {
        crate::ks::sift_ks_scan_dependencies(
            1259, oid, rev, deptype, zsub, zrsub, &mut arr, &mut n, err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((arr, n as usize))
    }
}
pub(super) unsafe fn ks_heap_stores(
    heapoid: u32,
    err: *mut SiftErrBuf,
) -> Result<std::vec::Vec<u32>, SiftStatus> {
    unsafe {
        let (arr, n) = ks_dep_scan(heapoid, true, b'a', true, true, err)?;
        let mut out = std::vec::Vec::new();
        for &oid in sift_pg_base::guard::opt_slice(arr, n) {
            if sift_keystore_is_store(oid) {
                out.push(oid);
            }
        }
        if !arr.is_null() {
            sift_cpg_pfree(arr.cast());
        }
        Ok(out)
    }
}
pub(super) unsafe fn ks_store_of_col(
    relid: u32,
    col: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !sift_keystore_is_store(relid) {
            return Ok(false);
        }
        let mut an = ptr::null_mut();
        let st = sift_cpg_get_attname(relid, 1, &mut an, err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let eq = !an.is_null()
            && core::ffi::CStr::from_ptr(an).to_bytes()
                == core::ffi::CStr::from_ptr(col).to_bytes();
        if !an.is_null() {
            sift_cpg_pfree(an.cast());
        }
        Ok(eq)
    }
}
pub unsafe fn ks_init_store(store: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let mut rel = ptr::null_mut();
        crate::try_status!(sift_cpg_table_open(store, 8, &mut rel, err));
        let st = crate::guard::run_ffi(err, || sift_rs_ks_finish_layout(rel));
        sift_cpg_table_close(rel, NO_LOCK);
        st
    }
}
pub(super) fn ks_comment_cstr(col: *const c_char, tbl: *const c_char) -> std::ffi::CString {
    unsafe {
        let cs = core::ffi::CStr::from_ptr(col).to_string_lossy();
        let ts = core::ffi::CStr::from_ptr(tbl).to_string_lossy();
        std::ffi::CString::new(std::format!(
        "Scope key store of column \"{cs}\" of table \"{ts}\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: it goes with the last index that uses it, or with the table."
    ))
    .unwrap()
    }
}
pub unsafe fn sift_ks_drop_unused_for_heap_try(
    heapoid: u32,
    cleaned_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *cleaned_out = false;
    let mut oc_res = ptr::null_mut();
    let st = unsafe {
        access::sift_cm_try_open(heapoid as u64, ACCESS_SHARE_LOCK as i64, &mut oc_res, err)
    };
    if st != SiftStatus::Ok || oc_res.is_null() {
        return st;
    }
    let heap = oc_res;
    let mut run_st = unsafe { crate::ks::sift_ks_lock_catalog(heapoid, err) };
    if run_st == SiftStatus::Ok {
        match unsafe { ks_heap_stores(heapoid, err) } {
            Ok(stores) => {
                for store in stores {
                    match unsafe { ks_dep_scan(store, true, b'n', false, false, err) } {
                        Ok((deps, nd)) => {
                            if !deps.is_null() {
                                unsafe { sift_cpg_pfree(deps.cast()) };
                            }
                            if nd == 0 {
                                run_st = unsafe { crate::ks::sift_ks_drop_relation(store, err) };
                                if run_st != SiftStatus::Ok {
                                    break;
                                }
                            }
                        }
                        Err(s) => {
                            run_st = s;
                            break;
                        }
                    }
                }
            }
            Err(s) => run_st = s,
        }
    }
    unsafe { sift_cpg_table_close(heap.cast(), NO_LOCK) };
    if run_st == SiftStatus::Ok {
        *cleaned_out = true;
    }
    run_st
}
pub unsafe fn sift_ks_ensure_one_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    attno: i16,
    pending_store_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *pending_store_out = 0 };
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let mut col = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_get_attname(hoid, attno, &mut col, err) });
    crate::try_status!(unsafe { crate::ks::sift_ks_lock_catalog(hoid, err) });
    let mut store = 0u32;
    crate::try_status!(unsafe { sift_ks_find_try(hoid, attno, &mut store, err) });
    let mut cq = crate::ks::KsRelation::default();
    crate::try_status!(unsafe { crate::ks::sift_ks_relation(hoid, &mut cq, err) });
    let hnsp = cq.namespace_oid;
    if store == 0 {
        let mut pass = 0;
        loop {
            let mut name = ptr::null_mut();
            let mut cand = 0;
            crate::try_status!(unsafe {
                crate::ks::sift_ks_candidate(heap, col, pass, hnsp, &mut name, &mut cand, err)
            });
            if cand == 0 {
                break;
            }
            match unsafe { ks_store_of_col(cand, col, err) } {
                Ok(true) => {
                    store = cand;
                    break;
                }
                Ok(false) => pass += 1,
                Err(s) => return s,
            }
        }
        if store != 0 {
            crate::try_status!(unsafe { crate::ks::sift_ks_depend(store, hoid, b'a', err) });
            crate::try_status!(unsafe { crate::ks::sift_ks_advance_command(err) });
            crate::try_status!(unsafe { ks_init_store(store, err) });
        }
    }
    if store == 0 {
        let mut pending = false;
        crate::try_status!(unsafe {
            crate::ks::sift_ks_create(heap, col, index, &mut store, &mut pending, err)
        });
        crate::try_status!(unsafe { crate::ks::sift_ks_depend(store, hoid, b'a', err) });
        let comm = ks_comment_cstr(col, unsafe { sift_cpg_rel_name(heap) });
        crate::try_status!(unsafe { crate::ks::sift_ks_comment(store, comm.as_ptr(), err) });
        if pending {
            unsafe { *pending_store_out = store };
        } else {
            crate::try_status!(unsafe { ks_init_store(store, err) });
        }
    }
    let ioid = unsafe { sift_cpg_rel_oid(index) };
    let (deps, nd) = match unsafe { ks_dep_scan(ioid, false, b'n', false, false, err) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let mut has_dep = false;
    for i in 0..nd {
        if unsafe { *deps.add(i) } == store {
            has_dep = true;
            break;
        }
    }
    if !deps.is_null() {
        unsafe { sift_cpg_pfree(deps.cast()) };
    }
    if !has_dep {
        crate::try_status!(unsafe { crate::ks::sift_ks_depend(ioid, store, b'n', err) });
        crate::try_status!(unsafe { crate::ks::sift_ks_advance_command(err) });
    }
    #[cfg(feature = "testing")]
    {
        crate::try_status!(unsafe { crate::ks::sift_ks_wait_lock(err) });
    }
    SiftStatus::Ok
}
pub unsafe fn sift_ks_init_store_if_exists_try(store: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut cq = crate::ks::KsRelation::default();
    crate::try_status!(unsafe { crate::ks::sift_ks_relation(store, &mut cq, err) });
    if cq.found {
        unsafe { ks_init_store(store, err) }
    } else {
        SiftStatus::Ok
    }
}
pub unsafe fn sift_ks_follow_owner_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut cq = crate::ks::KsRelation::default();
    crate::try_status!(unsafe { crate::ks::sift_ks_relation(heapoid, &mut cq, err) });
    if !cq.found {
        return SiftStatus::Ok;
    }
    let owner = cq.owner;
    let stores = match unsafe { ks_heap_stores(heapoid, err) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    for store in stores {
        let mut sq = crate::ks::KsRelation::default();
        crate::try_status!(unsafe { crate::ks::sift_ks_relation(store, &mut sq, err) });
        if sq.found && sq.owner != owner {
            crate::try_status!(unsafe { crate::ks::sift_ks_change_owner(store, owner, err) });
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_ks_follow_names_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let mut oc_res = ptr::null_mut();
        let st =
            access::sift_cm_try_open(heapoid as u64, ACCESS_SHARE_LOCK as i64, &mut oc_res, err);
        if st != SiftStatus::Ok || oc_res.is_null() {
            return st;
        }
        let heap = oc_res;
        let mut hq = crate::ks::KsRelation::default();
        crate::try_status!(crate::ks::sift_ks_relation(heapoid, &mut hq, err));
        let nsp = hq.namespace_oid;
        let mut run_st = SiftStatus::Ok;
        match ks_heap_stores(heapoid, err) {
            Ok(stores) => {
                for store in stores {
                    let mut sq = crate::ks::KsRelation::default();
                    crate::try_status!(crate::ks::sift_ks_relation(store, &mut sq, err));
                    let was = sq.namespace_oid;
                    let mut col = ptr::null_mut();
                    run_st = sift_cpg_get_attname(store, 1, &mut col, err);
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    let mut cur_name = ptr::null_mut();
                    run_st = crate::am::relation_access::sift_r3_lock_rel_name_try(
                        store,
                        &mut cur_name,
                        err,
                    );
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    let mut target: *mut c_char = ptr::null_mut();
                    let mut pass = 0;
                    loop {
                        let mut cand = ptr::null_mut();
                        let mut existing = 0;
                        run_st = crate::ks::sift_ks_candidate(
                            heap.cast(),
                            col,
                            pass,
                            nsp,
                            &mut cand,
                            &mut existing,
                            err,
                        );
                        if run_st != SiftStatus::Ok {
                            break;
                        }
                        if crate::host::f1::sift_rs_ks_name_matches(was, nsp, cand, cur_name) {
                            break;
                        }
                        if existing == 0 {
                            target = cand;
                            break;
                        }
                        pass += 1;
                    }
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    if target.is_null() {
                        continue;
                    }
                    let rename = if core::ffi::CStr::from_ptr(target).to_bytes()
                        != core::ffi::CStr::from_ptr(cur_name).to_bytes()
                    {
                        target
                    } else {
                        ptr::null_mut()
                    };
                    run_st = crate::ks::sift_ks_rename(store, was, nsp, rename, err);
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    let comm = ks_comment_cstr(col, sift_cpg_rel_name(heap.cast()));
                    run_st = crate::ks::sift_ks_comment(store, comm.as_ptr(), err);
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                }
            }
            Err(s) => run_st = s,
        }
        sift_cpg_table_close(heap.cast(), ACCESS_SHARE_LOCK);
        run_st
    }
}
pub unsafe fn sift_ks_find_try(
    heapoid: u32,
    attno: i16,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_oid = 0;
        let mut col = ptr::null_mut();
        crate::try_status!(sift_cpg_get_attname(heapoid, attno, &mut col, err));
        let stores = match ks_heap_stores(heapoid, err) {
            Ok(v) => v,
            Err(s) => return s,
        };
        for store in stores {
            match ks_store_of_col(store, col, err) {
                Ok(true) => {
                    *out_oid = store;
                    break;
                }
                Ok(false) => {}
                Err(s) => return s,
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_ks_collect_all_drop_heaps_try(
    heaps_out: *mut *mut u32,
    n_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut stores = ptr::null_mut();
    let mut nstores = 0;
    crate::try_status!(unsafe {
        crate::ks::sift_ks_drop_candidates(&mut stores, &mut nstores, err)
    });
    let mut heaps = std::vec::Vec::<u32>::new();
    for i in 0..nstores as usize {
        let sid = unsafe { *stores.add(i) };
        let (hs, nh) = match unsafe { ks_dep_scan(sid, false, b'a', false, false, err) } {
            Ok(v) => v,
            Err(st) => {
                if !stores.is_null() {
                    unsafe { sift_cpg_pfree(stores.cast()) };
                }
                return st;
            }
        };
        if nh > 0 && unsafe { *hs } != 0 {
            heaps.push(unsafe { *hs });
        }
        if !hs.is_null() {
            unsafe { sift_cpg_pfree(hs.cast()) };
        }
    }
    if !stores.is_null() {
        unsafe { sift_cpg_pfree(stores.cast()) };
    }
    if heaps.is_empty() {
        unsafe {
            *heaps_out = ptr::null_mut();
            *n_out = 0;
        }
        return SiftStatus::Ok;
    }
    let mut arr = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            heaps.len() * core::mem::size_of::<u32>(),
            false,
            &mut arr,
            err,
        )
    });
    unsafe {
        sift_pg_base::guard::write_slice(arr.cast::<u32>(), heaps.as_ref());
        *heaps_out = arr.cast();
        *n_out = heaps.len();
    }
    SiftStatus::Ok
}
pub unsafe extern "C" fn sift_keystore_is_store(relid: u32) -> bool {
    let mut c = crate::ks::KsRelation::default();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ks::sift_ks_relation(relid, &mut c, eb)
        })
    };
    c.found && c.is_store
}
pub unsafe extern "C" fn sift_keystore_open(store: u32, lock: c_int) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_ks_open_epoch(store, lock, 0, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_close(ks: *mut c_void) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_ks_close(ks)) };
}
pub unsafe extern "C" fn sift_keystore_refresh(ks: *mut c_void) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_ks_refresh(ks)) };
}
pub unsafe extern "C" fn sift_keystore_string(
    ks: *mut c_void,
    code: u32,
    len: *mut u32,
) -> *const c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null(), |out| {
            sift_rs_ks_string(ks, code, len, out)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_find_code(
    ks: *mut c_void,
    s: *const c_char,
    len: u32,
) -> i64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), -1, |out| {
            sift_rs_ks_find_code(ks, s, len, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_keystore_word_codes(
    ks: *mut c_void,
    words: *const i64,
    nwords: u32,
    out_ptr: *mut *mut i64,
    nout: *mut u32,
    cap: *mut u32,
    all_matched: *mut bool,
    limit: u32,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_ks_word_codes(
                ks,
                words,
                nwords,
                out_ptr,
                nout,
                cap,
                all_matched,
                limit,
                out,
                eb,
            )
        })
    }
}
pub unsafe extern "C" fn sift_keystore_intern(
    ks: *mut c_void,
    batch: *const c_void,
    pol: *const c_void,
    map: *mut u32,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), 0, |out| {
            sift_rs_ks_intern(ks, batch, pol, map, out)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_find(heap: *mut HostRel, attno: i16) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap, 0, |out| {
            sift_rs_ks_find(sift_cpg_rel_oid(heap), attno, out)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_need(
    needs: *mut c_void,
    heap: *mut HostRel,
    attno: i16,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(heap, ptr::null_mut(), |out, eb| {
            let mut p = ptr::null_mut();
            crate::try_status!(sift_cpg_palloc(
                sift_cpg_mcxt_current().cast(),
                core::mem::size_of::<CKeystoreNeed>(),
                false,
                &mut p,
                eb,
            ));
            *p.cast::<CKeystoreNeed>() = CKeystoreNeed {
                heap,
                relid: sift_cpg_rel_oid(heap),
                attno,
                _pad: 0,
            };
            crate::ks::sift_ks_append_need(needs, p, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_ensure_all(needs: *mut c_void, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            let mut arr = ptr::null_mut();
            let mut len = 0;
            crate::try_status!(crate::ks::sift_ks_needs(needs, &mut arr, &mut len, eb));
            if len == 0 {
                return SiftStatus::Ok;
            }
            let st = sift_rs_ks_ensure_all(arr, len as usize, index, eb);
            sift_cpg_pfree(arr.cast());
            st
        });
    }
}
pub unsafe extern "C" fn sift_keystore_note_drop(heapoid: u32) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_ks_note_drop(heapoid))
    };
}
pub unsafe extern "C" fn sift_keystore_finish_drops() -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_ks_finish_drops(out)
        })
    }
}
pub unsafe fn sift_keystore_follow_owner(heapoid: u32) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_ks_follow_owner(heapoid))
    };
}
pub unsafe fn sift_keystore_follow_names(heapoid: u32) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_ks_follow_names(heapoid))
    };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_col_ks_catalog: sift_pg_base::FnTable<13> = sift_pg_base::FnTable([
    sift_keystore_close as *const ::core::ffi::c_void,
    sift_keystore_ensure_all as *const ::core::ffi::c_void,
    sift_keystore_find as *const ::core::ffi::c_void,
    sift_keystore_find_code as *const ::core::ffi::c_void,
    sift_keystore_finish_drops as *const ::core::ffi::c_void,
    sift_keystore_intern as *const ::core::ffi::c_void,
    sift_keystore_is_store as *const ::core::ffi::c_void,
    sift_keystore_need as *const ::core::ffi::c_void,
    sift_keystore_note_drop as *const ::core::ffi::c_void,
    sift_keystore_open as *const ::core::ffi::c_void,
    sift_keystore_refresh as *const ::core::ffi::c_void,
    sift_keystore_string as *const ::core::ffi::c_void,
    sift_keystore_word_codes as *const ::core::ffi::c_void,
]);
