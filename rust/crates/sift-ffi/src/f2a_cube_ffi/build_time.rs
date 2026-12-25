//! Live Rust replacement for `src/col/f2/cube/build_time.c` and
//! `src/col/f2/cube/build_end_close.c`.
//!
//! Spilled month/day time runs for huge keys, streaming time-cell merge and
//! year/dayblock emission, and build/run/key BufFile close/abort callbacks.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    KeyAccC, SIFT_L2_HAS_MONTHS, SIFT_SCOPE_SPILL_BLK, SiftEmitStreamStitchC, SiftKeyRecC,
    SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeL2RootC, SiftScopeMonthCellC, SiftScopeMonthTableC,
    SiftScopeSectionC, SiftScopeShapeC, SiftScopeYearCellC, SiftScopeYearEntryC,
    sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_emit_stream_stitch_info,
    sift_f2a_phase_visit_build_time, sift_f2a_sbld_build_close_files,
    sift_f2a_sbld_end_close_files, sift_f2a_sbld_key_rec_set_l2, sift_f2a_sbld_pcw_abort,
    sift_f2a_sbld_run_close_files, sift_f2a_sbld_time_info, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scpool_append, sift_f2a_scpool_attach_budget,
    sift_f2a_scpool_close, sift_f2a_scpool_init_blk, sift_f2a_scpool_init_entries,
    sift_f2a_scpool_len, sift_f2a_scpool_seal, sift_f2a_scpool_section, sift_f2a_scpool_set_limit,
    sift_f2a_scpool_write_init, sift_f2a_scsort_close, sift_f2a_scsort_finish,
    sift_f2a_scsort_init_time, sift_f2a_scsort_len, sift_f2a_scsort_put, sift_f2a_temp_file_limit,
    sift_f2a_write_len,
};
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_scube_bytes, sift_scube_free,
    sift_smonth_bytes, sift_smonth_free,
};
use crate::f2a_cube_ffi::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_dayblock_pack_month, sift_rs_f2a_sday_merge_cube, sift_rs_f2a_sday_write_cube,
    sift_scope_day_start, sift_scope_year_of, sift_sday_bytes, sift_sday_free, sift_sday_init,
    sift_sday_sort,
};
use crate::f2a_cube_ffi::{pfree, set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TimeCellC {
    pub off: u64,
    pub len: u32,
    pub month: i32,
    pub day: i32,
    pub is_day: bool,
    pub excl: bool,
    pub pad: [u8; 2],
}

struct SbldTimeInfo {
    shape: SiftScopeShapeC,
    budget: usize,
    pool_budget: *mut c_void,
    order: *mut c_void,
    cubes: *mut c_void,
    directory: *mut c_void,
    block: *mut c_void,
}

unsafe fn sbld_time_info(b: *mut c_void) -> SbldTimeInfo {
    let mut shape = SiftScopeShapeC::default();
    let (mut budget, mut pool_budget) = (0usize, ptr::null_mut());
    let (mut order, mut cubes, mut directory, mut block) = (
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    // SAFETY: reads `b->end_work.time` and budget fields.
    unsafe {
        sift_f2a_sbld_time_info(
            b,
            &mut shape,
            &mut budget,
            &mut pool_budget,
            &mut order,
            &mut cubes,
            &mut directory,
            &mut block,
        );
    }
    SbldTimeInfo {
        shape,
        budget,
        pool_budget,
        order,
        cubes,
        directory,
        block,
    }
}

/// Comparator for `SiftScopeSort` over `TimeCellC`.
///
/// # Safety
/// `a` and `b` must point to valid `TimeCellC`.
pub unsafe extern "C" fn sift_f2a_time_cell_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: valid pointers.
    let (x, y) = unsafe { (&*a.cast::<TimeCellC>(), &*b.cast::<TimeCellC>()) };
    crate::f2a_cube_ffi::ord_i32(
        x.excl
            .cmp(&y.excl)
            .then_with(|| x.month.cmp(&y.month))
            .then_with(|| x.off.cmp(&y.off)),
    )
}

unsafe fn save_time(
    order: *mut c_void,
    cubes: *mut c_void,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_build_time(0) };
    // SAFETY: `months` and `days` are valid.
    let (mn, dn) = unsafe { ((*months).n, (*days).n) };
    // SAFETY: allocates StringInfo buffer.
    let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    let mut status = SiftStatus::Ok;
    for i in 0..(mn + dn) {
        let is_day = i >= mn;
        // SAFETY: reads current pool length.
        let off = unsafe { sift_f2a_scpool_len(cubes) };
        let mut cell = TimeCellC {
            off,
            len: 0,
            month: 0,
            day: 0,
            is_day,
            excl,
            pad: [0; 2],
        };
        buf.len = 0;
        buf.cursor = 0;
        if !buf.data.is_null() {
            // SAFETY: resets NUL terminator.
            unsafe { *buf.data = 0 };
        }
        if is_day {
            let j = i - mn;
            // SAFETY: `j < dn`.
            cell.day = unsafe { (*(*days).e.add(j as usize)).day_id };
            cell.month = scope_month_of(sift_scope_day_start(cell.day));
            // SAFETY: serializes day cube `j`.
            status = unsafe {
                sift_rs_f2a_sday_write_cube(days, j, ptr::from_mut(&mut buf).cast::<c_void>(), err)
            };
        } else {
            // SAFETY: `i < mn`.
            let me = unsafe { &*(*months).e.add(i as usize) };
            cell.month = me.month_id;
            // SAFETY: serializes month cube `i`.
            status = unsafe {
                sift_rs_f2a_scube_write(ptr::from_mut(&mut buf).cast::<c_void>(), &me.cube, err)
            };
        }
        if !status.is_ok() {
            break;
        }
        cell.len = buf.len as u32;
        // SAFETY: appends serialized cube to `cubes` pool.
        status = unsafe {
            sift_f2a_scpool_append(cubes, buf.data.cast::<c_void>(), u64::from(cell.len), err)
        };
        if !status.is_ok() {
            break;
        }
        // SAFETY: puts `TimeCellC` into `order` sort.
        status = unsafe { sift_f2a_scsort_put(order, ptr::from_ref(&cell).cast::<c_void>(), err) };
        if !status.is_ok() {
            break;
        }
    }
    // SAFETY: frees StringInfo buffer and month/day tables.
    unsafe {
        pfree(buf.data.cast::<c_void>());
        sift_smonth_free(months);
        sift_sday_free(days);
    }
    status
}

