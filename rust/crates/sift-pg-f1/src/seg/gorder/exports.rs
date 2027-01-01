//! Global order string rank, grouped TID lookups, and seek/position chunk helpers.
use crate::common::align8;
use crate::seg::gorder::core::{decode_addrs_chunk, gorder_group_at, gorder_range};
use crate::seg::gorder::core_exports::gorder_ngroups;
use crate::seg::gorder::scan::{gord_addrs, gord_seek};
use crate::seg::gorder::sub::{
    gord_dirent, gord_leaf, gord_strs, gorder_group_view, gorder_str, plain_get, plain_leaf, pos_resolve, seek_fence,
    seek_load, seek_window, window_set,
};
use crate::seg::segment::Segment;
use crate::seg::{
    GOrdLeafC, SIFT_CGORD_CAP, SIFT_CGORD_POS, SIFT_CGORD_POS_FIRST, SIFT_CGORD_SEEK, SIFT_CGORD_SUB, SIFT_COL_PAD,
    SiftCGOrdBufC, cgord_chunk_rows, seg_corrupt,
};
use crate::table::col::gorder::meta::sift_cgord_str_order;
use crate::table::col::gorder::read::{SiftCGOrdSeekC, sift_cgord_pos_decode, sift_cgord_seek_fence};
use crate::table::col::gorder::seek::SiftCGOrdDirC;
use core::ffi::c_int;
use core::ops::Range;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub(crate) fn gorder_collation(seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(0);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    Ok(unsafe { (&*g).hdr.collid })
}
pub(crate) fn gorder_strrank(seg: Segment<'_>, col: c_int, s: &[u8], after: bool) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no strings.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.strbytes == 0 {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no strings.")));
    }
    let _ = gord_strs(seg, gr, col)?;
    let (collid, hi) = (gr.hdr.collid, gr.nstr);
    Ok(sift_host::sort::try_partition_point_usize(0, hi as usize, |mid| {
        let (rstr, rlen) = gorder_str(seg, col, mid as u32)?;
        // SAFETY: `rstr` holds `rlen` bytes and `s` is a valid byte slice.
        let cmp = unsafe { sift_cgord_str_order(rstr, rlen, s.as_ptr().cast(), s.len() as u32, collid) };
        Ok(if after { cmp <= 0 } else { cmp < 0 })
    })? as u32)
}
pub(crate) fn gorder_grouped_by(seg: Segment<'_>, col: c_int, gcol: c_int) -> Result<bool, SiftError> {
    Ok(gorder_group_view(seg, col, gcol)? >= 0)
}
pub(crate) fn gorder_tids_group(
    seg: Segment<'_>,
    col: c_int,
    gcol: c_int,
    group: i64,
    (lo, hi): (i64, i64),
    limit: u32,
) -> Result<Option<Vec<u64>>, SiftError> {
    let slot = gorder_group_view(seg, col, gcol)?;
    if slot < 0 {
        return Ok(None);
    }
    let mut memo = Box::new(<SiftCGOrdBufC as FromZeros>::new_zeroed());
    memo.at = u32::MAX;
    let (vs, ve, _, _) = gorder_range(seg, slot, group)?;
    let (mut a, mut b) = (0u32, 0u32);
    if lo <= hi && vs < ve {
        a = gord_seek(seg, slot, vs..ve, lo, false, &mut memo)?;
        b = gord_seek(seg, slot, a..ve, hi, true, &mut memo)?;
    }
    if b - a > limit {
        return Ok(None);
    }
    let mut out = Vec::with_capacity((b - a) as usize);
    gord_addrs(seg, slot, a..b, &mut memo, &mut out)?;
    if out.len() > 1 {
        out.sort_unstable();
    }
    Ok(Some(out))
}
fn find_group_slot(seg: Segment<'_>, gcol: c_int) -> Result<c_int, SiftError> {
    let ncols = seg.columns().len() as c_int;
    for col in 0..ncols {
        let slot = gorder_group_view(seg, col, gcol)?;
        if slot >= 0 {
            return Ok(slot);
        }
    }
    Ok(-1)
}
pub(crate) fn gorder_tids_groups(
    seg: Segment<'_>,
    gcol: c_int,
    set: &[i64],
    limit: u32,
) -> Result<Option<Vec<u64>>, SiftError> {
    let slot = find_group_slot(seg, gcol)?;
    if slot < 0 {
        return Ok(None);
    }
    let mut total = 0u32;
    for &gv in set {
        let (vs, ve, ns, ne) = gorder_range(seg, slot, gv)?;
        total += (ve - vs) + (ne - ns);
        if total > limit {
            return Ok(None);
        }
    }
    let mut memo = Box::new(<SiftCGOrdBufC as FromZeros>::new_zeroed());
    memo.at = u32::MAX;
    let mut out = Vec::with_capacity(total as usize);
    for &gv in set {
        let (vs, ve, ns, ne) = gorder_range(seg, slot, gv)?;
        gord_addrs(seg, slot, vs..ve, &mut memo, &mut out)?;
        gord_addrs(seg, slot, ns..ne, &mut memo, &mut out)?;
    }
    if out.len() > 1 {
        out.sort_unstable();
    }
    Ok(Some(out))
}
pub(crate) fn gorder_tids_group_range(
    seg: Segment<'_>,
    gcol: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
) -> Result<Option<Vec<u64>>, SiftError> {
    let slot = find_group_slot(seg, gcol)?;
    if slot < 0 {
        return Ok(None);
    }
    let end = gorder_ngroups(seg, slot)?;
    let a = sift_host::sort::try_partition_point_usize(0, end as usize, |mid| {
        Ok(gorder_group_at(seg, slot, mid as u32)?.0 < lo)
    })? as u32;
    let b = sift_host::sort::try_partition_point_usize(a as usize, end as usize, |mid| {
        Ok(gorder_group_at(seg, slot, mid as u32)?.0 <= hi)
    })? as u32;
    let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
    if a < b {
        (_, vs, _, ns, _) = gorder_group_at(seg, slot, a)?;
        (_, _, ve, _, ne) = gorder_group_at(seg, slot, b - 1)?;
    }
    let total = (ve - vs) + (ne - ns);
    if total > limit {
        return Ok(None);
    }
    let mut memo = Box::new(<SiftCGOrdBufC as FromZeros>::new_zeroed());
    memo.at = u32::MAX;
    let mut out = Vec::with_capacity(total as usize);
    gord_addrs(seg, slot, vs..ve, &mut memo, &mut out)?;
    gord_addrs(seg, slot, ns..ne, &mut memo, &mut out)?;
    if out.len() > 1 {
        out.sort_unstable();
    }
    Ok(Some(out))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn gord_seek_fill(
    seg: Segment<'_>,
    gr: &GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    p: u32,
    w: u32,
    br: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let pe = p - c * gr.hdr.crows;
    if br.at == c * gr.hdr.crows
        && !br.compact
        && pe.wrapping_sub(br.afrom) < br.an
        && (w != u32::MAX || br.an == br.rows)
    {
        return Ok(());
    }
    let mut s: SiftCGOrdSeekC = FromZeros::new_zeroed();
    let _raw = seek_load(seg, gr, col, c, dr, &mut s, false)?;
    if s.ab.is_null() {
        let more = br.at == c * gr.hdr.crows && !br.compact;
        let n = w.min(if more { (2 * br.an).min(SIFT_CGORD_SUB as u32) } else { SIFT_CGORD_POS_FIRST });
        let (e0, e1) = if w == u32::MAX {
            (0, s.m)
        } else if br.desc {
            ((pe + 1).saturating_sub(n), pe + 1)
        } else {
            (pe, s.m.min(pe + n.max(1)))
        };
        // SAFETY: `s` was initialized by `seek_load` and `_raw` stays alive through this call.
        unsafe { pos_resolve(seg, col, &s, e0, e1, &mut br.key, &mut br.addr)? };
        window_set(gr, c, s.m, e0, e1, br);
        return Ok(());
    }
    let (b0, b1) = if w == u32::MAX {
        (0, s.nb)
    } else if br.desc {
        ((pe + 1).saturating_sub(w) / SIFT_CGORD_SUB as u32, pe / SIFT_CGORD_SUB as u32 + 1)
    } else {
        (pe / SIFT_CGORD_SUB as u32, s.nb.min((pe + w.max(1) - 1) / SIFT_CGORD_SUB as u32 + 1))
    };
    seek_window(gr, col, c, &s, b0, b1, br)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn gord_seek_seek(
    seg: Segment<'_>,
    gr: &GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    range: Range<u32>,
    key: i64,
    after: bool,
    mr: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    let (from, to) = (range.start, range.end);
    let base = c * gr.hdr.crows;
    let mut s: SiftCGOrdSeekC = FromZeros::new_zeroed();
    let _raw = seek_load(seg, gr, col, c, dr, &mut s, true)?;
    // SAFETY: `s` was initialized by `seek_load` and `_raw` stays alive through this call.
    let b = unsafe {
        seek_fence(
            seg,
            col,
            &s,
            (from - base) / SIFT_CGORD_SUB as u32 + 1,
            (to - 1 - base) / SIFT_CGORD_SUB as u32 + 1,
            key,
            after,
        )?
    } - 1;
    let end = to.min(base + (b + 1) * SIFT_CGORD_SUB as u32);
    if s.ab.is_null() {
        let start = from.max(base + b * SIFT_CGORD_SUB as u32) - base;
        let hi = end - base;
        let mut pos = [0i64; SIFT_CGORD_CAP];
        let pg = plain_leaf(seg, col)?;
        let pcol = col - seg.columns().len() as c_int;
        // SAFETY: `s` is initialized and `pos` holds `SIFT_CGORD_CAP`.
        unsafe { sift_cgord_pos_decode(&s, b, pos.as_mut_ptr()) };
        let lo = sift_host::sort::try_partition_point_usize(start as usize, hi as usize, |mid| {
            // SAFETY: `pg` lives in `seg.state().go`.
            let (k, _) = unsafe { plain_get(seg, &mut *pg, pcol, pos[mid] as u64)? };
            Ok(if after { k <= key } else { k < key })
        })? as u32;
        return Ok(base + lo);
    }
    seek_window(gr, col, c, &s, b, b + 1, mr)?;
    let start = from.max(base + b * SIFT_CGORD_SUB as u32);
    let mut ans = end;
    for i in start..end {
        let kv = mr.key[(i - base) as usize];
        if if after { kv > key } else { kv >= key } {
            ans = i;
            break;
        }
    }
    Ok(ans)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gord_seek_before(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
    mv: u32,
    v: i64,
    desc: bool,
    mr: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    let d = unsafe { gord_dirent(seg, gr, col, c)? };
    let mut s: SiftCGOrdSeekC = FromZeros::new_zeroed();
    let _raw = seek_load(seg, gr, col, c, &d, &mut s, true)?;
    let b = sift_cgord_seek_fence(&s, 1, mv.div_ceil(SIFT_CGORD_SUB as u32), v, desc) - 1;
    let end = mv.min((b + 1) * SIFT_CGORD_SUB as u32);
    seek_window(gr, col, c, &s, b, b + 1, mr)?;
    let start = b * SIFT_CGORD_SUB as u32;
    let i = start
        + mr.key[start as usize..end as usize].iter().take_while(|&&kv| if desc { kv <= v } else { kv < v }).count()
            as u32;
    Ok(i)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn gord_pos_head(
    seg: Segment<'_>,
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    w: u32,
    key: &mut [i64],
    addr: &mut [u64],
) -> Result<u32, SiftError> {
    let mut s: SiftCGOrdSeekC = FromZeros::new_zeroed();
    let _raw = seek_load(seg, g, col, c, d, &mut s, false)?;
    let take = w.min(s.m);
    // SAFETY: `s` was initialized by `seek_load` and `_raw` stays alive through this call.
    unsafe { pos_resolve(seg, col, &s, 0, take, key, addr)? };
    Ok(take)
}
pub(crate) fn gord_plain_addrs(
    seg: Segment<'_>,
    gr: &GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    br: &mut SiftCGOrdBufC,
    range: Range<u32>,
) -> Result<bool, SiftError> {
    let (from, to) = (range.start, range.end);
    let m = cgord_chunk_rows(&gr.hdr, c);
    if (dr.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0
        || br.at != c * gr.hdr.crows
        || br.compact
        || br.rows != m
        || br.kfrom != 0
        || br.kn < m
    {
        return Ok(false);
    }
    let klen8 = align8(dr.klen as usize);
    let alen8 = align8(dr.alen as usize);
    let mut raw = vec![0u8; alen8 + SIFT_COL_PAD];
    seg.read(gr.at + u64::from(dr.off) + (klen8 as u64), &mut raw[..alen8])?;
    let mut a0 = from;
    decode_addrs_chunk(seg, col, c, dr, m, &raw, &mut a0, to, br)?;
    br.afrom = from;
    br.an = to - from;
    Ok(true)
}
