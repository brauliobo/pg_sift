//! Live C-ABI cutover for `src/col/am/am.c`, backed by `sift-col-am::dispatch`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI8, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{
    CompareType, FormatMajor, SIFT_FORMAT1_MAJOR, translate_cmptype, translate_strategy,
};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::SIFT_META_QUARANTINED;
use crate::r3_tbl2_ffi::cstr_str;

static DEFAULT_CLASS_PRESENT: AtomicI8 = AtomicI8::new(-1);

const SIFT_SKIP_WRITE: c_int = 0;
const SIFT_SKIP_VACUUM: c_int = 1;

use crate::r3_core_ffi::meta_peek::{
    sift_new_relation_format_major, sift_tbl_pop_new_format, sift_tbl_push_new_format,
};

unsafe extern "C" {
    static sift_col_f1_ops: c_void;
    static sift_col_v2_ops: c_void;

    fn sift_r3_module_version() -> *const c_char;
    fn sift_r3_col_ops_flush_held_try(ops: *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_col_format1_only_try(
        index: *mut c_void,
        out_only: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_ops_check_build_try(
        ops: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_reset_test_workers();
    fn sift_r3_col_ambuild_run_try(
        ops: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        info: *mut c_void,
        out_res: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_ambuildempty_run_try(
        ops: *const c_void,
        index: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_quarantine_skips_try(
        index: *mut c_void,
        skip_kind: c_int,
        out_skip: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_aminsert_run_try(
        index: *mut c_void,
        values: *mut c_void,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut c_void,
        check_unique: c_int,
        index_unchanged: bool,
        index_info: *mut c_void,
        out_inserted: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_vacuum_stats_try(
        stats: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_ambulkdelete_run_try(
        info: *mut c_void,
        stats: *mut c_void,
        cb: *mut c_void,
        cb_state: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_amvacuumcleanup_run_try(
        info: *mut c_void,
        stats: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_amcostestimate_run_try(
        root: *mut c_void,
        path: *mut c_void,
        loop_count: f64,
        startup: *mut f64,
        total: *mut f64,
        selectivity: *mut f64,
        correlation: *mut f64,
        pages: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64;
    fn sift_r3_col_ops_buildphasename_try(
        ops: *const c_void,
        phase: i64,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_ambeginscan_run_try(
        index: *mut c_void,
        nkeys: c_int,
        norderbys: c_int,
        quar_flag: u32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_amcanreturn_run_try(
        index: *mut c_void,
        attno: c_int,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_col_default_opclass_present_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
}

struct FormatPushGuard {
    active: bool,
}

impl FormatPushGuard {
    fn push(active: bool) -> Self {
        if active {
            // SAFETY: pushes format override onto backend-local stack.
            sift_tbl_push_new_format(SIFT_FORMAT1_MAJOR);
        }
        Self { active }
    }
}

impl Drop for FormatPushGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: balances `sift_tbl_push_new_format`.
            sift_tbl_pop_new_format();
        }
    }
}

#[inline]
pub(crate) fn ops_ptr_for_major(major: u16) -> Result<*const c_void, sift_host::SiftError> {
    match FormatMajor::from_u16(major) {
        Ok(FormatMajor::F1) => Ok(&raw const sift_col_f1_ops),
        Ok(FormatMajor::F2) => Ok(&raw const sift_col_v2_ops),
        Err(_) => {
            // SAFETY: `sift_r3_module_version` returns a static NUL-terminated string.
            let ver = unsafe { cstr_str(sift_r3_module_version()) };
            Err(super::unsupported_format_major_err(
                "sift_col",
                major,
                ver,
                "Install the pg_sift release that wrote the index, or REINDEX it.",
            ))
        }
    }
}

/// Resolves the format ops table for `major`.
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ops_of_major(
    major: u16,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ops = ops_ptr_for_major(major)?;
        // SAFETY: caller provides valid writable `out`.
        unsafe { *out = ops };
        Ok(())
    })
}

/// Resolves the format ops table for newly built indexes.
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ops_for_build(
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads backend GUC / push stack for new relation format major.
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        // SAFETY: caller provides valid writable `out`.
        unsafe { *out = ops };
        Ok(())
    })
}

/// Flushes held rows for every registered `sift_col` format engine.
///
/// # Safety
/// `err` must be null or a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_flush_held(err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        for ops in [&raw const sift_col_f1_ops, &raw const sift_col_v2_ops] {
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_col_ops_flush_held_try(ops, eb) }
            })?;
        }
        Ok(())
    })
}

