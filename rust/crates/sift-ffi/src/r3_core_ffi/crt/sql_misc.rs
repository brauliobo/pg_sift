//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_sql_misc.c`
//! (`inspect`, `jsonbuild`, `argext`, `tokenize`, `facet_recheck`, `fsm_struct_reuse`, `page_io`, `filter_build`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_UNDEFINED_TABLE,
    ERRCODE_WRONG_OBJECT_TYPE, OP_ANALYZER_LOOKUP_IDX, OP_ARGEXT_AGG_CTX, OP_ARGEXT_AGGREF_DIR,
    OP_ARGEXT_DATUM_COPY, OP_ARGEXT_DESERIAL, OP_ARGEXT_META_OF, OP_ARGEXT_SERIAL,
    OP_ARGEXT_STATE_BETTER, OP_ARGEXT_STATE_SET, OP_FACET_BEGIN, OP_FACET_END, OP_FACET_VERIFY,
    OP_FILTER_BUILD, OP_FSM_REUSE_LOG, OP_FSM_REUSE_REDO, OP_INSPECT_ACL_ERR, OP_INSPECT_ACL_MASK,
    OP_INSPECT_CAT_TRIG_CHK, OP_INSPECT_EXPECT_LOOKUP, OP_INSPECT_MAY_AS, OP_INSPECT_OPEN_TARGET,
    OP_INSPECT_OWNER_CHECK, OP_INSPECT_PREVENT_RO, OP_INSPECT_REL_MISSING, OP_INSPECT_REL_MUST,
    OP_INSPECT_TRY_IDX_OPEN, OP_INSPECT_TRY_OPEN_LIST, OP_JSONB_BUILD_OBJ, OP_JSONB_CALLS,
    OP_JSONB_SWAP, OP_MCXT_ALLOC_ZERO, OP_SPAN_FAIL_DAMAGE, OP_TOKENIZE_EXEC, Q_FC_ARG,
    Q_FC_ARGTYPE, Q_FC_COLL, Q_FC_ISNULL, Q_HEAP_OF_REL, Q_MAY_READ_STATS, Q_PAGE_INIT,
    Q_REL_INDEX_READY, Q_REL_KIND_AND_NAME, Q_USER_IDS, crt_call, crt_q, crt_q_bool, crt_q_ptr,
    crt_ret_bool, crt_ret_i32, crt_ret_ptr, crt_ret_u32, crt_ret_u64, crt_void, set_pg_err,
    sift_par_host_pfree, sift_r3_host_rel_name,
};
use crate::flip7_core_root::filter::{sift_filter_create, sift_rs_filter_add_tbm_page};
use crate::flip7_core_root::span::sift_rs_span_fail_msg;
use crate::r3_aex_ffi::argext_ffi::{
    sift_rs_argext_aggref_dir, sift_rs_argext_is_better, sift_rs_argext_wire_decode,
    sift_rs_argext_wire_encode,
};
use crate::r3_core_ffi::ops_inspect::sift_rs_r3_inspect_expect_check;
use crate::r3_core_ffi::{cstr_or_empty, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// ---- Inspect / ACL helpers ----

pub(crate) unsafe fn may_inspect_as_inner(
    user: u32,
    heap: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ok = false;
    let st = unsafe {
        crt_ret_bool(
            OP_INSPECT_MAY_AS,
            &[],
            &[u64::from(user), u64::from(heap)],
            &[],
            &mut ok,
            err,
        )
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
    let uid = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 0) as u32 };
    unsafe { may_inspect_as_inner(uid, heap, err) }
}

pub(crate) unsafe fn may_inspect_rel_inner(
    rel: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut heap = rel;
    let k = unsafe {
        crt_q(
            Q_REL_KIND_AND_NAME,
            ptr::null(),
            ptr::null(),
            i64::from(rel),
        ) as u8
    };
    if k == b'i' || k == b'I' {
        heap = unsafe {
            crt_q(
                Q_HEAP_OF_REL,
                ptr::null(),
                ptr::null(),
                i64::from(rel) | (1i64 << 32),
            ) as u32
        };
    }
    unsafe { may_inspect_inner(heap, err) }
}

