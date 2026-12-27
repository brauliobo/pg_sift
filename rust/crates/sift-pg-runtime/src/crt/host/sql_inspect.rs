//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_sql_misc.c`
//! (`inspect`, `jsonbuild`, `argext`, `tokenize`, `facet_recheck`, `fsm_struct_reuse`, `page_io`, `filter_build`).

use super::leaf::actions;
use super::return_value;
use crate::crt::host::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::crt::host::ERRCODE_INSUFFICIENT_PRIVILEGE;
use crate::crt::host::ERRCODE_OBJECT_NOT_IN_PREREQ;
use crate::crt::host::ERRCODE_UNDEFINED_TABLE;
use crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE;
use crate::crt::host::set_pg_err;
use crate::crt::host::sift_par_host_pfree;
use crate::crt::host::sift_r3_host_rel_name;
use crate::crt::ops_inspect::sift_rs_r3_inspect_expect_check;
use crate::crt::{cstr_or_empty, pg_rs_call};
use crate::root::filter::sift_filter_create;
use crate::root::span::sift_rs_span_fail_msg;
use sift_pg_agg_exec::compat::execution_kernels::argext_ffi::{
    sift_rs_argext_aggref_dir, sift_rs_argext_is_better,
};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- Inspect / ACL helpers ----

pub(crate) unsafe fn may_inspect_as_inner(
    user: u32,
    heap: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ok = false;
    let st = unsafe {
        return_value(&mut ok, |result| {
            pg::sift_crt_pg_may_inspect(u64::from(user), u64::from(heap), result, err)
        })
    };
    if st == SiftStatus::Ok {
        Ok(ok)
    } else {
        Err(st)
    }
}

pub(crate) unsafe fn may_inspect_inner(
    heap: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let uid = unsafe { crate::crt::host::pg_syms::GetUserId() };
    unsafe { may_inspect_as_inner(uid, heap, err) }
}

pub(crate) unsafe fn may_inspect_rel_inner(
    rel: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let heap = crate::crt::host::leaf::q_rt::heap_of_rel(rel);
    unsafe { may_inspect_inner(heap, err) }
}

