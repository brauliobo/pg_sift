use super::*;
use core::cell::RefCell;
use sift_f2_cube::sec_hdr_cache::{SecHdrCache, SecHdrKey};

sift_pg_base::pg_backend_local! {
    static SEC_FOOTER_CACHE: RefCell<SecHdrCache<(u32, u64)>> =
        const { RefCell::new(SecHdrCache::new()) };
}
pub unsafe fn sift_rs_f2a_scope_node_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2a_scope_node_cube_needs(m, n, month, true, true, out, ok_out) }
}
pub unsafe fn sift_rs_f2a_scope_slice_cube_needs_stored(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = &*m;
        if slice_id >= mr.hdr.nl0_slices {
            *ok_out = false;
            return Ok(());
        }
        let mut scratch = SiftScopeL0SliceEntryC::default();
        let slice = match slice_at(mr, slice_id, &mut scratch) {
            Ok(p) => &*p,
            Err(e) => return Err(e),
        };
        let mut off = 0u64;
        sift_rs_f2a_scope_l0_cube_off(m, slice_id, slice, &mut off)?;
        sift_rs_f2a_scube_read_needs(
            ptr::from_ref(&mr.l0),
            off,
            slice.cube_len,
            distinct,
            dim_bins,
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_slice_cube(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2a_scope_slice_cube_needs(m, slice_id, true, true, out, ok_out) }
}
enum KeyDispatch {
    Overlay(u32),
    PartLocal(SiftScopeL2RootC),
    Stored(Option<SiftScopeL2RootC>),
}
unsafe fn classify_key_read(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    prefetched_root: Option<&SiftScopeL2RootC>,
    err: &mut SiftErrBuf,
) -> Result<KeyDispatch, SiftStatus> {
    unsafe {
        let has_overlay = !mr.delta_overlay.is_null();
        let check_v3 = is_native_v3(mr) && key_ord < mr.hdr.nkeys;
        if !has_overlay && !check_v3 {
            return Ok(KeyDispatch::Stored(prefetched_root.copied()));
        }
        let r = match prefetched_root {
            Some(r) => *r,
            None => {
                let mut scratch = SiftScopeL2RootC::default();
                *root_at(mr, key_ord, &mut scratch).map_err(|e| crate::status_of(err, Err(e)))?
            }
        };
        if has_overlay {
            let mut dord = u32::MAX;
            let mut ov = ptr::null();
            crate::check_status(crate::status_of(
                err,
                sift_rs_f2a_scope_l2_find_ord(
                    &*mr.delta_overlay,
                    r.scope_key,
                    ptr::null_mut(),
                    &mut dord,
                    &mut ov,
                ),
            ))?;
            if !ov.is_null() {
                return Ok(KeyDispatch::Overlay(dord));
            }
        }
        if check_v3 && (r.flags & SIFT_L2_PART_LOCAL) != 0 {
            return Ok(KeyDispatch::PartLocal(r));
        }
        Ok(KeyDispatch::Stored(Some(r)))
    }
}
#[inline]
unsafe fn dispatch_key_read<O>(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    prefetched_root: Option<&SiftScopeL2RootC>,
    ok_out: O,
    err: &mut SiftErrBuf,
    on_overlay: impl FnOnce(*const SiftScopeMetaC, u32, O) -> Result<(), sift_host::SiftError>,
    on_part_local: impl FnOnce(&SiftScopeL2RootC, O) -> Result<(), sift_host::SiftError>,
    on_stored: impl FnOnce(Option<SiftScopeL2RootC>, O, &mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    match unsafe { classify_key_read(mr, key_ord, prefetched_root, err) } {
        Ok(KeyDispatch::Overlay(dord)) => {
            crate::status_of(err, on_overlay(mr.delta_overlay, dord, ok_out))
        }
        Ok(KeyDispatch::PartLocal(r)) => crate::status_of(err, on_part_local(&r, ok_out)),
        Ok(KeyDispatch::Stored(r_opt)) => on_stored(r_opt, ok_out, err),
        Err(st) => st,
    }
}
unsafe fn footer_count_off(
    sec: &SiftScopeSectionC,
    meta_epoch: u64,
    rec_sz: u64,
    err: &mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    let key = SecHdrKey::new(
        sec.p.addr(),
        sec.arg.addr(),
        sec.off,
        sec.len,
        meta_epoch,
        rec_sz,
    );
    if let Some(hit) = SEC_FOOTER_CACHE.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.get(key)))
    {
        return Ok(Some(hit));
    }
    let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
    if unsafe {
        footer_read(sec, &mut cnt, &mut pool, rec_sz, &mut off, None)
            .map_err(|e| crate::status_of(err, Err(e)))?
    } {
        let val = (cnt, off);
        SEC_FOOTER_CACHE.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                g.insert(key, val);
            }
        });
        Ok(Some(val))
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
        let (owned, bytes) = crate::f2::cube::bytes_view(sec, off, u64::from(len))
            .map_err(|e| crate::status_of(err, Err(e)))?;
        let mut ok = false;
        let st = run(bytes, &mut ok);
        pfree(owned);
        st.into_result()?;
        Ok(ok)
    }
}
unsafe fn footer_nonempty_or_false<T>(
    sec: &SiftScopeSectionC,
    meta_epoch: u64,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    unsafe {
        if sec.len == 0 {
            *ok_out = false;
            return Ok(None);
        }
        match footer_count_off(sec, meta_epoch, size_of::<T>() as u64, err)? {
            Some((cnt, off)) if cnt > 0 => Ok(Some((cnt, off))),
            _ => {
                *ok_out = false;
                Ok(None)
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_key_year_cube_mask_with_root(
    m: *const SiftScopeMetaC,
    prefetched_root: *const SiftScopeL2RootC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mr = &*m;
        let pre = prefetched_root.as_ref();
        let cached_root = match classify_key_read(mr, key_ord, pre, &mut *err) {
            Ok(KeyDispatch::Overlay(dord)) => {
                return crate::status_of(
                    err,
                    sift_rs_f2a_scope_key_year_cube_mask_stored(
                        mr.delta_overlay,
                        dord,
                        year,
                        need,
                        out,
                        ok_out,
                    ),
                );
            }
            Ok(KeyDispatch::PartLocal(_)) => {
                return crate::status_of(
                    err,
                    sift_f2a_v3_key_year_cube(m, key_ord, year, need.distinct, out, ok_out),
                );
            }
            Ok(KeyDispatch::Stored(r_opt)) => r_opt,
            Err(st) => return st,
        };
        if mr.l2.len > 0 {
            let mut scratch = SiftScopeL2RootC::default();
            let r = match cached_root {
                Some(ref r) => r,
                None => match root_at(mr, key_ord, &mut scratch)
                    .map_err(|e| crate::status_of(err, Err(e)))
                {
                    Ok(p) => &*p,
                    Err(st) => return st,
                },
            };
            if r.nmonths == 1 {
                let mut cell = SiftScopeMonthCellC::default();
                let mdoff = sift_f2a_l2_month_dir_off(&*r);
                crate::try_status!(crate::status_of(
                    err,
                    crate::f2::cube::read_pod_into(ptr::from_ref(&mr.l2), mdoff, &mut cell)
                ));
                if sift_scope_year_of(cell.month_id) != year {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                return crate::status_of(
                    err,
                    sift_f2a_scope_key_cube_mask(m, r, cell.month_id, need, out, ok_out),
                );
            }
        }
        let (cnt, off) = match footer_nonempty_or_false::<SiftScopeYearCellC>(
            &mr.l2_year,
            mr.hdr.meta_epoch,
            ok_out,
            &mut *err,
        ) {
                Ok(Some(v)) => v,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
        let (mut lo, mut hi) = (0u32, cnt);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut cell = SiftScopeYearCellC::default();
            crate::try_status!(crate::status_of(
                err,
                crate::f2::cube::read_pod_into(
                    ptr::from_ref(&mr.l2_year),
                    off + u64::from(mid) * (size_of::<SiftScopeYearCellC>() as u64),
                    &mut cell
                )
            ));
            if cell.key_ord == key_ord && cell.year == year {
                return crate::status_of(
                    err,
                    sift_rs_f2a_scube_read_ext(
                        m,
                        ptr::from_ref(&mr.l2_year),
                        cell.cube_off,
                        cell.cube_len,
                        need,
                        out,
                        ok_out,
                    ),
                );
            }
            if cell.key_ord < key_ord || (cell.key_ord == key_ord && cell.year < year) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *ok_out = false;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_key_year_cube_mask_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_key_year_cube_mask_with_root(
            m,
            ptr::null(),
            key_ord,
            year,
            need,
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_key_year_cube(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_scope_key_year_cube_mask(
            m,
            key_ord,
            year,
            legacy_need(distinct, true),
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_dayblocks_range_read(
    sec: *const SiftScopeSectionC,
    entries_off: u64,
    cnt: u32,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let lo_mo = scope_month_of(sift_scope_day_start(lo_day));
        let hi_mo = scope_month_of(sift_scope_day_start(hi_day));
        let esz = size_of::<SiftScopeDayBlockEntryC>() as u64;
        let read_entry = |idx: u32| -> Result<SiftScopeDayBlockEntryC, SiftStatus> {
            crate::f2::cube::read_pod(sec, entries_off + u64::from(idx) * esz)
                .map_err(|e| crate::status_of(err, Err(e)))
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
                    crate::status_of(
                        &mut *err,
                        sift_rs_f2a_dayblock_sparse_key_walk(
                            bytes,
                            &e,
                            lo_day,
                            hi_day,
                            out,
                            any,
                            per_day,
                            ptr::null_mut(),
                            ok,
                        ),
                    )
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
                    crate::status_of(
                        &mut *err,
                        sift_rs_f2a_dayblock_unpack_days(
                            bytes,
                            &e,
                            want_mask,
                            mstart_day - lo_day,
                            out,
                            any,
                            ok,
                        ),
                    )
                } else {
                    crate::status_of(
                        &mut *err,
                        sift_rs_f2a_dayblock_unpack_mask(bytes, &e, want_mask, out, any, ok),
                    )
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
    })
}
pub(crate) unsafe fn sift_rs_f2a_scope_key_dayrange_cube_mask_with_root(
    m: *const SiftScopeMetaC,
    prefetched_root: *const SiftScopeL2RootC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mr = &*m;
        dispatch_key_read(
            mr,
            key_ord,
            prefetched_root.as_ref(),
            ok_out,
            &mut *err,
            |ov, dord, ok_out| {
                sift_rs_f2a_scope_key_dayrange_cube_mask_stored(
                    ov, dord, lo_day, hi_day, need, out, ok_out,
                )
            },
            |r, ok_out| {
                crate::f2::cube::native_v3_read::sift_rs_f2a_v3_dayrange_cube_with_root(
                    m,
                    r,
                    false,
                    lo_day,
                    hi_day,
                    crate::f2::cube::extrema::mm_or(need.meas_mask, need.map_mask),
                    out,
                    ok_out,
                )
            },
            |_, ok_out, err| {
                if lo_day > hi_day {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                let (cnt, off) = match footer_nonempty_or_false::<SiftScopeDayBlockEntryC>(
                    &mr.dayblocks,
                    mr.hdr.meta_epoch,
                    ok_out,
                    err,
                ) {
                    Ok(Some(v)) => v,
                    Ok(None) => return SiftStatus::Ok,
                    Err(st) => return st,
                };
                let (mut any, mut ok) = (false, false);
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scope_dayblocks_range_read(
                        &mr.dayblocks,
                        off,
                        cnt,
                        key_ord,
                        lo_day,
                        hi_day,
                        out,
                        &mut any,
                        false,
                        &mut ok
                    )
                ));
                *ok_out = ok && any;
                SiftStatus::Ok
            },
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_key_dayrange_cube_mask_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_key_dayrange_cube_mask_with_root(
            m,
            ptr::null(),
            key_ord,
            lo_day,
            hi_day,
            need,
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_key_dayrange_cube_mask_stored(
            m,
            key_ord,
            lo_day,
            hi_day,
            need_all(),
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_key_days_cubes_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mr = &*m;
        dispatch_key_read(
            mr,
            key_ord,
            None,
            ok_out,
            err,
            |ov, dord, ok_out| {
                sift_rs_f2a_scope_key_days_cubes_stored(ov, dord, lo_day, hi_day, day, has, ok_out)
            },
            |r, ok_out| {
                crate::f2::cube::native_v3_read::sift_rs_f2a_v3_days_cubes_with_root(
                    m, r, false, lo_day, hi_day, day, has, ok_out,
                )
            },
            |_, ok_out, err| {
                if lo_day > hi_day || mr.dayblocks.len == 0 {
                    *ok_out = true;
                    return SiftStatus::Ok;
                }
                let (cnt, off) = match footer_count_off(
                    &mr.dayblocks,
                    mr.hdr.meta_epoch,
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
                crate::status_of(
                    err,
                    sift_rs_f2a_scope_dayblocks_range_read(
                        &mr.dayblocks,
                        off,
                        cnt,
                        key_ord,
                        lo_day,
                        hi_day,
                        day,
                        has,
                        true,
                        ok_out,
                    ),
                )
            },
        )
    })
}