pub(crate) unsafe fn inspect_require_ready_inner(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !crt_q_bool(Q_REL_INDEX_READY, index, ptr::null(), 0) {
            let name = cstr_or_empty(sift_r3_host_rel_name(index));
            let msg = format!("sift index \"{name}\" is not ready to be read");
            return set_pg_err(
                eb,
                ERRCODE_OBJECT_NOT_IN_PREREQ,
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
pub unsafe extern "C" fn sift_inspect_require_ready(index: *mut c_void) {
    unsafe {
        pg_rs_call(index, |eb| inspect_require_ready_inner(index, eb));
    }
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
pub unsafe extern "C" fn sift_may_inspect(heap: u32) -> bool {
    let uid = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 0) as u32 };
    unsafe { sift_may_inspect_as(uid, heap) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_may_read_stats() -> bool {
    unsafe { crt_q_bool(Q_MAY_READ_STATS, ptr::null(), ptr::null(), 0) }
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
            crt_void(
                OP_INSPECT_ACL_MASK,
                &[],
                &[u64::from(relid), u64::from(any_of)],
                &[],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_open_target(relid: u32, lock: c_int, any_of: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crt_ret_ptr(
                OP_INSPECT_OPEN_TARGET,
                &[],
                &[u64::from(relid), u64::from(any_of)],
                &[i64::from(lock)],
                out,
                eb,
            )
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
            crt_ret_ptr(
                OP_INSPECT_TRY_OPEN_LIST,
                &[busy.cast()],
                &[u64::from(relid)],
                &[i64::from(lock)],
                out,
                eb,
            )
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
            crt_ret_ptr(
                OP_INSPECT_TRY_IDX_OPEN,
                &[busy.cast()],
                &[u64::from(relid)],
                &[i64::from(lock)],
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_require_writable(fn_name: *const c_char) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_INSPECT_PREVENT_RO,
                &[fn_name.cast_mut().cast()],
                &[],
                &[],
                eb,
            )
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
                crt_q_ptr(
                    Q_REL_KIND_AND_NAME,
                    ptr::null(),
                    ptr::null(),
                    i64::from(oid) | (1i64 << 32),
                )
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

pub(crate) unsafe fn check_inspect_inner(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let h = crt_q(Q_HEAP_OF_REL, ptr::null(), ptr::null(), i64::from(relid)) as u32;
        let heap = if h != 0 { h } else { relid };
        match may_inspect_inner(heap, eb) {
            Ok(true) => SiftStatus::Ok,
            Ok(false) => set_rel_priv_denied(relid, heap, false, eb),
            Err(st) => st,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_inspect(relid: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| check_inspect_inner(relid, eb));
    }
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
        let (name_p, am_p, is_idx, part) =
            match crt_call(OP_INSPECT_EXPECT_LOOKUP, &[], &[u64::from(relid)], &[], eb) {
                Ok(a) => {
                    if a.ret == 0 {
                        return SiftStatus::Ok;
                    }
                    (a.p[0].cast(), a.p[1].cast(), a.u[0] != 0, a.u[1] != 0)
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

pub(crate) unsafe extern "C" fn sift_crt_may_inspect_sql(
    isnull: bool,
    relid: u32,
    outer: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let oid = if isnull { 0 } else { relid };
    let uid = unsafe {
        crt_q(
            Q_USER_IDS,
            ptr::null(),
            ptr::null(),
            if outer { 2 } else { 0 },
        ) as u32
    };
    match unsafe { may_inspect_as_inner(uid, oid, err) } {
        Ok(v) => {
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe extern "C" fn sift_crt_require_owner(
    isnull: bool,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let oid = if isnull { 0 } else { relid };
    let user = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 2) as u32 };
    if oid == 0 {
        let mut is_su = false;
        st_try!(unsafe {
            crt_ret_bool(
                OP_INSPECT_OWNER_CHECK,
                &[],
                &[u64::from(user), 0],
                &[0],
                &mut is_su,
                err,
            )
        });
        if !is_su {
            return unsafe {
                set_pg_err(
                    err,
                    ERRCODE_INSUFFICIENT_PRIVILEGE,
                    "must be superuser to change the definition of a table that does not exist",
                    None,
                    None,
                )
            };
        }
        return SiftStatus::Ok;
    }
    unsafe { require_rel_acl(oid, user, 1, 1, err) }
}

unsafe fn require_rel_acl(
    oid: u32,
    user: u32,
    check_kind: i64,
    err_kind: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut verified = 0u32;
    st_try!(unsafe {
        crt_ret_u32(
            OP_INSPECT_REL_MUST,
            &[],
            &[u64::from(oid)],
            &[],
            &mut verified,
            err,
        )
    });
    let mut ok = false;
    st_try!(unsafe {
        crt_ret_bool(
            OP_INSPECT_OWNER_CHECK,
            &[],
            &[u64::from(user), u64::from(verified)],
            &[check_kind],
            &mut ok,
            err,
        )
    });
    if !ok {
        return unsafe { crt_void(OP_INSPECT_ACL_ERR, &[], &[u64::from(oid)], &[err_kind], err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe extern "C" fn sift_crt_require_select(
    isnull: bool,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let oid = if isnull { 0 } else { relid };
    if oid == 0 {
        return unsafe {
            set_pg_err(
                err,
                ERRCODE_UNDEFINED_TABLE,
                "the relation does not exist",
                None,
                None,
            )
        };
    }
    let user = unsafe { crt_q(Q_USER_IDS, ptr::null(), ptr::null(), 2) as u32 };
    unsafe { require_rel_acl(oid, user, 2, 0, err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_catalog_trigger(
    fcinfo: *mut c_void,
    fn_name: *const c_char,
    catalog: *const c_char,
) {
    unsafe { super::crt_pg_void3(OP_INSPECT_CAT_TRIG_CHK, fcinfo, fn_name, catalog) };
}

// ---- json_build_object ----

pub(crate) unsafe extern "C" fn sift_crt_json_build_object(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_JSONB_BUILD_OBJ, &[fcinfo], &[], &[], err) } {
        Ok(a) => {
            unsafe {
                *out_datum = a.ret as usize;
                *out_isnull = a.u[0] != 0;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_json_build_object_calls(q: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crt_ret_bool(OP_JSONB_CALLS, &[q], &[], &[], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_json_build_object_swap(q: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_JSONB_SWAP, &[q], &[], &[], eb)
        })
    };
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

pub(crate) unsafe extern "C" fn sift_crt_argext_trans(
    fcinfo: *mut c_void,
    dir: c_int,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_ARGEXT_AGG_CTX, &[fcinfo], &[], &[], &mut cx, err) });
    let s_null = unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 0) };
    let mut s: *mut CSiftArgState = if s_null {
        ptr::null_mut()
    } else {
        unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 0) as usize as *mut CSiftArgState }
    };
    if unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 2) } {
        unsafe {
            *out_isnull = s.is_null();
            *out_datum = s as usize;
        }
        return SiftStatus::Ok;
    }
    let cmp_arg = unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 2) };
    if s.is_null() {
        let cmp_type = unsafe { crt_q(Q_FC_ARGTYPE, fcinfo, ptr::null(), 2) as u32 };
        let val_type = unsafe { crt_q(Q_FC_ARGTYPE, fcinfo, ptr::null(), 1) as u32 };
        let coll = unsafe { crt_q(Q_FC_COLL, fcinfo, ptr::null(), 0) as u32 };
        let mut meta: *mut c_void = ptr::null_mut();
        st_try!(unsafe {
            crt_ret_ptr(
                OP_ARGEXT_META_OF,
                &[fcinfo],
                &[u64::from(cmp_type), u64::from(val_type), u64::from(coll)],
                &[],
                &mut meta,
                err,
            )
        });
        s = match unsafe { argext_alloc_state(cx, meta, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
    } else if unsafe { (*s).has } {
        match unsafe { argext_is_better(s, cmp_arg, dir, err) } {
            Ok(true) => {}
            Ok(false) => {
                unsafe {
                    *out_isnull = false;
                    *out_datum = s as usize;
                }
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }
    let val_null = unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 1) };
    let val_arg = if val_null {
        0
    } else {
        unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 1) }
    };
    st_try!(unsafe {
        crt_void(
            OP_ARGEXT_STATE_SET,
            &[s.cast(), cx],
            &[cmp_arg, val_arg, u64::from(val_null)],
            &[],
            err,
        )
    });
    unsafe {
        *out_isnull = false;
        *out_datum = s as usize;
    }
    SiftStatus::Ok
}

pub(crate) unsafe extern "C" fn sift_crt_argext_combine(
    fcinfo: *mut c_void,
    dir: c_int,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_ARGEXT_AGG_CTX, &[fcinfo], &[], &[], &mut cx, err) });
    let mut a: *mut CSiftArgState = if unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 0) } {
        ptr::null_mut()
    } else {
        unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 0) as usize as *mut CSiftArgState }
    };
    let b: *mut CSiftArgState = if unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 1) } {
        ptr::null_mut()
    } else {
        unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 1) as usize as *mut CSiftArgState }
    };
    if b.is_null() || !unsafe { (*b).has } {
        unsafe {
            *out_isnull = a.is_null();
            *out_datum = a as usize;
        }
        return SiftStatus::Ok;
    }
    if a.is_null() {
        a = match unsafe { argext_alloc_state(cx, (*b).m, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
    }
    let take_b = if !unsafe { (*a).has } {
        true
    } else {
        match unsafe { argext_is_better(a, (*b).cmp as u64, dir, err) } {
            Ok(v) => v,
            Err(st) => return st,
        }
    };
    if take_b {
        st_try!(unsafe {
            crt_void(
                OP_ARGEXT_STATE_SET,
                &[a.cast(), cx],
                &[(*b).cmp as u64, (*b).val as u64, u64::from((*b).val_null)],
                &[],
                err,
            )
        });
    }
    unsafe {
        *out_isnull = false;
        *out_datum = a as usize;
    }
    SiftStatus::Ok
}

unsafe fn argext_alloc_state(
    cx: *mut c_void,
    meta: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftArgState, SiftStatus> {
    let mut raw: *mut c_void = ptr::null_mut();
    let st = unsafe {
        crt_ret_ptr(
            OP_MCXT_ALLOC_ZERO,
            &[cx],
            &[core::mem::size_of::<CSiftArgState>() as u64],
            &[],
            &mut raw,
            err,
        )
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
        crt_ret_i32(
            OP_ARGEXT_STATE_BETTER,
            &[s.cast()],
            &[cmp_arg],
            &[],
            &mut cmp_res,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(sift_rs_argext_is_better(dir, cmp_res))
}

unsafe fn argext_wire_call(
    op: u32,
    fcinfo: *mut c_void,
    codec: *mut c_void,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe { crt_ret_u64(op, &[fcinfo, codec], &[], &[], &mut d, err) });
    unsafe { *out_datum = d as usize };
    SiftStatus::Ok
}

pub(crate) unsafe extern "C" fn sift_crt_argext_serial(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        argext_wire_call(
            OP_ARGEXT_SERIAL,
            fcinfo,
            sift_rs_argext_wire_encode as *mut c_void,
            out_datum,
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_argext_deserial(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        argext_wire_call(
            OP_ARGEXT_DESERIAL,
            fcinfo,
            sift_rs_argext_wire_decode as *mut c_void,
            out_datum,
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_argext_final(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s: *mut CSiftArgState = if unsafe { crt_q_bool(Q_FC_ISNULL, fcinfo, ptr::null(), 0) } {
        ptr::null_mut()
    } else {
        unsafe { crt_q(Q_FC_ARG, fcinfo, ptr::null(), 0) as usize as *mut CSiftArgState }
    };
    if s.is_null() || !unsafe { (*s).has } || unsafe { (*s).val_null } {
        unsafe { *out_isnull = true };
        return SiftStatus::Ok;
    }
    let mut d = 0u64;
    st_try!(unsafe { crt_ret_u64(OP_ARGEXT_DATUM_COPY, &[s.cast()], &[], &[], &mut d, err) });
    unsafe {
        *out_isnull = false;
        *out_datum = d as usize;
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_argext_aggref_dir(a: *const c_void) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0 as c_int, |out, eb| {
            match crt_call(OP_ARGEXT_AGGREF_DIR, &[a.cast_mut()], &[], &[], eb) {
                Ok(res) => {
                    let name = res.p[0].cast::<c_char>();
                    let flags = res.u[0];
                    let dir = sift_rs_argext_aggref_dir(
                        name,
                        (flags & 1) != 0,
                        (flags & 2) != 0,
                        (flags & 4) != 0,
                        (flags & 8) != 0,
                        (flags & 16) != 0,
                    );
                    if !name.is_null() {
                        sift_par_host_pfree(name.cast());
                    }
                    *out = dir;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        })
    }
}

// ---- Tokenize / Facet recheck / FSM struct reuse / Page / Span / Filter ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_lookup_index(indexoid: u32, cfg: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_ANALYZER_LOOKUP_IDX,
                &[cfg],
                &[u64::from(indexoid)],
                &[],
                eb,
            )
        });
    }
}

pub(crate) unsafe extern "C" fn sift_crt_tokenize(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_TOKENIZE_EXEC, &[fcinfo], &[], &[], err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_facet_recheck_begin(
    r: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    dir_version: u32,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            crt_void(
                OP_FACET_BEGIN,
                &[r, heap, index, snapshot],
                &[u64::from(dir_version)],
                &[],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_facet_recheck_verify(
    arg: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc: *mut *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crt_ret_bool(
                OP_FACET_VERIFY,
                &[arg, tid, doc.cast()],
                &[u64::from(want_doc)],
                &[],
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_facet_recheck_end(r: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_FACET_END, &[r], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_struct_reuse_log(rel: *mut c_void, ext: *const c_void, n: u32) {
    unsafe {
        pg_rs_call(rel, |eb| {
            crt_void(
                OP_FSM_REUSE_LOG,
                &[rel, ext.cast_mut()],
                &[u64::from(n)],
                &[],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_struct_reuse_redo(r: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_FSM_REUSE_REDO, &[r], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_init(page: *mut c_char, ptype: c_int, gen_id: u64) {
    unsafe {
        crt_q(
            Q_PAGE_INIT,
            page.cast(),
            (&raw const gen_id).cast(),
            i64::from(ptype),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_span_fail(what: *const c_char, need: usize, have: usize) {
    let mut msg = [0 as c_char; 256];
    unsafe {
        sift_rs_span_fail_msg(what, need, have, msg.as_mut_ptr(), msg.len());
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_SPAN_FAIL_DAMAGE,
                &[msg.as_mut_ptr().cast()],
                &[],
                &[],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_build(
    tbm: *mut c_void,
    maxbytes: usize,
    mcxt: *mut c_void,
) -> *mut c_void {
    unsafe {
        let f = sift_filter_create(mcxt.cast());
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_FILTER_BUILD,
                &[f.cast(), tbm, sift_rs_filter_add_tbm_page as *mut c_void],
                &[maxbytes as u64],
                &[],
                eb,
            )
        });
        f.cast()
    }
}
