//! Asks for the heads of the units a scan reads next, so that they are read while it works on the current one.

use crate::abi::src::SiftColSourceC;
use crate::host::sift_sr_ahead;
use crate::scan::ColCursorC;
use crate::seg::core::{sift_cseg_units_len, unit_head_span};
use crate::seg::segment::Segment;
use core::ffi::c_void;
use sift_pg_base::abi::engine::CSrAheadFn;
use sift_pg_base::guard::opt_slice;

unsafe fn next_head(cursor: *mut c_void) -> Option<(u64, u64)> {
    // SAFETY: `set` gives a cursor whose segment and bitmap live until it is called again.
    unsafe {
        let c = &*cursor.cast::<ColCursorC>();
        let seg = Segment::from_ref(&*c.seg);
        let units = seg.units();
        let keep = opt_slice(c.keep, units.len().div_ceil(64));
        let span = |unit: u32| (units[unit as usize].off, u64::from(units[unit as usize].len));
        let mut ahead = c.ahead.get();
        let unit = ahead.next(keep, c.cur, c.end, span);
        c.ahead.set(ahead);
        unit.map(|unit| unit_head_span(seg, unit))
    }
}

/// Asks for the units of a forward scan from now on when `on`, and for none otherwise. A scan over superunits does not
/// read the units themselves.
///
/// # Safety
/// `src` is open. With `on` the range of its cursors is set, and a call without it comes before their bitmaps go.
pub(crate) unsafe fn set(src: &SiftColSourceC, on: bool) {
    let next: CSrAheadFn = if on && !src.back && !src.super_flag { Some(next_head) } else { None };
    for i in 0..src.nseg as usize {
        unsafe {
            let cursor = core::ptr::NonNull::new_unchecked(src.seg.add(i));
            let c = cursor.as_ref();
            c.ahead.take();
            sift_sr_ahead(&mut *(*c.seg).sr.get().cast(), next, cursor.cast(), sift_cseg_units_len(c.seg));
        }
    }
}
