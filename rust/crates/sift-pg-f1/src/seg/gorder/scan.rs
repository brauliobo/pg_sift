//! Global order range seeks, counts, TID extraction, and row-before estimates.
use crate::common::align8;
use crate::seg::gorder::core::{
    GOrdProbeGuard, compact_load, compact_probe, gord_decoded, gord_fill, gord_probe_ok, gorder_range,
};
use crate::seg::gorder::exports::{gord_plain_addrs, gord_seek_before, gord_seek_seek, gorder_strrank};
use crate::seg::gorder::sub::{gord_dir_read, gord_dirent, gord_leaf};
use crate::seg::segment::Segment;
use crate::seg::{
    GOrdLeafC, SIFT_CGORD_COMPACT, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_COL_PAD, SiftCGOrdBufC,
    cgord_chunk_rows, seg_corrupt,
};
use crate::table::col::gorder::dec::sift_cgord_decode_keys;
use crate::table::col::gquant::sift_gq_kmax;
use core::ffi::c_int;
use core::ops::Range;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn seg_gord_dir_first(g: &GOrdLeafC, c: u32) -> i64 {
    unsafe { ptr::read_unaligned(g.ents.add((c as usize) * SIFT_CGORD_DIRENT as usize).cast::<i64>()) }
}
fn gord_chunk_memo(seg: Segment<'_>, col: c_int, c: u32, memo: &mut SiftCGOrdBufC) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let at = c * unsafe { (&*g).hdr.crows };
    if memo.at != at || (!memo.compact && (memo.afrom != 0 || memo.an < memo.rows)) {
        gord_fill(seg, col, at, u32::MAX, false, memo)?;
    }
    Ok(memo.cm)
}
unsafe fn gord_keys(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    let at = c * gr.hdr.crows;
    let m = cgord_chunk_rows(&gr.hdr, c);
    if memo.at != at || memo.compact || memo.kfrom != 0 || memo.kn < m {
        let d = unsafe { gord_dirent(seg, gr, col, c)? };
        let klen8 = align8(d.klen as usize);
        let mut raw = vec![0u8; klen8 + SIFT_COL_PAD];
        seg.read(gr.at + u64::from(d.off), &mut raw[..klen8])?;
        // SAFETY: `raw` holds `klen8 + SIFT_COL_PAD` bytes; `memo.key` holds `SIFT_CGORD_CAP >= m`.
        unsafe { sift_cgord_decode_keys(seg.mcxt, raw.as_ptr(), d.klen, m, m, memo.key.as_mut_ptr()) };
        gord_decoded(m);
        memo.at = at;
        memo.rows = m;
        memo.cm = m;
        memo.afrom = 0;
        memo.an = 0;
        memo.compact = false;
        memo.kfrom = 0;
        memo.kn = m;
    }
    Ok(memo.cm)
}
fn compact_bounds(buf: &SiftCGOrdBufC, from: u32, to: u32, key: i64, after: bool) -> (u32, u32) {
    let below = |v: i64| if after { v <= key } else { v < key };
    let lo0 = if from == 0 && to > 0 && below(buf.kmin[0]) { 1 } else { from };
    let i0 = lo0 + buf.kmin[lo0 as usize..to as usize].partition_point(|&km| below(sift_gq_kmax(km, buf.sh))) as u32;
    let i1 = i0 + buf.kmin[i0 as usize..to as usize].partition_point(|&km| below(km)) as u32;
    (i0, i1)
}
#[allow(clippy::too_many_arguments)]
unsafe fn compact_seek(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
    range: Range<u32>,
    key: i64,
    after: bool,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    let (from, to) = (range.start, range.end);
    let at = c * gr.hdr.crows;
    let d = unsafe { gord_dirent(seg, gr, col, c)? };
    if memo.at != at || !memo.compact || !memo.kmin_ok {
        compact_load(seg, gr, col, c, &d, true, memo)?;
    }
    let (start, hi) = compact_bounds(memo, from - at, to - at, key, after);
    let pr = unsafe { GOrdProbeGuard::open(seg, gr, col)? };
    let lo = sift_host::sort::try_partition_point_usize(start as usize, hi as usize, |mid| {
        let mut k = 0i64;
        for j in mid as u32..hi {
            if compact_probe(&pr, memo, j, &mut k)? {
                return Ok(if after { k <= key } else { k < key });
            }
        }
        Ok(false)
    })? as u32;
    pr.close()?;
    Ok((at + lo).max(from).min(to))
}
pub(crate) fn gord_seek(
    seg: Segment<'_>,
    col: c_int,
    range: Range<u32>,
    key: i64,
    after: bool,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    let (vs, ve) = (range.start, range.end);
    if vs >= ve {
        return Ok(ve);
    }
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    let crows = gr.hdr.crows;
    let c0 = vs / crows;
    let lo = c0 + 1;
    let hi = (ve - 1) / crows + 1;
    unsafe { gord_dir_read(seg, gr, col)? };
    let lo = sift_host::sort::partition_point_usize(lo as usize, hi as usize, |mid| {
        let f = unsafe { seg_gord_dir_first(gr, mid as u32) };
        if after { f <= key } else { f < key }
    }) as u32
        - 1;
    let d = unsafe { gord_dirent(seg, gr, col, lo)? };
    let from = vs.max(lo * crows);
    let to_lim = ve.min((lo + 1) * crows);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        return unsafe { compact_seek(seg, gr, col, lo, from..to_lim, key, after, memo) };
    }
    if (d.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
        return gord_seek_seek(seg, gr, col, lo, &d, from..to_lim, key, after, memo);
    }
    let m = unsafe { gord_keys(seg, gr, col, lo, memo)? };
    let to = ve.min(lo * crows + m);
    for i in from..to {
        let k = memo.key[(i - lo * crows) as usize];
        if if after { k > key } else { k >= key } {
            return Ok(i);
        }
    }
    Ok(to)
}
fn gorder_span(
    seg: Segment<'_>,
    col: c_int,
    is_str: bool,
    group: bool,
    (lo, hi): (i64, i64),
    memo: &mut SiftCGOrdBufC,
) -> Result<Option<(u32, u32)>, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(None);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if group {
        if gr.hdr.gcol < 0 || is_str || gr.hdr.vtotal != 0 {
            return Ok(None);
        }
        let (a, b, ns, ne) = gorder_range(seg, col, lo)?;
        return Ok((ns == ne).then_some((a, b)));
    }
    if gr.hdr.gcol >= 0
        || (gr.hdr.strbytes != 0) != is_str
        || gr.hdr.vtotal != 0
        || !unsafe { gord_probe_ok(seg, gr, col)? }
    {
        return Ok(None);
    }
    if lo > hi {
        return Ok(Some((0, 0)));
    }
    let vals = gr.hdr.values;
    let a = gord_seek(seg, col, 0..vals, lo, false, memo)?;
    let b = gord_seek(seg, col, a..vals, hi, true, memo)?;
    Ok(Some((a, b)))
}
pub(crate) fn gord_addrs(
    seg: Segment<'_>,
    col: c_int,
    range: Range<u32>,
    memo: &mut SiftCGOrdBufC,
    out: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let (a, b) = (range.start, range.end);
    if a >= b {
        return Ok(());
    }
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    let crows = gr.hdr.crows;
    for c in (a / crows)..=((b - 1) / crows) {
        let d = unsafe { gord_dirent(seg, gr, col, c)? };
        let from = a.max(c * crows);
        let to = b.min((c + 1) * crows);
        if !gord_plain_addrs(seg, gr, col, c, &d, memo, (from - c * crows)..(to - c * crows))? {
            let _ = gord_chunk_memo(seg, col, c, memo)?;
        }
        out.extend_from_slice(&memo.addr[(from - c * crows) as usize..(to - c * crows) as usize]);
    }
    Ok(())
}
unsafe fn gord_chunk_keys(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let d = unsafe { gord_dirent(seg, gr, col, c)? };
    let at = c * gr.hdr.crows;
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        if memo.at != at || !memo.compact || !memo.kmin_ok {
            compact_load(seg, gr, col, c, &d, true, memo)?;
        }
    } else {
        let _ = unsafe { gord_keys(seg, gr, col, c, memo)? };
    }
    Ok(())
}
pub(crate) fn gorder_seek(
    seg: Segment<'_>,
    col: c_int,
    range: Range<u32>,
    key: i64,
    after: bool,
    keep: Option<&mut SiftCGOrdBufC>,
) -> Result<u32, SiftError> {
    if let Some(memo) = keep {
        return gord_seek(seg, col, range, key, after, memo);
    }
    let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
    memo.at = u32::MAX;
    gord_seek(seg, col, range, key, after, &mut memo)
}
pub(crate) fn gorder_strkeys(
    seg: Segment<'_>,
    col: c_int,
    collid: u32,
    lo: Option<(&[u8], bool)>,
    hi: Option<(&[u8], bool)>,
) -> Result<Option<(i64, i64)>, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(None);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &*g };
    if gr.hdr.strbytes == 0 || gr.hdr.collid != collid {
        return Ok(None);
    }
    let rlo = match lo {
        None => 0i64,
        Some((s, excl)) => i64::from(gorder_strrank(seg, col, s, excl)?),
    };
    let rhi = match hi {
        None => i64::MAX,
        Some((s, excl)) => i64::from(gorder_strrank(seg, col, s, !excl)?) - 1,
    };
    Ok(Some((rlo, rhi)))
}
pub(crate) fn gorder_count(
    seg: Segment<'_>,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
) -> Result<u32, SiftError> {
    let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
    memo.at = u32::MAX;
    Ok(gorder_span(seg, col, is_str, group, (lo, hi), &mut memo)?.map_or(u32::MAX, |(a, b)| b - a))
}
pub(crate) fn gorder_tids(
    seg: Segment<'_>,
    col: c_int,
    is_str: bool,
    range: (i64, i64),
    limit: u32,
) -> Result<Option<Vec<u64>>, SiftError> {
    let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
    memo.at = u32::MAX;
    let Some((a, b)) = gorder_span(seg, col, is_str, false, range, &mut memo)? else {
        return Ok(None);
    };
    if b - a > limit {
        return Ok(None);
    }
    let mut out = Vec::with_capacity((b - a) as usize);
    gord_addrs(seg, col, a..b, &mut memo, &mut out)?;
    if out.len() > 1 {
        out.sort_unstable();
    }
    Ok(Some(out))
}
pub(crate) fn gorder_tids_keys(
    seg: Segment<'_>,
    col: c_int,
    keys: &[i64],
    limit: u32,
) -> Result<Option<Vec<u64>>, SiftError> {
    let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
    memo.at = u32::MAX;
    let mut acc: Vec<u64> = Vec::with_capacity(limit.min((keys.len() as u32).max(16)) as usize);
    for &key in keys {
        let Some((a, b)) = gorder_span(seg, col, false, false, (key, key), &mut memo)? else {
            return Ok(None);
        };
        if b - a > limit - (acc.len() as u32) {
            return Ok(None);
        }
        gord_addrs(seg, col, a..b, &mut memo, &mut acc)?;
    }
    if acc.len() > 1 {
        acc.sort_unstable();
    }
    Ok(Some(acc))
}
pub(crate) fn gorder_each(
    seg: Segment<'_>,
    col: c_int,
    is_str: bool,
    range: (i64, i64),
    limit: u32,
    mut on_tid: impl FnMut(u64),
) -> Result<bool, SiftError> {
    let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
    memo.at = u32::MAX;
    let Some((a, b)) = gorder_span(seg, col, is_str, false, range, &mut memo)? else {
        return Ok(false);
    };
    if b - a > limit {
        return Ok(false);
    }
    if a < b {
        let Some(g) = gord_leaf(seg, col)? else {
            return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
        };
        // SAFETY: `g` lives in `seg.state().go`.
        let crows = unsafe { (&*g).hdr.crows };
        for c in (a / crows)..=((b - 1) / crows) {
            let from = a.max(c * crows);
            let to = b.min((c + 1) * crows);
            let _ = gord_chunk_memo(seg, col, c, &mut memo)?;
            for i in from..to {
                on_tid(memo.addr[(i - c * crows) as usize]);
            }
        }
    }
    Ok(true)
}
pub(crate) fn gorder_before(
    seg: Segment<'_>,
    col: c_int,
    range: Range<u32>,
    v: i64,
    desc: bool,
    mr: &mut SiftCGOrdBufC,
) -> Result<Option<(u32, u32)>, SiftError> {
    let (vs, ve) = (range.start, range.end);
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(None);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol >= 0
        || gr.hdr.strbytes != 0
        || gr.hdr.vtotal != 0
        || ve > gr.hdr.values
        || !unsafe { gord_probe_ok(seg, gr, col)? }
    {
        return Ok(None);
    }
    if vs >= ve {
        return Ok(Some((0, 0)));
    }
    let crows = gr.hdr.crows;
    let lo = vs / crows + 1;
    let hi = (ve - 1) / crows + 1;
    unsafe { gord_dir_read(seg, gr, col)? };
    let cs = if !desc {
        let cs = sift_host::sort::partition_point_usize(lo as usize, hi as usize, |mid| unsafe {
            seg_gord_dir_first(gr, mid as u32) < v
        }) as u32
            - 1;
        if unsafe { gord_dirent(seg, gr, col, cs)? }.first >= v {
            return Ok(Some((0, 0)));
        }
        cs
    } else {
        let cs = sift_host::sort::partition_point_usize(lo as usize, hi as usize, |mid| unsafe {
            seg_gord_dir_first(gr, mid as u32) <= v
        }) as u32
            - 1;
        if unsafe { gord_dirent(seg, gr, col, cs)? }.first > v {
            return Ok(Some((ve - vs, ve - vs)));
        }
        cs
    };
    let base = cs * crows;
    let d = unsafe { gord_dirent(seg, gr, col, cs)? };
    let (pc, pp) = if (d.pad & SIFT_CGORD_SEEK) != 0 {
        let mv = cgord_chunk_rows(&gr.hdr, cs).min(gr.hdr.values - base);
        let p = base + unsafe { gord_seek_before(seg, gr, col, cs, mv, v, desc, mr)? };
        (p, p)
    } else {
        unsafe { gord_chunk_keys(seg, gr, col, cs, mr)? };
        let m = mr.rows.min(gr.hdr.values - base);
        if !mr.compact {
            let l = mr.key[..m as usize].partition_point(|&km| if desc { km <= v } else { km < v }) as u32;
            (base + l, base + l)
        } else if !desc {
            let (i0, i1) = compact_bounds(mr, 0, m, v, false);
            (base + i0, base + i1)
        } else {
            let (i0, i1) = compact_bounds(mr, 0, m, v, true);
            (base + i1, base + i0)
        }
    };
    let (clo, chi) = if !desc {
        (pc.max(vs).min(ve) - vs, pp.max(vs).min(ve) - vs)
    } else {
        (ve - pc.max(vs).min(ve), ve - pp.max(vs).min(ve))
    };
    Ok(Some((clo, chi)))
}