/// Routed `ambuild` entrypoint.
///
/// # Safety
/// All relation/info pointers must be valid PG handles; `out_res` and `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    out_res: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut format1 = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_format1_only_try(index, &mut format1, eb) }
        })?;
        // SAFETY: resets testing counter when `SIFT_TESTING` is enabled.
        unsafe { sift_r3_col_reset_test_workers() };
        let _guard = FormatPushGuard::push(format1);
        // SAFETY: reads active format major after push guard.
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_ops_check_build_try(ops, heap, index, eb) }
        })?;
        let mut res: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_ambuild_run_try(ops, heap, index, info, &mut res, eb) }
        })?;
        // SAFETY: caller provides writable `out_res`.
        unsafe { *out_res = res };
        Ok(())
    })
}

/// Routed `ambuildempty` entrypoint.
///
/// # Safety
/// `index` must be a valid PG `Relation`; `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_ambuildempty(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut format1 = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_format1_only_try(index, &mut format1, eb) }
        })?;
        let _guard = FormatPushGuard::push(format1);
        // SAFETY: reads active format major after push guard.
        let major = sift_new_relation_format_major();
        let ops = ops_ptr_for_major(major)?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_ops_check_build_try(ops, ptr::null_mut(), index, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_ambuildempty_run_try(ops, index, eb) }
        })?;
        Ok(())
    })
}

/// Routed `aminsert` entrypoint with quarantine pre-check.
///
/// # Safety
/// Pointers must match PG's `aminsert` ABI; `out_inserted` and `err` must be writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_route_aminsert(
    index: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut c_void,
    out_inserted: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut skip = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_quarantine_skips_try(index, SIFT_SKIP_WRITE, &mut skip, eb) }
        })?;
        let mut inserted = false;
        if !skip {
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_col_aminsert_run_try(
                        index,
                        values,
                        isnull,
                        heap_tid,
                        heap,
                        check_unique,
                        index_unchanged,
                        index_info,
                        &mut inserted,
                        eb,
                    )
                }
            })?;
        }
        // SAFETY: caller provides writable `out_inserted`.
        unsafe { *out_inserted = inserted };
        Ok(())
    })
}

unsafe fn route_vacuum_common(
    index: *mut c_void,
    stats: *mut c_void,
    out: *mut *mut c_void,
    run_fn: impl FnOnce(*mut *mut c_void, *mut SiftErrBuf) -> SiftStatus,
) -> Result<(), sift_host::SiftError> {
    let mut skip = false;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_col_quarantine_skips_try(index, SIFT_SKIP_VACUUM, &mut skip, eb) }
    })?;
    let mut res: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        if skip {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_vacuum_stats_try(stats, &mut res, eb) }
        } else {
            run_fn(&mut res, eb)
        }
    })?;
    // SAFETY: caller provides writable `out`.
    unsafe { *out = res };
    Ok(())
}

/// Routed `ambulkdelete` entrypoint with quarantine pre-check.
///
/// # Safety
/// Pointers must match PG's `ambulkdelete` ABI; `out` and `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_ambulkdelete(
    index: *mut c_void,
    info: *mut c_void,
    stats: *mut c_void,
    cb: *mut c_void,
    cb_state: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: forwards vacuum arguments inside `SIFT_HOST_TRY`.
        unsafe {
            route_vacuum_common(index, stats, out, |res, eb| {
                sift_r3_col_ambulkdelete_run_try(info, stats, cb, cb_state, res, eb)
            })
        }
    })
}

