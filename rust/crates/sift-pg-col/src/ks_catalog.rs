use crate::am::relation_access::sift_cpg_pfree;
use crate::common::run_err;
use crate::host::f1::{
    sift_rs_ks_close, sift_rs_ks_ensure_all, sift_rs_ks_find, sift_rs_ks_find_code, sift_rs_ks_finish_drops,
    sift_rs_ks_follow_names, sift_rs_ks_follow_owner, sift_rs_ks_intern, sift_rs_ks_note_drop, sift_rs_ks_open_epoch,
    sift_rs_ks_refresh, sift_rs_ks_string, sift_rs_ks_word_codes,
};
use crate::host::types::CKeystoreNeed;
use crate::ks::{
    KsRelation, ks_change_owner, ks_comment, ks_depend, ks_drop_relation, ks_lock_catalog, sift_ks_advance_command,
    sift_ks_finish_layout_try, vs_false_2, vs_false_3, vs_false_5, vs_noop_3, vs_noop_6, vs_refuse_1, vs_refuse_4,
    vs_refuse_5, vs_refuse_6, vs_refuse_6i, vs_refuse_ibld,
};
use crate::pg_prim::sift_cpg_get_attname;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCDict, SiftCcPolicy, SiftKeyStore};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, RelFields, TableRel};
use std::ffi::CString;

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
    // SAFETY: C caller guarantees `fns` has space for 14 table AM function pointers.
    unsafe { fns.cast::<*const c_void>().copy_from_nonoverlapping(KS_TAM_FNS.as_ptr(), KS_TAM_FNS.len()) };
}

fn pg_attname(relid: u32, attno: i16) -> Result<Option<CString>, SiftError> {
    // SAFETY: `sift_cpg_get_attname` returns a `palloc`'d C string or null.
    unsafe {
        let p = host_out(ptr::null_mut(), |o, eb| sift_cpg_get_attname(relid, attno, o, eb))?;
        if p.is_null() {
            return Ok(None);
        }
        let s = CStr::from_ptr(p).to_owned();
        sift_cpg_pfree(p.cast());
        Ok(Some(s))
    }
}

fn ks_candidate(heap: &HostRel, col: &CStr, pass: i32, nsp: u32) -> Result<(*mut c_char, u32), SiftError> {
    // SAFETY: `heap` is an open relation and `col` is NUL-terminated.
    host_out((ptr::null_mut(), 0), |(name, oid), eb| unsafe {
        crate::ks::sift_ks_candidate(heap.as_ptr(), col.as_ptr(), pass, nsp, name, oid, eb)
    })
}

pub fn ks_dep_scan(oid: u32, rev: bool, deptype: u8, zsub: bool, zrsub: bool) -> Result<Vec<u32>, SiftError> {
    let (mut arr, mut n) = (ptr::null_mut(), 0);
    // SAFETY: `sift_ks_scan_dependencies` allocates `arr` of `n` OIDs in the current context.
    unsafe {
        host_result!(crate::ks::sift_ks_scan_dependencies(1259, oid, rev, deptype, zsub, zrsub, &mut arr, &mut n,))?;
        let out = opt_slice(arr, n.max(0) as usize).to_vec();
        if !arr.is_null() {
            sift_cpg_pfree(arr.cast());
        }
        Ok(out)
    }
}

fn ks_relation_info(oid: u32) -> Result<KsRelation, SiftError> {
    let mut cq = KsRelation::default();
    // SAFETY: `cq` is a valid out-struct.
    unsafe { host_result!(crate::ks::sift_ks_relation(oid, &mut cq))? };
    Ok(cq)
}

fn ks_is_store(oid: u32) -> Result<bool, SiftError> {
    let cq = ks_relation_info(oid)?;
    Ok(cq.found && cq.is_store)
}

fn ks_heap_stores(heapoid: u32) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    for oid in ks_dep_scan(heapoid, true, b'a', true, true)? {
        if ks_is_store(oid)? {
            out.push(oid);
        }
    }
    Ok(out)
}