/// FFI entrypoint for `sift_sbld_time_cut`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_time_cut(
    b: *mut c_void,
    k: *mut KeyAccC,
    finish: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `b->end_work.time` and budget fields.
    let SbldTimeInfo {
        shape: _,
        budget,
        pool_budget,
        order,
        cubes,
        directory: _,
        block: _,
    } = unsafe { sbld_time_info(b) };
    // SAFETY: `k` is valid; computes byte usage.
    let kr = unsafe { &mut *k };
    // SAFETY: computes month/day/cube byte sizes.
    let mut used = unsafe { sift_smonth_bytes(&kr.l2_months) + sift_sday_bytes(&kr.l2_days) };
    // SAFETY: computes total key bytes.
    let mut key_used = used + unsafe { sift_scube_bytes(&kr.l2_all) };
    if !kr.excl.is_null() {
        // SAFETY: `kr.excl` is non-null.
        let ex = unsafe { &*kr.excl };
        // SAFETY: computes excl byte sizes.
        let excl_time = unsafe { sift_smonth_bytes(&ex.months) + sift_sday_bytes(&ex.days) };
        used += excl_time;
        // SAFETY: adds excl all cube size.
        key_used += excl_time + unsafe { sift_scube_bytes(&ex.all) };
    }
    // SAFETY: reads current sort record count.
    let order_n = unsafe { sift_f2a_scsort_len(order) };
    if (used == 0 || (used <= budget / 2 && key_used <= budget * 3 / 4))
        && (!finish || order_n == 0)
    {
        return SiftStatus::Ok;
    }
    if order_n == 0 {
        // SAFETY: gets current memory context.
        let mcxt = unsafe { sift_host_current_mcxt() };
        // SAFETY: initializes `order` sort for `TimeCellC`.
        crate::try_status!(unsafe {
            sift_f2a_scsort_init_time(order, mcxt, pool_budget, size_of::<TimeCellC>(), err)
        });
        // SAFETY: initializes `cubes` pool.
        crate::try_status!(unsafe {
            sift_f2a_scpool_init_blk(
                cubes,
                mcxt,
                (budget / 4) as u64,
                SIFT_SCOPE_SPILL_BLK,
                1,
                err,
            )
        });
        // SAFETY: attaches pool budget.
        unsafe { sift_f2a_scpool_attach_budget(cubes, pool_budget) };
    }
    // SAFETY: saves primary month/day tables.
    crate::try_status!(unsafe {
        save_time(order, cubes, &mut kr.l2_months, &mut kr.l2_days, false, err)
    });
    if !kr.excl.is_null() {
        // SAFETY: saves excl month/day tables.
        return unsafe {
            let ex = &mut *kr.excl;
            save_time(order, cubes, &mut ex.months, &mut ex.days, true, err)
        };
    }
    SiftStatus::Ok
}

