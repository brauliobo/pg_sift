use crate::cube::abi::Section;
use crate::cube::common::pg_bytes;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    KeyAccC, SIFT_L2_HAS_MONTHS, SIFT_SCOPE_SPILL_BLK, SiftEmitStreamStitchC, SiftKeyRecC, SiftScopeCubeAccC,
    SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeExclKeyC, SiftScopeExclMonthCellC, SiftScopeL2RootC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePoolC, SiftScopeShapeC, SiftScopeSortC, SiftScopeYearCellC,
    SiftScopeYearEntryC, sift_f2a_phase_visit_build_time, sift_f2a_sbld_build_close_files,
    sift_f2a_sbld_end_close_files, sift_f2a_sbld_key_rec_set_l2, sift_f2a_sbld_run_close_files,
    sift_f2a_scope_stream_range, sift_f2a_temp_file_limit,
};
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_scube_bytes, sift_scube_free, sift_smonth_bytes,
    sift_smonth_free,
};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_dayblock_pack_month, sift_rs_f2a_sday_merge_cube, sift_rs_f2a_sday_write_cube, sift_scope_day_start,
    sift_scope_year_of, sift_sday_bytes, sift_sday_free, sift_sday_init, sift_sday_sort,
};
use crate::f2::cube::pool::sort::{
    sift_rs_f2a_scsort_finish, sift_rs_f2a_scsort_put, sift_scsort_close, sift_scsort_init,
};
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_init_blk, sift_rs_f2a_scpool_init_entries, sift_scpool_attach_budget, sift_scpool_close,
    sift_scpool_section,
};
use crate::host::sift_host_current_mcxt;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TimeCellC {
    pub off: u64,
    pub len: u32,
    pub month: i32,
    pub day: i32,
    pub is_day: u8,
    pub excl: u8,
    pub pad: [u8; 2],
}
sift_pg_f2_storage::records! { TimeCellC { off, len, month, day, is_day, excl, pad } }
struct SbldTimeInfo {
    shape: SiftScopeShapeC,
    budget: usize,
    pool_budget: *mut c_void,
    order: *mut c_void,
    cubes: *mut crate::cube::abi::SiftScopePoolC,
    directory: *mut crate::cube::abi::SiftScopePoolC,
    block: *mut crate::cube::abi::SiftScopePoolC,
}
fn sbld_time_info(b: &mut crate::cube::abi::RustScopeBuild) -> SbldTimeInfo {
    SbldTimeInfo {
        shape: b.spec.shape,
        budget: b.budget,
        pool_budget: b.pool_budget.cast(),
        order: (&raw mut b.end_work.time_order).cast(),
        cubes: &raw mut b.end_work.time_cubes,
        directory: &raw mut b.end_work.time_directory,
        block: &raw mut b.end_work.time_block,
    }
}
pub unsafe extern "C" fn sift_f2a_time_cell_cmp(a: *const c_void, b: *const c_void) -> i32 {
    let (x, y) = unsafe { (&*a.cast::<TimeCellC>(), &*b.cast::<TimeCellC>()) };
    crate::f2::cube::ord_i32(x.excl.cmp(&y.excl).then_with(|| x.month.cmp(&y.month)).then_with(|| x.off.cmp(&y.off)))
}
unsafe fn save_time(
    order: &mut SiftScopeSortC,
    cubes: &mut SiftScopePoolC,
    months: &mut SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
    excl: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_build_time(0);
        let (mn, dn) = (months.n, days.n);
        let mut buf = pg_bytes(1024)?;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for i in 0..(mn + dn) {
            let is_day = i >= mn;
            let off = cubes.len;
            let mut cell = TimeCellC {
                off,
                len: 0,
                month: 0,
                day: 0,
                is_day: u8::from(is_day),
                excl: u8::from(excl),
                pad: [0; 2],
            };
            buf.clear();
            if is_day {
                let j = i - mn;
                cell.day = days.entries()[j as usize].day_id;
                cell.month = scope_month_of(sift_scope_day_start(cell.day));
                status = sift_rs_f2a_sday_write_cube(days, j, &mut buf);
            } else {
                let me = &sift_pg_base::guard::opt_slice(months.e, mn as usize)[i as usize];
                cell.month = me.month_id;
                status = sift_rs_f2a_scube_write(&mut buf, &me.cube);
            }
            if !status.is_ok() {
                break;
            }
            cell.len = buf.len() as u32;
            status = cubes.append(buf.as_slice());
            if !status.is_ok() {
                break;
            }
            status = sift_rs_f2a_scsort_put(order, ptr::from_ref(&cell).cast());
            if !status.is_ok() {
                break;
            }
        }
        drop(buf);
        sift_smonth_free(months);
        sift_sday_free(days);
        status
    }
}
pub unsafe fn sift_rs_f2a_sbld_time_cut(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    finish: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldTimeInfo { shape: _, budget, pool_budget, order, cubes, directory: _, block: _ } =
            sbld_time_info(&mut *b);
        let order = &mut *order.cast::<SiftScopeSortC>();
        let cubes = &mut *cubes;
        let kr = &mut *k;
        let mut used = sift_smonth_bytes(&kr.l2_months) + sift_sday_bytes(&kr.l2_days);
        let mut key_used = used + sift_scube_bytes(&kr.l2_all);
        if !kr.excl.is_null() {
            let ex = &*kr.excl;
            let excl_time = sift_smonth_bytes(&ex.months) + sift_sday_bytes(&ex.days);
            used += excl_time;
            key_used += excl_time + sift_scube_bytes(&ex.all);
        }
        let order_n = u64::from(order.n);
        if (used == 0 || (used <= budget / 2 && key_used <= budget * 3 / 4)) && (!finish || order_n == 0) {
            return Ok(());
        }
        if order_n == 0 {
            let mcxt = sift_host_current_mcxt();
            sift_scsort_init(
                order,
                sift_pg_base::pg::context(mcxt),
                pool_budget.cast(),
                size_of::<TimeCellC>() as u32,
                Some(crate::f2::cube::build_time::sift_f2a_time_cell_cmp),
                false,
            );
            sift_rs_f2a_scpool_init_blk(
                cubes,
                sift_pg_base::pg::context(mcxt),
                (budget / 4) as u64,
                SIFT_SCOPE_SPILL_BLK,
                1,
            )?;
            sift_scpool_attach_budget(cubes, pool_budget.cast());
        }
        save_time(order, cubes, &mut kr.l2_months, &mut kr.l2_days, false)?;
        if !kr.excl.is_null() {
            return {
                let ex = &mut *kr.excl;
                save_time(order, cubes, &mut ex.months, &mut ex.days, true)
            };
        }
        Ok(())
    }
}
unsafe fn write_cube(
    out: &mut dyn ScopeOut,
    cube: &SiftScopeCubeAccC,
    len_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let from = out.len();
        sift_rs_f2a_scube_write(out, cube)?;
        *len_out = (out.len() - from) as u32;
        Ok(())
    }
}
struct TimeOutput {
    st: SiftEmitStreamStitchC,
    block: *mut crate::cube::abi::SiftScopePoolC,
    directory: *mut crate::cube::abi::SiftScopePoolC,
    root: *mut SiftScopeL2RootC,
    excl: SiftScopeExclKeyC,
    year: SiftScopeYearEntryC,
    have_year: bool,
}
unsafe fn end_year(out: &mut TimeOutput, excl: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !out.have_year {
            return Ok(());
        }
        let cubes = &mut *if excl { out.st.excl_pool } else { out.st.year_pool };
        let (key_ord, root_nm) = (*out.st.nkeys, (&*out.root).nmonths);
        let cube_off = cubes.len;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if excl || root_nm > 1 {
            let mut cube_len = 0u32;
            status = write_cube(cubes, &out.year.cube, &mut cube_len);
            if status.is_ok() {
                let cell = SiftScopeYearCellC { key_ord, year: out.year.year, cube_off, cube_len, pad: 0 };
                let pool = if excl { out.st.excl_year_pool } else { out.st.year_desc_pool };
                status = (*pool.cast::<crate::cube::abi::SiftScopePoolC>())
                    .append(record_bytes(core::slice::from_ref(&cell)));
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
    cube: &SiftScopeCubeAccC,
    days: &mut SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cr, dr) = (cube, &*days);
        if cr.row_count > 0 {
            let year = sift_scope_year_of(month);
            let n_ptr = if excl { &mut out.excl.nmonths } else { &mut (&mut *out.root).nmonths };
            if *n_ptr == u16::MAX {
                return Err(crate::err_of_hint(
                    SiftStatus::ErrLimit,
                    "scope summary month count exceeds 65535 limit",
                    "Narrow the timestamp range per scope key.",
                ));
            }
            *n_ptr += 1;
            if out.have_year && year != out.year.year {
                end_year(out, excl)?;
            }
            if !out.have_year {
                out.year.year = year;
                scube_init_inner(&mut out.year.cube, cr.shape)?;
                out.have_year = true;
            }
            scube_merge_inner(&mut out.year.cube, cube)?;
            if excl {
                let cube_off = (&*out.st.excl_pool).len;
                let mut cube_len = 0u32;
                write_cube(&mut *out.st.excl_pool, cube, &mut cube_len)?;
                let cell = SiftScopeExclMonthCellC { month_id: month, cube_len, cube_off };
                (*out.st.excl_month_pool).append(record_bytes(core::slice::from_ref(&cell)))?;
                *out.st.nexcl_months += 1;
            } else {
                let cube_off = (&*out.block).len as u32;
                let mut cube_len = 0u32;
                write_cube(&mut *out.block, cube, &mut cube_len)?;
                let cell = SiftScopeMonthCellC { month_id: month, cube_off, cube_len };
                (*out.directory).append(record_bytes(core::slice::from_ref(&cell)))?;
            }
        }
        if dr.n > 0 {
            let mut entry = SiftScopeDayBlockEntryC::default();
            sift_sday_sort(days);
            let key_ord = *out.st.nkeys;
            let blocks = &mut *if excl { out.st.excl_pool } else { out.st.day_pool };
            sift_rs_f2a_dayblock_pack_month(key_ord, month, days, 0, dr.n, blocks, 0, &mut entry)?;
            let pool = if excl { out.st.excl_db_pool } else { out.st.day_desc_pool };
            (*pool.cast::<crate::cube::abi::SiftScopePoolC>()).append(record_bytes(core::slice::from_ref(&entry)))?;
            if excl {
                *out.st.nexcl_dbs += 1;
            } else {
                *out.st.ndays += 1;
            }
        }
        Ok(())
    }
}
unsafe fn merge_time(
    out: &mut TimeOutput,
    shape: SiftScopeShapeC,
    order: Section<'_>,
    cubes: Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_build_time(1);
        if order.len() == 0 {
            return Ok(());
        }
        let csz = size_of::<TimeCellC>() as u64;
        let mut cell: TimeCellC = order.read(0)?;
        let mut pos = 0u64;
        loop {
            if pos >= order.len() {
                break;
            }
            let (excl, month) = (cell.excl != 0, cell.month);
            let mut days: SiftScopeDayTableC = FromZeros::new_zeroed();
            let mut cube: SiftScopeCubeAccC = FromZeros::new_zeroed();
            sift_sday_init(&raw mut days);
            let st = scube_init_inner(&raw mut cube, shape);
            if !st.is_ok() {
                sift_sday_free(&raw mut days);
                return st;
            }
            let (cube, days) = (&mut cube, &mut days);
            let mut status;
            loop {
                status = sift_pg_base::pg::check_interrupts();
                if !status.is_ok() {
                    break;
                }
                let bytes = match cubes.view(cell.off, u64::from(cell.len)) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        status = Err(e);
                        break;
                    }
                };
                let mut part: SiftScopeCubeAccC = FromZeros::new_zeroed();
                let mut ok = false;
                status =
                    sift_rs_f2a_scube_read_bytes(bytes.as_ptr().cast(), cell.len, &raw mut part, true, true, &mut ok);
                drop(bytes);
                if !status.is_ok() {
                    break;
                }
                if !ok {
                    status = Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        if cell.is_day != 0 {
                            "scope build: damaged day in time run"
                        } else {
                            "scope build: damaged month in time run"
                        },
                    ));
                    break;
                }
                let part = &mut part;
                if cell.is_day != 0 {
                    status = sift_rs_f2a_sday_merge_cube(days, part.shape, cell.day, &*part);
                } else {
                    status = scube_merge_inner(cube, part);
                }
                sift_scube_free(part);
                if !status.is_ok() {
                    break;
                }
                pos += csz;
                if pos == order.len() {
                    break;
                }
                status = order.read(pos).map(|v| cell = v);
                if !status.is_ok() || cell.month != month || (cell.excl != 0) != excl {
                    break;
                }
            }
            if status.is_ok() {
                status = end_month(out, excl, month, cube, days);
            }
            if status.is_ok() && (pos == order.len() || (cell.excl != 0) != excl) {
                status = end_year(out, excl);
            }
            sift_scube_free(cube);
            sift_sday_free(days);
            status?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_time_emit(
    b: *mut crate::cube::abi::RustScopeBuild,
    st_stream: *mut c_void,
    k: *mut KeyAccC,
    rec: &mut SiftKeyRecC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldTimeInfo {
            shape,
            budget,
            pool_budget,
            order: order_sort,
            cubes: cubes_pool,
            directory: dir_pool,
            block: blk_pool,
        } = sbld_time_info(&mut *b);
        let order_sort = &mut *order_sort.cast::<SiftScopeSortC>();
        let cubes_pool = &mut *cubes_pool;
        let dir_pool = &mut *dir_pool;
        let blk_pool = &mut *blk_pool;
        let order_sec = sift_rs_f2a_scsort_finish(order_sort)?;
        let mut out = TimeOutput {
            st: crate::f2::cube::emit_stream::finish::sift_emit_stream_stitch_info(&mut *st_stream.cast()),
            block: blk_pool,
            directory: dir_pool,
            root: &mut (&mut *rec).root,
            excl: SiftScopeExclKeyC::default(),
            year: FromZeros::new_zeroed(),
            have_year: false,
        };
        let mcxt = sift_host_current_mcxt();
        sift_rs_f2a_scpool_init_entries(dir_pool, sift_pg_base::pg::context(mcxt))?;
        if sift_f2a_temp_file_limit() == 0 {
            dir_pool.limit = budget as u64;
        }
        sift_scpool_attach_budget(dir_pool, pool_budget.cast());
        sift_rs_f2a_scpool_init_blk(blk_pool, sift_pg_base::pg::context(mcxt), budget as u64, SIFT_SCOPE_SPILL_BLK, 1)?;
        sift_scpool_attach_budget(blk_pool, pool_budget.cast());
        cubes_pool.seal()?;
        let (kr, recr) = (&mut *k, &mut *rec);
        write_cube(blk_pool, &kr.l2_all, &mut recr.root.all_cube_len)?;
        if !recr.excl.is_null() {
            let ex = &*recr.excl;
            out.excl.key_ord = *out.st.nkeys;
            out.excl.all_off = (&*out.st.excl_pool).len;
            write_cube(&mut *out.st.excl_pool, &ex.all, &mut out.excl.all_len)?;
            out.excl.year_dir_off = *out.st.nexcl_years;
            out.excl.month_dir_off = *out.st.nexcl_months;
            out.excl.ring_excl_mask = ex.ring_excl_mask;
        }
        let cubes_sec = sift_scpool_section(cubes_pool);
        let st = merge_time(&mut out, shape, order_sec, cubes_sec);
        if !st.is_ok() {
            if out.have_year {
                sift_scube_free(&mut out.year.cube);
            }
            return st;
        }
        if !recr.excl.is_null() {
            (*out.st.excl_key_pool).append(record_bytes(core::slice::from_ref(&out.excl)))?;
            *out.st.nexcl_keys += 1;
            recr.excl = ptr::null_mut();
        }
        let dir_sec = sift_scpool_section(dir_pool);
        let blk_len0 = blk_pool.len;
        if blk_len0 + dir_sec.len() > u64::from(u32::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope summary level-2 block exceeds 4 GiB",
                "Narrow the timestamp range per scope key.",
            ));
        }
        if dir_sec.len() > 0 {
            recr.root.flags |= SIFT_L2_HAS_MONTHS;
            recr.root.month_dir_off = blk_len0 as u32;
            sift_f2a_scope_stream_range(blk_pool, dir_sec, 0, dir_sec.len())?;
        }
        blk_pool.seal()?;
        let blk_sec = sift_scpool_section(blk_pool);
        let final_len = blk_pool.len as u32;
        sift_f2a_sbld_key_rec_set_l2(&mut *rec, blk_sec, final_len);
        sift_scpool_close(dir_pool);
        sift_scpool_close(cubes_pool);
        sift_scsort_close(order_sort);
        Ok(())
    }
}
/* ---- build_end_close.c + sift_sbld_end_close / sift_sbld_key_reset_cb ---- */
pub(crate) unsafe extern "C" fn sift_sbld_key_reset_cb(arg: *mut c_void) {
    unsafe {
        sift_f2a_phase_visit_build_time(2);
        sift_f2a_sbld_end_close_files(&raw mut (*arg.cast::<crate::cube::abi::RustScopeBuild>()).end_work);
    }
}
pub(crate) unsafe fn sift_scope_build_abort(b: *mut crate::cube::abi::RustScopeBuild) {
    if b.is_null() {
        return;
    }
    unsafe {
        crate::f2::cube::part_contrib::sift_pcw_abort(&mut *b.cast());
        sift_f2a_sbld_build_close_files(&mut *b);
    }
}
pub(crate) unsafe extern "C" fn sift_scope_build_reset_cb(arg: *mut c_void) {
    unsafe { sift_f2a_sbld_build_close_files(&mut *arg.cast()) };
}
pub(crate) unsafe extern "C" fn sift_scope_build_run_reset_cb(arg: *mut c_void) {
    unsafe { sift_f2a_sbld_run_close_files(&mut *arg.cast()) };
}
