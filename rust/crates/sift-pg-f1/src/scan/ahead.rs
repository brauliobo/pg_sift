//! Asks for the heads of the units a scan reads next, so that they are read while it works on the current one.

use crate::abi::src::SiftColSourceC;
use crate::host::sift_sr_ahead;
use crate::scan::ColCursor;
use crate::seg::core::unit_head_span;
use sift_pg_base::abi::engine::CSrAheadFn;

fn next_head(c: &ColCursor) -> Option<(u64, u64)> {
    let seg = c.segment();
    let units = seg.units();
    let keep = &c.masks().keep;
    let span = |unit: u32| (units[unit as usize].off, u64::from(units[unit as usize].len));
    let mut ahead = c.ahead.get();
    let unit = ahead.next(keep, c.cur, c.end, span);
    c.ahead.set(ahead);
    unit.map(|unit| unit_head_span(seg, unit))
}

/// Asks for the units of a forward scan from now on when `on`, and for none otherwise. A scan over superunits does not
/// read the units themselves.
///
/// # Safety
/// `src` is open. With `on` the range of its cursors is set, and a call without it comes before their bitmaps go.
pub(crate) unsafe fn set(src: &SiftColSourceC, on: bool) {
    let next: CSrAheadFn =
        if on && !src.back && !src.super_flag { Some(|cursor| unsafe { next_head(&*cursor.cast()) }) } else { None };
    for c in &src.cursors {
        unsafe {
            let cursor = core::ptr::NonNull::from(c);
            c.ahead.take();
            sift_sr_ahead(
                &mut *c.segment().sr.get().cast(),
                next,
                cursor.cast(),
                c.segment().section(crate::abi::bm::SIFT_SEC_POSTINGS).len,
            );
        }
    }
}
