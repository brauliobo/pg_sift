//! C-caller trampolines for `col_scope_decl.c` and `col_scope_make.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftStatus};

use crate::pg_prim::CpgCall;
use crate::scope::journal::SiftConnKeysC;
use crate::scope::journal::SiftConnStampC;
use crate::{
    am::host_a::ACCESS_SHARE_LOCK, am::host_a::SIFT_CONN_NO_JOURNAL, am::host_a::SIFT_FORMAT_MAJOR,
    am::host_a::cm_op, am::host_a::cm_peek_format, am::host_a::cm_rel_info,
    am::host_a::sift_cpg_index_close, am::host_a::sift_cpg_rel_oid,
};
use crate::{am::tramps::sift_col_is_index, am::tramps::sift_col_options_row_key};
use crate::{pg_rs_call, pg_rs_call_out};
use crate::{
    scope::decl::SiftScopeLegC, scope::decl::sift_rs_scope_alter, scope::decl::sift_rs_scope_coded,
    scope::decl::sift_rs_scope_leaves, scope::decl::sift_rs_scope_legs_find,
    scope::decl::sift_rs_scope_path_index, scope::decl::sift_rs_scope_resolve,
    scope::decl::sift_rs_scope_stamp_key, scope::decl::sift_rs_scope_stamp_key_of,
};
use crate::{
    scope::journal::sift_rs_scope_changed, scope::journal::sift_rs_scope_has_journal,
    scope::journal::sift_rs_scope_journal_tagatt, scope::journal::sift_rs_scope_start,
    scope::journal::sift_rs_scope_take, scope::journal::sift_rs_scope_two_paths,
    scope::journal::sift_rs_scope_vouch,
};
use crate::{
    scope::make::sift_rs_scope_journal_alter, scope::make::sift_rs_scope_journal_drop_unused,
    scope::make::sift_rs_scope_journals_validate,
};
use crate::{
    scope::stale::sift_rs_scope_floor_stale, scope::stale::sift_rs_scope_stale_begin,
    scope::stale::sift_rs_scope_stale_end,
};

