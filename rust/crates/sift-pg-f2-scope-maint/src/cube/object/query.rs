use super::*;
pub unsafe fn sift_rs_f2a_scope_node_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_scope_node_cube_needs(SiftF2aScopeNodeCubeNeedsArgs {
            meta: m,
            n,
            month,
            distinct: true,
            dim_bins: true,
            out,
            ok_out,
            err,
        })
    }
}
pub unsafe fn sift_rs_f2a_scope_slice_cube_needs_stored(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mr = &*m;
        if slice_id >= mr.hdr.nl0_slices {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let mut scratch = SiftScopeL0SliceEntryC::default();
        let slice = match slice_at(mr, slice_id, &mut scratch, err) {
            Ok(p) => &*p,
            Err(st) => return st,
        };
        let mut off = 0u64;
        crate::try_status!(sift_rs_f2a_scope_l0_cube_off(
            m, slice_id, slice, &mut off, err
        ));
        sift_rs_f2a_scube_read_needs(SiftRsF2aScubeReadNeedsArgs {
            s: ptr::from_ref(&mr.l0),
            off,
            len: slice.cube_len,
            distinct,
            dim_bins,
            a: out,
            ok_out,
            err,
        })
    }
}
pub unsafe fn sift_rs_f2a_scope_slice_cube(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2a_scope_slice_cube_needs(m, slice_id, true, true, out, ok_out, err) }
}
unsafe fn find_overlay_ord(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: &mut SiftErrBuf,
) -> Result<Option<u32>, SiftStatus> {
    unsafe {
        if mr.delta_overlay.is_null() {
            return Ok(None);
        }
        let mut br = SiftScopeL2RootC::default();
        let base_r = &*root_at(mr, key_ord, &mut br, err)?;
        let mut dord = u32::MAX;
        let mut ov = ptr::null();
        crate::check_status(sift_rs_f2a_scope_l2_find_ord(
            &*mr.delta_overlay,
            base_r.scope_key,
            ptr::null_mut(),
            &mut dord,
            &mut ov,
            err,
        ))?;
        Ok((!ov.is_null()).then_some(dord))
    }
}
unsafe fn key_is_part_local(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut part_local = false;
    let st = unsafe { sift_f2a_v3_key_is_part_local(m, key_ord, &mut part_local, err) };
    if st.is_ok() { Ok(part_local) } else { Err(st) }
}
unsafe fn footer_count_off(
    sec: &SiftScopeSectionC,
    rec_sz: u64,
    err: &mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
    if unsafe { footer_read(sec, &mut cnt, &mut pool, rec_sz, &mut off, None, err)? } {
        Ok(Some((cnt, off)))
    } else {
        Ok(None)
    }
}
unsafe fn with_dayblock_view(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    err: *mut SiftErrBuf,
    run: impl FnOnce(*const c_char, &mut bool) -> SiftStatus,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !bytes_fit(&*sec, off, u64::from(len)) {
            return Ok(false);
        }
        let (owned, bytes) = crate::f2::cube::bytes_view(sec, off, u64::from(len), err)?;
        let mut ok = false;
        let st = run(bytes, &mut ok);
        pfree(owned);
        st.into_result()?;
        Ok(ok)
    }
}
enum KeyDispatch {
    Overlay(u32),
    PartLocal,
    Stored,
}
unsafe fn classify_key_read(
    m: *const SiftScopeMetaC,
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: &mut SiftErrBuf,
) -> Result<KeyDispatch, SiftStatus> {
    unsafe {
        if let Some(dord) = find_overlay_ord(mr, key_ord, err)? {
            return Ok(KeyDispatch::Overlay(dord));
        }
        if key_is_part_local(m, key_ord, err)? {
            return Ok(KeyDispatch::PartLocal);
        }
        Ok(KeyDispatch::Stored)
    }
}
unsafe fn dispatch_key_read(
    m: *const SiftScopeMetaC,
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
    on_overlay: impl FnOnce(*const SiftScopeMetaC, u32) -> SiftStatus,
    on_part_local: impl FnOnce() -> SiftStatus,
) -> Option<SiftStatus> {
    match unsafe { classify_key_read(m, mr, key_ord, &mut *err) } {
        Ok(KeyDispatch::Overlay(dord)) => Some(on_overlay(mr.delta_overlay, dord)),
        Ok(KeyDispatch::PartLocal) => Some(on_part_local()),
        Ok(KeyDispatch::Stored) => None,
        Err(st) => Some(st),
    }
}
unsafe fn footer_nonempty_or_false<T>(
    sec: &SiftScopeSectionC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    unsafe {
        if sec.len == 0 {
            *ok_out = false;
            return Ok(None);
        }
        match footer_count_off(sec, size_of::<T>() as u64, err)? {
            Some((cnt, off)) if cnt > 0 => Ok(Some((cnt, off))),
            _ => {
                *ok_out = false;
                Ok(None)
            }
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_key_year_cube_mask_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mr = &*m;
        if let Some(st) = dispatch_key_read(
            m,
            mr,
            key_ord,
            err,
            |ov, dord| {
                sift_rs_f2a_scope_key_year_cube_mask_stored(ov, dord, year, need, out, ok_out, err)
            },
            || sift_f2a_v3_key_year_cube(m, key_ord, year, need.distinct, out, ok_out, &mut *err),
        ) {
            return st;
        }
        if mr.l2.len > 0 {
            let mut scratch = SiftScopeL2RootC::default();
            let r = match root_at(mr, key_ord, &mut scratch, err) {
                Ok(p) => &*p,
                Err(st) => return st,
            };
            if r.nmonths == 1 {
                let mut cell = SiftScopeMonthCellC::default();
                let mdoff = sift_f2a_l2_month_dir_off(&*r);
                crate::try_status!(crate::f2::cube::read_pod_into(
                    ptr::from_ref(&mr.l2),
                    mdoff,
                    &mut cell,
                    err
                ));
                if sift_scope_year_of(cell.month_id) != year {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                return sift_f2a_scope_key_cube_mask(m, r, cell.month_id, need, out, ok_out, err);
            }
        }
        let (cnt, off) =
            match footer_nonempty_or_false::<SiftScopeYearCellC>(&mr.l2_year, ok_out, &mut *err) {
                Ok(Some(v)) => v,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
        let (mut lo, mut hi) = (0u32, cnt);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut cell = SiftScopeYearCellC::default();
            crate::try_status!(crate::f2::cube::read_pod_into(
                ptr::from_ref(&mr.l2_year),
                off + u64::from(mid) * (size_of::<SiftScopeYearCellC>() as u64),
                &mut cell,
                err,
            ));
            if cell.key_ord == key_ord && cell.year == year {
                return sift_rs_f2a_scube_read_ext(SiftRsF2aScubeReadExtArgs {
                    m,
                    s: ptr::from_ref(&mr.l2_year),
                    off: cell.cube_off,
                    len: cell.cube_len,
                    need,
                    a: out,
                    ok_out,
                    err,
                });
            }
            if cell.key_ord < key_ord || (cell.key_ord == key_ord && cell.year < year) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *ok_out = false;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_key_year_cube(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_scope_key_year_cube_mask(
            m,
            key_ord,
            year,
            legacy_need(distinct, true),
            out,
            ok_out,
            err,
        )
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeDayblocksRangeReadArgs<'a0> {
    pub sec: *const SiftScopeSectionC,
    pub entries_off: u64,
    pub cnt: u32,
    pub key_ord: u32,
    pub lo_day: i32,
    pub hi_day: i32,
    pub out: *mut SiftScopeCubeAccC,
    pub any: *mut bool,
    pub per_day: bool,
    pub ok_out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_dayblocks_range_read(
    SiftRsF2aScopeDayblocksRangeReadArgs {
        sec,
        entries_off,
        cnt,
        key_ord,
        lo_day,
        hi_day,
        out,
        any,
        per_day,
        ok_out,
        err,
    }: SiftRsF2aScopeDayblocksRangeReadArgs<'_>,
) -> SiftStatus {
    unsafe {
        let lo_mo = scope_month_of(sift_scope_day_start(lo_day));
        let hi_mo = scope_month_of(sift_scope_day_start(hi_day));
        let esz = size_of::<SiftScopeDayBlockEntryC>() as u64;
        let read_entry = |idx: u32| -> Result<SiftScopeDayBlockEntryC, SiftStatus> {
            crate::f2::cube::read_pod(sec, entries_off + u64::from(idx) * esz, err)
        };
        let (mut lo, mut hi) = (0u32, cnt);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let e = sift_pg_base::try_status!(value, read_entry(mid));
            if e.key_ord < key_ord || (e.key_ord == key_ord && e.month_id < lo_mo) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            let prev = sift_pg_base::try_status!(value, read_entry(lo - 1));
            if prev.key_ord == key_ord && (prev.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
                lo -= 1;
            }
        }
        for i in lo..cnt {
            let e = sift_pg_base::try_status!(value, read_entry(i));
            if e.key_ord != key_ord || e.month_id > hi_mo {
                break;
            }
            if (e.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
                let last_mo = i64::from(e.month_id) + i64::from(e.day_mask);
                if i64::from(lo_mo) > last_mo {
                    continue;
                }
                match with_dayblock_view(sec, e.off, e.len, err, |bytes, ok| {
                    sift_rs_f2a_dayblock_sparse_key_walk(SiftRsF2aDayblockSparseKeyWalkArgs {
                        bytes,
                        entry: &e,
                        lo_day,
                        hi_day,
                        out,
                        any,
                        per_day,
                        dst: ptr::null_mut(),
                        ok_out: ok,
                        err: &mut *err,
                    })
                }) {
                    Ok(true) => continue,
                    Ok(false) => {
                        *ok_out = false;
                        return SiftStatus::Ok;
                    }
                    Err(st) => return st,
                }
            }
            let mstart_day = sift_scope_day_of(sift_scope_month_start(e.month_id));
            let d0 = (lo_day - mstart_day).max(0);
            let d1 = (hi_day - mstart_day).min(30);
            let mut want_mask = 0u32;
            for d in d0..=d1 {
                want_mask |= 1u32 << (d as u32);
            }
            if (e.day_mask & want_mask) == 0 {
                continue;
            }
            match with_dayblock_view(sec, e.off, e.len, err, |bytes, ok| {
                if per_day {
                    sift_rs_f2a_dayblock_unpack_days(SiftRsF2aDayblockUnpackDaysArgs {
                        bytes,
                        entry: &e,
                        want_mask,
                        shift: mstart_day - lo_day,
                        day: out,
                        has: any,
                        ok_out: ok,
                        err: &mut *err,
                    })
                } else {
                    sift_rs_f2a_dayblock_unpack_mask(bytes, &e, want_mask, out, any, ok, &mut *err)
                }
            }) {
                Ok(true) => {}
                Ok(false) => {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mr = &*m;
        if let Some(st) = dispatch_key_read(
            m,
            mr,
            key_ord,
            err,
            |ov, dord| {
                sift_rs_f2a_scope_key_dayrange_cube_stored(
                    ov, dord, lo_day, hi_day, out, ok_out, err,
                )
            },
            || sift_f2a_v3_key_dayrange_cube(m, key_ord, lo_day, hi_day, out, ok_out, &mut *err),
        ) {
            return st;
        }
        if lo_day > hi_day {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (cnt, off) = match footer_nonempty_or_false::<SiftScopeDayBlockEntryC>(
            &mr.dayblocks,
            ok_out,
            &mut *err,
        ) {
            Ok(Some(v)) => v,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        let (mut any, mut ok) = (false, false);
        crate::try_status!(sift_rs_f2a_scope_dayblocks_range_read(
            SiftRsF2aScopeDayblocksRangeReadArgs {
                sec: &mr.dayblocks,
                entries_off: off,
                cnt,
                key_ord,
                lo_day,
                hi_day,
                out,
                any: &mut any,
                per_day: false,
                ok_out: &mut ok,
                err
            }
        ));
        *ok_out = ok && any;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeKeyDaysCubesStoredArgs<'a0, 'a1> {
    pub m: *const SiftScopeMetaC,
    pub key_ord: u32,
    pub lo_day: i32,
    pub hi_day: i32,
    pub day: *mut SiftScopeCubeAccC,
    pub has: *mut bool,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_key_days_cubes_stored(
    SiftRsF2aScopeKeyDaysCubesStoredArgs {
        m,
        key_ord,
        lo_day,
        hi_day,
        day,
        has,
        ok_out,
        err,
    }: SiftRsF2aScopeKeyDaysCubesStoredArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mr = &*m;
        match classify_key_read(m, mr, key_ord, err) {
            Ok(KeyDispatch::Overlay(dord)) => {
                return sift_rs_f2a_scope_key_days_cubes_stored(
                    SiftRsF2aScopeKeyDaysCubesStoredArgs {
                        m: mr.delta_overlay,
                        key_ord: dord,
                        lo_day,
                        hi_day,
                        day,
                        has,
                        ok_out,
                        err,
                    },
                );
            }
            Ok(KeyDispatch::PartLocal) => {
                return sift_f2a_v3_key_days_cubes(SiftF2aV3KeyDaysCubesArgs {
                    meta: m,
                    key_ord,
                    lo_day,
                    hi_day,
                    day,
                    has,
                    ok_out,
                    err,
                });
            }
            Ok(KeyDispatch::Stored) => {}
            Err(st) => return st,
        }
        if lo_day > hi_day || mr.dayblocks.len == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let (cnt, off) = match footer_count_off(
            &mr.dayblocks,
            size_of::<SiftScopeDayBlockEntryC>() as u64,
            err,
        ) {
            Ok(Some(v)) => v,
            Ok(None) => {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        };
        if cnt == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        sift_rs_f2a_scope_dayblocks_range_read(SiftRsF2aScopeDayblocksRangeReadArgs {
            sec: &mr.dayblocks,
            entries_off: off,
            cnt,
            key_ord,
            lo_day,
            hi_day,
            out: day,
            any: has,
            per_day: true,
            ok_out,
            err,
        })
    }
}
