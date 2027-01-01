use super::preds::trunc_boundary_aligned;
use super::*;
use crate::common::call_eb;
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_MONTH,
    SIFT_PDIM_INT64, pag_date_month, pag_floor_div, pag_month_first_day,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::key_buf::KeyPart;
use sift_f2_agg::map_preagg::kmap::canonical_f64_distinct_bits;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::views::{Period, StarDimView};
use sift_pg_base::c::sift_host_alloc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
/// Room for the rows of the periods that a granule or a cell matches, in a memory context.
#[repr(C)]
#[derive(Debug)]
pub struct MatchRows {
    rows: *mut u32,
    cap: u32,
}
impl MatchRows {
    pub(crate) const EMPTY: Self = Self { rows: ptr::null_mut(), cap: 0 };
    /// Makes room for `need` rows; the rows it held are gone.
    ///
    /// # Safety
    /// `cx` is valid, and the caller puts `EMPTY` here when it resets or deletes the context.
    pub(crate) unsafe fn reserve(&mut self, cx: Option<&HostMemCtx>, need: usize) -> Result<(), SiftError> {
        if need > self.cap as usize {
            // SAFETY: the caller promises the context.
            let rows = call_eb(|eb| unsafe {
                sift_host_alloc(
                    sift_pg_base::pg::mem::context_ptr(cx),
                    ptr::null_mut(),
                    need * size_of::<u32>(),
                    align_of::<u32>(),
                    true,
                    eb,
                )
            })?;
            *self = Self { rows: rows.cast(), cap: need as u32 };
        }
        Ok(())
    }
    pub(crate) fn slots(&mut self) -> &mut [u32] {
        // SAFETY: `reserve` allocated `cap` zeroed rows, and only this value reaches them.
        unsafe { opt_slice_mut(self.rows, self.cap as usize) }
    }
    pub(crate) fn row(&self, i: u32) -> u32 {
        self.first(i + 1)[i as usize]
    }
    pub(crate) fn first(&self, n: u32) -> &[u32] {
        // SAFETY: as in `slots`.
        let rows = unsafe { opt_slice(self.rows, self.cap as usize) };
        &rows[..n as usize]
    }
}
/// A payload of a dimension row as a part of a key: equal parts are values that GROUP BY puts together.
pub(crate) fn pay_part(dim: StarDimView<'_>, pay: usize, row: u32) -> KeyPart<'_> {
    match dim.pay_class(pay) {
        Some(SSC_STR) => dim.text(pay, row).map_or(KeyPart::Null, KeyPart::Bytes),
        Some(SSC_F64) => {
            dim.value(pay, row).map_or(KeyPart::Null, |bits| KeyPart::Word(canonical_f64_distinct_bits(bits)))
        }
        _ => dim.value(pay, row).map_or(KeyPart::Null, KeyPart::Word),
    }
}
/// The payloads of a table that the keys read, by key; a negative number is a key from elsewhere.
fn same_group(dim: StarDimView<'_>, pays: &[c_int], a: u32, b: u32) -> bool {
    let mut read = pays.iter().filter_map(|&pay| usize::try_from(pay).ok());
    read.all(|pay| pay_part(dim, pay, a) == pay_part(dim, pay, b))
}
fn groups_differ(dim: StarDimView<'_>, pays: &[c_int], rows: &[u32]) -> bool {
    rows.iter().enumerate().all(|(i, &a)| rows[i + 1..].iter().all(|&b| !same_group(dim, pays, a, b)))
}
/// Puts the rows of the periods that cover the span into `out`. `None` when a period covers a part of it only, or when two
/// rows fall into one group although `distinct` names the payloads that must tell them apart.
pub(crate) fn span_rows(
    dim: StarDimView<'_>,
    (lo, hi): (i64, i64),
    distinct: Option<&[c_int]>,
    out: &mut [u32],
) -> Option<u32> {
    let mut n = 0;
    for period in dim.periods().filter(|p| p.overlaps(lo, hi)) {
        if !period.covers(lo, hi) {
            return None;
        }
        out[n] = period.row;
        n += 1;
    }
    distinct.is_none_or(|pays| groups_differ(dim, pays, &out[..n])).then_some(n as u32)
}
/// The first and the last day of a month.
pub(crate) fn month_days(month: i32) -> (i64, i64) {
    (i64::from(pag_month_first_day(month)), i64::from(pag_month_first_day(month + 1)) - 1)
}
/// `span_rows` for the day or the month of a cell in the dimension `date`.
pub(crate) fn cell_rows(
    dim: StarDimView<'_>,
    cube: &CSiftPreaggCubeDesc,
    cell: &CSiftPreaggGroupHdr,
    date: c_int,
    distinct: Option<&[c_int]>,
    out: &mut [u32],
) -> Option<u32> {
    let d = usize::try_from(date).ok()?;
    let (kind, key) = (cube.dim_kind[d], cell.keys[d]);
    let span = if !is_date_day_dim(kind) {
        month_days(sift_agg_preagg_cell_month(cube, cell, date))
    } else {
        let day = match kind {
            SIFT_PDIM_INT64 => key as i32,
            _ if ts_finite(key) => pag_floor_div(key, SIFT_DATEBIN_DAY) as i32,
            _ if key < 0 => i32::MIN,
            _ => i32::MAX,
        };
        (i64::from(day), i64::from(day))
    };
    span_rows(dim, span, distinct, out)
}
fn starts_month(day: i64) -> bool {
    trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_GE, day)
}
fn ends_month(day: i64) -> bool {
    trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_LE, day)
}
/// Whether each period consists of whole months.
pub(crate) fn whole_months(dim: StarDimView<'_>) -> bool {
    (0..dim.nperiods()).all(|r| dim.period(r).is_some_and(|p| starts_month(p.lo) && ends_month(p.hi)))
}
pub unsafe extern "C" fn sift_agg_preagg_range_month_aligned(dim: *const CSiftStarDim) -> bool {
    // SAFETY: C passes null or a finished table.
    unsafe { dim.as_ref().map(StarDimView::new) }.is_none_or(whole_months)
}
pub unsafe fn sift_agg_preagg_load_range_zone(
    o: &GranuleOffer<'_>,
    phys: c_int,
    pb: &mut CSiftPreaggPredBind,
) -> Result<Option<SiftZone>, SiftError> {
    unsafe {
        if !pb.range_zones_done {
            pb.range_zones =
                crate::preagg::dist::sift_agg_preagg_read_zones(o, phys)?.map_or(ptr::null(), <[_]>::as_ptr);
            pb.range_zones_done = true;
        }
        let Some(zones) = sift_pg_base::guard::some_slice(pb.range_zones, (*o.record().part).hdr().ngranules as usize)
        else {
            return Ok(None);
        };
        let has_exc = |g| sift_f2_exc_has(pb.exc.cast(), pb.nexc, g, phys);
        if o.gd().is_some() {
            return Ok(if has_exc(o.g()) { None } else { zones.get(o.g() as usize).copied() });
        }
        let mut acc = SiftZone { flags: SIFT_ZONE_NONE, ..Default::default() };
        for (g, z) in zones.iter().enumerate() {
            if has_exc(g as u32) {
                return Ok(None);
            }
            if z.flags & SIFT_ZONE_NONE != 0 {
                continue;
            }
            if !zone_has_int_range(z) {
                return Ok(None);
            }
            if acc.flags & SIFT_ZONE_NONE != 0 {
                acc = *z;
            } else {
                acc.min_bits = (acc.min_bits as i64).min(z.min_bits as i64) as u64;
                acc.max_bits = (acc.max_bits as i64).max(z.max_bits as i64) as u64;
                acc.nnull |= z.nnull;
            }
        }
        Ok(Some(acc))
    }
}
/// Whether two periods that share a day of the span fall into different groups.
fn days_differ(dim: StarDimView<'_>, (lo, hi): (i64, i64), pays: &[c_int]) -> bool {
    let shared = |a: &Period, b: &Period| a.lo.max(b.lo).max(lo) <= a.hi.min(b.hi).min(hi);
    dim.periods()
        .enumerate()
        .all(|(i, a)| dim.periods().skip(i + 1).all(|b| !shared(&a, &b) || !same_group(dim, pays, a.row, b.row)))
}
/// How the periods of a range table apply to a granule.
#[derive(Copy, Clone, Debug)]
pub enum PeriodMatch {
    /// This many rows cover every row of the granule; `MatchRows` holds them.
    Rows(u32),
    /// Each cell has to look for its own rows.
    PerCell,
}
/// The rows of the range table for a granule. `None` when the stored cells cannot tell.
///
/// # Safety
/// `cx` is valid and outlives `rows` and the zones of `pb`; the offer describes an open part.
pub(crate) unsafe fn match_periods(
    or: &GranuleOffer<'_>,
    cx: Option<&HostMemCtx>,
    dim: StarDimView<'_>,
    range_leaf: c_int,
    cube: &CSiftPreaggCubeDesc,
    date: c_int,
    pb: &mut CSiftPreaggPredBind,
    distinct: Option<&[c_int]>,
    rows: &mut MatchRows,
) -> Result<Option<PeriodMatch>, SiftError> {
    let Ok(leaf) = usize::try_from(range_leaf) else {
        return Ok(None);
    };
    let Some(def) = or.columns().get(leaf) else {
        return Ok(None);
    };
    let phys = or.leaf(range_leaf);
    if phys < 0 || def.lanes > 1 || def.parent >= 0 || def.lane != 0 || def.store != SIFT_COLS_INT || def_has_kinds(def)
    {
        return Ok(None);
    }
    if dim.nperiods() == 0 {
        return Ok(Some(PeriodMatch::Rows(0)));
    }
    let Some(zone) = (unsafe { sift_agg_preagg_load_range_zone(or, phys, pb)? }) else { return Ok(None) };
    if zone.flags & SIFT_ZONE_NONE != 0 {
        return Ok(Some(PeriodMatch::Rows(0)));
    }
    unsafe {
        rows.reserve(cx, dim.nperiods())?;
    }
    let (zmin, zmax) = (zone.min_bits as i64, zone.max_bits as i64);
    let mut touching = dim.periods().filter(|p| p.overlaps(zmin, zmax));
    if touching.all(|p| zone.nnull == 0 && p.covers(zmin, zmax)) {
        return Ok(span_rows(dim, (zmin, zmax), distinct, rows.slots()).map(PeriodMatch::Rows));
    }
    let Ok(d) = usize::try_from(date) else {
        return Ok(None);
    };
    let kind = cube.dim_kind[d];
    if (!is_month_dim(kind) && !is_date_day_dim(kind))
        || c_int::from(cube.dim_leaf[d]) != phys
        || def.col_type != SIFT_COLT_DATE
        || zmin < SIFT_PAG_MONTH_DAY_MIN
        || zmax > SIFT_PAG_MONTH_DAY_MAX
    {
        return Ok(None);
    }
    if is_date_day_dim(kind) {
        let differ = distinct.is_none_or(|pays| days_differ(dim, (zmin, zmax), pays));
        return Ok(differ.then_some(PeriodMatch::PerCell));
    }
    let (first, last) = (pag_date_month(zmin as i32), pag_date_month(zmax as i32));
    let (lo, hi) = (month_days(first).0, month_days(last).1);
    let whole = |p: Period| (p.lo <= lo || starts_month(p.lo)) && (p.hi >= hi || ends_month(p.hi));
    if !dim.periods().filter(|p| p.overlaps(lo, hi)).all(whole) {
        return Ok(None);
    }
    if distinct.is_some() {
        if i64::from(last) - i64::from(first) > 4096 {
            return Ok(None);
        }
        if (first..=last).any(|month| span_rows(dim, month_days(month), distinct, rows.slots()).is_none()) {
            return Ok(None);
        }
    }
    Ok(Some(PeriodMatch::PerCell))
}
pub fn sift_agg_preagg_mapped_masks_pass(
    cdim: &[c_int],
    notnull_mask: u64,
    null_mask: u64,
    grp: &CSiftPreaggGroupHdr,
) -> bool {
    let mut mask = notnull_mask | null_mask;
    while mask != 0 {
        let c = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let d = cdim[c];
        if d < 0 || (grp.dim_null_mask & (1 << d) != 0) != (null_mask & (1 << c) != 0) {
            return false;
        }
    }
    notnull_mask & null_mask == 0
}
