use super::*;

unsafe fn merge_kept_src(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    sr: &SiftJoinSrcC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: merges pre-kept cube and optional month/day/excl tables.
    let mut st = unsafe { scube_merge_inner(all, sr.kept_cube, ptr::null(), err) };
    if st.is_ok() && !months.is_null() && !sr.kept_months.is_null() {
        // SAFETY: merges kept months.
        st = unsafe { sift_rs_f2a_smonth_merge(months, shape, sr.kept_months, ptr::null(), err) };
    }
    if st.is_ok() && !days.is_null() && !sr.kept_days.is_null() {
        // SAFETY: merges kept days.
        st = unsafe { sift_rs_f2a_sday_merge(days, shape, sr.kept_days, ptr::null(), err) };
    }
    if st.is_ok() && !excl.is_null() && !sr.kept_excl.is_null() {
        // SAFETY: merges kept excl.
        st = unsafe { merge_excl_into(excl, &*sr.kept_excl, shape, err) };
    }
    st
}

unsafe fn dayblocks_unpack_sec(
    sec: &SiftScopeSectionC,
    entries_off: u64,
    cnt: u32,
    key_ord: u32,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lo = match crate::f2a_cube_ffi::lower_bound_u32(cnt, |mid| {
        // SAFETY: reads `SiftScopeDayBlockEntryC` from section.
        let e: SiftScopeDayBlockEntryC =
            unsafe { crate::f2a_cube_ffi::read_pod_at(sec, entries_off, mid, err)? };
        Ok(e.key_ord < key_ord)
    }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    for i in lo..cnt {
        // SAFETY: reads `SiftScopeDayBlockEntryC` from section.
        let e: SiftScopeDayBlockEntryC =
            match unsafe { crate::f2a_cube_ffi::read_pod_at(sec, entries_off, i, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        if e.key_ord != key_ord {
            break;
        }
        if e.off > sec.len || u64::from(e.len) > sec.len - e.off {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope dayblock: entry outside section",
            );
        }
        // SAFETY: views section bytes.
        let (owned, bytes) = match unsafe {
            crate::f2a_cube_ffi::bytes_view(
                ptr::from_ref(sec).cast::<c_void>(),
                e.off,
                u64::from(e.len),
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut ok = false;
        // SAFETY: unpacks dayblock into `dst`.
        let st = unsafe { sift_rs_f2a_dayblock_unpack_to_table(bytes, &e, dst, &mut ok, err) };
        // SAFETY: frees view copy if allocated.
        unsafe { pfree(owned.cast::<c_void>()) };
        crate::try_status!(st);
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope dayblock: damaged dayblock",
            );
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_dayblocks_unpack_key`.
///
/// # Safety
/// `m` and `dst` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_dayblocks_unpack_key(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if mr.dayblocks.len < 16 {
        return SiftStatus::Ok;
    }
    let mut f = [0u32; 2];
    let mut pool = 0u64;
    // SAFETY: reads dayblocks footer.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.dayblocks).cast::<c_void>(),
            mr.dayblocks.len - 16,
            8,
            f.as_mut_ptr().cast::<c_void>(),
            err,
        )
    });
    // SAFETY: reads dayblocks pool size.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.dayblocks).cast::<c_void>(),
            mr.dayblocks.len - 8,
            8,
            ptr::from_mut(&mut pool).cast::<c_void>(),
            err,
        )
    });
    let esz = size_of::<SiftScopeDayBlockEntryC>() as u64;
    if f[0] == 0 || u64::from(f[0]) * esz + 16 > mr.dayblocks.len || pool > mr.dayblocks.len {
        return SiftStatus::Ok;
    }
    let off = mr.dayblocks.len - 16 - u64::from(f[0]) * esz;
    if off < pool {
        return SiftStatus::Ok;
    }
    // SAFETY: unpacks all dayblocks of `key_ord`.
    unsafe { dayblocks_unpack_sec(&mr.dayblocks, off, f[0], key_ord, dst, err) }
}

unsafe fn excl_ensure(
    dstp: *mut *mut SiftKeyExclC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dstp` is valid.
    if !unsafe { (*dstp).is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_join_coal(2) };
    // SAFETY: allocates and initializes `*dstp`.
    unsafe { crate::f2a_cube_ffi::ensure_key_excl(dstp, shape, err) }
}

/// FFI entrypoint for `sift_scope_excl_merge_key`.
///
/// # Safety
/// `m` and `dstp` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_merge_key(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    shape: SiftScopeShapeC,
    dstp: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let ft_sz = size_of::<SiftScopeExclFooterC>() as u64;
    if mr.excl.len < ft_sz {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_join_coal(3) };
    // SAFETY: reads `SiftScopeExclFooterC` from section.
    let ft: SiftScopeExclFooterC = match unsafe {
        crate::f2a_cube_ffi::read_pod(
            ptr::from_ref(&mr.excl).cast::<c_void>(),
            mr.excl.len - ft_sz,
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if ft.nkeys == 0
        || ft.keys_off > mr.excl.len
        || ft.months_off > mr.excl.len
        || ft.dayblocks_off > mr.excl.len
    {
        return SiftStatus::Ok;
    }
    let ek_sz = size_of::<SiftScopeExclKeyC>() as u64;
    let mut lo = 0u32;
    let mut hi = ft.nkeys;
    let mut ek = SiftScopeExclKeyC::default();
    let mut found = false;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads excl key entry.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&mr.excl).cast::<c_void>(),
                ft.keys_off + u64::from(mid) * ek_sz,
                ek_sz,
                ptr::from_mut(&mut ek).cast::<c_void>(),
                err,
            )
        });
        if ek.key_ord == key_ord {
            found = true;
            break;
        }
        if ek.key_ord < key_ord {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if !found {
        return SiftStatus::Ok;
    }
    // SAFETY: ensures `*dstp` is allocated.
    crate::try_status!(unsafe { excl_ensure(dstp, shape, err) });
    // SAFETY: `*dstp` is non-null.
    let dst = unsafe { &mut **dstp };
    let read_excl_cube = |off: u64, len: u32, msg: &str| -> Result<SiftScopeCubeAccC, SiftStatus> {
        // SAFETY: reads excl cube from `mr.excl`.
        unsafe {
            crate::f2a_cube_ffi::cube::ops::read_cube_checked(
                m.cast::<c_void>(),
                ptr::from_ref(&mr.excl).cast::<c_void>(),
                off,
                len,
                need_all_mask(),
                msg,
                err,
            )
        }
    };
    let mut c = match read_excl_cube(ek.all_off, ek.all_len, "scope excl merge: damaged all cube") {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: merges and frees `c`.
    let st = unsafe { scube_merge_inner(&mut dst.all, &c, ptr::null(), err) };
    // SAFETY: frees `c`.
    unsafe { sift_scube_free(&mut c) };
    crate::try_status!(st);

    let mc_sz = size_of::<SiftScopeExclMonthCellC>() as u64;
    for i in 0..u32::from(ek.nmonths) {
        // SAFETY: reads `SiftScopeExclMonthCellC` from section.
        let mc: SiftScopeExclMonthCellC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                ptr::from_ref(&mr.excl).cast::<c_void>(),
                ft.months_off + u64::from(ek.month_dir_off + i) * mc_sz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut cm = match read_excl_cube(
            mc.cube_off,
            mc.cube_len,
            "scope excl merge: damaged month cube",
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: merges excl month cube.
        let st = unsafe {
            sift_rs_f2a_smonth_merge_cube(
                &mut dst.months,
                shape,
                mc.month_id,
                &cm,
                ptr::null(),
                err,
            )
        };
        // SAFETY: frees `cm`.
        unsafe { sift_scube_free(&mut cm) };
        crate::try_status!(st);
    }
    if ft.ndayblocks > 0 {
        // SAFETY: unpacks excl dayblocks.
        return unsafe {
            dayblocks_unpack_sec(
                &mr.excl,
                ft.dayblocks_off,
                ft.ndayblocks,
                key_ord,
                &mut dst.days,
                err,
            )
        };
    }
    SiftStatus::Ok
}

unsafe fn merge_excl_into(
    dst: *mut *mut SiftKeyExclC,
    src: &SiftKeyExclC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: ensures `*dst` exists.
    crate::try_status!(unsafe { excl_ensure(dst, shape, err) });
    // SAFETY: `*dst` is non-null.
    let d = unsafe { &mut **dst };
    // SAFETY: merges all, months, days.
    crate::try_status!(unsafe { scube_merge_inner(&mut d.all, &src.all, ptr::null(), err) });
    // SAFETY: merges months.
    crate::try_status!(unsafe {
        sift_rs_f2a_smonth_merge(&mut d.months, shape, &src.months, ptr::null(), err)
    });
    // SAFETY: merges days.
    unsafe { sift_rs_f2a_sday_merge(&mut d.days, shape, &src.days, ptr::null(), err) }
}

/// FFI entrypoint for `sift_join_merge_l2_sources`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_join_merge_l2_sources(
    spec: *const c_void,
    src: *const SiftJoinSrcC,
    nsrc: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_join_coal(4) };
    let mut shape = SiftScopeShapeC::default();
    let mut flags = 0u32;
    // SAFETY: reads `spec->shape` and `spec->flags`.
    unsafe { sift_f2a_spec_join_info(spec, &mut shape, &mut flags) };

    for s in 0..(nsrc as usize) {
        // SAFETY: `s < nsrc`.
        let sr = unsafe { &*src.add(s) };
        if sr.root.is_null() {
            continue;
        }
        // SAFETY: `sr.meta` and `sr.root` are non-null.
        let (m, mr, rr) = unsafe { (sr.meta, &*sr.meta, &*sr.root) };
        if !sr.kept_cube.is_null() {
            // SAFETY: merges pre-kept cubes/tables.
            crate::try_status!(unsafe { merge_kept_src(all, months, days, excl, sr, shape, err) });
            continue;
        }
        if !sr.dirty_node.is_null() {
            let mut ndirty = 0u32;
            for i in 0..(rr.l1_count as usize) {
                // SAFETY: `i < rr.l1_count`.
                if unsafe { *sr.dirty_node.add(i) } {
                    ndirty += 1;
                }
            }
            if ndirty > 0 {
                if ndirty != rr.l1_count {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope join L2 merge: partial dirty nodes under L1_MEAS_ONLY",
                    );
                }
                continue;
            }
        }
        if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
            // SAFETY: resolves root ordinal.
            let ord = match unsafe {
                crate::f2a_cube_ffi::resolve_root_ord(m, sr.root, sr.root_ord, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if ord == u32::MAX {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join L2 merge: damaged native v3 partition cubes",
                );
            }
            let mut ka: *mut SiftScopeCubeAccC = ptr::null_mut();
            let mut km: *mut SiftScopeMonthTableC = ptr::null_mut();
            let mut kd: *mut SiftScopeDayTableC = ptr::null_mut();
            let mut ke: *mut SiftKeyExclC = ptr::null_mut();
            let mut vok = false;
            // SAFETY: loads v3 cold cubes.
            crate::try_status!(unsafe {
                sift_rs_f2a_v3_load_cold(
                    m.cast::<c_void>(),
                    sr.root,
                    ord,
                    ptr::null(),
                    0,
                    shape,
                    &mut ka,
                    &mut km,
                    &mut kd,
                    &mut ke,
                    &mut vok,
                    err,
                )
            });
            if !vok {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join L2 merge: damaged native v3 partition cubes",
                );
            }
            if !ka.is_null() {
                // SAFETY: merges and frees `ka`.
                let st = unsafe { scube_merge_inner(all, ka, ptr::null(), err) };
                // SAFETY: frees `ka`.
                unsafe {
                    sift_scube_free(ka);
                    pfree(ka.cast::<c_void>());
                }
                crate::try_status!(st);
            }
            if !km.is_null() {
                // SAFETY: merges and frees `km`.
                let st = unsafe { sift_rs_f2a_smonth_merge(months, shape, km, ptr::null(), err) };
                // SAFETY: frees `km`.
                unsafe {
                    sift_smonth_free(km);
                    pfree(km.cast::<c_void>());
                }
                crate::try_status!(st);
            }
            if !kd.is_null() {
                let mut dst_st = SiftStatus::Ok;
                if !days.is_null() {
                    // SAFETY: merges `kd`.
                    dst_st = unsafe { sift_rs_f2a_sday_merge(days, shape, kd, ptr::null(), err) };
                }
                // SAFETY: frees `kd`.
                unsafe {
                    sift_sday_free(kd);
                    pfree(kd.cast::<c_void>());
                }
                crate::try_status!(dst_st);
            }
            if !ke.is_null() {
                let mut est = SiftStatus::Ok;
                if (flags & SIFT_SMETA_DUAL_EXCL) != 0 && !excl.is_null() {
                    // SAFETY: merges `ke`.
                    est = unsafe { merge_excl_into(excl, &*ke, shape, err) };
                }
                // SAFETY: frees `ke`.
                unsafe {
                    sift_scube_free(&mut (*ke).all);
                    sift_smonth_free(&mut (*ke).months);
                    sift_sday_free(&mut (*ke).days);
                    pfree(ke.cast::<c_void>());
                }
                crate::try_status!(est);
            }
            continue;
        }

        let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut ok = false;
        // SAFETY: reads L2 all cube.
        crate::try_status!(unsafe {
            sift_f2a_scope_key_cube(
                m.cast::<c_void>(),
                sr.root,
                SIFT_SCOPE_NO_MONTH,
                c.as_mut_ptr(),
                &mut ok,
                err,
            )
        });
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope join L2 merge: damaged L2 all cube",
            );
        }
        // SAFETY: merges and frees `c`.
        let st = unsafe { scube_merge_inner(all, c.as_ptr(), ptr::null(), err) };
        // SAFETY: frees `c`.
        unsafe { sift_scube_free(c.as_mut_ptr()) };
        crate::try_status!(st);

        if rr.nmonths > 0 {
            // SAFETY: reads L2 month directory offset.
            let dir_off = unsafe { sift_f2a_l2_month_dir_off(sr.root) };
            let cbase = if (rr.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 {
                ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off)
            } else {
                0
            };
            for j in 0..u32::from(rr.nmonths) {
                // SAFETY: reads month cell.
                let cell: SiftScopeMonthCellC =
                    match unsafe { crate::f2a_cube_ffi::read_pod_at(&mr.l2, dir_off, j, err) } {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                let moff = cbase + u64::from(cell.cube_off);
                let mlen = u64::from(cell.cube_len);
                if moff > mr.l2.len || mlen > mr.l2.len - moff {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope join L2 merge: L2 month cube outside section",
                    );
                }
                // SAFETY: reads month cube.
                let mut mc = match unsafe {
                    crate::f2a_cube_ffi::cube::ops::read_cube_checked(
                        m.cast::<c_void>(),
                        ptr::from_ref(&mr.l2).cast::<c_void>(),
                        moff,
                        cell.cube_len,
                        need_all_mask(),
                        "scope join L2 merge: damaged L2 month cube",
                        err,
                    )
                } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                // SAFETY: merges and frees month cube.
                let st = unsafe {
                    let st = sift_rs_f2a_smonth_merge_cube(
                        months,
                        shape,
                        cell.month_id,
                        &mc,
                        ptr::null(),
                        err,
                    );
                    sift_scube_free(&mut mc);
                    st
                };
                crate::try_status!(st);
            }
        }

        let ord = if sr.root_ord != u32::MAX {
            sr.root_ord
        } else {
            let mut o = u32::MAX;
            // SAFETY: resolves root ordinal.
            crate::try_status!(unsafe { sift_rs_f2a_scope_root_ordinal(m, sr.root, &mut o, err) });
            o
        };
        if !days.is_null() && mr.dayblocks.len > 0 && ord != u32::MAX {
            // SAFETY: unpacks dayblocks.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_dayblocks_unpack_key(m, ord, days, err)
            });
        }
        if (flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 && ord != u32::MAX {
            // SAFETY: merges excl cubes.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_excl_merge_key(m, ord, shape, excl, err)
            });
        }
    }
    SiftStatus::Ok
}
