//! Global order metadata and fill accessors on `Segment`.
use crate::seg::gorder::core::{gord_fill, gord_probe_ok, gorder_head};
use crate::seg::gorder::sub::gord_leaf;
use crate::seg::segment::Segment;
use crate::seg::{SiftCGOrdBufC, seg_corrupt};
use core::ffi::c_int;
use sift_host::SiftError;
pub(crate) fn gorder_info(seg: Segment<'_>, col: c_int) -> Result<Option<(u32, u32)>, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(None);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.vtotal != 0 || !unsafe { gord_probe_ok(seg, gr, col)? } {
        return Ok(None);
    }
    Ok(Some((gr.hdr.entries, gr.hdr.values)))
}
pub(crate) fn gorder_compact(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(false);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    Ok(unsafe { (&*g).hdr.quant != 0 })
}
pub(crate) fn gorder_ends(seg: Segment<'_>, col: c_int) -> Result<Option<(u32, u32, u32, u32)>, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(None);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &*g };
    if gr.hdr.vtotal == 0 || gr.hdr.gcol >= 0 || gr.hdr.strbytes != 0 {
        return Ok(None);
    }
    Ok(Some((gr.hdr.entries, gr.hdr.values, gr.hdr.head, gr.hdr.vtotal)))
}
pub(crate) fn gorder_fill(
    seg: Segment<'_>,
    col: c_int,
    p: u32,
    w: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    gord_fill(seg, col, p, w, w != u32::MAX, buf)
}
pub(crate) fn gorder_chunk(
    seg: Segment<'_>,
    col: c_int,
    c: u32,
    key: &mut [i64],
    addr: &mut [u64],
) -> Result<u32, SiftError> {
    gorder_head(seg, col, c, u32::MAX, key, addr)
}
pub(crate) fn gorder_group(seg: Segment<'_>, col: c_int) -> Result<c_int, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(-1);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    Ok(unsafe { (&*g).hdr.gcol })
}
pub(crate) fn gorder_ngroups(seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &*g };
    Ok(if gr.hdr.gcol < 0 { 1 } else { gr.hdr.ngroups })
}
