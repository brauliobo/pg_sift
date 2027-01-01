use super::*;
use crate::cube::abi::Section;
use core::cell::Cell;
use sift_host::SiftError;
use sift_pg_f2_storage::host::SectionFooter;

pub unsafe fn sift_rs_f2a_scope_slice_cube_needs_stored(
    m: &SiftScopeMetaC,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mr = m;
        if slice_id >= mr.hdr.nl0_slices {
            *ok_out = false;
            return Ok(());
        }
        let slice = slice_at(mr, slice_id)?;
        let off = sift_rs_f2a_scope_l0_cube_off(m, slice_id, &slice)?;
        sift_rs_f2a_scube_read_needs(mr.l0.get(), off, slice.cube_len, distinct, dim_bins, out, ok_out)
    }
}

pub unsafe fn sift_rs_f2a_scope_slice_cube(
    m: &SiftScopeMetaC,
    slice_id: u32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_f2a_scope_slice_cube_needs(m, slice_id, true, true, out, ok_out) }
}

enum KeyDispatch {
    Overlay(u32),
    PartLocal(SiftScopeL2RootC),
    Stored(Option<SiftScopeL2RootC>),
}

fn classify_key_read(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    prefetched_root: Option<&SiftScopeL2RootC>,
) -> Result<KeyDispatch, SiftError> {
    let mv = MetaView::new(mr);
    let overlay = mv.delta_overlay();
    let check_v3 = mv.is_native_v3() && key_ord < mv.hdr().nkeys;
    if overlay.is_none() && !check_v3 {
        return Ok(KeyDispatch::Stored(prefetched_root.copied()));
    }
    let r = match prefetched_root {
        Some(r) => *r,
        None => root_at(mr, key_ord)?,
    };
    if let Some(ov_meta) = overlay
        && let Some((dord, _)) = sift_rs_f2a_scope_l2_find_ord(ov_meta, r.scope_key)?
    {
        return Ok(KeyDispatch::Overlay(dord));
    }
    if check_v3 && (r.flags & SIFT_L2_PART_LOCAL) != 0 {
        return Ok(KeyDispatch::PartLocal(r));
    }
    Ok(KeyDispatch::Stored(Some(r)))
}

#[inline]
fn dispatch_key_read<O>(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    prefetched_root: Option<&SiftScopeL2RootC>,
    ok_out: O,
    on_overlay: impl FnOnce(*const SiftScopeMetaC, u32, O) -> Result<(), SiftError>,
    on_part_local: impl FnOnce(&SiftScopeL2RootC, O) -> Result<(), SiftError>,
    on_stored: impl FnOnce(Option<SiftScopeL2RootC>, O) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    match classify_key_read(mr, key_ord, prefetched_root)? {
        KeyDispatch::Overlay(dord) => on_overlay(mr.delta_overlay, dord, ok_out),
        KeyDispatch::PartLocal(r) => on_part_local(&r, ok_out),
        KeyDispatch::Stored(r_opt) => on_stored(r_opt, ok_out),
    }
}

fn stored_footer<T>(sec: &SiftScopeSectionC, footer: &Cell<SectionFooter>) -> Result<Option<(u32, u64)>, SiftError> {
    if footer.get().is_read == 0 {
        let Some((count, off, _)) = footer_read(sec.get(), size_of::<T>() as u64)? else {
            return Ok(None);
        };
        footer.set(SectionFooter { count, is_read: 1, off });
    }
    Ok(Some((footer.get().count, footer.get().off)))
}

unsafe fn with_dayblock_view(
    sec: Section<'_>,
    off: u64,
    len: u32,
    run: impl FnOnce(*const c_char, &mut bool) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    if !sec.fits(off, u64::from(len)) {
        return Ok(false);
    }
    let bytes = sec.view(off, u64::from(len))?;
    let mut ok = false;
    let res = run(bytes.as_ptr().cast(), &mut ok);
    res?;
    Ok(ok)
}

pub(crate) unsafe fn sift_rs_f2a_scope_key_year_cube_mask_with_root(
    m: &SiftScopeMetaC,
    prefetched_root: *const SiftScopeL2RootC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mr = m;
        let pre = prefetched_root.as_ref();
        let cached_root = match classify_key_read(mr, key_ord, pre)? {
            KeyDispatch::Overlay(dord) => {
                return sift_rs_f2a_scope_key_year_cube_mask_stored(&*mr.delta_overlay, dord, year, need, out, ok_out);
            }
            KeyDispatch::PartLocal(_) => {
                return sift_f2a_v3_key_year_cube(m, key_ord, year, need.distinct, out, ok_out);
            }
            KeyDispatch::Stored(r_opt) => r_opt,
        };
        if !mr.l2.is_empty() {
            let r = match cached_root {
                Some(r) => r,
                None => root_at(mr, key_ord)?,
            };
            if r.nmonths == 1 {
                let cell: SiftScopeMonthCellC = mr.l2.get().read(sift_f2a_l2_month_dir_off(&r))?;
                if sift_scope_year_of(cell.month_id) != year {
                    *ok_out = false;
                    return Ok(());
                }
                return sift_f2a_scope_key_cube_mask(m, &r, cell.month_id, need, out, ok_out);
            }
        }
        let Some((cnt, off)) = stored_footer::<SiftScopeYearCellC>(&mr.l2_year, &mr.l2_year_footer)? else {
            *ok_out = false;
            return Ok(());
        };
        let lo = crate::f2::cube::lower_bound_u32(cnt, |mid| {
            let cell: SiftScopeYearCellC = mr.l2_year.get().read_nth(off, mid)?;
            Ok::<_, SiftError>((cell.key_ord, cell.year) < (key_ord, year))
        })?;
        if lo < cnt {
            let cell: SiftScopeYearCellC = mr.l2_year.get().read_nth(off, lo)?;
            if cell.key_ord == key_ord && cell.year == year {
                return sift_rs_f2a_scube_read_ext(
                    Some(m),
                    mr.l2_year.get(),
                    cell.cube_off,
                    cell.cube_len,
                    need,
                    out,
                    ok_out,
                );
            }
        }
        *ok_out = false;
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_scope_key_year_cube_mask_stored(
    m: &SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_f2a_scope_key_year_cube_mask_with_root(m, ptr::null(), key_ord, year, need, out, ok_out) }
}

