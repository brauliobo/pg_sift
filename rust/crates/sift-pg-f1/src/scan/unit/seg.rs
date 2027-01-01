use super::*;
use crate::abi::ws::cseg_zone;

use crate::seg::hooks::seg_checked;
fn table_allvisible_impl(src: &mut SiftColSourceC, seg: Segment<'_>) -> Result<bool, SiftError> {
    let mut av = [0u64; SIFT_PAGEMASK_WORDS];
    for u in 0..seg.nsb {
        src.visible_mask(cseg_unit_sb(seg, u), &mut av)?;
        if av.iter().any(|&w| w != u64::MAX) {
            return Ok(false);
        }
    }
    Ok(true)
}
fn mask_visible(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    u: u32,
    pm: &crate::seg::pagg_super::PageMask,
) -> Result<bool, SiftError> {
    // SAFETY: the mask and unit are from this open segment.
    unsafe {
        if cseg_keyed(&seg) {
            col_range_allvisible_impl(src, Some(seg), pm[0] as u32, (pm[0] >> 32) as u32)
        } else {
            col_sb_covers_impl(src, Some(seg), cseg_unit_sb(seg, u), None, pm)
        }
    }
}
unsafe fn seg_exact_impl(src: &mut SiftColSourceC, seg: Segment<'_>) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg.nsb;
        let flags: u32 = src.flags;
        if (flags & COLO_TABLE) != 0 {
            if !table_allvisible_impl(src, seg)? {
                return Ok(false);
            }
            let dirty = cseg_dirty_any_try(seg, 0, nsb)?;
            return Ok(!dirty);
        }
        for u in 0..nsb {
            let Some(pm) = cseg_page_mask_try(seg, u)? else {
                return Ok(false);
            };
            if !mask_visible(src, seg, u, &pm)? {
                return Ok(false);
            }
        }
        if !segments_current_impl(src)? {
            return Ok(false);
        }
        let dirty = cseg_dirty_any_try(seg, 0, nsb)?;
        Ok(!dirty)
    }
}
fn seg_overflows_impl(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    let nsb = seg.nsb;
    for u in 0..nsb {
        let z = cseg_zone(seg, col, u)?;
        if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn units_allvisible_impl(src: &mut SiftColSourceC, seg: Segment<'_>, first: u32, n: u32) -> Result<bool, SiftError> {
    let mut masks = [[0u64; SIFT_PAGEMASK_WORDS]; SIFT_SUPER_MAX_FAN];
    let masks = &mut masks[..n as usize];
    cseg_page_masks_try(seg, first, masks)?;
    for (u, pm) in (first..).zip(masks) {
        if !mask_visible(src, seg, u, pm)? {
            return Ok(false);
        }
    }
    Ok(true)
}
#[inline]
fn keep_all(c: &ColCursor, first: u32, n: u32) -> bool {
    (first..first + n).all(|i| sift_abi::bits::bit_test(&c.masks().keep, i as usize))
}
pub(crate) unsafe fn col_super_take_impl(
    src: &mut SiftColSourceC,
    index: usize,
    cu: &mut ColUnit<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let c = &src.cursors[index];
        let (cur, end) = (c.cur, c.end);
        let seg = Segment::from_ref(c.segment.as_ref());
        if cur + SIFT_SUPER_MIN_FAN > end
            || cur < c.nosuper_to
            || cseg_super_fan(seg) == 0
            || !keep_all(c, cur, SIFT_SUPER_MIN_FAN)
        {
            return Ok(false);
        }
        let mut skip = 0u32;
        while let Some(k) = cseg_super_at(seg, cur, skip) {
            skip += 1;
            let (_, n) = cseg_super_range(seg, k);
            if n < SIFT_SUPER_MIN_FAN
                || cur + n > end
                || !keep_all(&src.cursors[index], cur, n)
                || !units_allvisible_impl(src, seg, cur, n)?
            {
                continue;
            }
            if !segments_current_impl(src)? {
                return Ok(false);
            }
            jitter();
            let dirty = cseg_dirty_any_try(seg, cur, n)?;
            if dirty {
                continue;
            }
            let units = &seg.units()[cur as usize..][..n as usize];
            let rows = units.iter().map(|unit| unit.nrows).sum();
            cu.seg = Some(seg);
            cu.u = cur;
            cu.nsu = n;
            cu.sb = units[0].id;
            cu.v = crate::scan::unit::UnitView::with_nrows(rows);
            src.cursors[index].cur += n;
            return Ok(true);
        }
        Ok(false)
    }
}
pub(crate) unsafe fn sift_rs_col_zone(unit: &SiftColUnitC, col: c_int) -> Result<SiftColZoneC, SiftError> {
    unsafe {
        let cu = ColUnit::borrow(unit);
        let z = match cu.seg {
            None => cu.zones[col as usize],
            Some(seg) => seg_checked(seg, |s| crate::seg::zone_prune::leaf_zone(s, col, cu.u))?,
        };
        let inl = z.flags & SIFT_COLZ_INLINE != 0;
        Ok(SiftColZoneC {
            min: if inl { 0 } else { z.min },
            max: if inl { i64::MAX } else { z.max },
            sum_i: z.sum_i,
            sum_f: z.sum_f,
            nvals: z.nvals,
            nnull: z.nnull,
            nosum: z.flags & SIFT_COLZ_NOSUM != 0,
            has_nan: z.flags & SIFT_COLZ_NAN != 0,
            is_const: z.flags & SIFT_COLZ_CONST != 0,
            has_ovf: z.flags & SIFT_COLZ_OVERFLOW != 0,
            inline_vals: inl,
            pad_45: [0; 3],
        })
    }
}
pub unsafe fn sift_rs_col_unit_allvisible(unit: &SiftColUnitC) -> Result<bool, SiftError> {
    let mut r = unsafe { ScanUnit::from_unit(unit) };
    Ok(r.is_clean()? && r.pages_allvisible()?)
}
pub unsafe fn sift_rs_col_unit_seg_count(
    unit: &SiftColUnitC,
    col: c_int,
    op: c_int,
    c: &SiftColValueC,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let (src, cu) = r.parts_mut();
        let Some(seg) = cu.seg.filter(|_| src.flags & COLO_TABLE == 0) else { return Ok(None) };
        if !cseg_dict_counted(seg, col) || !seg_exact_impl(src, seg)? {
            return Ok(None);
        }
        seg_checked(seg, |s| crate::seg::dict_search_exports::dict_count(s, col, op, c))
    }
}
pub(crate) unsafe fn sift_rs_col_unit_seg_elems(
    unit: &SiftColUnitC,
    p: &SiftColPredC,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let (src, cu) = r.parts_mut();
        let Some(seg) = cu.seg.filter(|_| src.flags & COLO_TABLE == 0) else { return Ok(None) };
        let group = i32::from(seg.columns()[p.col as usize].parent);
        if group < 0 || seg_overflows_impl(seg, p.col)? || seg_overflows_impl(seg, group)? {
            return Ok(None);
        }
        let Some(n) = scan_point_count_impl(src, seg, p)? else { return Ok(None) };
        Ok(seg_exact_impl(src, seg)?.then_some(n))
    }
}
pub unsafe fn sift_rs_col_unit_seg_ktab(unit: &SiftColUnitC, col: c_int) -> Result<Option<&SiftCHistDimC>, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let (src, cu) = r.parts_mut();
        let Some(seg) = cu.seg else { return Ok(None) };
        let Some(kt) = seg_checked(seg, |s| crate::seg::sets_exports::key_table(s, col))? else { return Ok(None) };
        Ok(seg_exact_impl(src, seg)?.then_some(kt))
    }
}
pub(crate) unsafe fn sift_rs_col_unit_seg_range(
    unit: &SiftColUnitC,
    col: c_int,
    r: &SiftColRangeC,
    mut read: impl FnMut(u32) -> Result<(), SiftError>,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let mut ur = ScanUnit::from_unit(unit);
        let (src, cu) = ur.parts_mut();
        let Some(seg) = cu.seg.filter(|_| src.flags & COLO_TABLE == 0) else { return Ok(None) };
        if seg_checked(seg, |s| crate::seg::gorder::core_exports::gorder_info(s, col))?.is_none()
            || cseg_gorder_group(seg, col) >= 0
        {
            return Ok(None);
        }
        let (lo, hi) = if r.is_str {
            let Some(bounds) = cseg_gorder_strkeys_try(seg, col, r)? else { return Ok(None) };
            bounds
        } else {
            (r.lo, r.hi)
        };
        let nsb = seg.nsb;
        let keyed = cseg_keyed(&seg);
        let mut exact = Vec::with_capacity(nsb as usize);
        for u in 0..nsb {
            exact.push(match cseg_page_mask_try(seg, u)? {
                Some(pm) if keyed => col_range_allvisible_impl(src, Some(seg), pm[0] as u32, (pm[0] >> 32) as u32)?,
                Some(pm) => col_sb_covers_impl(src, Some(seg), cseg_unit_sb(seg, u), None, &pm)?,
                None => false,
            });
        }
        if !segments_current_impl(src)? {
            return Ok(None);
        }
        let mut nread = 0u32;
        for (u, covered) in exact.iter_mut().enumerate() {
            *covered = *covered && !crate::seg::core::unit_dirty(seg, u as u32)?;
            nread += u32::from(!*covered);
        }
        if nread == 0 {
            let m = crate::seg::gorder::scan::gorder_count(seg, col, r.is_str, false, lo, hi)?;
            return Ok((m != u32::MAX).then_some(u64::from(m)));
        }
        if keyed || nread > nsb / 4 {
            return Ok(None);
        }
        let Some(cnt) = cseg_gorder_each_exact_try(seg, col, r.is_str, (lo, hi), &exact)? else { return Ok(None) };
        for (u, covered) in exact.into_iter().enumerate() {
            if !covered {
                read(cseg_unit_sb(seg, u as u32))?;
            }
        }
        Ok(Some(cnt))
    }
}
pub(crate) unsafe fn sift_col_unit_super(unit: &SiftColUnitC) -> Option<(Segment<'_>, u32)> {
    unsafe {
        let cu = ColUnit::borrow(unit);
        if cu.nsu == 0 {
            return None;
        }
        let seg = cu.seg?;
        Some((seg, cseg_super_of(seg, cu.u, cu.nsu)?))
    }
}
pub unsafe fn sift_col_unit_stored(unit: &SiftColUnitC) -> Option<(&crate::seg::SiftColSegmentC, u32)> {
    unsafe {
        let cu = ColUnit::borrow(unit);
        if cu.nsu > 0 {
            return None;
        }
        Some((cu.seg.as_ref()?, cu.u))
    }
}
