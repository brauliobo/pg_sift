//! Live Rust replacement for `src/col/f2/cube/build_time.c` and
//! `src/col/f2/cube/build_end_close.c`.
//!
//! Spilled month/day time runs for huge keys, streaming time-cell merge and
//! year/dayblock emission, and build/run/key BufFile close/abort callbacks.

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2::cube::abi::{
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
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_scube_bytes, sift_scube_free,
    sift_smonth_bytes, sift_smonth_free,
};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_dayblock_pack_month, sift_rs_f2a_sday_merge_cube, sift_rs_f2a_sday_write_cube,
    sift_scope_day_start, sift_scope_year_of, sift_sday_bytes, sift_sday_free, sift_sday_init,
    sift_sday_sort,
};
use crate::f2::cube::{pfree, set_err, set_err_hint};
use crate::host::sift_host_current_mcxt;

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
    cubes: *mut crate::cube::abi::SiftScopePoolC,
    directory: *mut crate::cube::abi::SiftScopePoolC,
    block: *mut crate::cube::abi::SiftScopePoolC,
}

unsafe fn sbld_time_info(b: *mut crate::cube::abi::RustScopeBuild) -> SbldTimeInfo {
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
    crate::f2::cube::ord_i32(
        x.excl
            .cmp(&y.excl)
            .then_with(|| x.month.cmp(&y.month))
            .then_with(|| x.off.cmp(&y.off)),
    )
}

unsafe fn save_time(
    order: *mut c_void,
    cubes: *mut crate::cube::abi::SiftScopePoolC,
    months: &mut SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2a_phase_visit_build_time(0);
        let (mn, dn) = ((*months).n, (*days).n);
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let mut status = SiftStatus::Ok;
        for i in 0..(mn + dn) {
            let is_day = i >= mn;
            let off = sift_f2a_scpool_len(cubes);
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
                *buf.data = 0;
            }
            if is_day {
                let j = i - mn;
                cell.day = (*(*days).e.add(j as usize)).day_id;
                cell.month = scope_month_of(sift_scope_day_start(cell.day));
                status = sift_rs_f2a_sday_write_cube(
                    days,
                    j,
                    ptr::from_mut(&mut buf).cast::<c_void>(),
                    err,
                );
            } else {
                let me = &*(*months).e.add(i as usize);
                cell.month = me.month_id;
                status = sift_rs_f2a_scube_write(
                    ptr::from_mut(&mut buf).cast::<c_void>(),
                    &me.cube,
                    err,
                );
            }
            if !status.is_ok() {
                break;
            }
            cell.len = buf.len as u32;
            status =
                sift_f2a_scpool_append(cubes, buf.data.cast::<c_void>(), u64::from(cell.len), err);
            if !status.is_ok() {
                break;
            }
            status = sift_f2a_scsort_put(order, ptr::from_ref(&cell).cast::<c_void>(), err);
            if !status.is_ok() {
                break;
            }
        }

        pfree(buf.data);
        sift_smonth_free(months);
        sift_sday_free(days);

        status
    }
}

/// FFI entrypoint for `sift_sbld_time_cut`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe fn sift_rs_f2a_sbld_time_cut(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    finish: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let SbldTimeInfo {
            shape: _,
            budget,
            pool_budget,
            order,
            cubes,
            directory: _,
            block: _,
        } = sbld_time_info(b);
        let kr = &mut *k;
        let mut used = sift_smonth_bytes(&kr.l2_months) + sift_sday_bytes(&kr.l2_days);
        let mut key_used = used + sift_scube_bytes(&kr.l2_all);
        if !kr.excl.is_null() {
            let ex = &*kr.excl;
            let excl_time = sift_smonth_bytes(&ex.months) + sift_sday_bytes(&ex.days);
            used += excl_time;
            key_used += excl_time + sift_scube_bytes(&ex.all);
        }
        let order_n = sift_f2a_scsort_len(order.cast());
        if (used == 0 || (used <= budget / 2 && key_used <= budget * 3 / 4))
            && (!finish || order_n == 0)
        {
            return SiftStatus::Ok;
        }
        if order_n == 0 {
            let mcxt = sift_host_current_mcxt();
            crate::try_status!(sift_f2a_scsort_init_time(
                order,
                mcxt,
                pool_budget,
                size_of::<TimeCellC>(),
                err
            ));
            crate::try_status!(sift_f2a_scpool_init_blk(
                cubes,
                mcxt,
                (budget / 4) as u64,
                SIFT_SCOPE_SPILL_BLK,
                1,
                err,
            ));
            sift_f2a_scpool_attach_budget(cubes, pool_budget);
        }
        crate::try_status!(save_time(
            order,
            cubes,
            &mut kr.l2_months,
            &mut kr.l2_days,
            false,
            err
        ));
        if !kr.excl.is_null() {
            return {
                let ex = &mut *kr.excl;
                save_time(order, cubes, &mut ex.months, &mut ex.days, true, err)
            };
        }
        SiftStatus::Ok
    }
}

