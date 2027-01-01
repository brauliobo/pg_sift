//! Segment core accessors on `Segment` and C-ABI entrypoints.
use crate::abi::bm::{SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE};
use crate::core::SIFT_SB_PAGES;
use crate::core::unit_view::UnitView;
use crate::host::sift_cdict_retire;
use crate::seg::core::{
    SiftSrRangeC, cseg_unit, sift_r3_live_dirty_scan, sift_r3_live_ndead, sift_r3_sr_read_ranges, unit_head_span,
};
use crate::seg::seg_corrupt;
use crate::seg::segment::Segment;
use crate::store::ops::{Directory, try_dir_read};
use crate::store::types::CSiftSegEntry;
#[cfg(feature = "testing")]
use crate::{
    bm25::SiftSegEntry,
    core::SiftCUnitViewC,
    seg::{SiftColSegmentC, core::cseg_unit_view},
};
#[cfg(feature = "testing")]
use sift_abi::HostMemCtx;

use sift_abi::HostRel;
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
#[cfg(feature = "testing")]
pub unsafe fn with_test_segment(
    index: &HostRel,
    entry: &SiftSegEntry,
    mcxt: &HostMemCtx,
    run: &mut dyn FnMut(&SiftColSegmentC) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    crate::seg::core::with_segment(index, entry, mcxt, |segment| run(segment.record()))
}
pub(crate) fn cseg_unit_plan(
    seg: Segment<'_>,
    u: u32,
    v: &crate::core::unit_view::UnitView<'_>,
    want: &[u8],
    next: u32,
) -> Result<u64, SiftError> {
    let ncols = seg.columns().len();
    let base = seg.section(SIFT_SEC_POSTINGS).off + seg.units()[u as usize].off;
    let mut ranges: Vec<SiftSrRangeC> = Vec::with_capacity(ncols + 1);
    for (col, &wanted) in want.iter().enumerate() {
        if wanted != 0 {
            let (off, len) = v.chunk_span(col)?;
            if len > 0 {
                ranges.push(SiftSrRangeC { off: base + u64::from(off), len: u64::from(len) });
            }
        }
    }
    if next != u32::MAX {
        let (off, len) = unit_head_span(seg, next);
        ranges.push(SiftSrRangeC { off, len });
    }
    sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.off);
    // SAFETY: `seg` is an open segment and `ranges` is valid.
    unsafe { sift_r3_sr_read_ranges(seg, &ranges) }
}
#[cfg(feature = "testing")]
pub unsafe fn sift_rs_cseg_unit_view(seg: &SiftColSegmentC, u: u32, v: &mut SiftCUnitViewC) -> Result<bool, SiftError> {
    cseg_unit_view(unsafe { Segment::from_ref(seg) }, u, v)
}
pub(crate) fn sift_cseg_dir_units(entries: &[CSiftSegEntry]) -> u64 {
    let mut imm = Vec::with_capacity(entries.len());
    for e in entries {
        if e.kind == SIFT_SEG_IMMUTABLE {
            imm.push((e.sb_lo, e.sb_hi));
        }
    }
    sift_host::sort::sort_unstable_by_key(&mut imm[..], |&(lo, _)| lo);
    let (mut units, mut end) = (0u64, 0u64);
    for (sb_lo, sb_hi) in imm {
        let lo = u64::from(sb_lo).max(end);
        let hi = u64::from(sb_hi) + 1;
        if hi > lo {
            units += hi - lo;
            end = hi;
        }
    }
    units
}
fn read_segments(index: &HostRel, segments_only: bool) -> Result<Directory, SiftError> {
    let dir = if segments_only { Directory::read_segments(index)? } else { Directory::read(index)? };
    unsafe { sift_cdict_retire(index, dir.header()) };
    Ok(dir)
}
pub(crate) fn column_directory(index: &HostRel, scope: bool, segments_only: bool) -> Result<Directory, SiftError> {
    let mut dir = read_segments(index, segments_only)?;
    dir.retain_family(scope);
    Ok(dir)
}
pub(crate) fn scan_directory(
    index: &HostRel,
    scope: bool,
    keys: Option<&sift_abi::range::SiftKeyRange>,
) -> Result<Directory, SiftError> {
    let Some(keys) = keys else { return column_directory(index, scope, false) };
    let mut dir = try_dir_read(index, true, Some(keys))?;
    dir.retain_family(scope);
    Ok(dir)
}
pub(crate) fn column_families(index: &HostRel) -> Result<(Directory, Directory), SiftError> {
    let mut entities = read_segments(index, true)?;
    let mut scopes = entities.copy_segments()?;
    entities.retain_family(false);
    scopes.retain_family(true);
    Ok((entities, scopes))
}
fn dirty_scan(seg: Segment<'_>, first: u32, n: u32, out: Option<&mut [u64]>) -> Result<bool, SiftError> {
    let end = u64::from(first) + u64::from(n);
    if end > u64::from(seg.nsb) {
        return Err(seg_corrupt(format!("Units {first} to {end} of {} are not units of this segment.", seg.nsb)));
    }
    let sb_lo = seg.header().sb_lo;
    for u in first..end as u32 {
        let id = seg.units()[u as usize].id;
        if id < sb_lo {
            return Err(seg_corrupt(format!(
                "Unit {u} of {} (SB {id}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                seg.nsb,
            )));
        }
    }
    let dst = out.map(|bits| &mut bits[..(end as usize).div_ceil(64)]).unwrap_or_default();
    // SAFETY: the range is checked and the optional output covers all units through its end.
    unsafe { sift_r3_live_dirty_scan(seg, first, n, dst) }
}
pub(crate) fn cseg_dirty_any(seg: Segment<'_>, first: u32, n: u32) -> Result<bool, SiftError> {
    dirty_scan(seg, first, n, None)
}
pub(crate) fn cseg_dirty_units(seg: Segment<'_>, bits: &mut [u64]) -> Result<(), SiftError> {
    dirty_scan(seg, 0, seg.nsb, Some(bits)).map(|_| ())
}
pub(crate) fn live_rows(seg: Segment<'_>) -> Result<u64, SiftError> {
    let ndocs = seg.header().ndocs;
    if (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(ndocs);
    }
    // SAFETY: `seg` is an open segment.
    let ndead = sift_r3_live_ndead(seg)?;
    Ok(ndocs - ndead)
}
pub(crate) fn page_rows(
    seg: Segment<'_>,
    u: u32,
    blk: u32,
) -> Result<Option<(u32, [u64; SIFT_OFFMASK_WORDS])>, SiftError> {
    let Some(mut view) = UnitView::open_segment(seg, u)? else {
        let id = seg.units()[u as usize].id;
        return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
    };
    view.page_rows(blk % SIFT_SB_PAGES as u32)
}
pub(crate) fn unit_keys(seg: Segment<'_>, u: u32, keys: &mut [u64]) -> Result<(), SiftError> {
    let r = &seg.units()[u as usize];
    let record = cseg_unit(seg, u)?;
    let mut view = record
        .view()
        .filter(|v| v.nrows() == r.nrows && keys.len() >= r.nrows as usize)
        .ok_or_else(|| seg_corrupt(format!("Unit {u} (SB {}) does not parse.", r.id)))?;
    view.keys(r.id, &mut keys[..r.nrows as usize])
}
