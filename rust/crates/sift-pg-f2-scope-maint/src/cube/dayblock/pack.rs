use super::*;
use core::ffi::c_void;
use sift_pg_base::zero::FromZeros;
pub(crate) fn day_entry_as_cube_direct(
    days: &SiftScopeDayTableC,
    de: &SiftScopeDayEntryC,
    cshape: SiftScopeShapeC,
) -> SiftScopeCubeAccC {
    unsafe {
        let nm = usize::from(cshape.nmeas);
        let mut acc: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let p = &mut acc;
        p.shape = cshape;
        p.leaf = if nm > 0 {
            days.meas.add((de.slot as usize) * nm)
        } else {
            ptr::null_mut()
        };
        p.row_count = de.row_count;
        p.has_time = de.has_time;
        p.time_min = de.time_min;
        p.time_max = de.time_max;
        p.time_nn = u64::from(de.time_nn);
        p.time_min_cnt = u64::from(de.time_min_cnt);
        p.time_max_cnt = u64::from(de.time_max_cnt);
        acc
    }
}
pub(crate) fn day_entry_as_cube(
    days: &SiftScopeDayTableC,
    de: &SiftScopeDayEntryC,
    cshape: SiftScopeShapeC,
    _leaf: &mut [SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize],
) -> SiftScopeCubeAccC {
    day_entry_as_cube_direct(days, de, cshape)
}
pub unsafe fn sift_rs_f2a_smonth_from_days(
    months: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    days: *const SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cshape = SiftScopeShapeC {
            nmeas: shape.nmeas,
            float_meas: shape.float_meas,
            bin_meas: shape.bin_meas,
            minmax: shape.minmax,
            ..SiftScopeShapeC::default()
        };
        let dr = &*days;
        for de in sift_pg_base::guard::opt_slice(dr.e, dr.n.max(0) as usize) {
            let acc = day_entry_as_cube_direct(dr, de, cshape);
            let mid = scope_month_of(sift_scope_day_start(de.day_id));
            sift_rs_f2a_smonth_merge_cube(months, cshape, mid, &acc, ptr::null())?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_syear_from_months(
    y: *mut SiftScopeYearTableC,
    shape: SiftScopeShapeC,
    months: *const SiftScopeMonthTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *y = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_smonth_sort(months);
        let (yr_tbl, mr) = (&mut *y, &*months);
        for me in sift_pg_base::guard::opt_slice(mr.e, mr.n.max(0) as usize) {
            let yr = sift_scope_year_of(me.month_id);
            let need_new = yr_tbl.n == 0 || {
                sift_pg_base::guard::opt_slice(yr_tbl.e, yr_tbl.n as usize)[yr_tbl.n as usize - 1]
                    .year
                    != yr
            };
            if need_new {
                if yr_tbl.n == yr_tbl.cap {
                    yr_tbl.cap = if yr_tbl.cap == 0 { 4 } else { yr_tbl.cap * 2 };
                    yr_tbl.e = repalloc_or_alloc(
                        yr_tbl.e.cast::<c_void>().cast(),
                        (yr_tbl.cap as usize) * size_of::<SiftScopeYearEntryC>(),
                    )
                    .cast::<SiftScopeYearEntryC>();
                }
                let mut cube = SiftScopeCubeAccC::default();
                scube_init_inner(&mut cube, shape)?;
                yr_tbl
                    .e
                    .add(yr_tbl.n as usize)
                    .write(SiftScopeYearEntryC { year: yr, cube });
                yr_tbl.n += 1;
            }
            let dst_cube = &mut sift_pg_base::guard::opt_slice_mut(yr_tbl.e, yr_tbl.n as usize)
                [yr_tbl.n as usize - 1]
                .cube;
            scube_merge_inner(dst_cube, &me.cube, ptr::null())?;
        }
        Ok(())
    }
}
pub unsafe fn sift_syear_free(y: *mut SiftScopeYearTableC) {
    unsafe {
        let yr = &mut *y;
        let e_s = sift_pg_base::guard::opt_slice_mut(yr.e, yr.n as usize);
        for e in e_s {
            sift_scube_free(ptr::addr_of_mut!(e.cube));
        }
        pfree(yr.e);
        *y = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub(crate) fn sday_write_cube_vec(
    t: &SiftScopeDayTableC,
    idx: u32,
    out: &mut Vec<u8>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let de = &sift_pg_base::guard::opt_slice(t.e, t.n as usize)[idx as usize];
        let cshape = SiftScopeShapeC {
            nmeas: t.shape.nmeas,
            float_meas: t.shape.float_meas,
            bin_meas: t.shape.bin_meas,
            minmax: t.shape.minmax,
            ..SiftScopeShapeC::default()
        };
        let acc = day_entry_as_cube_direct(t, de, cshape);
        scube_write_ex_vec(out, &acc, ptr::null_mut(), SIFT_EXT_TOP2_MIN_ROWS)
    }
}
pub unsafe fn sift_rs_f2a_sday_write_cube(
    t: *const SiftScopeDayTableC,
    idx: u32,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut buf = Vec::new();
        sday_write_cube_vec(&*t, idx, &mut buf)?;
        si_append(out, &buf)
    }
}
pub(super) fn day_pack_mode_for_range(
    dtr: &SiftScopeDayTableC,
    start: u32,
    nentries: u32,
    force_dense: bool,
) -> (sift_f2_cube::day_pack_policy::DayPackMode, u8) {
    use sift_f2_cube::day_pack_policy::choose_day_pack_mode;
    if force_dense || nentries == 0 {
        return (choose_day_pack_mode(nentries, 0, force_dense), 0);
    }
    let cand_singletons = (0..nentries)
        .filter(|&i| unsafe {
            sift_pg_base::guard::opt_slice(dtr.e, dtr.n as usize)[(start + i) as usize].row_count
                == 1
        })
        .count() as u32;
    if cand_singletons == 0 {
        return (choose_day_pack_mode(nentries, 0, force_dense), 0);
    }
    let vf = sparse_analyze_inner(dtr, start, nentries);
    let nsingletons = if (vf & crate::f2::cube::dayblock_sparse::SP_ALL_SINGLETON) != 0 {
        nentries
    } else {
        cand_singletons.min(nentries.saturating_sub(1))
    };
    (choose_day_pack_mode(nentries, nsingletons, force_dense), vf)
}
pub(crate) fn dayblock_pack_month_vec(
    key_ord: u32,
    month_id: i32,
    dtr: &SiftScopeDayTableC,
    start: u32,
    nentries: u32,
    out_off: u64,
    out_bytes: &mut Vec<u8>,
    entry: &mut SiftScopeDayBlockEntryC,
) -> Result<(), sift_host::SiftError> {
    use sift_f2_cube::day_pack_policy::DayPackMode;
    let mstart_day = sift_scope_day_of(sift_scope_month_start(month_id));
    let mut mask = 0u32;
    for i in 0..nentries {
        let de =
            unsafe { &sift_pg_base::guard::opt_slice(dtr.e, dtr.n as usize)[(start + i) as usize] };
        let d = de.day_id - mstart_day;
        if !(0..31).contains(&d) {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "dayblock: day outside month",
            ));
        }
        mask |= 1u32 << (d as u32);
    }
    let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
    let (mode, vf) = day_pack_mode_for_range(dtr, start, nentries, force_dense);
    let (mut dense_raw, mut dense_packed) = (Vec::new(), None);
    let mut dense_stored = usize::MAX;
    if mode != DayPackMode::SparseOnly {
        let mut cb = Vec::with_capacity(256);
        for i in 0..nentries {
            cb.clear();
            sday_write_cube_vec(dtr, start + i, &mut cb)?;
            put_var(&mut dense_raw, cb.len() as u64);
            dense_raw.extend_from_slice(&cb);
        }
        dense_packed = if dense_raw.len() >= 128 && scope_inner_lz4() {
            lz4_try_compress(&dense_raw)
        } else {
            None
        };
        dense_stored = dense_packed.as_ref().map_or(dense_raw.len(), Vec::len);
    }
    let (mut sp_raw, mut sp_packed) = (Vec::new(), None);
    let mut sp_stored = usize::MAX;
    if mode != DayPackMode::DenseOnly {
        sparse_write_header_vec(&mut sp_raw, &dtr.shape, vf);
        for i in 0..nentries {
            sparse_write_day_vec(&mut sp_raw, dtr, start + i, vf)?;
        }
        sp_packed = if sp_raw.len() >= 128 && scope_inner_lz4() {
            lz4_try_compress(&sp_raw)
        } else {
            None
        };
        sp_stored = sp_packed.as_ref().map_or(sp_raw.len(), Vec::len);
    }
    let use_sparse = match mode {
        DayPackMode::SparseOnly => true,
        DayPackMode::DenseOnly => false,
        DayPackMode::TrialBoth => sp_stored < dense_stored,
    };
    let (raw_len, flags, stored_bytes) = if use_sparse {
        let bytes = sp_packed.as_deref().unwrap_or(&sp_raw);
        (
            sp_raw.len() as u32,
            SIFT_DAYBLOCK_SPARSE
                | if sp_packed.is_some() {
                    SIFT_DAYBLOCK_LZ4
                } else {
                    0
                },
            bytes,
        )
    } else {
        let bytes = dense_packed.as_deref().unwrap_or(&dense_raw);
        (
            dense_raw.len() as u32,
            if dense_packed.is_some() {
                SIFT_DAYBLOCK_LZ4
            } else {
                0
            },
            bytes,
        )
    };
    *entry = SiftScopeDayBlockEntryC {
        key_ord,
        month_id,
        day_mask: mask,
        len: stored_bytes.len() as u32,
        off: out_off,
        raw_len,
        flags,
        pad: [0; 3],
    };
    out_bytes.extend_from_slice(stored_bytes);
    Ok(())
}