unsafe fn write_cube(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    cube: *const SiftScopeCubeAccC,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let st = sift_rs_f2a_scube_write(ptr::from_mut(&mut buf).cast::<c_void>(), cube, err);
        if !st.is_ok() {
            pfree(buf.data);
            return st;
        }
        let len = buf.len as u32;
        let st = sift_f2a_scope_write(out, buf.data.cast::<c_void>(), u64::from(len), err);
        pfree(buf.data);
        crate::try_status!(st);
        *len_out = len;
        SiftStatus::Ok
    }
}

struct TimeOutput {
    st: SiftEmitStreamStitchC,
    block_wr: [u64; 11],
    directory: *mut crate::cube::abi::SiftScopePoolC,
    root: *mut SiftScopeL2RootC,
    excl: SiftScopeExclKeyC,
    year: SiftScopeYearEntryC,
    have_year: bool,
}

unsafe fn end_year(out: &mut TimeOutput, excl: bool, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !out.have_year {
            return SiftStatus::Ok;
        }
        let wr = if excl { out.st.excl_wr } else { out.st.year_wr };
        let (key_ord, root_nm) = (*out.st.nkeys, (*out.root).nmonths);
        let cube_off = sift_f2a_write_len(wr);
        let mut status = SiftStatus::Ok;
        if excl || root_nm > 1 {
            let mut cube_len = 0u32;
            status = write_cube(wr, &out.year.cube, &mut cube_len, err);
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
                status = sift_f2a_scpool_append(
                    pool.cast(),
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeYearCellC>() as u64,
                    err,
                );
                if status.is_ok() {
                    if excl {
                        out.excl.nyears += 1;
                        *out.st.nexcl_years += 1;
                    } else {
                        *out.st.nyears += 1;
                    }
                }
            }
        }
        sift_scube_free(&mut out.year.cube);
        out.have_year = false;
        status
    }
}

unsafe fn end_month(
    out: &mut TimeOutput,
    excl: bool,
    month: i32,
    cube: *mut SiftScopeCubeAccC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (cr, dr) = (&*cube, &*days);
        if cr.row_count > 0 {
            let year = sift_scope_year_of(month);
            let n_ptr = if excl {
                &mut out.excl.nmonths
            } else {
                &mut (*out.root).nmonths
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
                crate::try_status!(end_year(out, excl, err));
            }
            if !out.have_year {
                out.year.year = year;
                crate::try_status!(scube_init_inner(&mut out.year.cube, cr.shape, err));
                out.have_year = true;
            }
            crate::try_status!(scube_merge_inner(
                &mut out.year.cube,
                cube,
                ptr::null(),
                err
            ));
            if excl {
                let cube_off = sift_f2a_write_len(out.st.excl_wr);
                let mut cube_len = 0u32;
                crate::try_status!(write_cube(out.st.excl_wr, cube, &mut cube_len, err));
                let cell = SiftScopeExclMonthCellC {
                    month_id: month,
                    cube_len,
                    cube_off,
                };
                crate::try_status!(sift_f2a_scpool_append(
                    out.st.excl_month_pool,
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeExclMonthCellC>() as u64,
                    err,
                ));
                *out.st.nexcl_months += 1;
            } else {
                let block_wr_ptr = out.block_wr.as_mut_ptr().cast::<c_void>();
                let cube_off = sift_f2a_write_len(block_wr_ptr.cast()) as u32;
                let mut cube_len = 0u32;
                crate::try_status!(write_cube(block_wr_ptr.cast(), cube, &mut cube_len, err));
                let cell = SiftScopeMonthCellC {
                    month_id: month,
                    cube_off,
                    cube_len,
                };
                crate::try_status!(sift_f2a_scpool_append(
                    out.directory,
                    ptr::from_ref(&cell).cast::<c_void>(),
                    size_of::<SiftScopeMonthCellC>() as u64,
                    err,
                ));
            }
        }
        if dr.n > 0 {
            let mut entry = SiftScopeDayBlockEntryC::default();
            sift_sday_sort(days);
            let key_ord = *out.st.nkeys;
            let wr = if excl { out.st.excl_wr } else { out.st.day_wr };
            crate::try_status!(sift_rs_f2a_dayblock_pack_month(
                key_ord, month, days, 0, dr.n, wr, 0, &mut entry, err
            ));
            let pool = if excl {
                out.st.excl_db_pool
            } else {
                out.st.day_desc_pool
            };
            crate::try_status!(sift_f2a_scpool_append(
                pool.cast(),
                ptr::from_ref(&entry).cast::<c_void>(),
                size_of::<SiftScopeDayBlockEntryC>() as u64,
                err,
            ));
            if excl {
                *out.st.nexcl_dbs += 1;
            } else {
                *out.st.ndays += 1;
            }
        }
        SiftStatus::Ok
    }
}