/// Routed `amvacuumcleanup` entrypoint with quarantine pre-check.
///
/// # Safety
/// Pointers must match PG's `amvacuumcleanup` ABI; `out` and `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_amvacuumcleanup(
    index: *mut c_void,
    info: *mut c_void,
    stats: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: forwards vacuum arguments inside `SIFT_HOST_TRY`.
        unsafe {
            route_vacuum_common(index, stats, out, |res, eb| {
                sift_r3_col_amvacuumcleanup_run_try(info, stats, res, eb)
            })
        }
    })
}

/// Routed `amcostestimate` entrypoint.
///
/// # Safety
/// All pointers must match PG's `amcostestimate` ABI; `err` must be writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_route_amcostestimate(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_col_amcostestimate_run_try(
                root,
                path,
                loop_count,
                startup,
                total,
                selectivity,
                correlation,
                pages,
                eb,
            )
        })
    }
}

/// Routed `ambuildphasename` entrypoint.
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_ambuildphasename(
    phase: i64,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        for ops in [&raw const sift_col_v2_ops, &raw const sift_col_f1_ops] {
            // SAFETY: `ops` points to a static `SiftColFormatOps` table.
            if phase >= unsafe { sift_r3_col_ops_first_build_phase(ops) } {
                let mut name: *mut c_char = ptr::null_mut();
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                host_try(|eb| unsafe {
                    sift_r3_col_ops_buildphasename_try(ops, phase, &mut name, eb)
                })?;
                // SAFETY: caller provides writable `out`.
                unsafe { *out = name };
                return Ok(());
            }
        }
        // SAFETY: caller provides writable `out`.
        unsafe { *out = ptr::null_mut() };
        Ok(())
    })
}

/// Routed `ambeginscan` entrypoint.
///
/// # Safety
/// `index` must be a valid PG `Relation`; `out` and `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_ambeginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut scan: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_col_ambeginscan_run_try(
                    index,
                    nkeys,
                    norderbys,
                    SIFT_META_QUARANTINED,
                    &mut scan,
                    eb,
                )
            }
        })?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = scan };
        Ok(())
    })
}

/// Routed `amcanreturn` entrypoint.
///
/// # Safety
/// `index` must be a valid PG `Relation`; `out` and `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_route_amcanreturn(
    index: *mut c_void,
    attno: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut can = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_col_amcanreturn_run_try(index, attno, &mut can, eb) }
        })?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = can };
        Ok(())
    })
}

/// Translates PG18+ btree strategy number to `CompareType` via `sift-col-am`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_translatestrategy(strategy: u16) -> c_int {
    translate_strategy(strategy) as c_int
}

/// Translates PG18+ `CompareType` to btree strategy number via `sift-col-am`.
#[unsafe(no_mangle)]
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

/// Invalidates the cached `offers_order` default opclass presence flag.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_default_class_inval() {
    DEFAULT_CLASS_PRESENT.store(-1, Ordering::Relaxed);
}

/// Returns whether `sift_col` offers ordering (`amcanorder` / `amconsistentordering`).
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_offers_order(
    creating_extension: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if creating_extension {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = false };
            return Ok(());
        }
        let cached = DEFAULT_CLASS_PRESENT.load(Ordering::Relaxed);
        let present = if cached < 0 {
            let mut found = false;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_col_default_opclass_present_try(&mut found, eb) }
            })?;
            DEFAULT_CLASS_PRESENT.store(i8::from(found), Ordering::Relaxed);
            found
        } else {
            cached != 0
        };
        // SAFETY: caller provides writable `out`.
        unsafe { *out = present };
        Ok(())
    })
}
