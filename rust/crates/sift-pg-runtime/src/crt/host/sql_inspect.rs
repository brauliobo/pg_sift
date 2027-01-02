use super::leaf::actions;
use crate::abi::consts::ROLE_PG_READ_ALL_STATS;
use crate::bm25::SiftAnalyzerConfig;
use crate::crt::cstr_or_empty;
use crate::crt::host::ERRCODE_TRIGGER_VIOLATED;
use crate::crt::host::leaf::actions::TryOpen;
use crate::crt::host::pg;
use crate::crt::host::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_UNDEFINED_TABLE, ERRCODE_WRONG_OBJECT_TYPE,
    pg_err, sift_par_host_pfree, sift_r3_host_rel_name,
};
use crate::crt::ops_inspect::sift_rs_r3_inspect_expect_check;
use crate::csys::sql_api::opt_cstr;
use crate::root::filter;
use crate::root::filter::sift_filter_create;
use crate::root::format_ux::sift_rs_span_fail_msg;
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::argext_ffi::sift_rs_argext_aggref_dir;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_base::pg::rel::OpenRel;
use sift_pg_base::pg::types::LockMode;
use sift_pg_sys::pg::{GetUserId, has_privs_of_role};
pub(crate) fn may_inspect_as_inner(user: u32, heap: u32) -> Result<bool, SiftError> {
    // SAFETY: the check takes any object ids and returns an error of PostgreSQL.
    use sift_pg_sys::pg as sys_pg;
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let mut missing = false;
        let mode = (sys_pg::ACL_SELECT | sys_pg::ACL_MAINTAIN) as sys_pg::AclMode;
        sys_pg::has_privs_of_role(user, sys_pg::ROLE_PG_MONITOR)
            || (heap != 0
                && sys_pg::pg_class_aclcheck_ext(heap, user, mode, &raw mut missing) == sys_pg::AclResult::ACLCHECK_OK
                && !missing)
    })?)
}
pub(crate) fn may_inspect_inner(heap: u32) -> Result<bool, SiftError> {
    may_inspect_as_inner(sift_pg_sys::pg::GetUserId(), heap)
}
pub(crate) fn may_inspect_rel_inner(rel: u32) -> Result<bool, SiftError> {
    may_inspect_inner(heap_of_rel(rel))
}
pub(crate) fn inspect_require_ready_inner(index: &HostRel) -> Result<(), SiftError> {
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
    let Some(index) = (unsafe { index.as_ref() }) else { return };
    unsafe { pg_result(index.as_ptr(), || inspect_require_ready_inner(index)) };
}
pub extern "C" fn sift_may_inspect_as(user: u32, heap: u32) -> bool {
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
        match sift_pg_sys::pg::get_rel_relkind(relid) as u8 {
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
pub extern "C" fn sift_require_acl(relid: u32, any_of: u32) {
    unsafe {
        pg_global::result(|| actions::inspect_acl_mask(u64::from(relid), u64::from(any_of)));
    }
}
pub extern "C" fn sift_open_target(relid: u32, lock: c_int, any_of: u32) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let verified = pg::sift_crt_pg_must_exist(u64::from(relid))?;
            actions::inspect_acl_mask(u64::from(verified), u64::from(any_of))?;
            let lock = LockMode::from_raw(lock);
            let raw = pg::sift_crt_pg_open_relation(u64::from(verified), i64::from(lock.as_raw()))?;
            let rel = OpenRel::<HostRel>::from_raw(raw, lock);
            // Checked again under the lock; a refusal closes the relation.
            actions::inspect_acl_mask(u64::from(verified), u64::from(any_of))?;
            *out = rel.map_or(ptr::null_mut(), |rel| rel.into_raw().cast());
            Ok(())
        })
    }
}
fn try_open_nowait(kind: TryOpen, relid: u32, lock: c_int) -> (Option<OpenRel<HostRel>>, bool) {
    unsafe {
        pg_global::result_out((None, false), |out| {
            let mut is_busy = false;
            let rel = actions::inspect_try_open(kind, relid, LockMode::from_raw(lock), Some(&mut is_busy))?;
            *out = (rel, is_busy);
            Ok(())
        })
    }
}
pub extern "C" fn sift_try_open_listed(relid: u32, lock: c_int, busy: Option<&mut bool>) -> *mut c_void {
    let (rel, is_busy) = try_open_nowait(TryOpen::Relation, relid, lock);
    if let Some(b) = busy {
        *b = is_busy;
    }
    rel.map_or(ptr::null_mut(), |r| r.into_raw().cast())
}
pub unsafe extern "C" fn sift_try_index_open_nowait(
    relid: u32,
    lock: c_int,
    busy: *mut bool,
) -> *mut sift_abi::HostRel {
    // SAFETY: as in `sift_try_open_listed`.
    let (rel, is_busy) = try_open_nowait(TryOpen::Index, relid, lock);
    if let Some(b) = unsafe { busy.as_mut() } {
        *b = is_busy;
    }
    rel.map_or(ptr::null_mut(), OpenRel::into_raw)
}
pub unsafe extern "C" fn sift_require_writable(fn_name: *const c_char) {
    unsafe {
        pg_global::result(|| {
            let name = opt_cstr(fn_name).unwrap_or(c"");
            pg::sift_crt_pg_prevent_write(name)
        });
    }
}
pub extern "C" fn sift_may_inspect_rel(rel: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = may_inspect_rel_inner(rel)?;
            Ok(())
        })
    }
}
pub(crate) fn rel_priv_denied_err(relid: u32, heap: u32, maintain_only: bool) -> SiftError {
    unsafe {
        let rel_name = |oid: u32| cstr_or_empty(sift_pg_sys::pg::get_rel_name(oid));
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
pub fn require_inspect_access(relid: u32) {
    if !sift_may_inspect_rel(relid) {
        sift_require_acl(relid, (1 << 1) | (1 << 14));
    }
}
pub(crate) fn check_inspect_inner(relid: u32) -> Result<(), SiftError> {
    let heap = heap_of_rel(relid);
    if may_inspect_inner(heap)? { Ok(()) } else { Err(rel_priv_denied_err(relid, heap, false)) }
}
pub extern "C" fn sift_check_inspect(relid: u32) {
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
/// Refuses a relation that is not the one a function of ours wants.
pub(crate) fn inspect_expect_inner(relid: u32, want: Option<&CStr>, use_fn: Option<&CStr>) -> Result<(), SiftError> {
    let want_s = want.and_then(|s| s.to_str().ok());
    let use_s = use_fn.and_then(|s| s.to_str().ok());
    // SAFETY: the syscache lookup and check run on the backend thread under a guard.
    unsafe {
        let info = sift_pg_base::pg::guard(|| {
            let tup = sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::RELOID, relid as usize);
            (!tup.is_null()).then(|| {
                let f = &*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_class>(tup);
                let name = sift_pg_sys::pg::pstrdup(f.relname.data.as_ptr());
                let kind = if f.relam != 0 { sift_pg_sys::pg::get_am_name(f.relam) } else { ptr::null_mut() };
                let is_idx = f.relkind == sift_pg_sys::pg::RELKIND_INDEX as c_char;
                let is_part = f.relkind == sift_pg_sys::pg::RELKIND_PARTITIONED_INDEX as c_char;
                sift_pg_sys::pg::ReleaseSysCache(tup);
                (name, kind, is_idx, is_part)
            })
        })?;
        let Some((name, kind, is_idx, is_part)) = info else {
            return Ok(());
        };
        let name_s = cstr_or_empty(name.cast());
        let am_s = (!kind.is_null()).then(|| cstr_or_empty(kind.cast()));
        sift_pg_base::pg::pg_try(|eb| {
            let st = sift_rs_r3_inspect_expect_check(name_s, am_s, is_idx, is_part, want_s, use_s, eb);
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
    // SAFETY: C passes C strings or none.
    unsafe { pg_global::result(|| inspect_expect_inner(relid, opt_cstr(want), opt_cstr(use_fn))) };
}
pub(crate) fn sift_crt_may_inspect_sql(oid: u32, outer: bool) -> Result<bool, SiftError> {
    let uid = if outer { sift_pg_sys::pg::GetOuterUserId() } else { sift_pg_sys::pg::GetUserId() };
    may_inspect_as_inner(uid, oid)
}
pub(crate) fn sift_crt_require_owner(oid: u32) -> Result<(), SiftError> {
    unsafe {
        let user = sift_pg_sys::pg::GetOuterUserId();
        if oid == 0 {
            if !sift_pg_base::pg::guard(|| sift_pg_sys::pg::superuser_arg(user))? {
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
            |rel| {
                Ok(sift_pg_base::pg::guard(|| {
                    sift_pg_sys::pg::object_ownercheck(sift_pg_sys::pg::RelationRelationId, rel as u32, user)
                })?)
            },
            pg::sift_crt_pg_not_owner,
        )
    }
}
fn require_rel_acl(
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
pub(crate) fn sift_crt_require_select(oid: u32) -> Result<(), SiftError> {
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
    // SAFETY: a trigger function passes its call, its name and its catalog.
    unsafe {
        pg_global::result(|| {
            let refusal = match pg::sift_crt_pg_check_trigger(fcinfo.cast(), catalog.cast_mut().cast())? {
                1 => format!("{} is a BEFORE ROW trigger function", crate::crt::cstr_or_empty(fn_name)),
                2 => {
                    let (name, catalog) = (crate::crt::cstr_or_empty(fn_name), crate::crt::cstr_or_empty(catalog));
                    format!("{name}: only valid on {catalog}")
                }
                _ => return Ok(()),
            };
            Err(pg_err(ERRCODE_TRIGGER_VIOLATED, &refusal, None, None))
        });
    }
}
pub unsafe fn sift_json_build_object_calls(q: *mut u8) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_json_calls(q.cast())? != 0;
            Ok(())
        })
    }
}
pub extern "C" fn sift_json_build_object_swap(q: Option<&mut sift_pg_sys::pg::Query>) {
    let Some(q) = q else { return };
    unsafe { pg_global::result(|| pg::sift_crt_pg_json_swap(ptr::from_mut(q))) };
}
pub fn argext_aggref_dir(a: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Aggref>) -> Result<c_int, SiftError> {
    unsafe {
        let name = pg::sift_crt_pg_agg_name(a.as_ptr().cast())?;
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
        let extents = sift_pg_base::guard::opt_slice(ext.cast(), n as usize);
        pg_result(rel, || crate::crt::host::leaf::op_rt::fsm_reuse_log(&*rel, extents));
    }
}
pub unsafe extern "C" fn sift_fsm_struct_reuse_redo(r: *mut c_void) {
    unsafe { pg_global::result(|| crate::crt::host::leaf::op_rt::fsm_reuse_redo(&mut *r.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_init(page: *mut c_char, ptype: c_int, gen_id: u64) {
    unsafe {
        crate::crt::host::pg_syms::sift_page_init_data(&mut *page.cast(), ptype as u16, gen_id);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_span_fail(what: *const c_char, need: usize, have: usize) {
    unsafe {
        let mut msg = sift_rs_span_fail_msg(sift_pg_base::guard::opt_cstr(what), need, have);
        pg_global::result(|| pg::sift_crt_pg_filter_build(msg.as_mut_ptr().cast()));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_filter_build(
    tbm: Option<&mut sift_pg_sys::pg::TIDBitmap>,
    maxbytes: usize,
    mcxt: Option<&HostMemCtx>,
) -> *mut c_void {
    let Some(tbm) = tbm else { return ptr::null_mut() };
    // SAFETY: C passes a bitmap of rows and the context of the filter.
    unsafe {
        let f = sift_filter_create(mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr));
        pg_global::result(|| {
            let pages = pg::sift_crt_pg_tbm_begin(ptr::from_mut(tbm))?;
            let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
            let add = loop {
                let more = pg::sift_crt_pg_tbm_next(
                    pages.cast(),
                    (&raw mut blk).cast(),
                    (&raw mut lossy).cast(),
                    offs.as_mut_ptr().cast(),
                    (&raw mut noffs).cast(),
                );
                match more {
                    Ok(0) => break Ok(()),
                    Err(e) => break Err(e),
                    Ok(_) => {}
                }
                if let Some(f) = f.cast::<filter::SiftFilter>().as_mut() {
                    if let Err(e) = filter::FilterBuilder::borrow(f).add_tbm_page(
                        blk,
                        lossy,
                        offs.get(..noffs.max(0) as usize).unwrap_or_default(),
                        maxbytes as u64,
                    ) {
                        break Err(e);
                    }
                }
            };
            let _ = pg::sift_crt_pg_tbm_end(pages.cast());
            add
        });
        f.cast()
    }
}