unsafe fn write_cube(
    out: *mut c_void,
    cube: *const SiftScopeCubeAccC,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates StringInfo buffer.
    let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    // SAFETY: serializes cube.
    let st =
        unsafe { sift_rs_f2a_scube_write(ptr::from_mut(&mut buf).cast::<c_void>(), cube, err) };
    if !st.is_ok() {
        // SAFETY: frees buffer.
        unsafe { pfree(buf.data.cast::<c_void>()) };
        return st;
    }
    let len = buf.len as u32;
    // SAFETY: streams cube bytes to writer.
    let st = unsafe { sift_f2a_scope_write(out, buf.data.cast::<c_void>(), u64::from(len), err) };
    // SAFETY: frees buffer.
    unsafe { pfree(buf.data.cast::<c_void>()) };
    crate::try_status!(st);
    *len_out = len;
    SiftStatus::Ok
}

struct TimeOutput {
    st: SiftEmitStreamStitchC,
    block_wr: [u64; 11],
    directory: *mut c_void,
    root: *mut SiftScopeL2RootC,
    excl: SiftScopeExclKeyC,
    year: SiftScopeYearEntryC,
    have_year: bool,
}

unsafe fn end_year(out: &mut TimeOutput, excl: bool, err: *mut SiftErrBuf) -> SiftStatus {
    if !out.have_year {
        return SiftStatus::Ok;
    }
    let wr = if excl { out.st.excl_wr } else { out.st.year_wr };
    // SAFETY: `out.st.nkeys` and `out.root` are valid.
    let (key_ord, root_nm) = unsafe { (*out.st.nkeys, (*out.root).nmonths) };
    // SAFETY: reads writer length.
    let cube_off = unsafe { sift_f2a_write_len(wr) };
    let mut status = SiftStatus::Ok;
    if excl || root_nm > 1 {
        let mut cube_len = 0u32;
        // SAFETY: writes year cube.
        status = unsafe { write_cube(wr, &out.year.cube, &mut cube_len, err) };
        if status.is_ok() {
            let cell = SiftScopeYearCellC {
                key_ord,
                year: out.year.year,
                cube_off,
                cube_len,
                pad: 0,
            };
            let pool = if excl {
                out.st.excl_year_pool
            } else {
                out.st.year_desc_pool
            };
            // SAFETY: appends year cell descriptor to pool.
            status = unsafe {
                sift_f2a_scpool_append(
                    pool,
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeYearCellC>() as u64,
                    err,
                )
            };
            if status.is_ok() {
                if excl {
                    out.excl.nyears += 1;
                    // SAFETY: `out.st.nexcl_years` is valid.
                    unsafe { *out.st.nexcl_years += 1 };
                } else {
                    // SAFETY: `out.st.nyears` is valid.
                    unsafe { *out.st.nyears += 1 };
                }
            }
        }
    }
    // SAFETY: frees year cube.
    unsafe { sift_scube_free(&mut out.year.cube) };
    out.have_year = false;
    status
}

