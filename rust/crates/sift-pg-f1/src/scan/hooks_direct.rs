use super::*;
use crate::seg::hooks::{seg_checked, seg_direct_status};

use crate::seg::segment::Segment;
use crate::seg::sets::prune_sets;

use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;

pub(crate) unsafe fn cseg_prune_full_try(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
    pr: &PruneRangeC,
    sets: bool,
) -> Result<(), SiftError> {
    let words = (pr.uhi.min(seg.nsb) as usize).div_ceil(64);
    let cut = unsafe { opt_slice_mut(pr.setcut, words) };
    seg_checked(seg, |s| unsafe {
        crate::seg::prune::prune_units(s, col, t, &mut keep[..words], pr.ulo..pr.uhi, cut, sets)
    })
}
pub(crate) unsafe fn cseg_prune_sets_try(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
    pr: &PruneRangeC,
) -> Result<(), SiftError> {
    let words = (pr.uhi as usize).div_ceil(64);
    let cut = unsafe { opt_slice_mut(pr.setcut, words) };
    seg_checked(seg, |s| unsafe { prune_sets(s, col, t, &mut keep[..words], pr.ulo, pr.uhi, cut) })
}
pub(crate) unsafe fn cseg_unit_fill_try(
    seg: Segment<'_>,
    u: u32,
    off: u32,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(&seg, crate::guard::run_ffi(err, || crate::seg::core::cseg_unit_fill(seg, u, off, len)))
    }
}

pub(crate) fn cseg_dict_search_try(
    seg: Segment<'_>,
    col: c_int,
    op: c_int,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'_, SiftCDictC>>, SiftError> {
    let dict = seg_checked(seg, |s| crate::seg::dict_search_exports::dict_search(s, col, op))?;
    use crate::seg::dict_exports::Dictionary;
    let dict = match dict {
        Some(Dictionary::Parsed(d)) => d.as_ptr(),
        Some(Dictionary::Lazy(owner)) => unsafe { &raw mut (*owner.record.get()).stub },
        None => core::ptr::null_mut(),
    };
    // SAFETY: the dictionary belongs to the open segment.
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(dict) })
}
