use super::*;
use sift_host::SiftError;

unsafe fn merge_kept_src(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    sr: &SiftJoinSrcC,
    shape: SiftScopeShapeC,
) -> Result<(), SiftError> {
    unsafe {
        scube_merge_inner(all, sr.kept_cube, ptr::null())?;
        if !months.is_null() && !sr.kept_months.is_null() {
            sift_rs_f2a_smonth_merge(months, shape, sr.kept_months, ptr::null())?;
        }
        if !days.is_null() && !sr.kept_days.is_null() {
            sift_rs_f2a_sday_merge(days, shape, sr.kept_days, ptr::null())?;
        }
        if !excl.is_null() && !sr.kept_excl.is_null() {
            merge_excl_into(excl, &*sr.kept_excl, shape)?;
        }
        Ok(())
    }
}

unsafe fn dayblocks_unpack_sec(
    sec: &SiftScopeSectionC,
    entries_off: u64,
    cnt: u32,
    key_ord: u32,
    dst: *mut SiftScopeDayTableC,
) -> Result<(), SiftError> {
    unsafe {
        let lo = crate::f2::cube::lower_bound_u32(cnt, |mid| {
            let e: SiftScopeDayBlockEntryC = crate::f2::cube::read_pod_at(sec, entries_off, mid)?;
            Ok::<_, SiftError>(e.key_ord < key_ord)
        })?;
        for i in lo..cnt {
            let e: SiftScopeDayBlockEntryC = crate::f2::cube::read_pod_at(sec, entries_off, i)?;
            if e.key_ord != key_ord {
                break;
            }
            if e.off > sec.len || u64::from(e.len) > sec.len - e.off {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope dayblock: entry outside section",
                ));
            }
            let (owned, bytes) =
                crate::f2::cube::bytes_view(ptr::from_ref(sec), e.off, u64::from(e.len))?;
            let mut ok = false;
            let st = sift_rs_f2a_dayblock_unpack_to_table(bytes, &e, dst, &mut ok);
            pfree(owned);
            st?;
            if !ok {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope dayblock: damaged dayblock",
                ));
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_scope_dayblocks_unpack_key(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    dst: *mut SiftScopeDayTableC,
) -> Result<(), SiftError> {
    unsafe {
        let mr = &*m;
        if mr.dayblocks.len < 16 {
            return Ok(());
        }
        let mut f = [0u32; 2];
        let mut pool = 0u64;
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.dayblocks),
            mr.dayblocks.len - 16,
            8,
            f.as_mut_ptr().cast(),
        )?;
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.dayblocks),
            mr.dayblocks.len - 8,
            8,
            ptr::from_mut(&mut pool).cast(),
        )?;
        let esz = size_of::<SiftScopeDayBlockEntryC>() as u64;
        if f[0] == 0 || u64::from(f[0]) * esz + 16 > mr.dayblocks.len || pool > mr.dayblocks.len {
            return Ok(());
        }
        let off = mr.dayblocks.len - 16 - u64::from(f[0]) * esz;
        if off < pool {
            return Ok(());
        }
        dayblocks_unpack_sec(&mr.dayblocks, off, f[0], key_ord, dst)
    }
}

unsafe fn excl_ensure(
    dstp: *mut *mut SiftKeyExclC,
    shape: SiftScopeShapeC,
) -> Result<(), SiftError> {
    unsafe {
        if !(&*dstp).is_null() {
            return Ok(());
        }
        sift_f2a_phase_visit_join_coal(2);
        crate::f2::cube::ensure_key_excl(dstp, shape)
    }
}

