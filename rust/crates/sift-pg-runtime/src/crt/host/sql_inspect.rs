use super::leaf::actions;
use crate::crt::cstr_or_empty;
use crate::crt::host::pg;
use crate::crt::host::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_UNDEFINED_TABLE,
    ERRCODE_WRONG_OBJECT_TYPE, pg_err, sift_par_host_pfree, sift_r3_host_rel_name,
};
use crate::crt::ops_inspect::sift_rs_r3_inspect_expect_check;
use crate::root::filter::sift_filter_create;
use crate::root::span::sift_rs_span_fail_msg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::argext_ffi::{
    sift_rs_argext_aggref_dir, sift_rs_argext_is_better,
};
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
pub(crate) unsafe fn may_inspect_as_inner(user: u32, heap: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg::sift_crt_pg_may_inspect(u64::from(user), u64::from(heap))? } != 0)
}
pub(crate) unsafe fn may_inspect_inner(heap: u32) -> Result<bool, SiftError> {
    let uid = unsafe { crate::crt::host::pg_syms::GetUserId() };
    unsafe { may_inspect_as_inner(uid, heap) }
}
pub(crate) unsafe fn may_inspect_rel_inner(rel: u32) -> Result<bool, SiftError> {
    let heap = crate::crt::host::leaf::q_rt::heap_of_rel(rel);
    unsafe { may_inspect_inner(heap) }
}
pub(crate) unsafe fn inspect_require_ready_inner(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        if pg::sift_crt_pg_index_ready(index.cast()) == 0 {
            let name = cstr_or_empty(sift_r3_host_rel_name(index));
            let msg = format!("sift index \"{name}\" is not ready to be read");
            return Err(pg_err(
                ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                &msg,
                Some(
                    "Its CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY has not finished building it.",
                ),
                Some("Wait for the build to finish, or DROP INDEX the one a failed build left."),
            ));
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_inspect_require_ready(index: *mut HostRel) {
    unsafe { pg_result(index, || inspect_require_ready_inner(index)) };
}
pub unsafe extern "C" fn sift_may_inspect_as(user: u32, heap: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = may_inspect_as_inner(user, heap)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_may_read_stats() -> bool {
    crate::crt::host::leaf::q::may_read_stats() != 0
}
pub unsafe extern "C" fn sift_require_stats_reader(fn_name: *const c_char) {
    unsafe {
        if !sift_may_read_stats() {
            let name = cstr_or_empty(fn_name);
            let msg = format!("permission denied for function {name}");
            pg_global::result(|| {
                Err(pg_err(
                    ERRCODE_INSUFFICIENT_PRIVILEGE,
                    &msg,
                    Some("Only a role that is a member of pg_read_all_stats can call it."),
                    None,
                ))
            });
        }
    }
}
pub unsafe extern "C" fn sift_require_acl(relid: u32, any_of: u32) {
    unsafe {
        pg_global::result(|| actions::inspect_acl_mask(u64::from(relid), u64::from(any_of)));
    }
}
pub unsafe extern "C" fn sift_open_target(relid: u32, lock: c_int, any_of: u32) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = (actions::inspect_open_target(
                u64::from(relid),
                u64::from(any_of),
                i64::from(lock),
            )? as usize as *mut u8)
                .cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_try_open_listed(
    relid: u32,
    lock: c_int,
    busy: *mut bool,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = actions::inspect_try_open(
                pg::sift_crt_pg_try_relation,
                busy.cast(),
                u64::from(relid),
                i64::from(lock),
            )?
            .cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_try_index_open_nowait(
    relid: u32,
    lock: c_int,
    busy: *mut bool,
) -> *mut sift_abi::HostRel {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = actions::inspect_try_open(
                pg::sift_crt_pg_try_index,
                busy.cast(),
                u64::from(relid),
                i64::from(lock),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_require_writable(fn_name: *const c_char) {
    unsafe {
        pg_global::result(|| pg::sift_crt_pg_prevent_write(fn_name.cast_mut().cast()));
    }
}
pub unsafe extern "C" fn sift_may_inspect_rel(rel: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = may_inspect_rel_inner(rel)?;
            Ok(())
        })
    }
}
pub(crate) unsafe fn rel_priv_denied_err(relid: u32, heap: u32, maintain_only: bool) -> SiftError {
    unsafe {
        let rel_name = |oid: u32| {
            cstr_or_empty(
                (crate::crt::host::leaf::q_rt::rel_kind_and_name(i64::from(oid) | (1i64 << 32))
                    as usize as *mut u8)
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
        pg_err(ERRCODE_INSUFFICIENT_PRIVILEGE, &msg, Some(&det), None)
    }
}
pub unsafe fn require_inspect_access(relid: u32) {
    unsafe {
        if !sift_may_inspect_rel(relid) {
            sift_require_acl(relid, (1 << 1) | (1 << 14));
        }
    }
}
pub(crate) unsafe fn check_inspect_inner(relid: u32) -> Result<(), SiftError> {
    unsafe {
        let heap = crate::crt::host::leaf::q_rt::heap_of_rel(relid);
        if may_inspect_inner(heap)? {
            Ok(())
        } else {
            Err(rel_priv_denied_err(relid, heap, false))
        }
    }
}
pub unsafe extern "C" fn sift_check_inspect(relid: u32) {
    unsafe { pg_global::result(|| check_inspect_inner(relid)) };
}
pub unsafe extern "C" fn sift_refuse_partitioned_index(partitioned: bool, name: *const c_char) {
    unsafe {
        if partitioned {
            let n = cstr_or_empty(name);
            let msg = format!("\"{n}\" is a partitioned index, which holds no data");
            pg_global::result(|| {
                Err(pg_err(
                    ERRCODE_WRONG_OBJECT_TYPE,
                    &msg,
                    None,
                    Some("Use the index of one of its partitions."),
                ))
            });
        }
    }
}
pub(crate) unsafe fn inspect_expect_inner(
    relid: u32,
    want: *const c_char,
    use_fn: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let (p0, p1, ret, u0, u1) = actions::inspect_expect_lookup(u64::from(relid))?;
        if ret == 0 {
            return Ok(());
        }
        sift_pg_base::pg::pg_try(|eb| {
            let st = sift_rs_r3_inspect_expect_check(
                p0.cast(),
                p1.cast(),
                u0 != 0,
                u1 != 0,
                want,
                use_fn,
                eb,
            );
            if st != SiftStatus::Ok {
                eb.status = SiftStatus::ErrHostPropagate as u32;
                eb.arg0 = ERRCODE_WRONG_OBJECT_TYPE;
                return SiftStatus::ErrHostPropagate;
            }
            st
        })
    }
}
pub unsafe extern "C" fn sift_inspect_expect(
    relid: u32,
    want: *const c_char,
    use_fn: *const c_char,
) {
    unsafe { pg_global::result(|| inspect_expect_inner(relid, want, use_fn)) };
}
pub(crate) unsafe fn sift_crt_may_inspect_sql(
    isnull: bool,
    relid: u32,
    outer: bool,
) -> Result<bool, SiftError> {
    let oid = if isnull { 0 } else { relid };
    let uid = unsafe {
        if outer {
            crate::crt::host::pg_syms::GetOuterUserId()
        } else {
            crate::crt::host::pg_syms::GetUserId()
        }
    };
    unsafe { may_inspect_as_inner(uid, oid) }
}
pub(crate) unsafe fn sift_crt_require_owner(isnull: bool, relid: u32) -> Result<(), SiftError> {
    unsafe {
        let oid = if isnull { 0 } else { relid };
        let user = crate::crt::host::pg_syms::GetOuterUserId();
        if oid == 0 {
            if pg::sift_crt_pg_superuser(u64::from(user))? == 0 {
                return Err(pg_err(
                    ERRCODE_INSUFFICIENT_PRIVILEGE,
                    "must be superuser to change the definition of a table that does not exist",
                    None,
                    None,
                ));
            }
            return Ok(());
        }
        require_rel_acl(
            oid,
            |rel| Ok(pg::sift_crt_pg_is_owner(u64::from(user), rel)? != 0),
            pg::sift_crt_pg_not_owner,
        )
    }
}
unsafe fn require_rel_acl(
    oid: u32,
    check: impl FnOnce(u64) -> Result<bool, SiftError>,
    denied: unsafe fn(u64) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let verified = pg::sift_crt_pg_must_exist(u64::from(oid))?;
        if !check(u64::from(verified))? {
            return denied(u64::from(oid));
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_crt_require_select(isnull: bool, relid: u32) -> Result<(), SiftError> {
    unsafe {
        let oid = if isnull { 0 } else { relid };
        if oid == 0 {
            return Err(pg_err(
                ERRCODE_UNDEFINED_TABLE,
                "the relation does not exist",
                None,
                None,
            ));
        }
        let user = crate::crt::host::pg_syms::GetOuterUserId();
        require_rel_acl(
            oid,
            |rel| pg::sift_crt_pg_acl_check(u64::from(user), rel, 1 << 1),
            pg::sift_crt_pg_access_denied,
        )
    }
}
pub unsafe extern "C" fn sift_check_catalog_trigger(
    fcinfo: *mut HostCallInfo,
    fn_name: *const c_char,
    catalog: *const c_char,
) {
    unsafe { crate::crt::host::crt_pg_void3_inspect_cat_trig_chk(fcinfo.cast(), fn_name, catalog) };
}
pub unsafe fn sift_json_build_object_calls(q: *mut u8) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_json_calls(q.cast())? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_json_build_object_swap(q: *mut c_void) {
    unsafe { pg_global::result(|| pg::sift_crt_pg_json_swap(q.cast())) };
}
#[repr(C)]
struct CSiftArgState {
    m: *mut u8,
    has: bool,
    val_null: bool,
    cmp: usize,
    val: usize,
}
pub(crate) unsafe fn sift_crt_argext_trans(
    fcinfo: *mut HostCallInfo,
    dir: c_int,
) -> Result<Option<usize>, SiftError> {
    unsafe {
        let cx = pg::sift_crt_pg_arg_init(fcinfo.cast())? as usize as *mut HostMemCtx;
        let s_null = pg::sift_crt_pg_arg_null(fcinfo.cast(), 0) != 0;
        let mut s: *mut CSiftArgState = if s_null {
            ptr::null_mut()
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 0) as usize as *mut CSiftArgState
        };
        if pg::sift_crt_pg_arg_null(fcinfo.cast(), 2) != 0 {
            return Ok((!s.is_null()).then_some(s as usize));
        }
        let cmp_arg = pg::sift_crt_pg_arg(fcinfo.cast(), 2);
        if s.is_null() {
            let cmp_type = pg::sift_crt_pg_arg_type(fcinfo.cast(), 2) as u32;
            let val_type = pg::sift_crt_pg_arg_type(fcinfo.cast(), 1) as u32;
            let coll = pg::sift_crt_pg_collation(fcinfo.cast()) as u32;
            let meta = pg::sift_crt_pg_arg_meta(
                fcinfo.cast(),
                u64::from(cmp_type),
                u64::from(val_type),
                u64::from(coll),
            )? as usize as *mut u8;
            s = argext_alloc_state(cx, meta)?;
        } else if (&*s).has && !argext_is_better(s, cmp_arg, dir)? {
            return Ok(Some(s as usize));
        }
        let val_null = pg::sift_crt_pg_arg_null(fcinfo.cast(), 1) != 0;
        let val_arg = if val_null {
            0
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 1)
        };
        actions::argext_state_set(s.cast(), cx, cmp_arg, val_arg, u64::from(val_null))?;
        Ok(Some(s as usize))
    }
}
pub(crate) unsafe fn sift_crt_argext_combine(
    fcinfo: *mut HostCallInfo,
    dir: c_int,
) -> Result<Option<usize>, SiftError> {
    unsafe {
        let cx = pg::sift_crt_pg_arg_init(fcinfo.cast())? as usize as *mut HostMemCtx;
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
        let Some(b_ref) = b.as_ref().filter(|b| b.has) else {
            return Ok((!a.is_null()).then_some(a as usize));
        };
        if a.is_null() {
            a = argext_alloc_state(cx, b_ref.m)?;
        }
        let take_b = !(&*a).has || argext_is_better(a, b_ref.cmp as u64, dir)?;
        if take_b {
            actions::argext_state_set(
                a.cast(),
                cx,
                b_ref.cmp as u64,
                b_ref.val as u64,
                u64::from(b_ref.val_null),
            )?;
        }
        Ok(Some(a as usize))
    }
}
unsafe fn argext_alloc_state(
    cx: *mut HostMemCtx,
    meta: *mut u8,
) -> Result<*mut CSiftArgState, SiftError> {
    unsafe {
        let s: *mut CSiftArgState =
            pg::sift_crt_pg_alloc_zero(cx, core::mem::size_of::<CSiftArgState>() as u64)?.cast();
        (&mut *s).m = meta;
        Ok(s)
    }
}
unsafe fn argext_is_better(
    s: *mut CSiftArgState,
    cmp_arg: u64,
    dir: c_int,
) -> Result<bool, SiftError> {
    let cmp_res = unsafe { pg::sift_crt_pg_compare_datum(s.cast(), cmp_arg)? as i32 };
    Ok(sift_rs_argext_is_better(dir, cmp_res))
}
pub(crate) unsafe fn sift_crt_argext_serial(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    Ok(unsafe { actions::argext_serial(fcinfo.cast())? as usize })
}
pub(crate) unsafe fn sift_crt_argext_deserial(
    fcinfo: *mut HostCallInfo,
) -> Result<usize, SiftError> {
    Ok(unsafe { actions::argext_deserial(fcinfo.cast())? as usize })
}
pub(crate) unsafe fn sift_crt_argext_final(
    fcinfo: *mut HostCallInfo,
) -> Result<Option<usize>, SiftError> {
    unsafe {
        let s: *mut CSiftArgState = if pg::sift_crt_pg_arg_null(fcinfo.cast(), 0) != 0 {
            ptr::null_mut()
        } else {
            pg::sift_crt_pg_arg(fcinfo.cast(), 0) as usize as *mut CSiftArgState
        };
        let Some(s_ref) = s.as_ref().filter(|s| s.has && !s.val_null) else {
            return Ok(None);
        };
        let _ = s_ref;
        Ok(Some(actions::argext_datum_copy(s.cast())? as usize))
    }
}
pub unsafe extern "C" fn sift_argext_aggref_dir(a: *const sift_abi::handles::Aggref) -> c_int {
    unsafe {
        pg_global::result_out(0, |out| {
            let name = pg::sift_crt_pg_agg_name(a.cast())?;
            *out = sift_rs_argext_aggref_dir(name, false, false, false, false, false);
            if !name.is_null() {
                sift_par_host_pfree(name.cast());
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_analyzer_config_lookup_index(indexoid: u32, cfg: *mut u8) {
    unsafe { pg_global::result(|| actions::analyzer_lookup_idx(cfg, u64::from(indexoid))) };
}
pub(crate) unsafe fn sift_crt_tokenize(fcinfo: *mut HostCallInfo) -> Result<(), SiftError> {
    unsafe { actions::tokenize_exec(fcinfo.cast()) }
}
pub unsafe extern "C" fn sift_facet_recheck_begin(
    r: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    dir_version: u32,
) {
    unsafe {
        pg_result(index, || {
            pg::sift_crt_pg_facet_begin(
                r.cast(),
                heap.cast(),
                index.cast(),
                snapshot.cast(),
                u64::from(dir_version),
            )
        });
    }
}
pub unsafe fn sift_facet_recheck_verify(
    arg: *mut u8,
    tid: *mut u8,
    want_doc: bool,
    doc: *mut *mut u8,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_facet_verify(
                arg.cast(),
                tid.cast(),
                doc.cast(),
                u64::from(want_doc),
            )? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_facet_recheck_end(r: *mut c_void) {
    unsafe { pg_global::result(|| pg::sift_crt_pg_facet_end(r.cast())) };
}
pub unsafe extern "C" fn sift_fsm_struct_reuse_log(rel: *mut HostRel, ext: *const c_void, n: u32) {
    unsafe {
        pg_result(rel, || {
            crate::crt::host::leaf::op_rt::fsm_reuse_log(
                rel.cast(),
                ext.cast_mut().cast(),
                u64::from(n),
            )
        });
    }
}
pub unsafe extern "C" fn sift_fsm_struct_reuse_redo(r: *mut c_void) {
    unsafe { pg_global::result(|| crate::crt::host::leaf::op_rt::fsm_reuse_redo(r.cast())) };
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
        pg_global::result(|| pg::sift_crt_pg_filter_build(msg.as_mut_ptr().cast()));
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
        pg_global::result(|| actions::filter_build(f.cast(), tbm.cast(), maxbytes as u64));
        f.cast()
    }
}