pub(crate) unsafe fn inspect_require_ready_inner(
    index: *mut HostRel,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !(pg::sift_crt_pg_index_ready(index.cast()) != 0) {
            let name = cstr_or_empty(sift_r3_host_rel_name(index));
            let msg = format!("sift index \"{name}\" is not ready to be read");
            return set_pg_err(
                eb,
                ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                &msg,
                Some(
                    "Its CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY has not finished building it.",
                ),
                Some("Wait for the build to finish, or DROP INDEX the one a failed build left."),
            );
        }
        SiftStatus::Ok
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_require_ready(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| inspect_require_ready_inner(index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_may_inspect_as(user: u32, heap: u32) -> bool {
    unsafe {
        pg_rs_call_out(
            ptr::null_mut(),
            false,
            |out, eb| match may_inspect_as_inner(user, heap, eb) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_may_read_stats() -> bool {
    crate::crt::host::leaf::q::may_read_stats() != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_require_stats_reader(fn_name: *const c_char) {
    if !unsafe { sift_may_read_stats() } {
        let name = unsafe { cstr_or_empty(fn_name) };
        let msg = format!("permission denied for function {name}");
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_pg_err(
                    eb,
                    ERRCODE_INSUFFICIENT_PRIVILEGE,
                    &msg,
                    Some("Only a role that is a member of pg_read_all_stats can call it."),
                    None,
                )
            });
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_require_acl(relid: u32, any_of: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            actions::inspect_acl_mask(u64::from(relid), u64::from(any_of), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_open_target(relid: u32, lock: c_int, any_of: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            return_value(out, |result| {
                actions::inspect_open_target(
                    u64::from(relid),
                    u64::from(any_of),
                    i64::from(lock),
                    result,
                    eb,
                )
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_try_open_listed(
    relid: u32,
    lock: c_int,
    busy: *mut bool,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            return_value(out, |result| {
                actions::inspect_try_open(
                    pg::sift_crt_pg_try_relation,
                    busy.cast(),
                    u64::from(relid),
                    i64::from(lock),
                    result,
                    eb,
                )
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_try_index_open_nowait(
    relid: u32,
    lock: c_int,
    busy: *mut bool,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            return_value(out, |result| {
                actions::inspect_try_open(
                    pg::sift_crt_pg_try_index,
                    busy.cast(),
                    u64::from(relid),
                    i64::from(lock),
                    result,
                    eb,
                )
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_require_writable(fn_name: *const c_char) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_prevent_write(fn_name.cast_mut().cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_may_inspect_rel(rel: u32) -> bool {
    unsafe {
        pg_rs_call_out(
            ptr::null_mut(),
            false,
            |out, eb| match may_inspect_rel_inner(rel, eb) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

pub(crate) unsafe fn set_rel_priv_denied(
    relid: u32,
    heap: u32,
    maintain_only: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rel_name = |oid: u32| {
            cstr_or_empty(
                (crate::crt::host::leaf::q_rt::rel_kind_and_name(i64::from(oid) | (1i64 << 32))
                    as usize as *mut c_void)
                    .cast(),
            )
        };
        let (rname, hname) = (rel_name(relid), rel_name(heap));
        let kind = if heap == relid { "table" } else { "index" };
        let msg = format!("permission denied for {kind} \"{rname}\"");
        let det = if maintain_only {
            format!(
                "Only the owner of table \"{hname}\" or a role with the MAINTAIN privilege on it can do this."
            )
        } else {
            format!(
                "Only a role that can read table \"{hname}\", maintain it, or is a member of pg_monitor can do this."
            )
        };
        set_pg_err(eb, ERRCODE_INSUFFICIENT_PRIVILEGE, &msg, Some(&det), None)
    }
}

pub unsafe extern "C" fn require_inspect_access(relid: u32) {
    unsafe {
        if !sift_may_inspect_rel(relid) {
            sift_require_acl(relid, (1 << 1) | (1 << 14));
        }
    }
}

pub(crate) unsafe fn check_inspect_inner(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let heap = crate::crt::host::leaf::q_rt::heap_of_rel(relid);
        match may_inspect_inner(heap, eb) {
            Ok(true) => SiftStatus::Ok,
            Ok(false) => set_rel_priv_denied(relid, heap, false, eb),
            Err(st) => st,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_inspect(relid: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| check_inspect_inner(relid, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_refuse_partitioned_index(partitioned: bool, name: *const c_char) {
    if partitioned {
        let n = unsafe { cstr_or_empty(name) };
        let msg = format!("\"{n}\" is a partitioned index, which holds no data");
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_pg_err(
                    eb,
                    ERRCODE_WRONG_OBJECT_TYPE,
                    &msg,
                    None,
                    Some("Use the index of one of its partitions."),
                )
            });
        }
    }
}

pub(crate) unsafe fn inspect_expect_inner(
    relid: u32,
    want: *const c_char,
    use_fn: *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (name_p, am_p, is_idx, part) = match crate::crt::host::outputs(
            |(result_ret, result_p0, result_p1, result_u0, result_u1)| {
                actions::inspect_expect_lookup(
                    u64::from(relid),
                    result_p0,
                    result_p1,
                    result_ret,
                    result_u0,
                    result_u1,
                    eb,
                )
            },
        ) {
            Ok((result_ret, result_p0, result_p1, result_u0, result_u1)) => {
                if result_ret == 0 {
                    return SiftStatus::Ok;
                }
                (
                    result_p0.cast(),
                    result_p1.cast(),
                    result_u0 != 0,
                    result_u1 != 0,
                )
            }
            Err(st) => return st,
        };
        let st = sift_rs_r3_inspect_expect_check(name_p, am_p, is_idx, part, want, use_fn, eb);
        if st != SiftStatus::Ok && !eb.is_null() {
            (*eb).status = SiftStatus::ErrHostPropagate as u32;
            (*eb).arg0 = ERRCODE_WRONG_OBJECT_TYPE;
            return SiftStatus::ErrHostPropagate;
        }
        st
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_expect(
    relid: u32,
    want: *const c_char,
    use_fn: *const c_char,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            inspect_expect_inner(relid, want, use_fn, eb)
        });
    }
}

pub(crate) unsafe fn sift_crt_may_inspect_sql(
    isnull: bool,
    relid: u32,
    outer: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let oid = if isnull { 0 } else { relid };
    let uid = unsafe {
        if outer {
            crate::crt::host::pg_syms::GetOuterUserId()
        } else {
            crate::crt::host::pg_syms::GetUserId()
        }
    };
    match unsafe { may_inspect_as_inner(uid, oid, err) } {
        Ok(v) => {
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_crt_require_owner(
    isnull: bool,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let oid = if isnull { 0 } else { relid };
        let user = crate::crt::host::pg_syms::GetOuterUserId();
        if oid == 0 {
            let mut is_su = false;
            st_try!(return_value(&mut is_su, |result| {
                pg::sift_crt_pg_superuser(u64::from(user), result, err)
            }));
            if !is_su {
                return set_pg_err(
                    err,
                    ERRCODE_INSUFFICIENT_PRIVILEGE,
                    "must be superuser to change the definition of a table that does not exist",
                    None,
                    None,
                );
            }
            return SiftStatus::Ok;
        }

        require_rel_acl(
            oid,
            |rel, ok| pg::sift_crt_pg_is_owner(u64::from(user), rel, ok, err),
            pg::sift_crt_pg_not_owner,
            err,
        )
    }
}

unsafe fn require_rel_acl(
    oid: u32,
    check: impl FnOnce(u64, &mut u64) -> SiftStatus,
    denied: unsafe extern "C" fn(u64, *mut SiftErrBuf) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut verified = 0;
    st_try!(unsafe { pg::sift_crt_pg_must_exist(u64::from(oid), &mut verified, err) });
    let mut ok = 0;
    st_try!(check(verified, &mut ok));
    if ok == 0 {
        return unsafe { denied(u64::from(oid), err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_crt_require_select(
    isnull: bool,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let oid = if isnull { 0 } else { relid };
        if oid == 0 {
            return set_pg_err(
                err,
                ERRCODE_UNDEFINED_TABLE,
                "the relation does not exist",
                None,
                None,
            );
        }
        let user = crate::crt::host::pg_syms::GetOuterUserId();

        require_rel_acl(
            oid,
            |rel, ok| pg::sift_crt_pg_acl_check(u64::from(user), rel, 1 << 1, ok, err),
            pg::sift_crt_pg_access_denied,
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_catalog_trigger(
    fcinfo: *mut HostCallInfo,
    fn_name: *const c_char,
    catalog: *const c_char,
) {
    unsafe { crate::crt::host::crt_pg_void3_inspect_cat_trig_chk(fcinfo.cast(), fn_name, catalog) };
}

// ---- json_build_object ----

pub(crate) unsafe fn sift_crt_json_build_object(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        match crate::crt::host::outputs(|(result_ret, result_u0)| {
            actions::jsonb_build_obj(fcinfo.cast(), result_ret, result_u0, err)
        }) {
            Ok((result_ret, result_u0)) => {
                *out_datum = result_ret as usize;
                *out_isnull = result_u0 != 0;

                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

pub unsafe fn sift_json_build_object_calls(q: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            return_value(out, |result| pg::sift_crt_pg_json_calls(q, result, eb))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_json_build_object_swap(q: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_json_swap(q, eb)) };
}

// ---- argext SQL aggregate orchestration (moved from `core_sql_misc.c`) ----

#[repr(C)]
struct CSiftArgState {
    m: *mut c_void,
    has: bool,
    val_null: bool,
    cmp: usize,
    val: usize,
}

pub(crate) unsafe fn sift_crt_argext_trans(
    fcinfo: *mut HostCallInfo,
    dir: c_int,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cx = ptr::null_mut();
        st_try!(return_value(&mut cx, |result| {
            pg::sift_crt_pg_arg_init(fcinfo.cast(), result, err)
        }));
        let s_null = pg::sift_crt_pg_arg_null(fcinfo.cast(), 0) != 0;
        let mut s: *mut CSiftArgState = if s_null {
            ptr::null_mut()
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 0) as usize as *mut CSiftArgState
        };
        if pg::sift_crt_pg_arg_null(fcinfo.cast(), 2) != 0 {
            *out_isnull = s.is_null();
            *out_datum = s as usize;

            return SiftStatus::Ok;
        }
        let cmp_arg = pg::sift_crt_pg_arg(fcinfo.cast(), 2);
        if s.is_null() {
            let cmp_type = pg::sift_crt_pg_arg_type(fcinfo.cast(), 2) as u32;
            let val_type = pg::sift_crt_pg_arg_type(fcinfo.cast(), 1) as u32;
            let coll = pg::sift_crt_pg_collation(fcinfo.cast()) as u32;
            let mut meta = ptr::null_mut();
            st_try!(return_value(&mut meta, |result| {
                pg::sift_crt_pg_arg_meta(
                    fcinfo.cast(),
                    u64::from(cmp_type),
                    u64::from(val_type),
                    u64::from(coll),
                    result,
                    err,
                )
            }));
            s = match argext_alloc_state(cx, meta, err) {
                Ok(p) => p,
                Err(st) => return st,
            };
        } else if (*s).has {
            match argext_is_better(s, cmp_arg, dir, err) {
                Ok(true) => {}
                Ok(false) => {
                    *out_isnull = false;
                    *out_datum = s as usize;

                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let val_null = pg::sift_crt_pg_arg_null(fcinfo.cast(), 1) != 0;
        let val_arg = if val_null {
            0
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 1)
        };
        st_try!(actions::argext_state_set(
            s.cast(),
            cx,
            cmp_arg,
            val_arg,
            u64::from(val_null),
            err,
        ));

        *out_isnull = false;
        *out_datum = s as usize;

        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_crt_argext_combine(
    fcinfo: *mut HostCallInfo,
    dir: c_int,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cx = ptr::null_mut();
        st_try!(return_value(&mut cx, |result| {
            pg::sift_crt_pg_arg_init(fcinfo.cast(), result, err)
        }));
        let mut a: *mut CSiftArgState = if pg::sift_crt_pg_arg_null(fcinfo.cast(), 0) != 0 {
            ptr::null_mut()
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 0) as usize as *mut CSiftArgState
        };
        let b: *mut CSiftArgState = if pg::sift_crt_pg_arg_null(fcinfo.cast(), 1) != 0 {
            ptr::null_mut()
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 1) as usize as *mut CSiftArgState
        };
        if b.is_null() || !(*b).has {
            *out_isnull = a.is_null();
            *out_datum = a as usize;

            return SiftStatus::Ok;
        }
        if a.is_null() {
            a = match argext_alloc_state(cx, (*b).m, err) {
                Ok(p) => p,
                Err(st) => return st,
            };
        }
        let take_b = if !(*a).has {
            true
        } else {
            match argext_is_better(a, (*b).cmp as u64, dir, err) {
                Ok(v) => v,
                Err(st) => return st,
            }
        };
        if take_b {
            st_try!(actions::argext_state_set(
                a.cast(),
                cx,
                (*b).cmp as u64,
                (*b).val as u64,
                u64::from((*b).val_null),
                err,
            ));
        }

        *out_isnull = false;
        *out_datum = a as usize;

        SiftStatus::Ok
    }
}

unsafe fn argext_alloc_state(
    cx: *mut HostMemCtx,
    meta: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftArgState, SiftStatus> {
    let mut raw: *mut c_void = ptr::null_mut();
    let st = unsafe {
        return_value(&mut raw, |result| {
            pg::sift_crt_pg_alloc_zero(
                cx,
                core::mem::size_of::<CSiftArgState>() as u64,
                result,
                err,
            )
        })
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let s: *mut CSiftArgState = raw.cast();
    unsafe { (*s).m = meta };
    Ok(s)
}

unsafe fn argext_is_better(
    s: *mut CSiftArgState,
    cmp_arg: u64,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut cmp_res: i32 = 0;
    let st = unsafe {
        return_value(&mut cmp_res, |result| {
            pg::sift_crt_pg_compare_datum(s.cast(), cmp_arg, result, err)
        })
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(sift_rs_argext_is_better(dir, cmp_res))
}

pub(crate) unsafe fn sift_crt_argext_serial(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe {
        return_value(&mut d, |result| {
            actions::argext_serial(fcinfo.cast(), result, err)
        })
    });
    unsafe { *out_datum = d as usize };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_crt_argext_deserial(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe {
        return_value(&mut d, |result| {
            actions::argext_deserial(fcinfo.cast(), result, err)
        })
    });
    unsafe { *out_datum = d as usize };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_crt_argext_final(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s: *mut CSiftArgState = if unsafe { pg::sift_crt_pg_arg_null(fcinfo.cast(), 0) != 0 } {
        ptr::null_mut()
    } else {
        unsafe { pg::sift_crt_pg_arg(fcinfo.cast(), 0) as usize as *mut CSiftArgState }
    };
    if s.is_null() || !unsafe { (*s).has } || unsafe { (*s).val_null } {
        unsafe { *out_isnull = true };
        return SiftStatus::Ok;
    }
    let mut d = 0u64;
    st_try!(unsafe {
        return_value(&mut d, |result| {
            actions::argext_datum_copy(s.cast(), result, err)
        })
    });
    unsafe {
        *out_isnull = false;
        *out_datum = d as usize;
    }
    SiftStatus::Ok
}

pub unsafe extern "C" fn sift_argext_aggref_dir(a: *const c_void) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            let mut name = 0;
            let st = crate::crt::host::pg::sift_crt_pg_agg_name(a, &mut name, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let name = name as usize as *mut c_char;
            *out = sift_rs_argext_aggref_dir(name, false, false, false, false, false);
            if !name.is_null() {
                sift_par_host_pfree(name.cast());
            }
            SiftStatus::Ok
        })
    }
}

// ---- Tokenize / Facet recheck / FSM struct reuse / Page / Span / Filter ----

pub unsafe fn sift_analyzer_config_lookup_index(indexoid: u32, cfg: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            actions::analyzer_lookup_idx(cfg, u64::from(indexoid), eb)
        });
    }
}

pub(crate) unsafe fn sift_crt_tokenize(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { actions::tokenize_exec(fcinfo.cast(), err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_facet_recheck_begin(
    r: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    dir_version: u32,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            pg::sift_crt_pg_facet_begin(
                r,
                heap.cast(),
                index.cast(),
                snapshot.cast(),
                u64::from(dir_version),
                eb,
            )
        });
    }
}

pub unsafe fn sift_facet_recheck_verify(
    arg: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc: *mut *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            return_value(out, |result| {
                pg::sift_crt_pg_facet_verify(arg, tid, doc.cast(), u64::from(want_doc), result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_facet_recheck_end(r: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_facet_end(r, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_struct_reuse_log(rel: *mut HostRel, ext: *const c_void, n: u32) {
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::crt::host::leaf::op_rt::fsm_reuse_log(
                rel.cast(),
                ext.cast_mut(),
                u64::from(n),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_struct_reuse_redo(r: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::op_rt::fsm_reuse_redo(r, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_init(page: *mut c_char, ptype: c_int, gen_id: u64) {
    unsafe {
        crate::crt::host::leaf::q_sql::page_init(
            page.cast(),
            (&raw const gen_id).cast(),
            i64::from(ptype),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_span_fail(what: *const c_char, need: usize, have: usize) {
    let mut msg: [c_char; 256] = [0; 256];
    unsafe {
        sift_rs_span_fail_msg(what, need, have, msg.as_mut_ptr(), msg.len());
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_filter_build(msg.as_mut_ptr().cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_build(
    tbm: *mut c_void,
    maxbytes: usize,
    mcxt: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        let f = sift_filter_create(mcxt);
        pg_rs_call(ptr::null_mut(), |eb| {
            actions::filter_build(f.cast(), tbm, maxbytes as u64, eb)
        });
        f.cast()
    }
}
