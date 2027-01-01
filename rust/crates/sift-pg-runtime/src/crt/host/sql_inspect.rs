use super::leaf::actions;
use crate::abi::consts::ROLE_PG_READ_ALL_STATS;
use crate::bm25::SiftAnalyzerConfig;
use crate::crt::cstr_or_empty;
use crate::crt::host::pg;
use crate::crt::host::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_UNDEFINED_TABLE, ERRCODE_WRONG_OBJECT_TYPE,
    pg_err, sift_par_host_pfree, sift_r3_host_rel_name,
};
use crate::crt::ops_inspect::sift_rs_r3_inspect_expect_check;
use crate::root::filter::sift_filter_create;
use crate::root::span::sift_rs_span_fail_msg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::argext_ffi::sift_rs_argext_aggref_dir;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_sys::pg::{GetUserId, has_privs_of_role};
pub(crate) fn may_inspect_as_inner(user: u32, heap: u32) -> Result<bool, SiftError> {
    // SAFETY: the check takes any object ids and returns an error of PostgreSQL.
    Ok(unsafe { pg::sift_crt_pg_may_inspect(u64::from(user), u64::from(heap))? } != 0)
}
pub(crate) fn may_inspect_inner(heap: u32) -> Result<bool, SiftError> {
    // SAFETY: the user is a value of this backend.
    may_inspect_as_inner(unsafe { sift_pg_sys::pg::GetUserId() }, heap)
}
pub(crate) unsafe fn may_inspect_rel_inner(rel: u32) -> Result<bool, SiftError> {
    may_inspect_inner(heap_of_rel(rel))
}
pub(crate) unsafe fn inspect_require_ready_inner(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        if pg::sift_crt_pg_index_ready(index.as_ptr().cast()) == 0 {
            let name = cstr_or_empty(sift_r3_host_rel_name(index.as_ptr()));
            let msg = format!("sift index \"{name}\" is not ready to be read");
            return Err(pg_err(
                ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                &msg,
                Some("Its CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY has not finished building it."),
                Some("Wait for the build to finish, or DROP INDEX the one a failed build left."),
            ));
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_inspect_require_ready(index: *mut HostRel) {
    unsafe { pg_result(index, || inspect_require_ready_inner(&*index)) };
}
pub unsafe extern "C" fn sift_may_inspect_as(user: u32, heap: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = may_inspect_as_inner(user, heap)?;
            Ok(())
        })
    }
}
/// The table of an index; any other relation stands for itself.
pub(crate) fn heap_of_rel(relid: u32) -> u32 {
    // SAFETY: lookups by an object id.
    unsafe {
        match crate::crt::host::pg_syms::get_rel_relkind(relid) as u8 {
            b'i' | b'I' => sift_pg_sys::pg::IndexGetRelation(relid, true),
            _ => relid,
        }
    }
}
pub unsafe extern "C" fn sift_may_read_stats() -> bool {
    // SAFETY: a check of the roles of the current user.
    unsafe { has_privs_of_role(GetUserId(), ROLE_PG_READ_ALL_STATS) }
}
pub unsafe extern "C" fn sift_require_stats_reader(fn_name: *const c_char) {
    unsafe {
        if !sift_may_read_stats() {
            let name = cstr_or_empty(fn_name);
            pg_global::result(|| {
                let msg = format!("permission denied for function {name}");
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
            *out = actions::inspect_open_target(u64::from(relid), u64::from(any_of), i64::from(lock))?.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_try_open_listed(relid: u32, lock: c_int, busy: *mut bool) -> *mut c_void {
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
            *out =
                actions::inspect_try_open(pg::sift_crt_pg_try_index, busy.cast(), u64::from(relid), i64::from(lock))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_require_writable(fn_name: *const c_char) {
    unsafe {
        pg_global::result(|| pg::sift_crt_pg_prevent_write(crate::ffi_ptr(fn_name)));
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
        let rel_name = |oid: u32| cstr_or_empty(crate::crt::host::pg_syms::get_rel_name(oid));
        let (rname, hname) = (rel_name(relid), rel_name(heap));
        let kind = if heap == relid { "table" } else { "index" };
        let msg = format!("permission denied for {kind} \"{rname}\"");
        let det = if maintain_only {
            format!("Only the owner of table \"{hname}\" or a role with the MAINTAIN privilege on it can do this.")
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
        let heap = heap_of_rel(relid);
        if may_inspect_inner(heap)? { Ok(()) } else { Err(rel_priv_denied_err(relid, heap, false)) }
    }
}
pub unsafe extern "C" fn sift_check_inspect(relid: u32) {
    unsafe { pg_global::result(|| check_inspect_inner(relid)) };
}
pub unsafe extern "C" fn sift_refuse_partitioned_index(partitioned: bool, name: *const c_char) {
    unsafe {
        if partitioned {
            let n = cstr_or_empty(name);
            pg_global::result(|| {
                let msg = format!("\"{n}\" is a partitioned index, which holds no data");
                Err(pg_err(ERRCODE_WRONG_OBJECT_TYPE, &msg, None, Some("Use the index of one of its partitions.")))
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
            let st = sift_rs_r3_inspect_expect_check(p0.cast(), p1.cast(), u0 != 0, u1 != 0, want, use_fn, eb);
            if st != SiftStatus::Ok {
                eb.status = SiftStatus::ErrHostPropagate as u32;
                eb.arg0 = ERRCODE_WRONG_OBJECT_TYPE;
                return SiftStatus::ErrHostPropagate;
            }
            st
        })
    }
}
pub unsafe extern "C" fn sift_inspect_expect(relid: u32, want: *const c_char, use_fn: *const c_char) {
    unsafe { pg_global::result(|| inspect_expect_inner(relid, want, use_fn)) };
}
pub(crate) unsafe fn sift_crt_may_inspect_sql(oid: u32, outer: bool) -> Result<bool, SiftError> {
    let uid = unsafe { if outer { sift_pg_sys::pg::GetOuterUserId() } else { sift_pg_sys::pg::GetUserId() } };
    may_inspect_as_inner(uid, oid)
}
pub(crate) unsafe fn sift_crt_require_owner(oid: u32) -> Result<(), SiftError> {
    unsafe {
        let user = sift_pg_sys::pg::GetOuterUserId();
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
        require_rel_acl(oid, |rel| Ok(pg::sift_crt_pg_is_owner(u64::from(user), rel)? != 0), pg::sift_crt_pg_not_owner)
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
pub(crate) unsafe fn sift_crt_require_select(oid: u32) -> Result<(), SiftError> {
    unsafe {
        if oid == 0 {
            return Err(pg_err(ERRCODE_UNDEFINED_TABLE, "the relation does not exist", None, None));
        }
        let user = sift_pg_sys::pg::GetOuterUserId();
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
pub unsafe fn argext_aggref_dir(a: *const sift_pg_sys::pg::Aggref) -> Result<c_int, SiftError> {
    unsafe {
        let name = pg::sift_crt_pg_agg_name(a.cast())?;
        let dir = sift_rs_argext_aggref_dir(name, false, false, false, false, false);
        if !name.is_null() {
            sift_par_host_pfree(name.cast());
        }
        Ok(dir)
    }
}
pub fn index_analyzer_options(index: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    actions::index_analyzer_options(index)
}
pub unsafe extern "C" fn sift_fsm_struct_reuse_log(rel: *mut HostRel, ext: *const c_void, n: u32) {
    unsafe {
        pg_result(rel, || crate::crt::host::leaf::op_rt::fsm_reuse_log(rel.cast(), crate::ffi_ptr(ext), u64::from(n)));
    }
}
pub unsafe extern "C" fn sift_fsm_struct_reuse_redo(r: *mut c_void) {
    unsafe { pg_global::result(|| crate::crt::host::leaf::op_rt::fsm_reuse_redo(r.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_init(page: *mut c_char, ptype: c_int, gen_id: u64) {
    unsafe {
        crate::crt::host::pg_syms::sift_page_init_data(page.cast(), ptype as u16, gen_id);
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
pub unsafe extern "C" fn sift_filter_build(tbm: *mut c_void, maxbytes: usize, mcxt: *mut HostMemCtx) -> *mut c_void {
    unsafe {
        let f = sift_filter_create(mcxt);
        pg_global::result(|| actions::filter_build(f.cast(), tbm.cast(), maxbytes as u64));
        f.cast()
    }
}
