use super::*;

/// Builds a read-only `SiftScopeCubeAccC` view of a single day entry backed by `leaf`.
///
/// # Safety
/// `days.meas` must have at least `(de.slot + 1) * nm` elements when `nm > 0`.
pub(crate) fn day_entry_as_cube(
    days: &SiftScopeDayTableC,
    de: &SiftScopeDayEntryC,
    cshape: SiftScopeShapeC,
    leaf: &mut [SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize],
) -> SiftScopeCubeAccC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nm = usize::from(cshape.nmeas);
        if nm > 0 {
            ptr::copy_nonoverlapping(
                days.meas.add((de.slot as usize) * nm),
                leaf.as_mut_ptr(),
                nm,
            );
        }
        let mut acc = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();

        let p = acc.as_mut_ptr();
        (*p).shape = cshape;
        (*p).leaf = leaf.as_mut_ptr();
        (*p).row_count = de.row_count;
        (*p).has_time = de.has_time;
        (*p).time_min = de.time_min;
        (*p).time_max = de.time_max;
        (*p).time_nn = u64::from(de.time_nn);
        (*p).time_min_cnt = u64::from(de.time_min_cnt);
        (*p).time_max_cnt = u64::from(de.time_max_cnt);
        acc.assume_init()
    }
}

/// FFI entrypoint for `sift_smonth_from_days`.
///
/// # Safety
/// `months` and `days` must be valid.
pub unsafe fn sift_rs_f2a_smonth_from_days(
    months: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cshape = SiftScopeShapeC {
        nmeas: shape.nmeas,
        float_meas: shape.float_meas,
        bin_meas: shape.bin_meas,
        minmax: shape.minmax,
        ..SiftScopeShapeC::default()
    };
    // SAFETY: `days` is valid.
    let dr = unsafe { &*days };
    for de in unsafe { sift_pg_base::guard::opt_slice(dr.e, dr.n.max(0) as usize) } {
        let mut leaf = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
        let acc = day_entry_as_cube(dr, de, cshape, &mut leaf);
        let mid = scope_month_of(sift_scope_day_start(de.day_id));
        // SAFETY: merges day cube into month table.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_merge_cube(months, cshape, mid, &acc, ptr::null(), err)
        });
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_syear_from_months`.
///
/// # Safety
/// `y` and `months` must be valid.
pub unsafe fn sift_rs_f2a_syear_from_months(
    y: *mut SiftScopeYearTableC,
    shape: SiftScopeShapeC,
    months: *const SiftScopeMonthTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(y, 0, 1);
        sift_smonth_sort(months);

        let (yr_tbl, mr) = (&mut *y, &*months);
        for me in sift_pg_base::guard::opt_slice(mr.e, mr.n.max(0) as usize) {
            let yr = sift_scope_year_of(me.month_id);
            let need_new = yr_tbl.n == 0 || { (*yr_tbl.e.add((yr_tbl.n - 1) as usize)).year != yr };
            if need_new {
                if yr_tbl.n == yr_tbl.cap {
                    yr_tbl.cap = if yr_tbl.cap == 0 { 4 } else { yr_tbl.cap * 2 };
                    yr_tbl.e = repalloc_or_alloc(
                        yr_tbl.e.cast::<c_void>(),
                        (yr_tbl.cap as usize) * size_of::<SiftScopeYearEntryC>(),
                    )
                    .cast::<SiftScopeYearEntryC>();
                }
                let ent = &mut *yr_tbl.e.add(yr_tbl.n as usize);
                ent.year = yr;
                crate::try_status!(scube_init_inner(&mut ent.cube, shape, err));
                yr_tbl.n += 1;
            }
            let dst_cube = ptr::addr_of_mut!((*yr_tbl.e.add((yr_tbl.n - 1) as usize)).cube);
            crate::try_status!(scube_merge_inner(dst_cube, &me.cube, ptr::null(), err));
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `y` must be valid.
pub unsafe fn sift_syear_free(y: *mut SiftScopeYearTableC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let yr = &mut *y;
        for i in 0..yr.n {
            sift_scube_free(ptr::addr_of_mut!((*yr.e.add(i as usize)).cube));
        }

        pfree(yr.e);
        ptr::write_bytes(y, 0, 1);
    }
}

pub(crate) fn sday_write_cube_vec(
    t: &SiftScopeDayTableC,
    idx: u32,
    out: &mut Vec<u8>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let de = &*t.e.add(idx as usize);
        let nm = usize::from(t.shape.nmeas);
        let mut leaf = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
        if nm > 0 {
            ptr::copy_nonoverlapping(t.meas.add((de.slot as usize) * nm), leaf.as_mut_ptr(), nm);
        }
        let mut acc = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let acc = {
            let p = acc.as_mut_ptr();
            (*p).shape = SiftScopeShapeC {
                nmeas: t.shape.nmeas,
                float_meas: t.shape.float_meas,
                bin_meas: t.shape.bin_meas,
                minmax: t.shape.minmax,
                ..SiftScopeShapeC::default()
            };
            (*p).leaf = leaf.as_mut_ptr();
            (*p).row_count = de.row_count;
            (*p).has_time = de.has_time;
            (*p).time_min = de.time_min;
            (*p).time_max = de.time_max;
            (*p).time_nn = u64::from(de.time_nn);
            (*p).time_min_cnt = u64::from(de.time_min_cnt);
            (*p).time_max_cnt = u64::from(de.time_max_cnt);
            acc.assume_init()
        };
        scube_write_ex_vec(out, &acc, ptr::null_mut(), SIFT_EXT_TOP2_MIN_ROWS, err)
    }
}

/// FFI entrypoint for `sift_sday_write_cube`.
///
/// # Safety
/// `t` and `out` must be valid.
pub unsafe fn sift_rs_f2a_sday_write_cube(
    t: *const SiftScopeDayTableC,
    idx: u32,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `t` is valid.
    crate::try_status!(sday_write_cube_vec(unsafe { &*t }, idx, &mut buf, err));
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mstart_day = sift_scope_day_of(sift_scope_month_start(month_id));
    let mut dense_raw = Vec::new();
    let mut mask = 0u32;
    for i in 0..nentries {
        // SAFETY: `start + i < dtr.n`.
        let de = unsafe { &*dtr.e.add((start + i) as usize) };
        let d = de.day_id - mstart_day;
        if !(0..31).contains(&d) {
            return set_err(err, SiftStatus::ErrInvariant, "dayblock: day outside month");
        }
        mask |= 1u32 << (d as u32);
        let mut cb = Vec::new();
        crate::try_status!(sday_write_cube_vec(dtr, start + i, &mut cb, err));
        put_var(&mut dense_raw, cb.len() as u64);
        dense_raw.extend_from_slice(&cb);
    }
    let dense_packed = if dense_raw.len() >= 128 && scope_inner_lz4() {
        lz4_try_compress(&dense_raw)
    } else {
        None
    };
    let dense_stored = dense_packed.as_ref().map_or(dense_raw.len(), Vec::len);

    let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
    let mut use_sparse = false;
    let mut sp_raw = Vec::new();
    let mut sp_packed: Option<Vec<u8>> = None;
    if !force_dense && nentries > 0 {
        let vf = sparse_analyze_inner(dtr, start, nentries);
        sparse_write_header_vec(&mut sp_raw, &dtr.shape, vf);
        for i in 0..nentries {
            crate::try_status!(sparse_write_day_vec(&mut sp_raw, dtr, start + i, vf, err));
        }
        sp_packed = if sp_raw.len() >= 128 && scope_inner_lz4() {
            lz4_try_compress(&sp_raw)
        } else {
            None
        };
        let sp_stored = sp_packed.as_ref().map_or(sp_raw.len(), Vec::len);
        if sp_stored < dense_stored {
            use_sparse = true;
        }
    }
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
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_dayblock_pack_month`.
///
/// # Safety
/// `dt`, `out`, and `entry` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_dayblock_pack_month(
    key_ord: u32,
    month_id: i32,
    dt: *const SiftScopeDayTableC,
    start: u32,
    nentries: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entry: *mut SiftScopeDayBlockEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cur_len = sift_f2a_write_len(out);
        let mut buf = Vec::new();
        crate::try_status!(dayblock_pack_month_vec(
            key_ord,
            month_id,
            &*dt,
            start,
            nentries,
            cur_len - base,
            &mut buf,
            &mut *entry,
            err,
        ));
        crate::f2::cube::write_bytes_st(out, &buf, err)
    }
}

