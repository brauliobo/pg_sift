use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_LOCK, cm_rel_info, sift_cpg_get_attnum, sift_cpg_index_close,
    sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::table::sift_rs_col_ops_for_build;
use crate::host::types::{CVxidConflict, SiftConnSpecsC};
use crate::leaves::access;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftColFormatOps;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::PgSlice;
use sift_pg_base::sys::pg::{IndexBulkDeleteResult, IndexStmt, IndexVacuumInfo};
pub unsafe fn sift_r3_col_vacuum_stats_try(
    stats: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult,
) -> Result<*mut c_void, SiftError> {
    if !stats.is_null() {
        return Ok(stats.cast());
    }
    host_out(ptr::null_mut(), |out, eb| unsafe { sift_cpg_palloc(sift_cpg_mcxt_current().cast(), 128, true, out, eb) })
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn route_amcostestimate(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut sift_pg_base::sys::pg::IndexPath,
    lc: f64,
    st: *mut f64,
    tot: *mut f64,
    sel: *mut f64,
    cor: *mut f64,
    pgs: *mut f64,
) {
    // SAFETY: caller passes valid planner cost estimate pointers.
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::guard::run_ffi(eb, || {
                sift_pg_base::host_result!(access::sift_cm_estimate_cost(
                    path.cast(),
                    st.cast(),
                    tot.cast(),
                    sel.cast(),
                    cor.cast(),
                    pgs as usize as u64,
                    root.cast(),
                    lc,
                ))
            })
        });
    }
}
pub unsafe fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64 {
    let format_flags = unsafe { access::sift_cm_format_flags((ops as *mut u8).cast()) };
    format_flags.phase
}
#[derive(Debug)]
pub struct ColIndexStmt<'a> {
    stmt: &'a IndexStmt,
    name: &'a str,
}
impl<'a> ColIndexStmt<'a> {
    /// The parse tree and its strings must stay live and unchanged through acquisition of the locks.
    pub unsafe fn ordinary(parse: Option<&'a sift_abi::PgNode>) -> Option<Self> {
        unsafe {
            let info = access::sift_cm_index_statement(parse?.as_ptr().cast());
            let stmt = info.statement.cast::<IndexStmt>().as_ref()?;
            let name = core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(info.name.cast())).unwrap_or("");
            Some(Self { stmt, name })
        }
    }

    pub fn name(&self) -> &str {
        self.name
    }

    pub fn option(&self, name: &CStr) -> Result<&str, SiftError> {
        // SAFETY: the option is a string in the statement context or a static empty string.
        unsafe {
            let value =
                host_out(ptr::null(), |out, eb| sift_r3_lock_build_option_try(self.stmt, name.as_ptr(), out, eb))?;
            Ok(core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(value)).unwrap_or(""))
        }
    }

    pub fn child(&self, mode: c_int) -> Result<u32, SiftError> {
        host_out(0, |out, eb| unsafe {
            sift_r3_lock_child_relid_try(ptr::from_ref(self.stmt).cast_mut(), mode, out, eb)
        })
    }
}
pub fn sift_r3_lock_build_ops_info_try() -> Result<(bool, bool, *const c_void), SiftError> {
    unsafe {
        let ops = host_out(ptr::null(), |out, eb| sift_rs_col_ops_for_build(out, eb))?;
        let flags = access::sift_cm_format_flags(ops.cast_mut());
        Ok((flags.journal_ready, flags.tracks_addresses, ops))
    }
}
pub fn sift_r3_lock_is_plain_heap_am_try(oid: u32) -> Result<bool, SiftError> {
    let am = host_out(0u64, |out, eb| unsafe { access::sift_cm_relation_am(u64::from(oid), out, eb) })?;
    Ok(am == 2) // HEAP_TABLE_AM_OID = 2
}
pub fn sift_r3_lock_held_by_me(oid: u32, mode: c_int) -> bool {
    unsafe { access::sift_cm_lock_held(oid, mode) }
}
pub fn sift_r3_lock_collect_auto_parents_try(
    child: u32,
    stmt: &ColIndexStmt<'_>,
) -> Result<Vec<(u32, i16)>, SiftError> {
    unsafe {
        let (mut n, mut data) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_auto_parents(
            u64::from(child),
            ptr::from_ref(stmt.stmt).cast_mut().cast(),
            &mut data,
            &mut n
        ))?;
        let keys = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast::<u64>(), n as usize));
        Ok(keys.as_deref().unwrap_or_default().iter().map(|&v| ((v >> 16) as u32, v as i16)).collect())
    }
}
pub fn sift_r3_lock_collect_named_parents_try(child: u32, text: &CStr) -> Result<Vec<(u32, i16)>, SiftError> {
    unsafe {
        let mut perr = ptr::null();
        let specs: *mut SiftConnSpecsC = sift_conn_parse(text.as_ptr(), &mut perr);
        let Some(parsed) = specs.as_ref() else { return Ok(Vec::new()) };
        let res = (|| {
            let mut keys = Vec::with_capacity(parsed.n as usize);
            for &spec in &parsed.c[..parsed.n as usize] {
                let s = &*spec;
                let p = crate::common::resolve_scope_rel(
                    child,
                    (!s.parent_schema.is_null()).then(|| core::ffi::CStr::from_ptr(s.parent_schema)),
                    core::ffi::CStr::from_ptr(s.parent_table),
                    NO_LOCK,
                    true,
                )?;
                if p == 0 || p == child {
                    continue;
                }
                let a = sift_cpg_get_attnum(p, s.parent_key);
                if a != 0 {
                    keys.push((p, a));
                }
            }
            Ok(keys)
        })();
        sift_conn_specs_free(specs);
        res
    }
}
fn parent_held_strong(relid: u32) -> Result<bool, SiftError> {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(u64::from(relid), ROW_EXCLUSIVE_LOCK, &mut c_p0, &mut c_i2))?;
        if !c_p0.is_null() {
            sift_cpg_pfree(c_p0);
        }
        Ok(c_i2 > 0)
    }
}
pub unsafe fn sift_r3_lock_prelock_parent_try(table: u32, att: i16, ops: &SiftColFormatOps) -> Result<(), SiftError> {
    unsafe {
        if sift_r3_lock_held_by_me(table, SHARE_LOCK) || parent_held_strong(table)? {
            return Ok(());
        }
        let parent = crate::common::try_open_rel_op(table, ACCESS_SHARE_LOCK)?;
        if parent.is_null() {
            return Ok(());
        }
        let run = (|| -> Result<(), SiftError> {
            if !cm_rel_info(parent.cast()).plain_heap {
                return Ok(());
            }
            let major = access::sift_cm_format_flags(ops.as_ptr().cast()).major as u16;
            let pidx = host_out(0u32, |out, eb| {
                crate::host::table::sift_rs_conn_serving_index(parent.cast(), att, major, out, eb)
            })?;
            if pidx == 0 {
                return Ok(());
            }
            let idx = host_out(ptr::null_mut(), |out, eb| sift_cpg_index_open(pidx, ACCESS_SHARE_LOCK, out, eb))?;
            let ready = host_out(false, |out, eb| {
                access::sift_cm_journal_ready(ops.as_ptr().cast(), parent, idx.cast(), out, eb)
            });
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            if !ready? && !parent_held_strong(table)? {
                let acquired =
                    host_out(false, |out, eb| access::sift_cm_try_lock(parent, i64::from(SHARE_LOCK), out, eb))?;
                if !acquired && !parent_held_strong(table)? {
                    host_result!(access::sift_cm_lock(parent, i64::from(SHARE_LOCK)))?;
                }
            }
            Ok(())
        })();
        sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK);
        run
    }
}
pub fn sift_r3_lock_get_conflicts_try(relid: u32, mode: c_int) -> Result<Vec<CVxidConflict>, SiftError> {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(u64::from(relid), i64::from(mode), &mut c_p0, &mut c_i2))?;
        let count = c_i2 as usize;
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct RawVxid {
            proc_number: c_int,
            local_xid: u32,
        }
        let ids = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(c_p0.cast::<RawVxid>(), count));
        Ok(ids
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|v| CVxidConflict {
                pid: access::sift_cm_backend_pid(v.proc_number),
                proc_number: v.proc_number,
                local_xid: v.local_xid,
            })
            .collect())
    }
}
pub unsafe fn sift_r3_lock_evtrig_parsetree(fcinfo: &sift_abi::HostCallInfo, out_ok: &mut bool) -> *mut c_void {
    unsafe {
        let trigger_info = access::sift_cm_trigger_info(fcinfo.as_ptr().cast());
        *out_ok = trigger_info.event_trigger;
        trigger_info.statement
    }
}
pub unsafe fn cm_peek_format(idx: &HostRel) -> Result<(u64, u16, u64), SiftError> {
    let (mut c_u0, mut c_u1, mut c_u2) = (0u64, 0u64, 0u64);
    unsafe { host_result!(access::sift_cm_peek_format(idx.as_ptr().cast(), &mut c_u0, &mut c_u1, &mut c_u2))? };
    Ok((c_u0, c_u1 as u16, c_u2))
}
sift_pg_base::pg_status! {
    pub fn sift_r3_col_aminsert_run_try(index: *mut HostRel, values: *mut u64, isnull: *mut bool, heap_tid: *mut sift_abi::ffi::CItemPointerData, heap: *mut HostRel, check_unique: c_int, index_unchanged: bool, index_info: *mut sift_abi::PgIndexInfo, out_inserted: *mut bool);
    pub fn sift_r3_col_ambulkdelete_run_try(info: *mut IndexVacuumInfo, stats: *mut IndexBulkDeleteResult, cb: *mut c_void, cb_state: *mut c_void, out: *mut *mut IndexBulkDeleteResult);
    pub fn sift_r3_col_amvacuumcleanup_run_try(info: *mut IndexVacuumInfo, stats: *mut IndexBulkDeleteResult, out: *mut *mut IndexBulkDeleteResult);
    pub fn sift_r3_col_ambeginscan_run_try(index: *mut HostRel, nkeys: c_int, norderbys: c_int, quar_flag: u32, out: *mut *mut sift_abi::HostIndexScan);
    pub fn sift_r3_col_amcanreturn_run_try(index: *mut HostRel, attno: c_int, out: *mut bool);
    pub fn sift_r3_col_default_opclass_present_try(out: *mut bool);
    pub fn sift_r3_lock_db_has_extension_try(out: *mut bool);
    pub fn sift_r3_lock_build_option_try(stmt: *const IndexStmt, name: *const c_char, out: *mut *const c_char);
    pub fn sift_r3_lock_conditional_oid_try(oid: u32, mode: c_int, out_ok: *mut bool);
    pub fn sift_r3_lock_log_waiting_try(relid: u32, count: c_int, detail: *const c_char);
    pub fn sift_r3_lock_wait_for_lockers_try(relid: u32, mode: c_int);
}
sift_pg_base::pg_status! {
    pub fn sift_r3_col_ops_buildphasename_try(ops: *const SiftColFormatOps, phase: i64, out: *mut *mut c_char);
    pub fn sift_r3_lock_child_relid_try(stmt: *mut IndexStmt, mode: c_int, out_oid: *mut u32);
    pub fn sift_r3_lock_is_plain_heap_try(oid: u32, out_plain: *mut bool);
}

#[inline]
pub unsafe fn sift_r3_lock_unlock_oid_try(oid: u32, mode: c_int) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::UnlockRelationOid(oid, mode)) }
}

#[inline]
pub fn sift_r3_lock_rel_name_try(oid: u32) -> Result<*mut c_char, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::get_rel_name(oid)) }
}
