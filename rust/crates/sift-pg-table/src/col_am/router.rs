use crate::common::SIFT_META_QUARANTINED;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI8, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{
    CompareType, SIFT_FORMAT1_MAJOR, translate_cmptype, translate_strategy,
};
use sift_pg_base::host_result;
static DEFAULT_CLASS_PRESENT: AtomicI8 = AtomicI8::new(-1);
const SIFT_SKIP_WRITE: c_int = 0;
const SIFT_SKIP_VACUUM: c_int = 1;
use crate::host::{
    sift_new_relation_format_major, sift_tbl_pop_new_format, sift_tbl_push_new_format,
};
use sift_pg_col::am::index_maintenance::{
    CostEstimateOut, sift_r3_col_ambeginscan_run_try, sift_r3_col_ambulkdelete_run_try,
    sift_r3_col_amcanreturn_run_try, sift_r3_col_amcostestimate_run_try,
    sift_r3_col_aminsert_run_try, sift_r3_col_amvacuumcleanup_run_try,
    sift_r3_col_default_opclass_present_try, sift_r3_col_ops_buildphasename_try,
    sift_r3_col_ops_first_build_phase, sift_r3_col_vacuum_stats_try,
};
use sift_pg_col::am::relation_access::{
    sift_r3_col_ambuild_run_try, sift_r3_col_ambuildempty_run_try, sift_r3_col_format1_only_try,
    sift_r3_col_ops_check_build_try, sift_r3_col_ops_flush_held_try,
    sift_r3_col_quarantine_skips_try, sift_r3_col_reset_test_workers,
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
        (
            sift_col_am::dispatch::SIFT_FORMAT2_MAJOR_ID,
            &raw const sift_col_v2_ops,
        ),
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
pub unsafe fn sift_rs_col_ops_of_major(
    major: u16,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let ops = ops_ptr_for_major(major)?;
            *out = ops;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_col_ops_for_build(
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let major = sift_new_relation_format_major();
            let ops = ops_ptr_for_major(major)?;
            *out = ops;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_col_flush_held() -> Result<(), sift_host::SiftError> {
    for &(_, ops) in &col_format_ops_table() {
        unsafe { host_result!(sift_r3_col_ops_flush_held_try(ops.cast())) }?;
    }
    Ok(())
}
pub unsafe fn sift_rs_col_route_ambuild(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    out_res: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let format1 = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_col_format1_only_try(index, output, eb)
        })?;
        sift_r3_col_reset_test_workers();
        let _guard = FormatPushGuard::push(format1);
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        host_result!(sift_r3_col_ops_check_build_try(ops.cast(), heap, index))?;
        let res = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_col_ambuild_run_try(ops.cast(), heap, index, info, output, eb)
        })?;
        *out_res = res.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_route_ambuildempty(
    index: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let format1 = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_col_format1_only_try(index, output, eb)
        })?;
        let _guard = FormatPushGuard::push(format1);
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        host_result!(sift_r3_col_ops_check_build_try(
            ops.cast(),
            ptr::null_mut(),
            index
        ))?;
        host_result!(sift_r3_col_ambuildempty_run_try(ops.cast(), index))?;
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
pub unsafe fn sift_rs_col_route_aminsert(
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
        sift_r3_col_quarantine_skips_try(index, SIFT_SKIP_WRITE, &mut skip);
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
unsafe fn route_vacuum_common(
    index: *mut HostRel,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    out: *mut *mut c_void,
    run_fn: impl FnOnce(*mut *mut c_void, &mut SiftErrBuf) -> SiftStatus,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut skip = false;
        sift_r3_col_quarantine_skips_try(index, SIFT_SKIP_VACUUM, &mut skip);
        let mut res = ptr::null_mut();
        if skip {
            host_result!(sift_r3_col_vacuum_stats_try(stats.cast(), &mut res))?;
        } else {
            host_result!((run_fn)(&mut res))?;
        }
        *out = res;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_route_ambulkdelete(
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    stats: *mut c_void,
    cb: *mut c_void,
    cb_state: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        route_vacuum_common(index, stats.cast(), out, |res, eb| {
            sift_r3_col_ambulkdelete_run_try(
                info.cast(),
                stats.cast(),
                cb,
                cb_state,
                res.cast(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_rs_col_route_amvacuumcleanup(
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    stats: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        route_vacuum_common(index, stats.cast(), out, |res, eb| {
            sift_r3_col_amvacuumcleanup_run_try(info.cast(), stats.cast(), res.cast(), eb)
        })
    }
}
#[derive(Debug)]
pub struct SiftRsColRouteAmcostestimateArgs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub path: *mut sift_abi::PgNode,
    pub loop_count: f64,
    pub startup: *mut f64,
    pub total: *mut f64,
    pub selectivity: *mut f64,
    pub correlation: *mut f64,
    pub pages: *mut f64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_col_route_amcostestimate(
    SiftRsColRouteAmcostestimateArgs {
        root,
        path,
        loop_count,
        startup,
        total,
        selectivity,
        correlation,
        pages,
        err,
    }: SiftRsColRouteAmcostestimateArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_col_amcostestimate_run_try(
                root,
                path,
                loop_count,
                CostEstimateOut {
                    startup,
                    total,
                    selectivity,
                    correlation,
                    pages,
                },
                eb,
            )
        })
    }
}
pub unsafe fn sift_rs_col_route_ambuildphasename(
    phase: i64,
    out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for &(_, ops) in col_format_ops_table().iter().rev() {
            if phase >= sift_r3_col_ops_first_build_phase(ops) {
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
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let scan = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_col_ambeginscan_run_try(
                index,
                nkeys,
                norderbys,
                SIFT_META_QUARANTINED,
                output,
                eb,
            )
        })?;
        *out = scan.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_route_amcanreturn(
    index: *mut HostRel,
    attno: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let can = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_col_amcanreturn_run_try(index, attno, output, eb)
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
pub unsafe extern "C" fn sift_rs_col_offers_order(
    creating_extension: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if creating_extension {
                *out = false;
                return Ok(());
            }
            let cached = DEFAULT_CLASS_PRESENT.load(Ordering::Relaxed);
            let present = if cached < 0 {
                let found = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_col_default_opclass_present_try(output, eb)
                })?;
                DEFAULT_CLASS_PRESENT.store(i8::from(found), Ordering::Relaxed);
                found
            } else {
                cached != 0
            };
            *out = present;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