unsafe fn merge_time(
    out: &mut TimeOutput,
    shape: SiftScopeShapeC,
    order: &SiftScopeSectionC,
    cubes: &SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2a_phase_visit_build_time(1);
        if order.len == 0 {
            return SiftStatus::Ok;
        }
        let csz = size_of::<TimeCellC>() as u64;
        let mut cell: TimeCellC = match crate::f2::cube::read_pod(ptr::from_ref(order), 0, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut pos = 0u64;
        while pos < order.len {
            let excl = cell.excl;
            let month = cell.month;
            let mut days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
            let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            sift_sday_init(days.as_mut_ptr());
            let st = scube_init_inner(cube.as_mut_ptr(), shape, err);
            if !st.is_ok() {
                sift_sday_free(days.as_mut_ptr());
                return st;
            }
            let (cube, days) = (cube.assume_init_mut(), days.assume_init_mut());
            let mut status;
            loop {
                status = sift_host_check_interrupts(err);
                if !status.is_ok() {
                    break;
                }
                let mut owned = ptr::null_mut();
                let mut bytes = ptr::null();
                status = sift_f2a_bytes_view(
                    ptr::from_ref(cubes),
                    cell.off,
                    u64::from(cell.len),
                    &mut owned,
                    &mut bytes,
                    err,
                );
                if !status.is_ok() {
                    break;
                }
                let mut part = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut ok = false;
                status = sift_rs_f2a_scube_read_bytes(
                    bytes,
                    cell.len,
                    part.as_mut_ptr(),
                    true,
                    true,
                    &mut ok,
                    err,
                );
                pfree(owned);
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
                let part = part.assume_init_mut();
                if cell.is_day {
                    status = sift_rs_f2a_sday_merge_cube(
                        days,
                        part.shape,
                        cell.day,
                        part,
                        ptr::null(),
                        err,
                    );
                } else {
                    status = scube_merge_inner(cube, part, ptr::null(), err);
                }
                sift_scube_free(part);
                if !status.is_ok() {
                    break;
                }
                pos += csz;
                if pos == order.len {
                    break;
                }
                status = sift_f2a_bytes_read(
                    ptr::from_ref(order),
                    pos,
                    csz,
                    ptr::from_mut(&mut cell).cast::<c_void>(),
                    err,
                );
                if !status.is_ok() || cell.month != month || cell.excl != excl {
                    break;
                }
            }
            if status.is_ok() {
                status = end_month(out, excl, month, cube, days, err);
            }
            if status.is_ok() && (pos == order.len || cell.excl != excl) {
                status = end_year(out, excl, err);
            }

            sift_scube_free(cube);
            sift_sday_free(days);

            crate::try_status!(status);
        }
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_sbld_time_emit`.
///
/// # Safety
/// `b`, `st_stream`, `k`, and `rec` must be valid.
pub unsafe fn sift_rs_f2a_sbld_time_emit(
    b: *mut crate::cube::abi::RustScopeBuild,
    st_stream: *mut c_void,
    k: *mut KeyAccC,
    rec: *mut SiftKeyRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let SbldTimeInfo {
            shape,
            budget,
            pool_budget,
            order: order_sort,
            cubes: cubes_pool,
            directory: dir_pool,
            block: blk_pool,
        } = sbld_time_info(b);

        let mut order_sec = crate::f2::cube::empty_section();
        crate::try_status!(sift_f2a_scsort_finish(order_sort, &mut order_sec, err));

        let mut out = TimeOutput {
            st: core::mem::zeroed(),
            block_wr: [0u64; 11],
            directory: dir_pool,
            root: &mut (*rec).root,
            excl: SiftScopeExclKeyC::default(),
            year: core::mem::zeroed(),
            have_year: false,
        };

        sift_f2a_emit_stream_stitch_info(st_stream, &mut out.st);
        sift_f2a_scpool_write_init((out.block_wr.as_mut_ptr()).cast(), blk_pool);

        let mcxt = sift_host_current_mcxt();
        crate::try_status!(sift_f2a_scpool_init_entries(dir_pool, mcxt, err));
        if sift_f2a_temp_file_limit() == 0 {
            sift_f2a_scpool_set_limit(dir_pool, budget as u64);
        }
        sift_f2a_scpool_attach_budget(dir_pool, pool_budget);
        crate::try_status!(sift_f2a_scpool_init_blk(
            blk_pool,
            mcxt,
            budget as u64,
            SIFT_SCOPE_SPILL_BLK,
            1,
            err
        ));

        sift_f2a_scpool_attach_budget(blk_pool, pool_budget);

        crate::try_status!(sift_f2a_scpool_seal(cubes_pool, err));

        let (kr, recr) = (&mut *k, &mut *rec);
        let block_wr_ptr = out.block_wr.as_mut_ptr().cast::<c_void>();
        crate::try_status!(write_cube(
            block_wr_ptr.cast(),
            &kr.l2_all,
            &mut recr.root.all_cube_len,
            err,
        ));
        if !recr.excl.is_null() {
            let ex = &*recr.excl;
            out.excl.key_ord = *out.st.nkeys;
            out.excl.all_off = sift_f2a_write_len(out.st.excl_wr);
            crate::try_status!(write_cube(
                out.st.excl_wr,
                &ex.all,
                &mut out.excl.all_len,
                err
            ));

            out.excl.year_dir_off = *out.st.nexcl_years;
            out.excl.month_dir_off = *out.st.nexcl_months;

            out.excl.ring_excl_mask = ex.ring_excl_mask;
        }

        let mut cubes_sec = crate::f2::cube::empty_section();
        sift_f2a_scpool_section(cubes_pool, &mut cubes_sec);
        let st = merge_time(&mut out, shape, &order_sec, &cubes_sec, err);
        if !st.is_ok() {
            if out.have_year {
                sift_scube_free(&mut out.year.cube);
            }
            return st;
        }
        if !recr.excl.is_null() {
            crate::try_status!(sift_f2a_scpool_append(
                out.st.excl_key_pool,
                ptr::from_ref(&out.excl).cast::<c_void>(),
                size_of::<SiftScopeExclKeyC>() as u64,
                err,
            ));
            *out.st.nexcl_keys += 1;
            recr.excl = ptr::null_mut();
        }

        let mut dir_sec = crate::f2::cube::empty_section();
        sift_f2a_scpool_section(dir_pool, &mut dir_sec);
        let blk_len0 = sift_f2a_write_len(block_wr_ptr.cast());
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
            crate::try_status!(sift_f2a_scope_stream_range(
                block_wr_ptr.cast(),
                ptr::from_ref(&dir_sec),
                0,
                dir_sec.len,
                err,
            ));
        }
        crate::try_status!(sift_f2a_scpool_seal(blk_pool, err));
        let mut blk_sec = crate::f2::cube::empty_section();

        sift_f2a_scpool_section(blk_pool, &mut blk_sec);
        let final_len = sift_f2a_write_len(block_wr_ptr.cast()) as u32;
        sift_f2a_sbld_key_rec_set_l2(rec, &blk_sec, final_len);

        crate::try_status!(sift_f2a_scpool_close(dir_pool, false, err));
        crate::try_status!(sift_f2a_scpool_close(cubes_pool, false, err));
        sift_f2a_scsort_close(order_sort, err)
    }
}

/* ---- build_end_close.c + sift_sbld_end_close / sift_sbld_key_reset_cb ---- */

/// C-ABI export for `sift_sbld_key_reset_cb`.
///
/// # Safety
/// `arg` must point to a valid `SiftScopeBuild`.
pub(crate) unsafe extern "C" fn sift_sbld_key_reset_cb(arg: *mut c_void) {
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
pub(crate) unsafe extern "C" fn sift_scope_build_abort(b: *mut crate::cube::abi::RustScopeBuild) {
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
pub(crate) unsafe extern "C" fn sift_scope_build_reset_cb(arg: *mut c_void) {
    // SAFETY: unwind-closes build files.
    unsafe { sift_f2a_sbld_build_close_files(arg.cast()) };
}

/// C-ABI export for `sift_scope_build_run_reset_cb`.
///
/// # Safety
/// `arg` must point to a valid `SiftScopeBuild`.
pub(crate) unsafe extern "C" fn sift_scope_build_run_reset_cb(arg: *mut c_void) {
    // SAFETY: unwind-closes run files if build is open.
    unsafe { sift_f2a_sbld_run_close_files(arg.cast()) };
}
