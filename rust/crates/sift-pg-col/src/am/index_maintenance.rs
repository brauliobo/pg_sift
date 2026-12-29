use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_LOCK, cm_rel_info, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::table::sift_rs_col_ops_for_build;
use crate::host::types::{CParentKey, CVxidConflict, SiftConnSpecsC};
use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{IndexBulkDeleteResult, IndexStmt, IndexVacuumInfo, SiftColFormatOps};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
pub unsafe fn sift_r3_col_vacuum_stats_try(
    stats: *mut sift_abi::handles::IndexBulkDeleteResult,
) -> Result<*mut c_void, SiftError> {
    if !stats.is_null() {
        return Ok(stats.cast());
    }
    host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_cpg_palloc(sift_cpg_mcxt_current().cast(), 128, true, out, eb)
    })
}
#[derive(Copy, Clone, Debug)]
pub struct CostEstimateOut {
    pub startup: *mut f64,
    pub total: *mut f64,
    pub selectivity: *mut f64,
    pub correlation: *mut f64,
    pub pages: *mut f64,
}
pub unsafe fn sift_r3_col_amcostestimate_run_try(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    loop_count: f64,
    out: CostEstimateOut,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_estimate_cost(
            path.cast(),
            out.startup.cast(),
            out.total.cast(),
            out.selectivity.cast(),
            out.correlation.cast(),
            out.pages as usize as u64,
            root.cast(),
            loop_count,
        ))
    }
}
pub unsafe fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64 {
    let format_flags = unsafe { access::sift_cm_format_flags((ops as *mut u8).cast()) };
    format_flags.phase
}
pub unsafe fn sift_r3_lock_ordinary_col_index(parse: *mut sift_abi::PgNode) -> *mut c_void {
    let index_statement = unsafe { access::sift_cm_index_statement(parse.cast()) };
    index_statement.statement
}
pub unsafe fn sift_r3_lock_build_ops_info_try() -> Result<(bool, bool, *const c_void), SiftError> {
    unsafe {
        let ops = host_out(ptr::null(), |out, eb| sift_rs_col_ops_for_build(out, eb))?;
        let flags = access::sift_cm_format_flags(ops.cast_mut());
        Ok((flags.journal_ready, flags.tracks_addresses, ops))
    }
}
pub unsafe fn sift_r3_lock_stmt_idxname(
    stmt: *const sift_abi::handles::IndexStmt,
) -> *const c_char {
    let index_statement = unsafe { access::sift_cm_index_statement((stmt as *mut u8).cast()) };
    index_statement.name.cast()
}
pub unsafe fn sift_r3_lock_is_plain_heap_am_try(oid: u32) -> Result<bool, SiftError> {
    let am = host_out(0u64, |out, eb| unsafe {
        access::sift_cm_relation_am(u64::from(oid), out, eb)
    })?;
    Ok(am == 2) // HEAP_TABLE_AM_OID = 2
}
pub unsafe fn sift_r3_lock_held_by_me(oid: u32, mode: c_int) -> bool {
    unsafe { access::sift_cm_lock_held(oid, mode) }
}
unsafe fn map_palloc_free<S: Copy, D>(
    src: *mut S,
    n: usize,
    f: impl Fn(S) -> D,
) -> Result<(*mut D, c_int), SiftError> {
    unsafe {
        if n == 0 {
            if !src.is_null() {
                sift_cpg_pfree(src.cast());
            }
            return Ok((ptr::null_mut(), 0));
        }
        let dst = crate::pg_prim::palloc_cur_res::<D>(n, false)
            .inspect_err(|_| sift_cpg_pfree(src.cast()))?;
        for (i, &v) in sift_pg_base::guard::opt_slice(src, n).iter().enumerate() {
            *dst.add(i) = f(v);
        }
        sift_cpg_pfree(src.cast());
        Ok((dst, n as c_int))
    }
}
pub unsafe fn sift_r3_lock_collect_auto_parents_try(
    child: u32,
    stmt: *mut sift_abi::handles::IndexStmt,
) -> Result<(*mut CParentKey, c_int), SiftError> {
    unsafe {
        let (mut c_i1, mut c_p1) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_auto_parents(
            u64::from(child),
            stmt.cast(),
            &mut c_p1,
            &mut c_i1
        ))?;
        map_palloc_free(c_p1.cast::<u64>(), c_i1 as usize, |v| CParentKey {
            table: (v >> 16) as u32,
            att: (v & 0xffff) as u16 as i16,
        })
    }
}
pub unsafe fn sift_r3_lock_collect_named_parents_try(
    child: u32,
    text: *const c_char,
) -> Result<(*mut CParentKey, c_int), SiftError> {
    unsafe {
        let mut perr = ptr::null();
        let specs: *mut SiftConnSpecsC = sift_conn_parse(text, &mut perr);
        if specs.is_null() {
            return Ok((ptr::null_mut(), 0));
        }
        let cap = ((*specs).n).max(1) as usize;
        let mut eb = SiftErrBuf::default();
        let res = (|| -> Result<(*mut CParentKey, c_int), SiftError> {
            let dst = crate::pg_prim::palloc_cur::<CParentKey>(cap, false, &mut eb)
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
            let mut n = 0usize;
            for i in 0..((*specs).n as usize) {
                let s = (*specs).c[i];
                let p = crate::common::resolve_scope_rel(
                    child,
                    (*s).parent_schema,
                    (*s).parent_table,
                    NO_LOCK,
                    true,
                    &mut eb,
                )
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                if p == 0 || p == child {
                    continue;
                }
                let a = sift_cpg_get_attnum(p, (*s).parent_key);
                if a != 0 {
                    *dst.add(n) = CParentKey { table: p, att: a };
                    n += 1;
                }
            }
            Ok((dst, n as c_int))
        })();
        sift_conn_specs_free(specs);
        res
    }
}
unsafe fn parent_held_strong(relid: u32) -> Result<bool, SiftError> {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(
            u64::from(relid),
            ROW_EXCLUSIVE_LOCK,
            &mut c_p0,
            &mut c_i2
        ))?;
        if !c_p0.is_null() {
            sift_cpg_pfree(c_p0);
        }
        Ok(c_i2 > 0)
    }
}
pub unsafe fn sift_r3_lock_prelock_parent_try(
    table: u32,
    att: i16,
    ops: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        if sift_r3_lock_held_by_me(table, SHARE_LOCK) || parent_held_strong(table)? {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let parent = crate::common::try_open_rel_op(table, ACCESS_SHARE_LOCK, &mut eb)
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        if parent.is_null() {
            return Ok(());
        }
        let run = (|| -> Result<(), SiftError> {
            if !cm_rel_info(parent.cast()).plain_heap {
                return Ok(());
            }
            let major = access::sift_cm_format_flags(ops.cast_mut()).major as u16;
            let pidx = host_out(0u32, |out, eb| {
                crate::host::table::sift_rs_conn_serving_index(parent.cast(), att, major, out, eb)
            })?;
            if pidx == 0 {
                return Ok(());
            }
            let idx = host_out(ptr::null_mut(), |out, eb| {
                sift_cpg_index_open(pidx, ACCESS_SHARE_LOCK, out, eb)
            })?;
            let ready = host_out(false, |out, eb| {
                access::sift_cm_journal_ready(ops.cast_mut(), parent, idx.cast(), out, eb)
            });
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            if !ready? && !parent_held_strong(table)? {
                let acquired = host_out(false, |out, eb| {
                    access::sift_cm_try_lock(parent, i64::from(SHARE_LOCK), out, eb)
                })?;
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
pub unsafe fn sift_r3_lock_get_conflicts_try(
    relid: u32,
    mode: c_int,
) -> Result<(*mut CVxidConflict, c_int), SiftError> {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        host_result!(access::sift_cm_lock_conflicts(
            u64::from(relid),
            i64::from(mode),
            &mut c_p0,
            &mut c_i2
        ))?;
        let count = c_i2 as usize;
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct RawVxid {
            proc_number: c_int,
            local_xid: u32,
        }
        map_palloc_free(c_p0.cast::<RawVxid>(), count, |v| CVxidConflict {
            pid: access::sift_cm_backend_pid(v.proc_number),
            proc_number: v.proc_number,
            local_xid: v.local_xid,
        })
    }
}
pub unsafe fn sift_r3_lock_evtrig_parsetree(
    fcinfo: *mut sift_abi::HostCallInfo,
    out_ok: &mut bool,
) -> *mut c_void {
    unsafe {
        let trigger_info = access::sift_cm_trigger_info(fcinfo.cast());
        *out_ok = trigger_info.event_trigger;
        trigger_info.statement
    }
}
pub unsafe fn cm_peek_format(
    idx: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(u64, u16, u64), SiftStatus> {
    let (mut c_u0, mut c_u1, mut c_u2) = (0u64, 0u64, 0u64);
    let st =
        unsafe { access::sift_cm_peek_format(idx.cast(), &mut c_u0, &mut c_u1, &mut c_u2, err) };
    st.into_result()?;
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
pub unsafe fn sift_r3_lock_unlock_oid_try(
    oid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg_prim::pg_try_eb(err, || {
            sift_pg_base::pg::externs::UnlockRelationOid(oid, mode)
        })
    }
}

#[inline]
pub unsafe fn sift_r3_lock_rel_name_try(
    oid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg_prim::pg_try_eb(err, || {
            *out = sift_pg_base::pg::externs::get_rel_name(oid);
        })
    }
}
