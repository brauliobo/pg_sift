use crate::seg::gorder::core::*;
use crate::seg::{GOrdLeafC, SiftCGOrdBufC, SiftColSegmentC, seg_corrupt};
use crate::table::col::gorder::seek::SiftCGOrdGrpC;
use core::ffi::c_int;
/* ---------- FFI entrypoints ---------- */
pub unsafe fn sift_rs_cseg_gorder_slot(
    seg: *mut SiftColSegmentC,
    col: c_int,
    grouped: bool,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = cseg_gorder_slot_impl(seg, col, grouped)?;
        *out = s;
        Ok(())
    }
}
pub unsafe fn sift_rs_seg_gord_probe_ok(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = seg_gord_probe_ok_impl(seg, g, col)?;
        *out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_gorder(
    seg: *mut SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        if g.as_ref().is_none_or(|gr| gr.hdr.vtotal != 0) || !seg_gord_probe_ok_impl(seg, g, col)? {
            *out = false;
            return Ok(());
        }
        let gr = &*g;
        *entries = gr.hdr.entries;
        *values = gr.hdr.values;
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_gorder_compact(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        *out = g.as_ref().is_some_and(|gr| gr.hdr.quant != 0);
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_gorder_ends(
    seg: *mut SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    head: &mut u32,
    vtotal: &mut u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        let Some(gr) = g.as_ref() else {
            *out = false;
            return Ok(());
        };
        if gr.hdr.vtotal == 0 || gr.hdr.gcol >= 0 || gr.hdr.strbytes != 0 {
            *out = false;
            return Ok(());
        }
        *entries = gr.hdr.entries;
        *values = gr.hdr.values;
        *head = gr.hdr.head;
        *vtotal = gr.hdr.vtotal;
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_gorder_fill(
    seg: *mut SiftColSegmentC,
    col: c_int,
    p: u32,
    w: u32,
    buf: *mut SiftCGOrdBufC,
) -> Result<(), sift_host::SiftError> {
    unsafe { gord_fill_impl(seg, col, p, w, w != u32::MAX, &mut *buf) }
}
pub(crate) unsafe fn sift_rs_cseg_gorder_chunk(
    seg: *mut SiftColSegmentC,
    col: c_int,
    c: u32,
    key: *mut i64,
    addr: *mut u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = cseg_gorder_head_impl(seg, col, c, u32::MAX, key, addr)?;
        *out = n;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_gorder_group(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        *out = g.as_ref().map_or(-1, |gr| gr.hdr.gcol);
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_gorder_range(
    seg: *mut SiftColSegmentC,
    col: c_int,
    group: i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { cseg_gorder_range_impl(seg, col, group, vs, ve, ns, ne) }
}
pub unsafe fn sift_rs_cseg_gorder_ngroups(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        let Some(gr) = g.as_ref() else {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} is not there."
            )));
        };
        *out = if gr.hdr.gcol < 0 { 1 } else { gr.hdr.ngroups };
        Ok(())
    }
}
pub unsafe fn sift_rs_seg_gord_grp_read(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    i: u32,
    n: u32,
    out: *mut SiftCGOrdGrpC,
) -> Result<(), sift_host::SiftError> {
    unsafe { seg_gord_grp_read_impl(seg, g, col, i, n, out) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cseg_gorder_group_at(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gi: u32,
    group: *mut i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { cseg_gorder_group_at_impl(seg, col, gi, group, vs, ve, ns, ne) }
}