pub unsafe fn sift_rs_f2a_scope_excl_merge_key(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    shape: SiftScopeShapeC,
    dstp: *mut *mut SiftKeyExclC,
) -> Result<(), SiftError> {
    unsafe {
        let mr = &*m;
        let ft_sz = size_of::<SiftScopeExclFooterC>() as u64;
        if mr.excl.len < ft_sz {
            return Ok(());
        }
        sift_f2a_phase_visit_join_coal(3);
        let ft: SiftScopeExclFooterC =
            crate::f2::cube::read_pod(ptr::from_ref(&mr.excl), mr.excl.len - ft_sz)?;
        if ft.nkeys == 0
            || ft.keys_off > mr.excl.len
            || ft.months_off > mr.excl.len
            || ft.dayblocks_off > mr.excl.len
        {
            return Ok(());
        }
        let lo = crate::f2::cube::lower_bound_u32(ft.nkeys, |mid| {
            let ek: SiftScopeExclKeyC = crate::f2::cube::read_pod_at(&mr.excl, ft.keys_off, mid)?;
            Ok::<_, SiftError>(ek.key_ord < key_ord)
        })?;
        if lo >= ft.nkeys {
            return Ok(());
        }
        let ek: SiftScopeExclKeyC = crate::f2::cube::read_pod_at(&mr.excl, ft.keys_off, lo)?;
        if ek.key_ord != key_ord {
            return Ok(());
        }
        excl_ensure(dstp, shape)?;
        let dst = &mut **dstp;
        let read_excl_cube = |off: u64, len: u32, msg: &str| {
            crate::f2::cube::cube::ops::read_cube_checked(
                m,
                ptr::from_ref(&mr.excl),
                off,
                len,
                need_all_mask(),
                msg,
            )
        };
        let mut c = read_excl_cube(ek.all_off, ek.all_len, "scope excl merge: damaged all cube")?;
        let res = scube_merge_inner(&mut dst.all, &c, ptr::null());
        sift_scube_free(&mut c);
        res?;
        let mc_sz = size_of::<SiftScopeExclMonthCellC>() as u64;
        for i in 0..u32::from(ek.nmonths) {
            let mc: SiftScopeExclMonthCellC = crate::f2::cube::read_pod(
                ptr::from_ref(&mr.excl),
                ft.months_off + u64::from(ek.month_dir_off + i) * mc_sz,
            )?;
            let mut cm = read_excl_cube(
                mc.cube_off,
                mc.cube_len,
                "scope excl merge: damaged month cube",
            )?;
            let res = sift_rs_f2a_smonth_merge_cube(
                &mut dst.months,
                shape,
                mc.month_id,
                &cm,
                ptr::null(),
            );
            sift_scube_free(&mut cm);
            res?;
        }
        if ft.ndayblocks > 0 {
            return dayblocks_unpack_sec(
                &mr.excl,
                ft.dayblocks_off,
                ft.ndayblocks,
                key_ord,
                &mut dst.days,
            );
        }
        Ok(())
    }
}

unsafe fn merge_excl_into(
    dst: *mut *mut SiftKeyExclC,
    src: &SiftKeyExclC,
    shape: SiftScopeShapeC,
) -> Result<(), SiftError> {
    unsafe {
        excl_ensure(dst, shape)?;
        let d = &mut **dst;
        scube_merge_inner(&mut d.all, &src.all, ptr::null())?;
        sift_rs_f2a_smonth_merge(&mut d.months, shape, &src.months, ptr::null())?;
        sift_rs_f2a_sday_merge(&mut d.days, shape, &src.days, ptr::null())
    }
}

