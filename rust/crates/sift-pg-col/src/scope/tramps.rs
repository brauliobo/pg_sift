use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FORMAT_MAJOR, cm_peek_format, cm_rel_info, sift_cpg_index_close,
};
use crate::am::tramps::{sift_col_is_index, sift_col_options_row_key};
use crate::leaves::access;
use crate::scope::decl::{
    SiftScopeLegC, sift_rs_scope_legs_find, sift_rs_scope_path_index, sift_rs_scope_resolve, sift_rs_scope_stamp_key,
    sift_rs_scope_stamp_key_of,
};
use crate::scope::journal::{
    ScopeStamps, SiftConnKeysC, SiftConnStampC, sift_rs_scope_changed, sift_rs_scope_has_journal, sift_rs_scope_start,
    sift_rs_scope_take, sift_rs_scope_vouch,
};
use crate::scope::make::{sift_rs_scope_journal_drop_unused, sift_rs_scope_journals_validate};
use crate::scope::stale::{sift_rs_scope_floor_stale, sift_rs_scope_stale_begin, sift_rs_scope_stale_end};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftKeyMap, SiftScopeSpec, SiftScopeStale};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe extern "C" fn sift_scope_fact_oid(owner: *mut sift_abi::HostRel) -> u32 {
    let info = unsafe { cm_rel_info(owner) };
    if info.heap_oid != 0 { info.heap_oid } else { unsafe { (*owner).oid() } }
}
pub unsafe extern "C" fn sift_scope_is_journal(oid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let idx = host_out(ptr::null_mut(), |o, eb| {
                access::sift_cm_try_open(oid as u64, ACCESS_SHARE_LOCK as i64, o, eb)
            })?;
            if idx.is_null() {
                return Ok(());
            }
            let res = if sift_col_is_index(idx.cast())
                && sift_pg_base::cstr::cstr_bytes(sift_col_options_row_key(idx.cast())) == b"ctid"
            {
                cm_peek_format(&*idx.cast::<sift_abi::HostRel>()).map(|(_, maj, _)| maj == SIFT_FORMAT_MAJOR as u16)
            } else {
                Ok(false)
            };
            sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK);
            *out = res?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_scope_relation_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const SiftScopeSpec,
    rel: *mut *mut HostRel,
    member: *mut i16,
    scope_key: *mut i16,
) -> u32 {
    unsafe { sift_scope_hop_index(heap, index, s, 0, rel, member, scope_key) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_scope_hop_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const SiftScopeSpec,
    hop: c_int,
    rel: *mut *mut HostRel,
    a: *mut i16,
    b: *mut i16,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |out| {
            let (r, ra, rb, bt) = sift_rs_scope_path_index(&*heap, &*index, &*s, hop)?;
            *rel = r.map_or(ptr::null_mut(), sift_pg_base::pg::OpenRel::into_raw);
            *a = ra;
            *b = rb;
            *out = bt;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_scope_resolve(heap: *mut HostRel, index: *mut HostRel, sticky: bool, make: c_int) {
    unsafe { pg_result(index, || sift_rs_scope_resolve(&*heap, &*index, sticky, make)) };
}
pub unsafe extern "C" fn sift_scope_stamp_key_of(index: *mut HostRel, ord: c_int) -> bool {
    unsafe { pg_result_out(index, false, |out| sift_rs_scope_stamp_key_of(&*index, ord, out)) }
}
pub unsafe fn sift_scope_stamp_key(index: &HostRel) -> bool {
    unsafe { pg_result_out(index.as_ptr(), false, |out| sift_rs_scope_stamp_key(index, out)) }
}
pub unsafe fn sift_scope_legs_find(index: *mut HostRel, scope: c_int, legs: *mut SiftScopeLegC) -> c_int {
    unsafe { pg_result_out(index, 0, |out| sift_rs_scope_legs_find(&*index, scope, legs, out)) }
}
pub unsafe extern "C" fn sift_scope_has_journal(index: *mut HostRel, scope: c_int) -> bool {
    unsafe { pg_result_out(index, false, |out| sift_rs_scope_has_journal(&*index, scope, out)) }
}
pub unsafe extern "C" fn sift_scope_take(
    index: *mut HostRel,
    scope: c_int,
    snap: *mut HostSnap,
    stamp: *mut SiftConnStampC,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            let mut stamps = ScopeStamps::default();
            let result = sift_rs_scope_take(&*index, scope, &*snap, &mut stamps, out);
            stamp.cast::<ScopeStamps>().write_unaligned(stamps);
            result
        })
    }
}
pub unsafe extern "C" fn sift_scope_vouch(
    index: *mut HostRel,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            sift_rs_scope_vouch(&*index, scope, &stamp.cast::<ScopeStamps>().read_unaligned(), &*snap, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_scope_changed(
    index: *mut HostRel,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut SiftKeyMap,
    out_keys: *mut SiftConnKeysC,
) -> c_int {
    unsafe {
        pg_result_out(index, SIFT_CONN_NO_JOURNAL, |out| {
            let (k, why) = sift_rs_scope_changed(
                &*index,
                scope,
                &stamp.cast::<ScopeStamps>().read_unaligned(),
                &*snap,
                cap,
                (!keys.is_null()).then(|| sift_pg_base::guard::opt_slice(keys, nkeys as usize)),
                km.as_ref(),
            )?;
            *out_keys = k;
            *out = why;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_scope_start(_heap: *mut HostRel, index: *mut HostRel, read_after: bool) {
    unsafe { pg_result(index, || sift_rs_scope_start(&*index, read_after)) };
}
pub unsafe fn sift_scope_stale_begin(index: &HostRel, mcxt: *mut HostMemCtx) -> *mut SiftScopeStale {
    unsafe {
        pg_result_out(index.as_ptr(), ptr::null_mut(), |out| {
            sift_rs_scope_stale_begin(index, mcxt, core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe fn sift_scope_floor_stale(st: *mut SiftScopeStale) -> bool {
    unsafe { pg_result_out(ptr::null_mut(), false, |out| sift_rs_scope_floor_stale(st.cast(), out)) }
}
pub unsafe fn sift_scope_stale(st: *mut SiftScopeStale, seg: *const crate::host::types::SiftColSegmentC) -> bool {
    let flags = unsafe { (*seg).entry.flags };
    (flags & SIFT_SEG_SCOPE) != 0 && unsafe { sift_scope_floor_stale(st) }
}
pub unsafe fn sift_scope_stale_end(st: *mut SiftScopeStale) {
    unsafe { pg_global::result(|| sift_rs_scope_stale_end(st.cast())) };
}
pub unsafe extern "C" fn sift_scope_journal_drop_unused() {
    unsafe { pg_global::result(|| sift_rs_scope_journal_drop_unused()) };
}
pub unsafe extern "C" fn sift_scope_journals_validate() {
    unsafe { pg_global::result(|| sift_rs_scope_journals_validate()) };
}
pub unsafe extern "C" fn sift_scope_time_leaf(d: *const sift_abi::ffi::CSiftColDef, n: c_int) -> c_int {
    unsafe { pg_result_out(ptr::null_mut(), -1, |o| crate::scope::decl::sift_rs_scope_time_leaf(d.cast(), n, o)) }
}
pub unsafe fn sift_scope_pairs_multiset(i: *mut c_void, s: *const c_void) -> bool {
    unsafe {
        pg_result_out(i.cast(), false, |o| {
            *o = crate::scope::decl::sift_rs_scope_pairs_multiset(&*i.cast(), &*s.cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_scope_journal_managed(i: u32) -> bool {
    unsafe { pg_global::result_out(false, |o| crate::scope::make::sift_rs_scope_journal_managed(i, o)) }
}
pub unsafe fn sift_scope_journal_index(r: *mut c_void, m: i16, k: i16, bt: u32) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |o| {
            crate::scope::make::sift_rs_scope_journal_index(&*r.cast::<sift_abi::HostRel>(), m, k, bt, o)
        })
    }
}
pub unsafe fn sift_scope_hop_journal(r: *mut c_void, h: c_int, a: i16, b: i16, bt: u32) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |o| {
            *o = crate::scope::make::sift_rs_scope_hop_journal(&*r.cast::<sift_abi::HostRel>(), h, a, b, bt)?;
            Ok(())
        })
    }
}
pub unsafe fn scope_users_vec(index: u32) -> Result<std::vec::Vec<u32>, SiftError> {
    let arr = crate::ks::ks_dep_scan(index, true, b'n', true, false)?;
    let scope_am = host_out(0u32, |o, eb| unsafe { super::ffi::sift_sc_am(o, eb) })?;
    let idx_rel = super::ffi::sift_sc_index_heap(index, true)?;
    let mut users = std::vec::Vec::new();
    for oid in arr {
        let mut qk = crate::ks::KsRelation::default();
        unsafe { host_result!(crate::ks::sift_ks_relation(oid, &mut qk))? };
        if !qk.found || qk.kind != b'i' {
            continue;
        }
        let user = host_out(ptr::null_mut(), |o, eb| unsafe {
            crate::am::relation_access::sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, o, eb)
        })?;
        let uinfo = unsafe { cm_rel_info(user) };
        let ok = unsafe { sift_col_is_index(user) } || (uinfo.am == scope_am && uinfo.heap_oid != idx_rel);
        if ok && host_out(false, |o, eb| unsafe { super::ffi::sift_sc_has_specs(user, o, eb) })? {
            users.push(oid);
        }
        unsafe { sift_cpg_index_close(user, ACCESS_SHARE_LOCK) };
    }
    Ok(users)
}
pub unsafe extern "C" fn sift_scope_users(index: u32) -> *mut sift_abi::PgList {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let users = scope_users_vec(index)?;
            *out = host_out(ptr::null_mut(), |o, eb| {
                crate::track::host::sift_r3_th_oid_list_make(users.as_ptr(), users.len() as c_int, o, eb)
            })?;
            Ok(())
        })
    }
}