fn ks_store_of_col(relid: u32, col: &CStr) -> Result<bool, SiftError> {
    Ok(ks_is_store(relid)? && pg_attname(relid, 1)?.as_deref() == Some(col))
}

fn ks_init_store(store: u32) -> Result<(), SiftError> {
    let rel = OpenRel::<TableRel>::open(store, LockMode::ACCESS_EXCLUSIVE)?;
    sift_ks_finish_layout_try(&rel)?;
    rel.keep_lock();
    Ok(())
}

fn ks_comment_cstr(col: &str, tbl: &str) -> CString {
    sift_pg_base::cstr::cstring_lossy(format!(
        "Scope key store of column \"{col}\" of table \"{tbl}\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: it goes with the last index that uses it, or with the table."
    ))
}

pub fn sift_ks_drop_unused_for_heap_try(heapoid: u32, cleaned_out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        *cleaned_out = false;
        let Some(heap) = OpenRel::<HostRel>::existing(heapoid, LockMode::ACCESS_SHARE)? else {
            return Ok(());
        };
        ks_lock_catalog(heapoid)?;
        for store in ks_heap_stores(heapoid)? {
            if ks_dep_scan(store, true, b'n', false, false)?.is_empty() {
                ks_drop_relation(store)?;
            }
        }
        heap.keep_lock();
        *cleaned_out = true;
        Ok(())
    })
}

fn ks_find_inner(heapoid: u32, attno: i16) -> Result<u32, SiftError> {
    let Some(col) = pg_attname(heapoid, attno)? else { return Ok(0) };
    for store in ks_heap_stores(heapoid)? {
        if ks_store_of_col(store, &col)? {
            return Ok(store);
        }
    }
    Ok(0)
}

fn ks_ensure_one(heap: &HostRel, index: &HostRel, attno: i16) -> Result<u32, SiftError> {
    let hoid = heap.oid();
    let col = pg_attname(hoid, attno)?.unwrap_or_default();
    ks_lock_catalog(hoid)?;
    let mut store = ks_find_inner(hoid, attno)?;
    let hnsp = ks_relation_info(hoid)?.namespace_oid;
    if store == 0 {
        for pass in 0.. {
            let (_, cand) = ks_candidate(heap, &col, pass, hnsp)?;
            if cand == 0 {
                break;
            }
            if ks_store_of_col(cand, &col)? {
                store = cand;
                break;
            }
        }
        if store != 0 {
            ks_depend(store, hoid, b'a')?;
            sift_ks_advance_command()?;
            ks_init_store(store)?;
        }
    }
    let mut pending_store = 0;
    if store == 0 {
        let mut pending = false;
        // SAFETY: `heap` and `index` are open relations and `col` is NUL-terminated.
        unsafe {
            host_result!(crate::ks::sift_ks_create(
                heap.as_ptr(),
                col.as_ptr(),
                index.as_ptr(),
                &mut store,
                &mut pending,
            ))?;
        }
        ks_depend(store, hoid, b'a')?;
        let comm = ks_comment_cstr(&col.to_string_lossy(), &heap.name());
        ks_comment(store, &comm)?;
        if pending {
            pending_store = store;
        } else {
            ks_init_store(store)?;
        }
    }
    let ioid = index.oid();
    if !ks_dep_scan(ioid, false, b'n', false, false)?.contains(&store) {
        ks_depend(ioid, store, b'n')?;
        sift_ks_advance_command()?;
    }
    #[cfg(feature = "testing")]
    // SAFETY: test hook taking no pointers.
    unsafe {
        host_result!(crate::ks::sift_ks_wait_lock())?
    };
    Ok(pending_store)
}

pub fn sift_ks_ensure_one_try(
    heap: &HostRel,
    index: &HostRel,
    attno: i16,
    pending_store_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        *pending_store_out = 0;
        *pending_store_out = ks_ensure_one(heap, index, attno)?;
        Ok(())
    })
}

pub fn sift_ks_init_store_if_exists_try(store: u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        if ks_relation_info(store)?.found {
            ks_init_store(store)?;
        }
        Ok(())
    })
}