pub unsafe fn sift_rs_f2a_scope_key_year_cube(
    m: &SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_f2a_scope_key_year_cube_mask(m, key_ord, year, legacy_need(distinct, true), out, ok_out) }
}

pub unsafe fn sift_rs_f2a_scope_dayblocks_range_read(
    sec: Section<'_>,
    entries_off: u64,
    cnt: u32,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let lo_mo = scope_month_of(sift_scope_day_start(lo_day));
        let hi_mo = scope_month_of(sift_scope_day_start(hi_day));
        let read_entry = |idx: u32| -> Result<SiftScopeDayBlockEntryC, SiftError> { sec.read_nth(entries_off, idx) };
        let mut lo = crate::f2::cube::lower_bound_u32(cnt, |mid| {
            let e = read_entry(mid)?;
            Ok::<_, SiftError>((e.key_ord, e.month_id) < (key_ord, lo_mo))
        })?;
        if lo > 0 {
            let prev = read_entry(lo - 1)?;
            if prev.key_ord == key_ord && (prev.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
                lo -= 1;
            }
        }
        for i in lo..cnt {
            let e = read_entry(i)?;
            if e.key_ord != key_ord || e.month_id > hi_mo {
                break;
            }
            if (e.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
                let last_mo = i64::from(e.month_id) + i64::from(e.day_mask);
                if i64::from(lo_mo) > last_mo {
                    continue;
                }
                if !with_dayblock_view(sec, e.off, e.len, |bytes, ok| {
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
                    )
                })? {
                    *ok_out = false;
                    return Ok(());
                }
                continue;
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
            if !with_dayblock_view(sec, e.off, e.len, |bytes, ok| {
                if per_day {
                    sift_rs_f2a_dayblock_unpack_days(bytes, &e, want_mask, mstart_day - lo_day, out, any, ok)
                } else {
                    sift_rs_f2a_dayblock_unpack_mask(bytes, &e, want_mask, out, any, ok)
                }
            })? {
                *ok_out = false;
                return Ok(());
            }
        }
        *ok_out = true;
        Ok(())
    }
}

pub(crate) unsafe fn sift_rs_f2a_scope_key_dayrange_cube_mask_with_root(
    m: &SiftScopeMetaC,
    prefetched_root: *const SiftScopeL2RootC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mr = m;
        dispatch_key_read(
            mr,
            key_ord,
            prefetched_root.as_ref(),
            ok_out,
            |ov, dord, ok_out| {
                sift_rs_f2a_scope_key_dayrange_cube_mask_stored(&*ov, dord, lo_day, hi_day, need, out, ok_out)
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
            |_, ok_out| {
                if lo_day > hi_day {
                    *ok_out = false;
                    return Ok(());
                }
                let Some((cnt, off)) = stored_footer::<SiftScopeDayBlockEntryC>(&mr.dayblocks, &mr.dayblocks_footer)?
                else {
                    *ok_out = false;
                    return Ok(());
                };
                let (mut any, mut ok) = (false, false);
                sift_rs_f2a_scope_dayblocks_range_read(
                    mr.dayblocks.get(),
                    off,
                    cnt,
                    key_ord,
                    lo_day,
                    hi_day,
                    out,
                    &mut any,
                    false,
                    &mut ok,
                )?;
                *ok_out = ok && any;
                Ok(())
            },
        )
    }
}

pub unsafe fn sift_rs_f2a_scope_key_dayrange_cube_mask_stored(
    m: &SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_f2a_scope_key_dayrange_cube_mask_with_root(m, ptr::null(), key_ord, lo_day, hi_day, need, out, ok_out)
    }
}

pub unsafe fn sift_rs_f2a_scope_key_dayrange_cube_stored(
    m: &SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_f2a_scope_key_dayrange_cube_mask_stored(m, key_ord, lo_day, hi_day, need_all(), out, ok_out) }
}

pub unsafe fn sift_rs_f2a_scope_key_days_cubes_stored(
    m: &SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mr = m;
        dispatch_key_read(
            mr,
            key_ord,
            None,
            ok_out,
            |ov, dord, ok_out| sift_rs_f2a_scope_key_days_cubes_stored(&*ov, dord, lo_day, hi_day, day, has, ok_out),
            |r, ok_out| {
                crate::f2::cube::native_v3_read::sift_rs_f2a_v3_days_cubes_with_root(
                    m, r, false, lo_day, hi_day, day, has, ok_out,
                )
            },
            |_, ok_out| {
                if lo_day > hi_day || mr.dayblocks.len() == 0 {
                    *ok_out = true;
                    return Ok(());
                }
                let Some((cnt, off)) = stored_footer::<SiftScopeDayBlockEntryC>(&mr.dayblocks, &mr.dayblocks_footer)?
                else {
                    *ok_out = false;
                    return Ok(());
                };
                if cnt == 0 {
                    *ok_out = true;
                    return Ok(());
                }
                sift_rs_f2a_scope_dayblocks_range_read(
                    mr.dayblocks.get(),
                    off,
                    cnt,
                    key_ord,
                    lo_day,
                    hi_day,
                    day,
                    has,
                    true,
                    ok_out,
                )
            },
        )
    }
}