unsafe fn end_month(
    out: &mut TimeOutput,
    excl: bool,
    month: i32,
    cube: *mut SiftScopeCubeAccC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `cube` and `days` are valid.
    let (cr, dr) = unsafe { (&*cube, &*days) };
    if cr.row_count > 0 {
        let year = sift_scope_year_of(month);
        let n_ptr = if excl {
            &mut out.excl.nmonths
        } else {
            // SAFETY: `out.root` is valid.
            unsafe { &mut (*out.root).nmonths }
        };
        if *n_ptr == u16::MAX {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope summary month count exceeds 65535 limit",
                "Narrow the timestamp range per scope key.",
            );
        }
        *n_ptr += 1;
        if out.have_year && year != out.year.year {
            // SAFETY: flushes previous year.
            crate::try_status!(unsafe { end_year(out, excl, err) });
        }
        if !out.have_year {
            out.year.year = year;
            // SAFETY: initializes new year cube.
            crate::try_status!(unsafe { scube_init_inner(&mut out.year.cube, cr.shape, err) });
            out.have_year = true;
        }
        // SAFETY: merges month cube into year cube.
        crate::try_status!(unsafe {
            scube_merge_inner(&mut out.year.cube, cube, ptr::null(), err)
        });
        if excl {
            // SAFETY: reads excl writer length.
            let cube_off = unsafe { sift_f2a_write_len(out.st.excl_wr) };
            let mut cube_len = 0u32;
            // SAFETY: writes excl month cube.
            crate::try_status!(unsafe { write_cube(out.st.excl_wr, cube, &mut cube_len, err) });
            let cell = SiftScopeExclMonthCellC {
                month_id: month,
                cube_len,
                cube_off,
            };
            // SAFETY: appends excl month cell.
            crate::try_status!(unsafe {
                sift_f2a_scpool_append(
                    out.st.excl_month_pool,
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeExclMonthCellC>() as u64,
                    err,
                )
            });
            // SAFETY: increments `nexcl_months`.
            unsafe { *out.st.nexcl_months += 1 };
        } else {
            let block_wr_ptr = out.block_wr.as_mut_ptr().cast::<c_void>();
            // SAFETY: reads block writer length.
            let cube_off = unsafe { sift_f2a_write_len(block_wr_ptr) } as u32;
            let mut cube_len = 0u32;
            // SAFETY: writes primary month cube.
            crate::try_status!(unsafe { write_cube(block_wr_ptr, cube, &mut cube_len, err) });
            let cell = SiftScopeMonthCellC {
                month_id: month,
                cube_off,
                cube_len,
            };
            // SAFETY: appends primary month cell to directory pool.
            crate::try_status!(unsafe {
                sift_f2a_scpool_append(
                    out.directory,
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeMonthCellC>() as u64,
                    err,
                )
            });
        }
    }
    if dr.n > 0 {
        let mut entry = SiftScopeDayBlockEntryC::default();
        // SAFETY: sorts `days` and packs month dayblock.
        unsafe { sift_sday_sort(days) };
        // SAFETY: `out.st.nkeys` is valid.
        let key_ord = unsafe { *out.st.nkeys };
        let wr = if excl { out.st.excl_wr } else { out.st.day_wr };
        // SAFETY: packs dayblock into writer.
        crate::try_status!(unsafe {
            sift_rs_f2a_dayblock_pack_month(key_ord, month, days, 0, dr.n, wr, 0, &mut entry, err)
        });
        let pool = if excl {
            out.st.excl_db_pool
        } else {
            out.st.day_desc_pool
        };
        // SAFETY: appends dayblock entry descriptor.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                pool,
                ptr::from_ref(&entry).cast::<c_void>(),
                size_of::<SiftScopeDayBlockEntryC>() as u64,
                err,
            )
        });
        if excl {
            // SAFETY: increments `nexcl_dbs`.
            unsafe { *out.st.nexcl_dbs += 1 };
        } else {
            // SAFETY: increments `ndays`.
            unsafe { *out.st.ndays += 1 };
        }
    }
    SiftStatus::Ok
}