pub fn sift_ks_follow_owner_try(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        let cq = ks_relation_info(heapoid)?;
        if !cq.found {
            return Ok(());
        }
        for store in ks_heap_stores(heapoid)? {
            let sq = ks_relation_info(store)?;
            if sq.found && sq.owner != cq.owner {
                ks_change_owner(store, cq.owner)?;
            }
        }
        Ok(())
    })
}

pub fn sift_ks_follow_names_try(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        let Some(heap) = OpenRel::<HostRel>::existing(heapoid, LockMode::ACCESS_SHARE)? else {
            return Ok(());
        };
        let nsp = ks_relation_info(heapoid)?.namespace_oid;
        for store in ks_heap_stores(heapoid)? {
            let was = ks_relation_info(store)?.namespace_oid;
            let col = pg_attname(store, 1)?.unwrap_or_default();
            // SAFETY: `cur_name` and `cand` are valid NUL-terminated C strings in the current context.
            unsafe {
                let cur_name = crate::am::relation_access::sift_r3_lock_rel_name_try(store)?;
                let mut target: *mut c_char = ptr::null_mut();
                for pass in 0.. {
                    let (cand, existing) = ks_candidate(&heap, &col, pass, nsp)?;
                    let named = !cand.is_null() && !cur_name.is_null();
                    if named
                        && crate::host::f1::sift_rs_ks_name_matches(
                            was,
                            nsp,
                            CStr::from_ptr(cand),
                            CStr::from_ptr(cur_name),
                        )
                    {
                        break;
                    }
                    if existing == 0 {
                        target = cand;
                        break;
                    }
                }
                if target.is_null() {
                    continue;
                }
                let rename = if CStr::from_ptr(target).to_bytes() != sift_pg_base::cstr::cstr_bytes(cur_name) {
                    target
                } else {
                    ptr::null_mut()
                };
                host_result!(crate::ks::sift_ks_rename(store, was, nsp, rename))?;
            }
            let comm = ks_comment_cstr(&col.to_string_lossy(), &heap.name());
            ks_comment(store, &comm)?;
        }
        Ok(())
    })
}

pub fn sift_ks_find_try(heapoid: u32, attno: i16, out_oid: &mut u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        *out_oid = ks_find_inner(heapoid, attno)?;
        Ok(())
    })
}

pub fn sift_ks_collect_all_drop_heaps_try(heaps: &mut Vec<u32>, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        let (mut stores, mut nstores) = (ptr::null_mut(), 0);
        // SAFETY: `sift_ks_drop_candidates` allocates `stores` of `nstores` OIDs in the current context.
        let stores = unsafe {
            host_result!(crate::ks::sift_ks_drop_candidates(&mut stores, &mut nstores))?;
            sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(stores, nstores.max(0) as usize))
        };
        for &sid in stores.as_deref().unwrap_or_default() {
            if let Some(&h) = ks_dep_scan(sid, false, b'a', false, false)?.first()
                && h != 0
            {
                heaps.push(h);
            }
        }
        Ok(())
    })
}

pub unsafe extern "C" fn sift_keystore_is_store(relid: u32) -> bool {
    let mut c = KsRelation::default();
    // SAFETY: C entry point with no Rust `Drop` frames on the stack.
    unsafe { pg_global::call(|eb| crate::ks::sift_ks_relation(relid, &mut c, eb)) };
    c.found && c.is_store
}