pub(crate) unsafe fn sift_rs_f2a_join_merge_l2_sources(
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    src: *const SiftJoinSrcC,
    nsrc: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_join_coal(4);
        let (mut shape, mut flags) = (SiftScopeShapeC::default(), 0u32);
        sift_f2a_spec_join_info(spec, &mut shape, &mut flags);
        let src_s = sift_pg_base::guard::opt_slice(src, nsrc as usize);
        for s in 0..(nsrc as usize) {
            let sr = &src_s[s];
            if sr.root.is_null() {
                continue;
            }
            let (m, mr, rr) = (sr.meta, &*sr.meta, &*sr.root);
            if !sr.kept_cube.is_null() {
                merge_kept_src(all, months, days, excl, sr, shape)?;
                continue;
            }
            if !sr.dirty_node.is_null() {
                let mut ndirty = 0u32;
                for i in 0..(rr.l1_count as usize) {
                    if sift_pg_base::guard::opt_slice(sr.dirty_node, (rr.l1_count) as usize)[i] {
                        ndirty += 1;
                    }
                }
                if ndirty > 0 {
                    if ndirty != rr.l1_count {
                        return Err(crate::err_of(
                            SiftStatus::ErrInvariant,
                            "scope join L2 merge: partial dirty nodes under L1_MEAS_ONLY",
                        ));
                    }
                    continue;
                }
            }
            if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
                let ord = crate::f2::cube::resolve_root_ord(m, sr.root, sr.root_ord)?;
                if ord == u32::MAX {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        "scope join L2 merge: damaged native v3 partition cubes",
                    ));
                }
                let tables = load_cold_opts(m, sr.root, ord, &[], shape, !days.is_null())?
                    .ok_or_else(|| {
                        crate::err_of(
                            SiftStatus::ErrInvariant,
                            "scope join L2 merge: damaged native v3 partition cubes",
                        )
                    })?;
                if !tables.all.is_null() {
                    scube_merge_inner(all, tables.all, ptr::null())?;
                }
                if !tables.months.is_null() {
                    sift_rs_f2a_smonth_merge(months, shape, tables.months, ptr::null())?;
                }
                if !tables.days.is_null() && !days.is_null() {
                    sift_rs_f2a_sday_merge(days, shape, tables.days, ptr::null())?;
                }
                if !tables.excl.is_null() && (flags & SIFT_SMETA_DUAL_EXCL) != 0 && !excl.is_null()
                {
                    merge_excl_into(excl, &*tables.excl, shape)?;
                }
                continue;
            }
            let mut c = SiftScopeCubeAccC::default();
            let mut ok = false;
            sift_f2a_scope_key_cube(m, sr.root, SIFT_SCOPE_NO_MONTH, &raw mut c, &mut ok)?;
            if !ok {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope join L2 merge: damaged L2 all cube",
                ));
            }
            let res = scube_merge_inner(all, &raw const c, ptr::null());
            sift_scube_free(&mut c);
            res?;
            if rr.nmonths > 0 {
                let dir_off = sift_f2a_l2_month_dir_off(&*sr.root);
                let cbase = if (rr.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 {
                    ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off)
                } else {
                    0
                };
                for j in 0..u32::from(rr.nmonths) {
                    let cell: SiftScopeMonthCellC =
                        crate::f2::cube::read_pod_at(&mr.l2, dir_off, j)?;
                    let moff = cbase + u64::from(cell.cube_off);
                    let mlen = u64::from(cell.cube_len);
                    if moff > mr.l2.len || mlen > mr.l2.len - moff {
                        return Err(crate::err_of(
                            SiftStatus::ErrInvariant,
                            "scope join L2 merge: L2 month cube outside section",
                        ));
                    }
                    let mut mc = crate::f2::cube::cube::ops::read_cube_checked(
                        m,
                        ptr::from_ref(&mr.l2),
                        moff,
                        cell.cube_len,
                        need_all_mask(),
                        "scope join L2 merge: damaged L2 month cube",
                    )?;
                    let res = sift_rs_f2a_smonth_merge_cube(
                        months,
                        shape,
                        cell.month_id,
                        &mc,
                        ptr::null(),
                    );
                    sift_scube_free(&mut mc);
                    res?;
                }
            }
            let ord = if sr.root_ord != u32::MAX {
                sr.root_ord
            } else {
                let mut o = u32::MAX;
                sift_rs_f2a_scope_root_ordinal(&*m, sr.root, &mut o)?;
                o
            };
            if !days.is_null() && mr.dayblocks.len > 0 && ord != u32::MAX {
                sift_rs_f2a_scope_dayblocks_unpack_key(m, ord, days)?;
            }
            if (flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 && ord != u32::MAX {
                sift_rs_f2a_scope_excl_merge_key(m, ord, shape, excl)?;
            }
        }
        Ok(())
    }
}