pub unsafe fn sift_rs_f2a_dayblock_pack_month(
    key_ord: u32,
    month_id: i32,
    dt: *const SiftScopeDayTableC,
    start: u32,
    nentries: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entry: *mut SiftScopeDayBlockEntryC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cur_len = sift_f2a_write_len(out);
        let mut buf = Vec::new();
        dayblock_pack_month_vec(
            key_ord,
            month_id,
            &*dt,
            start,
            nentries,
            cur_len - base,
            &mut buf,
            &mut *entry,
        )?;
        crate::f2::cube::write_bytes_st(out, &buf)
    }
}
pub(crate) unsafe fn dayblock_raw_inner<'a>(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    raw_vec: &'a mut Vec<u8>,
) -> Result<Option<&'a [u8]>, sift_host::SiftError> {
    unsafe {
        if (entry.flags & SIFT_DAYBLOCK_LZ4) == 0 {
            if entry.raw_len != entry.len {
                return Ok(None);
            }
            return Ok(Some(sift_pg_base::guard::opt_slice(
                bytes.cast::<u8>(),
                entry.len as usize,
            )));
        }
        if entry.raw_len == 0
            || u64::from(entry.raw_len) > u64::from(entry.len) * DAYBLOCK_LZ4_MAX_RATIO
            || (entry.raw_len as usize) > PG_MAX_ALLOC_SIZE
        {
            return Ok(None);
        }
        require_lz4()?;
        raw_vec.resize(entry.raw_len as usize, 0);
        let src = sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), entry.len as usize);
        if lz4_decompress_exact(src, raw_vec.as_mut_slice()) {
            Ok(Some(raw_vec.as_slice()))
        } else {
            Ok(None)
        }
    }
}
pub(crate) unsafe fn dayblock_put_inner(
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    c: &mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if *any {
            if !sift_scope_shape_compatible(&(&*out).shape, &(&*c).shape) {
                sift_scube_free(c);
                return Ok(false);
            }
            let res = scube_merge_inner(out, c, ptr::null());
            sift_scube_free(c);
            res?;
        } else {
            *out = *c;
            *any = true;
        }
        Ok(true)
    }
}