pub unsafe extern "C" fn sift_keystore_open(store: u32, lock: c_int) -> *mut SiftKeyStore {
    // SAFETY: C entry point with no Rust `Drop` frames on the stack.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_ks_open_epoch(store, lock, 0)?;
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_keystore_close(ks: *mut SiftKeyStore) {
    // SAFETY: C caller guarantees `ks` is null or a live `SiftKeyStore`.
    unsafe { pg_global::result(|| sift_rs_ks_close(ks.as_mut())) };
}

pub unsafe extern "C" fn sift_keystore_refresh(ks: *mut SiftKeyStore) {
    // SAFETY: C caller guarantees `ks` is a live `SiftKeyStore`.
    unsafe { pg_global::result(|| sift_rs_ks_refresh(&mut *ks)) };
}

pub unsafe extern "C" fn sift_keystore_string(ks: *mut SiftKeyStore, code: u32, len: *mut u32) -> *const c_char {
    // SAFETY: C caller guarantees `ks` is live and `len` is writable.
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            let key = sift_rs_ks_string(&mut *ks, code)?;
            (*len, *out) = (key.len() as u32, key.as_ptr().cast());
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_keystore_find_code(ks: *mut SiftKeyStore, s: *const c_char, len: u32) -> i64 {
    // SAFETY: C caller guarantees `ks` is live and `s` has `len` readable bytes.
    unsafe {
        pg_global::result_out(-1, |out| {
            *out = sift_rs_ks_find_code(&mut *ks, sift_pg_base::guard::opt_slice(s.cast(), len as usize))?;
            Ok(())
        })
    }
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
    // SAFETY: C caller guarantees all pointers are valid for this call.
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_ks_word_codes(&mut *ks, words, nwords, out_ptr, nout, cap, all_matched, limit, out, eb)
        })
    }
}

pub unsafe fn sift_keystore_intern(
    ks: sift_pg_base::pg::borrow::PgRef<'_, SiftKeyStore>,
    batch: &SiftCDict,
    pol: &SiftCcPolicy,
    map: &mut [u32],
) -> u32 {
    // The caller supplies one code per dictionary entry inside a PostgreSQL error frame.
    unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_rs_ks_intern(&mut *ks.as_ptr(), batch, Some(pol), map)?;
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_keystore_find(heap: *mut HostRel, attno: i16) -> u32 {
    // SAFETY: C caller guarantees `heap` is an open relation.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap, 0, |out| {
            *out = sift_rs_ks_find((*heap).oid(), attno)?;
            Ok(())
        })
    }
}

pub unsafe fn sift_keystore_need(
    needs: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    heap: &HostRel,
    attno: i16,
) -> *mut sift_abi::PgList {
    // SAFETY: caller guarantees `needs` is null or a valid `List *` with no `Drop` frames on the stack.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(heap.as_ptr(), ptr::null_mut(), |out| {
            let p = McxtRef::from_raw(ptr::null_mut()).alloc(CKeystoreNeed {
                heap: heap.as_ptr(),
                relid: heap.oid(),
                attno,
                _pad: 0,
            })?;
            *out = host_out(ptr::null_mut(), |o, eb| {
                crate::ks::sift_ks_append_need(needs.as_ptr().cast(), ptr::from_mut(p).cast(), o, eb)
            })?;
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_keystore_ensure_all(needs: *mut sift_abi::PgList, index: *mut HostRel) {
    // SAFETY: C caller guarantees `needs` is null or a valid `List *` and `index` is an open relation.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            let (mut arr, mut len) = (ptr::null_mut(), 0);
            host_result!(crate::ks::sift_ks_needs(needs, &mut arr, &mut len))?;
            if len == 0 {
                return Ok(());
            }
            let res = sift_rs_ks_ensure_all(sift_pg_base::guard::opt_slice(arr, len as usize), &*index);
            sift_cpg_pfree(arr.cast());
            res
        });
    }
}

pub unsafe extern "C" fn sift_keystore_note_drop(heapoid: u32) {
    // SAFETY: C entry point with no Rust `Drop` frames on the stack.
    unsafe { pg_global::result(|| sift_rs_ks_note_drop(heapoid)) };
}

pub unsafe extern "C" fn sift_keystore_finish_drops() -> bool {
    // SAFETY: C entry point with no Rust `Drop` frames on the stack.
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_ks_finish_drops()?;
            Ok(())
        })
    }
}

pub unsafe fn sift_keystore_follow_owner(heapoid: u32) {
    // SAFETY: caller guarantees no Rust `Drop` frames on the stack (called under `guard`).
    unsafe { pg_global::result(|| sift_rs_ks_follow_owner(heapoid)) };
}

pub unsafe fn sift_keystore_follow_names(heapoid: u32) {
    // SAFETY: caller guarantees no Rust `Drop` frames on the stack.
    unsafe { pg_global::result(|| sift_rs_ks_follow_names(heapoid)) };
}