unsafe fn merge_time(
    out: &mut TimeOutput,
    shape: SiftScopeShapeC,
    order: &SiftScopeSectionC,
    cubes: &SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_build_time(1) };
    if order.len == 0 {
        return SiftStatus::Ok;
    }
    let csz = size_of::<TimeCellC>() as u64;
    // SAFETY: reads `TimeCellC` from section.
    let mut cell: TimeCellC = match unsafe {
        crate::f2a_cube_ffi::read_pod(ptr::from_ref(order).cast::<c_void>(), 0, err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut pos = 0u64;
    while pos < order.len {
        let excl = cell.excl;
        let month = cell.month;
        let mut days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
        let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: initializes month cube and day table.
        unsafe { sift_sday_init(days.as_mut_ptr()) };
        // SAFETY: initializes `cube`.
        let st = unsafe { scube_init_inner(cube.as_mut_ptr(), shape, err) };
        if !st.is_ok() {
            // SAFETY: frees `days`.
            unsafe { sift_sday_free(days.as_mut_ptr()) };
            return st;
        }
        // SAFETY: both are initialized.
        let (cube, days) = unsafe { (cube.assume_init_mut(), days.assume_init_mut()) };
        let mut status;
        loop {
            // SAFETY: checks interrupts.
            status = unsafe { sift_host_check_interrupts(err) };
            if !status.is_ok() {
                break;
            }
            let mut owned: *mut c_char = ptr::null_mut();
            let mut bytes: *const c_char = ptr::null();
            // SAFETY: views serialized cube.
            status = unsafe {
                sift_f2a_bytes_view(
                    ptr::from_ref(cubes).cast::<c_void>(),
                    cell.off,
                    u64::from(cell.len),
                    &mut owned,
                    &mut bytes,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            let mut part = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut ok = false;
            // SAFETY: decodes cube bytes.
            status = unsafe {
                sift_rs_f2a_scube_read_bytes(
                    bytes,
                    cell.len,
                    part.as_mut_ptr(),
                    true,
                    true,
                    &mut ok,
                    err,
                )
            };
            // SAFETY: frees view copy if allocated.
            unsafe { pfree(owned.cast::<c_void>()) };
            if !status.is_ok() {
                break;
            }
            if !ok {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    if cell.is_day {
                        "scope build: damaged day in time run"
                    } else {
                        "scope build: damaged month in time run"
                    },
                );
                break;
            }
            // SAFETY: `part` is initialized.
            let part = unsafe { part.assume_init_mut() };
            if cell.is_day {
                // SAFETY: merges day cube.
                status = unsafe {
                    sift_rs_f2a_sday_merge_cube(days, part.shape, cell.day, part, ptr::null(), err)
                };
            } else {
                // SAFETY: merges month cube.
                status = unsafe { scube_merge_inner(cube, part, ptr::null(), err) };
            }
            // SAFETY: frees `part`.
            unsafe { sift_scube_free(part) };
            if !status.is_ok() {
                break;
            }
            pos += csz;
            if pos == order.len {
                break;
            }
            // SAFETY: reads next `TimeCellC`.
            status = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(order).cast::<c_void>(),
                    pos,
                    csz,
                    ptr::from_mut(&mut cell).cast::<c_void>(),
                    err,
                )
            };
            if !status.is_ok() || cell.month != month || cell.excl != excl {
                break;
            }
        }
        if status.is_ok() {
            // SAFETY: emits completed month.
            status = unsafe { end_month(out, excl, month, cube, days, err) };
        }
        if status.is_ok() && (pos == order.len || cell.excl != excl) {
            // SAFETY: flushes completed year.
            status = unsafe { end_year(out, excl, err) };
        }
        // SAFETY: frees month cube and day table.
        unsafe {
            sift_scube_free(cube);
            sift_sday_free(days);
        }
        crate::try_status!(status);
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_time_emit`.
///
/// # Safety
/// `b`, `st_stream`, `k`, and `rec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_time_emit(
    b: *mut c_void,
    st_stream: *mut c_void,
    k: *mut KeyAccC,
    rec: *mut SiftKeyRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `b->end_work.time` fields.
    let SbldTimeInfo {
        shape,
        budget,
        pool_budget,
        order: order_sort,
        cubes: cubes_pool,
        directory: dir_pool,
        block: blk_pool,
    } = unsafe { sbld_time_info(b) };

    let mut order_sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: finishes sort on `order_sort`.
    crate::try_status!(unsafe { sift_f2a_scsort_finish(order_sort, &mut order_sec, err) });

    let mut out = TimeOutput {
        // SAFETY: `st` is populated immediately by `sift_f2a_emit_stream_stitch_info`.
        st: unsafe { core::mem::zeroed() },
        block_wr: [0u64; 11],
        directory: dir_pool,
        // SAFETY: `rec` is valid.
        root: unsafe { &mut (*rec).root },
        excl: SiftScopeExclKeyC::default(),
        // SAFETY: `have_year` is false so `year` is uninitialized until `scube_init_inner`.
        year: unsafe { core::mem::zeroed() },
        have_year: false,
    };
    // SAFETY: populates `out.st` and `out.block_wr`.
    unsafe {
        sift_f2a_emit_stream_stitch_info(st_stream, &mut out.st);
        sift_f2a_scpool_write_init(out.block_wr.as_mut_ptr().cast::<c_void>(), blk_pool);
    }
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `dir_pool`.
    crate::try_status!(unsafe { sift_f2a_scpool_init_entries(dir_pool, mcxt, err) });
    // SAFETY: adjusts limit when `temp_file_limit == 0`.
    if unsafe { sift_f2a_temp_file_limit() } == 0 {
        // SAFETY: sets directory pool limit.
        unsafe { sift_f2a_scpool_set_limit(dir_pool, budget as u64) };
    }
    // SAFETY: attaches pool budget to `dir_pool`.
    unsafe { sift_f2a_scpool_attach_budget(dir_pool, pool_budget) };
    // SAFETY: initializes `blk_pool`.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init_blk(blk_pool, mcxt, budget as u64, SIFT_SCOPE_SPILL_BLK, 1, err)
    });
    // SAFETY: attaches pool budget and seals `cubes_pool`.
    unsafe {
        sift_f2a_scpool_attach_budget(blk_pool, pool_budget);
    }
    // SAFETY: seals `cubes_pool`.
    crate::try_status!(unsafe { sift_f2a_scpool_seal(cubes_pool, err) });

    // SAFETY: `k` and `rec` are valid.
    let (kr, recr) = unsafe { (&mut *k, &mut *rec) };
    let block_wr_ptr = out.block_wr.as_mut_ptr().cast::<c_void>();
    // SAFETY: writes `l2_all` cube to `out.block_wr`.
    crate::try_status!(unsafe {
        write_cube(block_wr_ptr, &kr.l2_all, &mut recr.root.all_cube_len, err)
    });
    if !recr.excl.is_null() {
        // SAFETY: `out.st.*` and `recr.excl` are valid.
        let ex = unsafe { &*recr.excl };
        // SAFETY: reads key ordinal and writer lengths.
        out.excl.key_ord = unsafe { *out.st.nkeys };
        // SAFETY: reads excl writer length.
        out.excl.all_off = unsafe { sift_f2a_write_len(out.st.excl_wr) };
        // SAFETY: writes excl all cube.
        crate::try_status!(unsafe {
            write_cube(out.st.excl_wr, &ex.all, &mut out.excl.all_len, err)
        });
        // SAFETY: copies excl metadata.
        unsafe {
            out.excl.year_dir_off = *out.st.nexcl_years;
            out.excl.month_dir_off = *out.st.nexcl_months;
        }
        out.excl.ring_excl_mask = ex.ring_excl_mask;
    }

    let mut cubes_sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: gets section view of `cubes_pool`.
    unsafe { sift_f2a_scpool_section(cubes_pool, &mut cubes_sec) };
    // SAFETY: merges time cells.
    let st = unsafe { merge_time(&mut out, shape, &order_sec, &cubes_sec, err) };
    if !st.is_ok() {
        if out.have_year {
            // SAFETY: frees leaked year cube on error.
            unsafe { sift_scube_free(&mut out.year.cube) };
        }
        return st;
    }
    if !recr.excl.is_null() {
        // SAFETY: appends excl key descriptor.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                out.st.excl_key_pool,
                ptr::from_ref(&out.excl).cast::<c_void>(),
                size_of::<SiftScopeExclKeyC>() as u64,
                err,
            )
        });
        // SAFETY: increments `nexcl_keys`.
        unsafe { *out.st.nexcl_keys += 1 };
        recr.excl = ptr::null_mut();
    }

    let mut dir_sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: gets section view of `dir_pool`.
    unsafe { sift_f2a_scpool_section(dir_pool, &mut dir_sec) };
    // SAFETY: reads block length.
    let blk_len0 = unsafe { sift_f2a_write_len(block_wr_ptr) };
    if blk_len0 + dir_sec.len > u64::from(u32::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope summary level-2 block exceeds 4 GiB",
            "Narrow the timestamp range per scope key.",
        );
    }
    if dir_sec.len > 0 {
        recr.root.flags |= SIFT_L2_HAS_MONTHS;
        recr.root.month_dir_off = blk_len0 as u32;
        // SAFETY: streams directory into block writer.
        crate::try_status!(unsafe {
            sift_f2a_scope_stream_range(
                block_wr_ptr,
                ptr::from_ref(&dir_sec).cast::<c_void>(),
                0,
                dir_sec.len,
                err,
            )
        });
    }
    // SAFETY: seals `blk_pool`.
    crate::try_status!(unsafe { sift_f2a_scpool_seal(blk_pool, err) });
    let mut blk_sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: gets section view of `blk_pool` and sets `rec->l2section` / `rec->l2block_len`.
    unsafe {
        sift_f2a_scpool_section(blk_pool, &mut blk_sec);
        let final_len = sift_f2a_write_len(block_wr_ptr) as u32;
        sift_f2a_sbld_key_rec_set_l2(rec, &blk_sec, final_len);
    }
    // SAFETY: closes temporary pools and sort.
    crate::try_status!(unsafe { sift_f2a_scpool_close(dir_pool, false, err) });
    // SAFETY: closes `cubes_pool`.
    crate::try_status!(unsafe { sift_f2a_scpool_close(cubes_pool, false, err) });
    // SAFETY: closes `order_sort`.
    unsafe { sift_f2a_scsort_close(order_sort, err) }
}

