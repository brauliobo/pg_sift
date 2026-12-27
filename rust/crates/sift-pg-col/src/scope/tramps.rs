//! C-caller trampolines for `col_scope_decl.c` and `col_scope_make.c`.

use crate::leaves::access;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use sift_abi::{HostMemCtx, HostRel, SiftStatus};

use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FORMAT_MAJOR, cm_peek_format, cm_rel_info,
    sift_cpg_index_close, sift_cpg_rel_oid,
};
use crate::am::tramps::{sift_col_is_index, sift_col_options_row_key};

use crate::pg_rs_call_out;
use crate::scope::decl::{
    SiftScopeLegC, sift_rs_scope_legs_find, sift_rs_scope_path_index, sift_rs_scope_resolve,
    sift_rs_scope_stamp_key, sift_rs_scope_stamp_key_of,
};
use crate::scope::journal::{
    SiftConnKeysC, SiftConnStampC, sift_rs_scope_changed, sift_rs_scope_has_journal,
    sift_rs_scope_start, sift_rs_scope_take, sift_rs_scope_vouch,
};
use crate::scope::make::{sift_rs_scope_journal_drop_unused, sift_rs_scope_journals_validate};
use crate::scope::stale::{
    sift_rs_scope_floor_stale, sift_rs_scope_stale_begin, sift_rs_scope_stale_end,
};

