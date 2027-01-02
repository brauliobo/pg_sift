use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FORMAT_MAJOR, cm_peek_format, cm_rel_info,
};
use crate::am::tramps::{sift_col_is_index, sift_col_options_row_key};
use crate::scope::decl::{
    SiftScopeLegC, sift_rs_scope_legs_find, sift_rs_scope_path_index, sift_rs_scope_resolve, sift_rs_scope_stamp_key,
};
use crate::scope::journal::{
    ScopeStamps, SiftConnKeysC, SiftConnStampC, sift_rs_scope_changed, sift_rs_scope_has_journal, sift_rs_scope_start,
    sift_rs_scope_take, sift_rs_scope_vouch,
};
use crate::scope::make::{sift_rs_scope_journal_drop_unused, sift_rs_scope_journals_validate};
use crate::scope::stale::{ScopeStaleState, sift_rs_scope_floor_stale, sift_rs_scope_stale_begin};
use core::ffi::c_int;
use core::ptr;
use sift_abi::handles::{SiftKeyMap, SiftScopeSpec};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::index_open;
pub unsafe extern "C" fn sift_scope_fact_oid(owner: *mut sift_abi::HostRel) -> u32 {
    let info = unsafe { cm_rel_info(owner) };
    if info.heap_oid != 0 { info.heap_oid } else { unsafe { (*owner).oid() } }
}
pub extern "C" fn sift_scope_is_journal(oid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let Some(idx) = sift_pg_base::pg::OpenRel::<sift_abi::HostRel>::existing(
                oid,
                sift_pg_base::pg::LockMode::ACCESS_SHARE,
            )?
            else {
                return Ok(());
            };
            *out = if sift_col_is_index(idx.as_ptr().cast())
                && sift_pg_base::cstr::cstr_bytes(sift_col_options_row_key(idx.as_ptr().cast())) == b"ctid"
            {
                cm_peek_format(&idx)?.1 == SIFT_FORMAT_MAJOR as u16
            } else {
                false
            };
            Ok(())
        })
    }
}
pub extern "C" fn sift_scope_relation_index(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    s: Option<&SiftScopeSpec>,
    rel: Option<&mut *mut HostRel>,
    member: Option<&mut i16>,
    scope_key: Option<&mut i16>,
) -> u32 {
    sift_scope_hop_index(heap, index, s, 0, rel, member, scope_key)
}
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_scope_hop_index(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    s: Option<&SiftScopeSpec>,
    hop: c_int,
    rel: Option<&mut *mut HostRel>,
    a: Option<&mut i16>,
    b: Option<&mut i16>,
) -> u32 {
    let (Some(heap), Some(index), Some(s), Some(rel), Some(a), Some(b)) = (heap, index, s, rel, a, b) else {
        return 0;
    };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), 0, |out| {
            let (r, ra, rb, bt) = sift_rs_scope_path_index(heap, index, s, hop)?;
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
pub extern "C" fn sift_scope_stamp_key_of(index: Option<&HostRel>, ord: c_int) -> bool {
    let Some(index) = index else { return false };
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            *out = super::host_a3::stamp_key_of(index, ord.into())?;
            Ok(())
        })
    }
}
pub fn sift_scope_stamp_key(index: &HostRel) -> bool {
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            *out = sift_rs_scope_stamp_key(index)?;
            Ok(())
        })
    }
}
pub fn sift_scope_legs_find(index: &HostRel, scope: c_int) -> ([SiftScopeLegC; 2], c_int) {
    unsafe {
        pg_result_out(index.as_ptr(), Default::default(), |out| {
            *out = sift_rs_scope_legs_find(index, scope)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_scope_has_journal(index: Option<&HostRel>, scope: c_int) -> bool {
    let Some(index) = index else { return false };
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            *out = sift_rs_scope_has_journal(index, scope)?;
            Ok(())
        })
    }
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
pub extern "C" fn sift_scope_vouch(
    index: Option<&HostRel>,
    scope: c_int,
    stamp: Option<&SiftConnStampC>,
    snap: Option<&HostSnap>,
) -> c_int {
    let (Some(index), Some(stamp), Some(snap)) = (index, stamp, snap) else {
        return SIFT_CONN_NO_JOURNAL;
    };
    unsafe {
        pg_result_out(index.as_ptr(), SIFT_CONN_NO_JOURNAL, |out| {
            sift_rs_scope_vouch(index, scope, &ptr::from_ref(stamp).cast::<ScopeStamps>().read_unaligned(), snap, out)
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
use sift_pg_base::pg::{McxtRef, PgBox};
pub fn sift_scope_stale_begin<'a>(index: &'a HostRel, mcxt: McxtRef<'a>) -> Option<PgBox<'a, ScopeStaleState<'a>>> {
    unsafe {
        pg_result_out(index.as_ptr(), None, |out| {
            *out = sift_rs_scope_stale_begin(index, mcxt)?;
            Ok(())
        })
    }
}
pub fn sift_scope_floor_stale(st: &mut ScopeStaleState<'_>) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            *out = sift_rs_scope_floor_stale(st)?;
            Ok(())
        })
    }
}
pub fn sift_scope_stale(st: Option<&mut ScopeStaleState<'_>>, seg: &crate::host::types::SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_SCOPE) != 0 && st.is_some_and(|st| sift_scope_floor_stale(st))
}
pub fn sift_scope_stale_end(st: Option<PgBox<'_, ScopeStaleState<'_>>>) {
    unsafe {
        pg_global::result(|| {
            drop(st);
            Ok(())
        })
    };
}
pub extern "C" fn sift_scope_journal_drop_unused() {
    unsafe { pg_global::result(|| sift_rs_scope_journal_drop_unused()) };
}
pub unsafe extern "C" fn sift_scope_journals_validate() {
    unsafe { pg_global::result(|| sift_rs_scope_journals_validate()) };
}
pub unsafe extern "C" fn sift_scope_time_leaf(d: *const sift_abi::ffi::CSiftColDef, n: c_int) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), -1, |o| {
            *o = super::decl::time_leaf(sift_pg_base::view::slice_i32(d.cast(), n));
            Ok(())
        })
    }
}
pub fn sift_scope_pairs_multiset(i: &HostRel, s: &SiftScopeSpec) -> bool {
    unsafe {
        pg_result_out(i.as_ptr(), false, |o| {
            *o = crate::scope::decl::sift_rs_scope_pairs_multiset(i, s)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_scope_journal_managed(i: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |o| {
            *o = crate::scope::make::sift_rs_scope_journal_managed(i)?;
            Ok(())
        })
    }
}
pub fn scope_users_vec(index: u32) -> Result<std::vec::Vec<u32>, SiftError> {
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
        let user = guard(|| unsafe { index_open(oid, ACCESS_SHARE_LOCK) })?;
        let uinfo = unsafe { cm_rel_info(user) };
        let ok = unsafe { sift_col_is_index(user) } || (uinfo.am == scope_am && uinfo.heap_oid != idx_rel);
        if ok && host_out(false, |o, eb| unsafe { super::ffi::sift_sc_has_specs(user, o, eb) })? {
            users.push(oid);
        }
        unsafe { index_close(user, ACCESS_SHARE_LOCK) };
    }
    Ok(users)
}
pub extern "C" fn sift_scope_users(index: u32) -> *mut sift_abi::PgList {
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