pub(crate) unsafe fn dayblock_raw_inner<'a>(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    raw_vec: &'a mut Vec<u8>,
    err: *mut SiftErrBuf,
) -> Result<Option<&'a [u8]>, SiftStatus> {
    if (entry.flags & SIFT_DAYBLOCK_LZ4) == 0 {
        if entry.raw_len != entry.len {
            return Ok(None);
        }
        // SAFETY: `bytes` spans `entry.len` bytes.
        return Ok(Some(unsafe {
            slice::from_raw_parts(bytes.cast::<u8>(), entry.len as usize)
        }));
    }
    if entry.raw_len == 0
        || u64::from(entry.raw_len) > u64::from(entry.len) * DAYBLOCK_LZ4_MAX_RATIO
        || (entry.raw_len as usize) > PG_MAX_ALLOC_SIZE
    {
        return Ok(None);
    }
    crate::check_status(require_lz4(err))?;
    raw_vec.resize(entry.raw_len as usize, 0);
    // SAFETY: `bytes` spans `entry.len` bytes.
    let src = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), entry.len as usize) };
    if lz4_decompress_exact(src, raw_vec.as_mut_slice()) {
        Ok(Some(raw_vec.as_slice()))
    } else {
        Ok(None)
    }
}

pub(crate) unsafe fn dayblock_put_inner(
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    c: &mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if *any {
            if !sift_scope_shape_compatible(&(*out).shape, &(*c).shape) {
                sift_scube_free(c);
                return Ok(false);
            }
            let st = scube_merge_inner(out, c, ptr::null(), err);
            sift_scube_free(c);
            if !st.is_ok() {
                return Err(st);
            }
        } else {
            *out = *c;
            *any = true;
        }
        Ok(true)
    }
}