use crate::abi::consts::SIFT_SEG_SCOPE;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fact_oid(owner: *mut c_void) -> u32 {
    let info = unsafe { cm_rel_info(owner.cast()) };
    if info.heap_oid != 0 {
        info.heap_oid
    } else {
        unsafe { sift_cpg_rel_oid(owner.cast()) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_is_journal(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut oc_res: *mut c_void = ptr::null_mut();
            let st =
                access::sift_cm_try_open(oid as u64, ACCESS_SHARE_LOCK as i64, &mut oc_res, eb);
            if st != SiftStatus::Ok || oc_res.is_null() {
                return st;
            }
            let idx = oc_res;
            let mut ctid = false;
            if sift_col_is_index(idx.cast())
                && core::ffi::CStr::from_ptr(sift_col_options_row_key(idx.cast())).to_bytes()
                    == b"ctid"
            {
                match cm_peek_format(idx.cast(), eb) {
                    Ok((_, maj, _)) => ctid = maj == SIFT_FORMAT_MAJOR as u16,
                    Err(s) => {
                        sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK);
                        return s;
                    }
                }
            }
            sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK);
            *out = ctid;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_relation_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const c_void,
    rel: *mut *mut HostRel,
    member: *mut i16,
    scope_key: *mut i16,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |out| {
            sift_rs_scope_path_index(heap, index, s, 0, rel, member, scope_key, out)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_hop_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const c_void,
    hop: c_int,
    rel: *mut *mut HostRel,
    a: *mut i16,
    b: *mut i16,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |out| {
            sift_rs_scope_path_index(heap, index, s, hop, rel, a, b, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_resolve(
    heap: *mut HostRel,
    index: *mut HostRel,
    sticky: bool,
    make: c_int,
) {
    unsafe { pg_result(index, || sift_rs_scope_resolve(heap, index, sticky, make)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stamp_key_of(index: *mut HostRel, ord: c_int) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            sift_rs_scope_stamp_key_of(index, ord, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stamp_key(index: *mut HostRel) -> bool {
    unsafe { pg_result_out(index, false, |out| sift_rs_scope_stamp_key(index, out)) }
}

pub unsafe extern "C" fn sift_scope_legs_find(
    index: *mut HostRel,
    scope: c_int,
    legs: *mut SiftScopeLegC,
) -> c_int {
    unsafe {
        pg_result_out(index, 0, |out| {
            sift_rs_scope_legs_find(index, scope, legs, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_has_journal(index: *mut HostRel, scope: c_int) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            sift_rs_scope_has_journal(index, scope, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_take(
    index: *mut HostRel,
    scope: c_int,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            sift_rs_scope_take(index, scope, snap, stamp.cast(), out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_vouch(
    index: *mut HostRel,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            sift_rs_scope_vouch(index, scope, stamp.cast(), snap, out)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_changed(
    index: *mut HostRel,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    out_keys: *mut SiftConnKeysC,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            sift_rs_scope_changed(
                index,
                scope,
                stamp.cast(),
                snap,
                cap,
                keys,
                nkeys,
                km,
                out_keys.cast(),
                out,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_start(
    _heap: *mut sift_abi::HostRel,
    index: *mut HostRel,
    read_after: bool,
) {
    unsafe { pg_result(index, || sift_rs_scope_start(index, read_after)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stale_begin(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_scope_stale_begin(index, mcxt, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_stale(st: *mut c_void) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_scope_floor_stale(st, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stale(
    st: *mut c_void,
    seg: *const crate::host::types::SiftColSegmentC,
) -> bool {
    let flags = unsafe { (*seg).entry.flags };
    (flags & SIFT_SEG_SCOPE) != 0 && unsafe { sift_scope_floor_stale(st) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stale_end(st: *mut c_void) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_scope_stale_end(st)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_drop_unused() {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_scope_journal_drop_unused()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journals_validate() {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_scope_journals_validate()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_time_leaf(d: *const c_void, n: c_int) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), -1, |o| {
            crate::scope::decl::sift_rs_scope_time_leaf(d, n, o)
        })
    }
}

pub unsafe extern "C" fn sift_scope_pairs_multiset(i: *mut c_void, s: *const c_void) -> bool {
    unsafe {
        pg_result_out(i.cast(), false, |o| {
            crate::scope::decl::sift_rs_scope_pairs_multiset(i.cast(), s, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_managed(i: u32) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |o| {
            crate::scope::make::sift_rs_scope_journal_managed(i, o)
        })
    }
}

pub unsafe fn sift_scope_journal_index(r: *mut c_void, m: i16, k: i16, bt: u32) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |o| {
            crate::scope::make::sift_rs_scope_journal_index(r.cast(), m, k, bt, o)
        })
    }
}

pub unsafe fn sift_scope_hop_journal(r: *mut c_void, h: c_int, a: i16, b: i16, bt: u32) -> u32 {
    unsafe {
        pg_rs_call_out(r.cast(), 0, |o, eb| {
            crate::scope::make::sift_rs_scope_hop_journal(r.cast(), h, a, b, bt, o, eb)
        })
    }
}

pub unsafe fn scope_users_vec(
    index: u32,
    eb: *mut sift_abi::SiftErrBuf,
) -> Result<std::vec::Vec<u32>, SiftStatus> {
    let (arr, n) = match unsafe { crate::ks_host::ks_dep_scan(index, true, b'n', true, false, eb) }
    {
        Ok(v) => v,
        Err(s) => return Err(s),
    };
    let mut scope_am = 0;
    let mut idx_rel = 0;
    let st = unsafe { super::ffi::sift_sc_am(&mut scope_am, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let st = unsafe { super::ffi::sift_sc_index_heap(index, true, &mut idx_rel, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut users = std::vec::Vec::new();
    for i in 0..n {
        let oid = unsafe { *arr.add(i) };
        let mut qk = crate::ks_host::KsRelation::default();
        let st = unsafe { crate::ks_host::sift_ks_relation(oid, &mut qk, eb) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !qk.found || qk.kind != b'i' {
            continue;
        }
        let mut user = ptr::null_mut();
        let st = unsafe {
            crate::am::relation_access::sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, &mut user, eb)
        };
        if st != SiftStatus::Ok {
            if !arr.is_null() {
                unsafe { crate::am::relation_access::sift_cpg_pfree(arr.cast()) };
            }
            return Err(st);
        }
        let uinfo = unsafe { cm_rel_info(user) };
        let ok = unsafe { sift_col_is_index(user) }
            || (uinfo.am == scope_am && uinfo.heap_oid != idx_rel);
        if ok {
            let mut present = false;
            if unsafe { super::ffi::sift_sc_has_specs(user, &mut present, eb) } == SiftStatus::Ok
                && present
            {
                users.push(oid);
            }
        }
        unsafe { sift_cpg_index_close(user, ACCESS_SHARE_LOCK) };
    }
    if !arr.is_null() {
        unsafe { crate::am::relation_access::sift_cpg_pfree(arr.cast()) };
    }
    Ok(users)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_users(index: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let users = match scope_users_vec(index, eb) {
                Ok(v) => v,
                Err(s) => return s,
            };
            crate::track::host::sift_r3_th_oid_list_make(
                users.as_ptr(),
                users.len() as c_int,
                out,
                eb,
            )
        })
    }
}