/* ---- build_end_close.c + sift_sbld_end_close / sift_sbld_key_reset_cb ---- */

/// C-ABI export for `sift_sbld_end_close`.
///
/// # Safety
/// `w`, `parts`, and `close_file` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sbld_end_close(
    w: *mut c_void,
    parts: *mut c_void,
    close_file: *const c_void,
) {
    // SAFETY: delegates BufFile field closes to thin C trampoline.
    unsafe { sift_f2a_sbld_end_close_files(w, parts, close_file) };
}

/// C-ABI export for `sift_sbld_key_reset_cb`.
///
/// # Safety
/// `arg` must point to a valid `SiftScopeBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sbld_key_reset_cb(arg: *mut c_void) {
    // SAFETY: records phase visit and unwind-closes `end_work` files.
    unsafe {
        sift_f2a_phase_visit_build_time(2);
        sift_f2a_sbld_end_close_files(arg, ptr::null_mut(), ptr::null());
    }
}

/// C-ABI export for `sift_scope_build_abort`.
///
/// # Safety
/// `b` must be null or a valid `SiftScopeBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_abort(b: *mut c_void) {
    if b.is_null() {
        return;
    }
    // SAFETY: aborts pcw and unwind-closes build files if not already closed.
    unsafe {
        sift_f2a_sbld_pcw_abort(b);
        sift_f2a_sbld_build_close_files(b);
    }
}

/// C-ABI export for `sift_scope_build_reset_cb`.
///
/// # Safety
/// `arg` must point to a valid `SiftScopeBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_reset_cb(arg: *mut c_void) {
    // SAFETY: unwind-closes build files.
    unsafe { sift_f2a_sbld_build_close_files(arg) };
}

/// C-ABI export for `sift_scope_build_run_reset_cb`.
///
/// # Safety
/// `arg` must point to a valid `SiftScopeBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_run_reset_cb(arg: *mut c_void) {
    // SAFETY: unwind-closes run files if build is open.
    unsafe { sift_f2a_sbld_run_close_files(arg) };
}
