use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_pfree,
    sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
};
use crate::host::f1::{
    sift_rs_ks_close, sift_rs_ks_ensure_all, sift_rs_ks_find, sift_rs_ks_find_code,
    sift_rs_ks_finish_drops, sift_rs_ks_finish_layout, sift_rs_ks_follow_names,
    sift_rs_ks_follow_owner, sift_rs_ks_intern, sift_rs_ks_note_drop, sift_rs_ks_open_epoch,
    sift_rs_ks_refresh, sift_rs_ks_string, sift_rs_ks_word_codes,
};
use crate::host::types::CKeystoreNeed;
use crate::ks::{
    vs_false_2, vs_false_3, vs_false_5, vs_noop_3, vs_noop_6, vs_refuse_1, vs_refuse_4,
    vs_refuse_5, vs_refuse_6, vs_refuse_6i, vs_refuse_ibld,
};
use crate::leaves::access;
use crate::pg_prim::sift_cpg_get_attname;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCDict, SiftCcPolicy, SiftKeyStore};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
const KS_TAM_FNS: [*const c_void; 14] = [
    (vs_noop_6 as *const u8).cast(),
    (vs_noop_3 as *const u8).cast(),
    (vs_false_2 as *const u8).cast(),
    (vs_false_5 as *const u8).cast(),
    (vs_false_2 as *const u8).cast(),
    (vs_false_3 as *const u8).cast(),
    (vs_false_2 as *const u8).cast(),
    (vs_false_5 as *const u8).cast(),
    (vs_refuse_5 as *const u8).cast(),
    (vs_refuse_6 as *const u8).cast(),
    (vs_refuse_4 as *const u8).cast(),
    (vs_refuse_6i as *const u8).cast(),
    (vs_refuse_1 as *const u8).cast(),
    (vs_refuse_ibld as *const u8).cast(),
];
pub unsafe extern "C" fn sift_rs_ks_tam_fns(fns: *mut *mut c_void) {
    unsafe { crate::common::write_fn_table(fns, &KS_TAM_FNS) };
}
pub unsafe fn ks_dep_scan(
    oid: u32,
    rev: bool,
    deptype: u8,
    zsub: bool,
    zrsub: bool,
) -> Result<std::vec::Vec<u32>, SiftError> {
    let (mut arr, mut n) = (ptr::null_mut(), 0);
    unsafe {
        host_result!(crate::ks::sift_ks_scan_dependencies(
            1259, oid, rev, deptype, zsub, zrsub, &mut arr, &mut n,
        ))?;
        let out = sift_pg_base::guard::opt_slice(arr, n.max(0) as usize).to_vec();
        if !arr.is_null() {
            sift_cpg_pfree(arr.cast());
        }
        Ok(out)
    }
}
pub(super) unsafe fn ks_heap_stores(heapoid: u32) -> Result<std::vec::Vec<u32>, SiftError> {
    let deps = unsafe { ks_dep_scan(heapoid, true, b'a', true, true) }?;
    Ok(deps
        .into_iter()
        .filter(|&oid| unsafe { sift_keystore_is_store(oid) })
        .collect())
}
pub(super) unsafe fn ks_store_of_col(relid: u32, col: *const c_char) -> Result<bool, SiftError> {
    unsafe {
        if !sift_keystore_is_store(relid) {
            return Ok(false);
        }
        let an = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(relid, 1, o, eb)
        })?;
        let eq = !an.is_null()
            && core::ffi::CStr::from_ptr(an).to_bytes() == sift_pg_base::cstr::cstr_bytes(col);
        if !an.is_null() {
            sift_cpg_pfree(an.cast());
        }
        Ok(eq)
    }
}
pub unsafe fn ks_init_store(store: u32) -> Result<(), SiftError> {
    unsafe {
        let rel = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_table_open(store, 8, o, eb)
        })?;
        let res = sift_rs_ks_finish_layout(rel);
        sift_cpg_table_close(rel, NO_LOCK);
        res
    }
}
fn ks_relation_info(oid: u32) -> Result<crate::ks::KsRelation, SiftError> {
    let mut cq = crate::ks::KsRelation::default();
    unsafe { host_result!(crate::ks::sift_ks_relation(oid, &mut cq))? };
    Ok(cq)
}
pub(super) fn ks_comment_cstr(col: *const c_char, tbl: *const c_char) -> std::ffi::CString {
    unsafe {
        let cs = sift_pg_base::cstr::cstr_lossy(col);
        let ts = sift_pg_base::cstr::cstr_lossy(tbl);
        sift_pg_base::cstr::cstring_lossy(std::format!(
            "Scope key store of column \"{cs}\" of table \"{ts}\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: it goes with the last index that uses it, or with the table."
        ))
    }
}
pub unsafe fn sift_ks_drop_unused_for_heap_try(
    heapoid: u32,
    cleaned_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *cleaned_out = false;
            let heap = host_out(ptr::null_mut(), |o, eb| {
                access::sift_cm_try_open(heapoid as u64, ACCESS_SHARE_LOCK as i64, o, eb)
            })?;
            if heap.is_null() {
                return Ok(());
            }
            let res = (|| -> Result<(), SiftError> {
                host_result!(crate::ks::sift_ks_lock_catalog(heapoid))?;
                for store in ks_heap_stores(heapoid)? {
                    if ks_dep_scan(store, true, b'n', false, false)?.is_empty() {
                        host_result!(crate::ks::sift_ks_drop_relation(store))?;
                    }
                }
                Ok(())
            })();
            sift_cpg_table_close(heap.cast(), NO_LOCK);
            res?;
            *cleaned_out = true;
            Ok(())
        })
    }
}
unsafe fn ks_find_inner(heapoid: u32, attno: i16) -> Result<u32, SiftError> {
    unsafe {
        let col = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(heapoid, attno, o, eb)
        })?;
        for store in ks_heap_stores(heapoid)? {
            if ks_store_of_col(store, col)? {
                return Ok(store);
            }
        }
        Ok(0)
    }
}
pub unsafe fn sift_ks_ensure_one_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    attno: i16,
    pending_store_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *pending_store_out = 0;
            let hoid = sift_cpg_rel_oid(heap);
            let col = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_get_attname(hoid, attno, o, eb)
            })?;
            host_result!(crate::ks::sift_ks_lock_catalog(hoid))?;
            let mut store = ks_find_inner(hoid, attno)?;
            let hnsp = ks_relation_info(hoid)?.namespace_oid;
            if store == 0 {
                let mut pass = 0;
                loop {
                    let (mut name, mut cand) = (ptr::null_mut(), 0);
                    host_result!(crate::ks::sift_ks_candidate(
                        heap, col, pass, hnsp, &mut name, &mut cand,
                    ))?;
                    if cand == 0 {
                        break;
                    }
                    if ks_store_of_col(cand, col)? {
                        store = cand;
                        break;
                    }
                    pass += 1;
                }
                if store != 0 {
                    host_result!(crate::ks::sift_ks_depend(store, hoid, b'a'))?;
                    crate::ks::sift_ks_advance_command()?;
                    ks_init_store(store)?;
                }
            }
            if store == 0 {
                let mut pending = false;
                host_result!(crate::ks::sift_ks_create(
                    heap,
                    col,
                    index,
                    &mut store,
                    &mut pending,
                ))?;
                host_result!(crate::ks::sift_ks_depend(store, hoid, b'a'))?;
                let comm = ks_comment_cstr(col, sift_cpg_rel_name(heap));
                crate::ks::sift_ks_comment(store, comm.as_ptr())?;
                if pending {
                    *pending_store_out = store;
                } else {
                    ks_init_store(store)?;
                }
            }
            let ioid = sift_cpg_rel_oid(index);
            if !ks_dep_scan(ioid, false, b'n', false, false)?.contains(&store) {
                host_result!(crate::ks::sift_ks_depend(ioid, store, b'n'))?;
                crate::ks::sift_ks_advance_command()?;
            }
            #[cfg(feature = "testing")]
            host_result!(crate::ks::sift_ks_wait_lock())?;
            Ok(())
        })
    }
}
pub unsafe fn sift_ks_init_store_if_exists_try(store: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            if ks_relation_info(store)?.found {
                ks_init_store(store)?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_ks_follow_owner_try(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let cq = ks_relation_info(heapoid)?;
            if !cq.found {
                return Ok(());
            }
            for store in ks_heap_stores(heapoid)? {
                let sq = ks_relation_info(store)?;
                if sq.found && sq.owner != cq.owner {
                    host_result!(crate::ks::sift_ks_change_owner(store, cq.owner))?;
                }
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_ks_follow_names_try(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let heap = host_out(ptr::null_mut(), |o, eb| {
                access::sift_cm_try_open(heapoid as u64, ACCESS_SHARE_LOCK as i64, o, eb)
            })?;
            if heap.is_null() {
                return Ok(());
            }
            let res = (|| -> Result<(), SiftError> {
                let nsp = ks_relation_info(heapoid)?.namespace_oid;
                for store in ks_heap_stores(heapoid)? {
                    let was = ks_relation_info(store)?.namespace_oid;
                    let col = host_out(ptr::null_mut(), |o, eb| {
                        sift_cpg_get_attname(store, 1, o, eb)
                    })?;
                    let cur_name = crate::am::relation_access::sift_r3_lock_rel_name_try(store)?;
                    let mut target: *mut c_char = ptr::null_mut();
                    let mut pass = 0;
                    loop {
                        let (mut cand, mut existing) = (ptr::null_mut(), 0);
                        host_result!(crate::ks::sift_ks_candidate(
                            heap.cast(),
                            col,
                            pass,
                            nsp,
                            &mut cand,
                            &mut existing,
                        ))?;
                        if crate::host::f1::sift_rs_ks_name_matches(was, nsp, cand, cur_name) {
                            break;
                        }
                        if existing == 0 {
                            target = cand;
                            break;
                        }
                        pass += 1;
                    }
                    if target.is_null() {
                        continue;
                    }
                    let rename = if core::ffi::CStr::from_ptr(target).to_bytes()
                        != sift_pg_base::cstr::cstr_bytes(cur_name)
                    {
                        target
                    } else {
                        ptr::null_mut()
                    };
                    host_result!(crate::ks::sift_ks_rename(store, was, nsp, rename))?;
                    let comm = ks_comment_cstr(col, sift_cpg_rel_name(heap.cast()));
                    crate::ks::sift_ks_comment(store, comm.as_ptr())?;
                }
                Ok(())
            })();
            sift_cpg_table_close(heap.cast(), ACCESS_SHARE_LOCK);
            res
        })
    }
}
pub unsafe fn sift_ks_find_try(
    heapoid: u32,
    attno: i16,
    out_oid: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out_oid = ks_find_inner(heapoid, attno)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_ks_collect_all_drop_heaps_try(
    heaps_out: &mut *mut u32,
    n_out: *mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let (mut stores, mut nstores) = (ptr::null_mut(), 0);
            host_result!(crate::ks::sift_ks_drop_candidates(
                &mut stores,
                &mut nstores
            ))?;
            let store_vec =
                sift_pg_base::guard::opt_slice(stores, nstores.max(0) as usize).to_vec();
            if !stores.is_null() {
                sift_cpg_pfree(stores.cast());
            }
            let mut heaps = std::vec::Vec::<u32>::new();
            for sid in store_vec {
                let hs = ks_dep_scan(sid, false, b'a', false, false)?;
                if let Some(&h) = hs.first()
                    && h != 0
                {
                    heaps.push(h);
                }
            }
            if heaps.is_empty() {
                *heaps_out = ptr::null_mut();
                *n_out = 0;
                return Ok(());
            }
            let arr = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_palloc(
                    sift_cpg_mcxt_current().cast(),
                    heaps.len() * core::mem::size_of::<u32>(),
                    false,
                    o,
                    eb,
                )
            })?;
            sift_pg_base::guard::write_slice(arr.cast::<u32>(), heaps.as_ref());
            *heaps_out = arr.cast();
            *n_out = heaps.len();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_keystore_is_store(relid: u32) -> bool {
    let mut c = crate::ks::KsRelation::default();
    unsafe { pg_global::call(|eb| crate::ks::sift_ks_relation(relid, &mut c, eb)) };
    c.found && c.is_store
}
pub unsafe extern "C" fn sift_keystore_open(store: u32, lock: c_int) -> *mut SiftKeyStore {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            sift_rs_ks_open_epoch(store, lock, 0, core::ptr::from_mut(out).cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_close(ks: *mut SiftKeyStore) {
    unsafe { pg_global::result(|| sift_rs_ks_close(ks.cast())) };
}
pub unsafe extern "C" fn sift_keystore_refresh(ks: *mut SiftKeyStore) {
    unsafe { pg_global::result(|| sift_rs_ks_refresh(ks.cast())) };
}
pub unsafe extern "C" fn sift_keystore_string(
    ks: *mut SiftKeyStore,
    code: u32,
    len: *mut u32,
) -> *const c_char {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            sift_rs_ks_string(ks.cast(), code, len, out)
        })
    }
}
pub unsafe extern "C" fn sift_keystore_find_code(
    ks: *mut SiftKeyStore,
    s: *const c_char,
    len: u32,
) -> i64 {
    unsafe { pg_global::result_out(-1, |out| sift_rs_ks_find_code(ks.cast(), s, len, out)) }
}
pub unsafe extern "C" fn sift_keystore_word_codes(
    ks: *mut SiftKeyStore,
    words: *const i64,
    nwords: u32,
    out_ptr: *mut *mut i64,
    nout: *mut u32,
    cap: *mut u32,
    all_matched: *mut bool,
    limit: u32,
) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_ks_word_codes(
                ks.cast(),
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
    ks: *mut SiftKeyStore,
    batch: *const SiftCDict,
    pol: *const SiftCcPolicy,
    map: *mut u32,
) -> u32 {
    unsafe {
        pg_global::result_out(0, |out| {
            sift_rs_ks_intern(ks.cast(), batch.cast(), pol.cast(), map, out)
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
    needs: *mut sift_abi::PgList,
    heap: *mut HostRel,
    attno: i16,
) -> *mut sift_abi::PgList {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap, ptr::null_mut(), |out| {
            let p = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_palloc(
                    sift_cpg_mcxt_current().cast(),
                    core::mem::size_of::<CKeystoreNeed>(),
                    false,
                    o,
                    eb,
                )
            })?;
            *p.cast::<CKeystoreNeed>() = CKeystoreNeed {
                heap,
                relid: sift_cpg_rel_oid(heap),
                attno,
                _pad: 0,
            };
            *out = host_out(ptr::null_mut(), |o, eb| {
                crate::ks::sift_ks_append_need(needs, p.cast(), o, eb)
            })?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_keystore_ensure_all(
    needs: *mut sift_abi::PgList,
    index: *mut HostRel,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            let (mut arr, mut len) = (ptr::null_mut(), 0);
            host_result!(crate::ks::sift_ks_needs(needs, &mut arr, &mut len))?;
            if len == 0 {
                return Ok(());
            }
            let res = host_result!(sift_rs_ks_ensure_all(arr, len as usize, index));
            sift_cpg_pfree(arr.cast());
            res
        });
    }
}
pub unsafe extern "C" fn sift_keystore_note_drop(heapoid: u32) {
    unsafe { pg_global::result(|| sift_rs_ks_note_drop(heapoid)) };
}
pub unsafe extern "C" fn sift_keystore_finish_drops() -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_ks_finish_drops(out)) }
}
pub unsafe fn sift_keystore_follow_owner(heapoid: u32) {
    unsafe { pg_global::result(|| sift_rs_ks_follow_owner(heapoid)) };
}
pub unsafe fn sift_keystore_follow_names(heapoid: u32) {
    unsafe { pg_global::result(|| sift_rs_ks_follow_names(heapoid)) };
}