use crate::abi::consts::SIFT_SEG_SCOPE;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fact_oid(owner: *mut c_void) -> u32 {
    let info = unsafe { cm_rel_info(owner) };
    if info.u[1] != 0 {
        info.u[1] as u32
    } else {
        unsafe { sift_cpg_rel_oid(owner) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_is_journal(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut oc = CpgCall::default();
            oc.i[0] = 15;
            oc.u[0] = oid as u64;
            oc.i[1] = ACCESS_SHARE_LOCK as i64;
            let st = cm_op(12, &mut oc, eb);
            if st != SiftStatus::Ok || oc.p[1].is_null() {
                return st;
            }
            let idx = oc.p[1];
            let mut ctid = false;
            if sift_col_is_index(idx)
                && core::ffi::CStr::from_ptr(sift_col_options_row_key(idx)).to_bytes() == b"ctid"
            {
                match cm_peek_format(idx, eb) {
                    Ok((_, maj, _)) => ctid = maj == SIFT_FORMAT_MAJOR as u16,
                    Err(s) => {
                        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                        return s;
                    }
                }
            }
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            *out = ctid;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_relation_index(
    heap: *mut c_void,
    index: *mut c_void,
    s: *const c_void,
    rel: *mut *mut c_void,
    member: *mut i16,
    scope_key: *mut i16,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_scope_path_index(heap, index, s, 0, rel, member, scope_key, out, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_hop_index(
    heap: *mut c_void,
    index: *mut c_void,
    s: *const c_void,
    hop: c_int,
    rel: *mut *mut c_void,
    a: *mut i16,
    b: *mut i16,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_scope_path_index(heap, index, s, hop, rel, a, b, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_resolve(
    heap: *mut c_void,
    index: *mut c_void,
    sticky: bool,
    make: c_int,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_scope_resolve(heap, index, sticky, make, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_alter(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_scope_alter(heap, index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_coded(index: *mut c_void) -> bool {
    unsafe { pg_rs_call_out(index, false, |out, eb| sift_rs_scope_coded(index, out, eb)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stamp_key_of(index: *mut c_void, ord: c_int) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_scope_stamp_key_of(index, ord, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stamp_key(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_scope_stamp_key(index, out, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_leaves(
    index: *mut c_void,
    defs: *mut c_void,
    n: c_int,
    max: c_int,
    leaf: *mut c_int,
    nscope: *mut c_int,
    kept: *mut bool,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, n, |out, eb| {
            sift_rs_scope_leaves(index, defs, n, max, leaf, nscope, kept, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_legs_find(
    index: *mut c_void,
    scope: c_int,
    legs: *mut SiftScopeLegC,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_scope_legs_find(index, scope, legs, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_has_journal(index: *mut c_void, scope: c_int) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_scope_has_journal(index, scope, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_two_paths(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_scope_two_paths(index, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_take(
    index: *mut c_void,
    scope: c_int,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |out, eb| {
            sift_rs_scope_take(index, scope, snap, stamp.cast(), out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_vouch(
    index: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |out, eb| {
            sift_rs_scope_vouch(index, scope, stamp.cast(), snap, out, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_changed(
    index: *mut c_void,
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
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |out, eb| {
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
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_tagatt(
    owner: u32,
    heap: *mut c_void,
    index: *mut c_void,
) -> i16 {
    unsafe {
        pg_rs_call_out(index, 0, |out, eb| {
            sift_rs_scope_journal_tagatt(owner, heap, index, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_start(
    _heap: *mut c_void,
    index: *mut c_void,
    read_after: bool,
) {
    unsafe { pg_rs_call(index, |eb| sift_rs_scope_start(index, read_after, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stale_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_scope_stale_begin(index, mcxt, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_stale(st: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_scope_floor_stale(st, out, eb)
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
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_scope_stale_end(st, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_pending(index: u32) -> bool {
    crate::host::f2::sift_rs_f2b_pending_journal_has(index)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_drop_unused() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_scope_journal_drop_unused(eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journals_validate() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_scope_journals_validate(eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_alter(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_scope_journal_alter(index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_time_leaf(d: *const c_void, n: c_int) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), -1, |o, eb| {
            crate::scope::decl::sift_rs_scope_time_leaf(d, n, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pairs_multiset(i: *mut c_void, s: *const c_void) -> bool {
    unsafe {
        pg_rs_call_out(i, false, |o, eb| {
            crate::scope::decl::sift_rs_scope_pairs_multiset(i, s, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_managed(i: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            crate::scope::make::sift_rs_scope_journal_managed(i, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_index(r: *mut c_void, m: i16, k: i16, bt: u32) -> u32 {
    unsafe {
        pg_rs_call_out(r, 0, |o, eb| {
            crate::scope::make::sift_rs_scope_journal_index(r, m, k, bt, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_hop_journal(
    r: *mut c_void,
    h: c_int,
    a: i16,
    b: i16,
    bt: u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(r, 0, |o, eb| {
            crate::scope::make::sift_rs_scope_hop_journal(r, h, a, b, bt, o, eb)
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
    let mut sac = CpgCall::default();
    sac.i[0] = 9;
    let _ = unsafe { crate::scope::host_a::sc_op(7, &mut sac, eb) };
    let scope_am = sac.u[1];
    let mut gc = CpgCall::default();
    gc.i[0] = 7;
    gc.u[0] = u64::from(index);
    gc.b[0] = true;
    let _ = unsafe { crate::scope::host_a::sc_op(7, &mut gc, eb) };
    let idx_rel = gc.u[1];
    let mut users = std::vec::Vec::new();
    for i in 0..n {
        let oid = unsafe { *arr.add(i) };
        let mut qk = CpgCall::default();
        qk.u[0] = u64::from(oid);
        unsafe { crate::ks_host::sift_cm_ks_q_pub(11, &mut qk) };
        if !qk.b[0] || qk.i[0] as u8 != b'i' {
            continue;
        }
        let mut user = ptr::null_mut();
        let st = unsafe {
            crate::am::host_a::sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, &mut user, eb)
        };
        if st != SiftStatus::Ok {
            if !arr.is_null() {
                unsafe { crate::am::host_a::sift_cpg_pfree(arr.cast()) };
            }
            return Err(st);
        }
        let uinfo = unsafe { cm_rel_info(user) };
        let ok =
            unsafe { sift_col_is_index(user) } || (uinfo.u[0] == scope_am && uinfo.u[1] != idx_rel);
        if ok {
            let mut spc = CpgCall::default();
            spc.p[0] = user;
            spc.i[0] = -1;
            if unsafe { crate::scope::host_a::sc_op(1, &mut spc, eb) } == SiftStatus::Ok
                && !spc.p[2].is_null()
            {
                users.push(oid);
            }
        }
        unsafe { sift_cpg_index_close(user, ACCESS_SHARE_LOCK) };
    }
    if !arr.is_null() {
        unsafe { crate::am::host_a::sift_cpg_pfree(arr.cast()) };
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
