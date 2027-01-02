use crate::common::SIFT_META_QUARANTINED;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI8, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{CompareType, SIFT_FORMAT1_MAJOR, translate_cmptype, translate_strategy};
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::sys::pg::IndexBulkDeleteResult;
static DEFAULT_CLASS_PRESENT: AtomicI8 = AtomicI8::new(-1);
use crate::host::{sift_new_relation_format_major, sift_tbl_pop_new_format, sift_tbl_push_new_format};
use sift_host::pg_consts::{SIFT_SKIP_VACUUM, SIFT_SKIP_WRITE};
use sift_pg_base::pg::RelFields;
use sift_pg_col::am::index_maintenance::{
    sift_r3_col_ambeginscan_run_try, sift_r3_col_ambulkdelete_run_try, sift_r3_col_amcanreturn_run_try,
    sift_r3_col_aminsert_run_try, sift_r3_col_amvacuumcleanup_run_try, sift_r3_col_default_opclass_present_try,
    sift_r3_col_ops_buildphasename_try, sift_r3_col_ops_first_build_phase, sift_r3_col_vacuum_stats_try,
};
use sift_pg_col::am::relation_access::{
    sift_r3_col_ambuildempty_run_try, sift_r3_col_format1_only_try, sift_r3_col_ops_check_build_try,
    sift_r3_col_ops_flush_held_try, sift_r3_col_quarantine_skips_try, sift_r3_col_reset_test_workers,
};
unsafe extern "C" {
    static sift_col_f1_ops: c_void;
    static sift_col_v2_ops: c_void;
}
struct FormatPushGuard {
    active: bool,
}
impl FormatPushGuard {
    fn push(active: bool) -> Self {
        if active {
            sift_tbl_push_new_format(SIFT_FORMAT1_MAJOR);
        }
        Self { active }
    }
}
impl Drop for FormatPushGuard {
    fn drop(&mut self) {
        if self.active {
            sift_tbl_pop_new_format();
        }
    }
}
#[inline]
fn col_format_ops_table() -> [(u16, *const c_void); 2] {
    [
        (SIFT_FORMAT1_MAJOR, &raw const sift_col_f1_ops),
        (sift_col_am::dispatch::SIFT_FORMAT2_MAJOR_ID, &raw const sift_col_v2_ops),
    ]
}
#[inline]
pub fn ops_ptr_for_major(major: u16) -> Result<*const c_void, sift_host::SiftError> {
    let table = col_format_ops_table();
    crate::common::router_ops_or_err(
        "sift_col",
        major,
        &table,
        "Install the pg_sift release that wrote the index, or REINDEX it.",
    )
}
pub unsafe fn sift_rs_col_ops_of_major(major: u16, out: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = ops_ptr_for_major(major)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_col_ops_for_build(out: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = ops_ptr_for_major(sift_new_relation_format_major())?;
            Ok(())
        })
    }
}
pub fn sift_rs_col_flush_held() -> Result<(), sift_host::SiftError> {
    for &(_, ops) in &col_format_ops_table() {
        unsafe { host_result!(sift_r3_col_ops_flush_held_try(ops.cast())) }?;
    }
    Ok(())
}
pub unsafe fn sift_rs_col_route_ambuild(
    heap: &HostRel,
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    out_res: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let format1 = sift_r3_col_format1_only_try(&*index)?;
        sift_r3_col_reset_test_workers();
        let _guard = FormatPushGuard::push(format1);
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        host_result!(sift_r3_col_ops_check_build_try(ops.cast(), heap.as_ptr(), index.as_ptr()))?;
        let res = run_ambuild(ops.cast(), heap, index, info)?;
        *out_res = res.cast();
        Ok(())
    }
}
unsafe fn run_ambuild(
    ops: *const sift_pg_col::am::relation_access::ColFormatOpsVtbl,
    heap: &HostRel,
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
) -> Result<*mut sift_pg_sys::pg::IndexBuildResult, sift_host::SiftError> {
    // SAFETY: caller passes valid format ops vtable, open relations, and PG IndexInfo.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let vtbl = &*ops;
            let ii = &*info.cast::<sift_pg_sys::pg::IndexInfo>();
            if ii.ii_Concurrent
                && vtbl.major == sift_pg_col::am::relation_access::SIFT_FORMAT_MAJOR as u16
                && sift_pg_col::track::swap::sift_col_ric_origin(index.as_ptr()) != 0
            {
                let nm = sift_pg_base::cstr::cstr_lossy(sift_pg_col::host::f1::sift_col_final_name(index));
                let msg =
                    sift_pg_base::cstr::cstring_lossy(std::format!("sift_col index \"{nm}\" will stay in Format 1",));
                if sift_pg_sys::pg::errstart(sift_pg_base::abi::consts::PG_NOTICE, ptr::null()) {
                    sift_pg_sys::pg::errmsg_internal(c"%s".as_ptr(), msg.as_ptr());
                    sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
                }
            }
            let out = (vtbl.ambuild)(heap.as_ptr(), index.as_ptr(), info);
            crate::am::utility::sift_tbl_track_reindex_build(index.oid(), ii.ii_Concurrent);
            out
        })
    }
}
pub fn sift_rs_col_route_ambuildempty(index: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        let format1 = sift_r3_col_format1_only_try(&*index)?;
        let _guard = FormatPushGuard::push(format1);
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        host_result!(sift_r3_col_ops_check_build_try(ops.cast(), ptr::null_mut(), index.as_ptr()))?;
        host_result!(sift_r3_col_ambuildempty_run_try(ops.cast(), index.as_ptr()))?;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsColRouteAminsertArgs {
    pub index: *mut HostRel,
    pub values: *mut c_void,
    pub isnull: *mut bool,
    pub heap_tid: *mut c_void,
    pub heap: *mut HostRel,
    pub check_unique: c_int,
    pub index_unchanged: bool,
    pub index_info: *mut c_void,
    pub out_inserted: *mut bool,
}
pub fn sift_rs_col_route_aminsert(
    SiftRsColRouteAminsertArgs {
        index,
        values,
        isnull,
        heap_tid,
        heap,
        check_unique,
        index_unchanged,
        index_info,
        out_inserted,
    }: SiftRsColRouteAminsertArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut skip = false;
        sift_r3_col_quarantine_skips_try(&*index, SIFT_SKIP_WRITE as c_int, &mut skip);
        let mut inserted = false;
        if !skip {
            host_result!(sift_r3_col_aminsert_run_try(
                index,
                values.cast(),
                isnull,
                heap_tid.cast(),
                heap,
                check_unique,
                index_unchanged,
                index_info.cast(),
                &mut inserted
            ))?;
        }
        *out_inserted = inserted;
        Ok(())
    }
}
fn route_vacuum_common(
    index: &HostRel,
    stats: Option<sift_pg_base::pg::borrow::PgRef<'_, IndexBulkDeleteResult>>,
    run: impl FnOnce() -> Result<*mut IndexBulkDeleteResult, sift_host::SiftError>,
) -> Result<*mut IndexBulkDeleteResult, sift_host::SiftError> {
    let mut skip = false;
    sift_r3_col_quarantine_skips_try(index, SIFT_SKIP_VACUUM as c_int, &mut skip);
    if !skip {
        run()
    } else if let Some(stats) = stats {
        Ok(stats.as_ptr())
    } else {
        sift_r3_col_vacuum_stats_try()
    }
}
macro_rules! route_vacuum_ffi {
    ($index:expr, $stats:expr, $out:expr, |$res:ident, $eb:ident| $call:expr) => {
        unsafe {
            *$out = route_vacuum_common($index, sift_pg_base::pg::borrow::PgRef::from_raw($stats.cast()), || {
                host_out(ptr::null_mut(), |$res, $eb| $call)
            })?
            .cast();
            Ok(())
        }
    };
}
pub unsafe fn sift_rs_col_route_ambulkdelete(
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    stats: *mut c_void,
    cb: *mut c_void,
    cb_state: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    route_vacuum_ffi!(index, stats, out, |res, eb| {
        sift_r3_col_ambulkdelete_run_try(info.cast(), stats.cast(), cb, cb_state, res, eb)
    })
}
pub unsafe fn sift_rs_col_route_amvacuumcleanup(
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    stats: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    route_vacuum_ffi!(index, stats, out, |res, eb| sift_r3_col_amvacuumcleanup_run_try(
        info.cast(),
        stats.cast(),
        res,
        eb
    ))
}
pub unsafe fn sift_rs_col_route_ambuildphasename(
    phase: i64,
    out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for &(_, ops) in col_format_ops_table().iter().rev() {
            if phase >= sift_r3_col_ops_first_build_phase(&*ops.cast()) {
                let name = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_col_ops_buildphasename_try(ops.cast(), phase, output, eb)
                })?;
                *out = name;
                return Ok(());
            }
        }
        *out = ptr::null_mut();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_route_ambeginscan(
    index: &HostRel,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let scan = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_col_ambeginscan_run_try(index.as_ptr(), nkeys, norderbys, SIFT_META_QUARANTINED, output, eb)
        })?;
        *out = scan.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_route_amcanreturn(
    index: &HostRel,
    attno: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let can = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_col_amcanreturn_run_try(index.as_ptr(), attno, output, eb)
        })?;
        *out = can;
        Ok(())
    }
}
pub extern "C" fn sift_rs_col_translatestrategy(strategy: u16) -> c_int {
    translate_strategy(strategy) as c_int
}
pub extern "C" fn sift_rs_col_translatecmptype(cmptype: c_int) -> u16 {
    let ct = match cmptype {
        1 => CompareType::Lt,
        2 => CompareType::Le,
        3 => CompareType::Eq,
        4 => CompareType::Ge,
        5 => CompareType::Gt,
        _ => CompareType::Invalid,
    };
    translate_cmptype(ct).unwrap_or(0)
}
pub extern "C" fn sift_rs_col_default_class_inval() {
    DEFAULT_CLASS_PRESENT.store(-1, Ordering::Relaxed);
}
pub extern "C" fn sift_rs_col_offers_order(
    creating_extension: bool,
    out: Option<&mut bool>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi_opt(err, || {
            let Some(out) = out else { return Ok(()) };
            if creating_extension {
                *out = false;
                return Ok(());
            }
            let cached = DEFAULT_CLASS_PRESENT.load(Ordering::Relaxed);
            *out = if cached < 0 {
                let found = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_col_default_opclass_present_try(output, eb)
                })?;
                DEFAULT_CLASS_PRESENT.store(i8::from(found), Ordering::Relaxed);
                found
            } else {
                cached != 0
            };
            Ok(())
        })
    }
}
