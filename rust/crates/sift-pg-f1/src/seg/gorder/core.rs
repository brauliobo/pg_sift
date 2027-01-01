//! Global order chunk decoding, compact key probing, and group directory lookups.
use crate::common::align8;
use crate::seg::gorder::exports::{gord_pos_head, gord_seek_fill};
use crate::seg::gorder::sub::{gord_dirent, gord_gat, gord_leaf};
use crate::seg::probe::{SegmentHeapProbe, probe_close, probe_key, probe_ok, probe_open};
use crate::seg::segment::Segment;
use crate::seg::{
    GOrdLeafC, SIFT_CGORD_COMPACT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_COL_PAD, SiftCGOrdBufC, cgord_anchor_bytes,
    cgord_anchors, cgord_chunk_rows, seg_corrupt,
};
use crate::table::col::gorder::dec::{
    SiftCgordDecodeAddrsArgs, SiftCgordDecodeArgs, SiftCgordDecodeCompactArgs, sift_cgord_decode,
    sift_cgord_decode_addrs, sift_cgord_decode_compact, sift_cgord_decode_keys, sift_cgord_group_bounds,
};
pub(crate) use crate::table::col::gorder::read::SIFT_CGORD_GRPENT;
use crate::table::col::gorder::read::{sift_cgord_grp_span, sift_cgord_grp_unpack};
use crate::table::col::gorder::seek::{SiftCGOrdDirC, SiftCGOrdGrpC};
use crate::table::col::gquant::sift_gq_kmax;
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) const SIFT_CGORD_GRP_EAGER: u64 = 1_048_576;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_col_gorder_decoded: i64;
}
#[inline]
pub(crate) fn gord_decoded(_n: u32) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_col_gorder_decoded += i64::from(_n)
    };
}
pub(crate) unsafe fn gord_probe_ok(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int) -> Result<bool, SiftError> {
    if gr.hdr.quant == 0 {
        return Ok(true);
    }
    if gr.probe == 0 {
        let ok = probe_ok(seg, gr, col)?;
        gr.probe = if ok { 1 } else { -1 };
    }
    Ok(gr.probe > 0)
}
pub(crate) fn gorder_slot(seg: Segment<'_>, col: c_int, grouped: bool) -> Result<c_int, SiftError> {
    let ncols = seg.columns().len() as c_int;
    if grouped && let Some(g) = gord_leaf(seg, ncols + col)? {
        // SAFETY: `g` lives in `seg.state().go`.
        return Ok(if unsafe { gord_probe_ok(seg, &mut *g, ncols + col)? } { ncols + col } else { -1 });
    }
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(-1);
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if (gr.hdr.gcol >= 0) == grouped && unsafe { gord_probe_ok(seg, gr, col)? } { Ok(col) } else { Ok(-1) }
}
pub(crate) struct GOrdProbeGuard(*mut SegmentHeapProbe);
impl GOrdProbeGuard {
    pub(crate) unsafe fn open(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int) -> Result<Self, SiftError> {
        let h = if gr.hdr.quant != 0 && unsafe { gord_probe_ok(seg, gr, col)? } {
            probe_open(seg, gr, col)?
        } else {
            ptr::null_mut()
        };
        Ok(Self(h))
    }
    pub(crate) fn key(&self, addr: u64, out: &mut i64) -> Result<bool, SiftError> {
        // SAFETY: `self.0` was opened by `probe_open` and is live until drop.
        let Some(pr) = (unsafe { self.0.as_ref() }) else {
            return Ok(false);
        };
        match unsafe { probe_key(pr, addr)? } {
            Some(k) => {
                *out = k;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    pub(crate) fn close(mut self) -> Result<(), SiftError> {
        let h = self.0;
        self.0 = ptr::null_mut();
        if !h.is_null() {
            // SAFETY: `h` was opened by `probe_open` and is closed once.
            unsafe { probe_close(h)? };
        }
        Ok(())
    }
}
impl Drop for GOrdProbeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { probe_close(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}
pub(crate) fn compact_probe(
    pr: &GOrdProbeGuard,
    buf: &SiftCGOrdBufC,
    i: u32,
    key: &mut i64,
) -> Result<bool, SiftError> {
    let idx = i as usize;
    let lo = buf.kmin[idx];
    let hi = if i == 0 { lo } else { sift_gq_kmax(lo, buf.sh) };
    *key = lo;
    if lo == hi {
        return Ok(true);
    }
    let mut k = 0i64;
    if !pr.key(buf.addr[idx], &mut k)? {
        return Ok(false);
    }
    *key = lo.max(hi.min(k));
    Ok(true)
}
pub(crate) fn compact_key(pr: &GOrdProbeGuard, buf: &mut SiftCGOrdBufC, i: u32) -> Result<i64, SiftError> {
    let idx = i as usize;
    if ((buf.exact[idx / 64] >> (idx % 64)) & 1) == 0 {
        let mut k = 0i64;
        if !compact_probe(pr, buf, i, &mut k)? {
            k = if i == 0 {
                buf.kmin[0]
            } else {
                let prev = compact_key(pr, buf, i - 1)?;
                buf.kmin[idx].max(prev)
            };
        }
        buf.key[idx] = k;
        buf.exact[idx / 64] |= 1u64 << (idx % 64);
    }
    Ok(buf.key[idx])
}
pub(crate) fn compact_load(
    seg: Segment<'_>,
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    keys: bool,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let m = cgord_chunk_rows(&g.hdr, c);
    let nan = cgord_anchors(d.pad);
    let klen8 = align8(d.klen as usize);
    let front = klen8 + align8(d.alen as usize);
    let anc = cgord_anchor_bytes(nan) as usize;
    let mut raw = vec![0u8; front + anc + SIFT_COL_PAD];
    seg.read(g.at + u64::from(d.off), &mut raw[..front + anc])?;
    // SAFETY: `raw` holds `front + anc + SIFT_COL_PAD` bytes; `buf` arrays hold `SIFT_CGORD_CAP >= m`.
    let (ok, bounds_ok) = unsafe {
        let ok = sift_cgord_decode_compact(SiftCgordDecodeCompactArgs {
            _mcxt: seg.mcxt,
            kb: raw.as_ptr(),
            klen: d.klen,
            ab: raw.as_ptr().add(klen8),
            alen: d.alen,
            pad: d.pad,
            m,
            first: d.first,
            w: m,
            kmin: if keys { buf.kmin.as_mut_ptr() } else { ptr::null_mut() },
            sh: &mut buf.sh,
            addr: buf.addr.as_mut_ptr(),
        });
        buf.exact.fill(0);
        let bounds_ok = !keys
            || nan == 0
            || sift_cgord_group_bounds(
                buf.kmin.as_mut_ptr(),
                buf.key.as_mut_ptr(),
                buf.exact.as_mut_ptr(),
                m,
                d.first,
                raw.as_ptr().add(front),
                nan,
            );
        (ok, bounds_ok)
    };
    if !ok || !bounds_ok {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
    }
    buf.at = c * g.hdr.crows;
    buf.rows = m;
    buf.cm = m;
    buf.afrom = 0;
    buf.an = m;
    buf.compact = true;
    buf.kmin_ok = keys;
    buf.kfrom = 0;
    buf.kn = 0;
    Ok(())
}
pub(crate) unsafe fn compact_resolve(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    buf: &mut SiftCGOrdBufC,
    i: u32,
) -> Result<(), SiftError> {
    let idx = i as usize;
    if ((buf.exact[idx / 64] >> (idx % 64)) & 1) == 0 {
        let pr = unsafe { GOrdProbeGuard::open(seg, gr, col)? };
        let _ = compact_key(&pr, buf, i)?;
        pr.close()?;
    }
    buf.kfrom = i;
    buf.kn = 1;
    Ok(())
}
pub(crate) unsafe fn compact_all(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    compact_load(seg, gr, col, c, d, true, buf)?;
    let pr = unsafe { GOrdProbeGuard::open(seg, gr, col)? };
    for i in 0..buf.rows {
        let _ = compact_key(&pr, buf, i)?;
    }
    pr.close()?;
    buf.kfrom = 0;
    buf.kn = buf.rows;
    Ok(())
}
pub(crate) fn gorder_head(
    seg: Segment<'_>,
    col: c_int,
    c: u32,
    w: u32,
    key: &mut [i64],
    addr: &mut [u64],
) -> Result<u32, SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no chunk {c}.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if c >= gr.hdr.chunks {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no chunk {c}.")));
    }
    let d = unsafe { gord_dirent(seg, gr, col, c)? };
    let m = cgord_chunk_rows(&gr.hdr, c);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        let mut all: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
        unsafe { compact_all(seg, gr, col, c, &d, &mut all)? };
        let take = w.min(m) as usize;
        key[..take].copy_from_slice(&all.key[..take]);
        addr[..take].copy_from_slice(&all.addr[..take]);
        return Ok(take as u32);
    }
    if (d.pad & SIFT_CGORD_POS) != 0 {
        return gord_pos_head(seg, gr, col, c, &d, w, key, addr);
    }
    let klen8 = align8(d.klen as usize);
    let alen8 = align8(d.alen as usize);
    let mut buf = vec![0u8; klen8 + alen8 + SIFT_COL_PAD];
    seg.read(gr.at + u64::from(d.off), &mut buf[..klen8 + alen8])?;
    // SAFETY: `buf` holds `klen8 + alen8 + SIFT_COL_PAD` bytes; `key`/`addr` have room for `w.min(m)`.
    let ok = unsafe {
        sift_cgord_decode(SiftCgordDecodeArgs {
            mcxt: seg.mcxt,
            kb: buf.as_ptr(),
            klen: d.klen,
            ab: buf.as_ptr().add(klen8),
            alen: d.alen,
            pad: d.pad,
            m,
            first: d.first,
            w,
            key: key.as_mut_ptr(),
            addr: addr.as_mut_ptr(),
        })
    };
    if !ok {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
    }
    let take = w.min(m);
    gord_decoded(take);
    Ok(take)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn gord_window(
    seg: Segment<'_>,
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    p: u32,
    w: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let at = c * g.hdr.crows;
    let m = cgord_chunk_rows(&g.hdr, c);
    let i0 = p - at;
    let len = w.max(1);
    let e = if buf.desc { i0 + 1 } else { m.min(i0 + len) };
    let mut a0 = if buf.desc { e.saturating_sub(len) } else { i0 };
    let same = buf.at == at && !buf.compact && buf.rows == m;
    let klen8 = align8(d.klen as usize);
    let alen8 = align8(d.alen as usize);
    let mut raw = vec![0u8; klen8 + alen8 + SIFT_COL_PAD];
    seg.read(g.at + u64::from(d.off), &mut raw[..klen8 + alen8])?;
    let mcxt = seg.mcxt;
    if !same || buf.cm < e {
        // SAFETY: `raw` holds `klen8` key bytes; `buf.key` holds `SIFT_CGORD_CAP >= e`.
        unsafe { sift_cgord_decode_keys(mcxt, raw.as_ptr(), d.klen, m, e, buf.key.as_mut_ptr()) };
        gord_decoded(e);
        buf.cm = e;
    }
    decode_addrs_chunk(seg, col, c, d, m, &raw[klen8..], &mut a0, e, buf)?;
    buf.at = at;
    buf.rows = m;
    buf.afrom = a0;
    buf.an = e - a0;
    buf.compact = false;
    buf.kfrom = 0;
    buf.kn = buf.cm;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_addrs_chunk(
    seg: Segment<'_>,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    m: u32,
    ab: &[u8],
    a0: &mut u32,
    a1: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    // SAFETY: `ab` holds `align8(d.alen) + SIFT_COL_PAD` bytes; `buf.key`/`buf.addr` hold `SIFT_CGORD_CAP >= a1`.
    let ok = unsafe {
        sift_cgord_decode_addrs(SiftCgordDecodeAddrsArgs {
            _mcxt: seg.mcxt,
            ab: ab.as_ptr(),
            alen: d.alen,
            pad: d.pad,
            m,
            key: buf.key.as_ptr(),
            a0,
            a1,
            addr: buf.addr.as_mut_ptr(),
        })
    };
    if !ok {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
    }
    Ok(())
}
pub(crate) fn gord_fill(
    seg: Segment<'_>,
    col: c_int,
    p: u32,
    w: u32,
    keys: bool,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    let crows = gr.hdr.crows;
    let c = p / crows;
    let d = unsafe { gord_dirent(seg, gr, col, c)? };
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        if buf.at != c * crows || !buf.compact || (keys && !buf.kmin_ok) {
            compact_load(seg, gr, col, c, &d, keys, buf)?;
        }
        if keys && (p - buf.at).wrapping_sub(buf.kfrom) >= buf.kn {
            unsafe { compact_resolve(seg, gr, col, buf, p - buf.at)? };
        }
        return Ok(());
    }
    if (d.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
        return gord_seek_fill(seg, gr, col, c, &d, p, w, buf);
    }
    if w == u32::MAX {
        buf.at = c * crows;
        buf.rows = cgord_chunk_rows(&gr.hdr, c);
        buf.cm = gorder_head(seg, col, c, u32::MAX, &mut buf.key, &mut buf.addr)?;
        buf.afrom = 0;
        buf.an = buf.cm;
        buf.compact = false;
        buf.kfrom = 0;
        buf.kn = buf.cm;
        return Ok(());
    }
    gord_window(seg, gr, col, c, &d, p, w, buf)
}
pub(crate) unsafe fn gord_grp_read(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    i: u32,
    out: &mut [SiftCGOrdGrpC],
) -> Result<(), SiftError> {
    let at = gr.at + unsafe { gord_gat(seg, gr, col)? };
    if gr.hdr.gbits == 0 {
        return seg.read(at + u64::from(i) * SIFT_CGORD_GRPENT, out);
    }
    if !gr.gfirst_ok {
        gr.gfirst = seg.read_one(at)?;
        gr.gfirst_ok = true;
    }
    let (mut off, mut len) = (0u64, 0u32);
    // SAFETY: `gr.hdr` is valid; `out` has room for `out.len()` groups.
    unsafe {
        sift_cgord_grp_span(&gr.hdr, i, out.len() as u32, &mut off, &mut len);
        let mut win = vec![0u8; len as usize];
        seg.read(at + off, &mut win)?;
        sift_cgord_grp_unpack(&gr.hdr, gr.gfirst, i, out.len() as u32, win.as_ptr(), out.as_mut_ptr());
    }
    Ok(())
}
pub(crate) fn gord_group_table(seg: Segment<'_>, col: c_int) -> Result<(), SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Ok(());
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol < 0 || !gr.grps.is_null() || gr.hdr.ngroups == 0 || gr.hdr.gbits != 0 {
        return Ok(());
    }
    let n = gr.hdr.ngroups as usize;
    let bytes = n * size_of::<SiftCGOrdGrpC>();
    // SAFETY: `seg.mcxt` is live; `dst` holds `n` `SiftCGOrdGrpC` entries for the segment lifetime.
    unsafe {
        let dst: *mut SiftCGOrdGrpC = host_alloc(seg.mcxt, bytes, 8, false).cast();
        gord_grp_read(seg, gr, col, 0, sift_pg_base::guard::opt_slice_mut(dst, n))?;
        gr.grps = dst.cast();
    }
    Ok(())
}
pub(crate) fn gorder_range(seg: Segment<'_>, col: c_int, group: i64) -> Result<(u32, u32, u32, u32), SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} is not there.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol < 0 {
        return Ok((0, gr.hdr.values, gr.hdr.values, gr.hdr.entries));
    }
    let (mut lo, mut hi) = (0u32, gr.hdr.ngroups);
    if gr.grps.is_null() {
        gr.gprobes += 1;
        if gr.gprobes > 1 && u64::from(gr.hdr.ngroups) * SIFT_CGORD_GRPENT <= SIFT_CGORD_GRP_EAGER {
            gord_group_table(seg, col)?;
        }
    }
    let grps: *const SiftCGOrdGrpC = gr.grps.cast();
    // SAFETY: `grps` is null or holds `gr.hdr.ngroups` entries in `seg.mcxt`.
    let grps_sl = unsafe { opt_slice(grps, gr.hdr.ngroups as usize) };
    if !grps_sl.is_empty() {
        let (start, stop) = (i64::from(gr.ghint) + 1, i64::from(gr.ghint) - 1);
        let mut c = start;
        while c >= stop {
            if c >= 0 && (c as u32) < hi && grps_sl[c as usize].group == group {
                lo = c as u32;
                hi = lo;
                break;
            }
            c -= 1;
        }
    }
    lo = sift_host::sort::try_partition_point_usize(lo as usize, hi as usize, |mid| {
        let e = if !grps_sl.is_empty() {
            grps_sl[mid]
        } else {
            let mut one = [SiftCGOrdGrpC::default()];
            unsafe { gord_grp_read(seg, gr, col, mid as u32, &mut one)? };
            one[0]
        };
        Ok(e.group < group)
    })? as u32;
    if lo < gr.hdr.ngroups {
        let e = if !grps_sl.is_empty() {
            grps_sl[lo as usize]
        } else {
            let mut one = [SiftCGOrdGrpC::default()];
            unsafe { gord_grp_read(seg, gr, col, lo, &mut one)? };
            one[0]
        };
        if e.group == group {
            if u64::from(e.vstart) + u64::from(e.vcount) > u64::from(gr.hdr.values)
                || e.nstart < gr.hdr.values
                || u64::from(e.nstart) + u64::from(e.ncount) > u64::from(gr.hdr.entries)
            {
                return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed group.")));
            }
            gr.ghint = lo;
            return Ok((e.vstart, e.vstart + e.vcount, e.nstart, e.nstart + e.ncount));
        }
    }
    Ok((0, 0, 0, 0))
}
pub(crate) fn gorder_group_at(seg: Segment<'_>, col: c_int, gi: u32) -> Result<(i64, u32, u32, u32, u32), SiftError> {
    let Some(g) = gord_leaf(seg, col)? else {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no group {gi}.")));
    };
    // SAFETY: `g` lives in `seg.state().go`.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol < 0 || gi >= gr.hdr.ngroups {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no group {gi}.")));
    }
    if u64::from(gr.hdr.ngroups) * SIFT_CGORD_GRPENT <= SIFT_CGORD_GRP_EAGER {
        gord_group_table(seg, col)?;
    }
    let e = if !gr.grps.is_null() {
        let grps: *const SiftCGOrdGrpC = gr.grps.cast();
        // SAFETY: `grps` holds `gr.hdr.ngroups` entries in `seg.mcxt`.
        unsafe { opt_slice(grps, gr.hdr.ngroups as usize)[gi as usize] }
    } else {
        let mut one = [SiftCGOrdGrpC::default()];
        unsafe { gord_grp_read(seg, gr, col, gi, &mut one)? };
        one[0]
    };
    if u64::from(e.vstart) + u64::from(e.vcount) > u64::from(gr.hdr.values)
        || e.nstart < gr.hdr.values
        || u64::from(e.nstart) + u64::from(e.ncount) > u64::from(gr.hdr.entries)
    {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed group.")));
    }
    Ok((e.group, e.vstart, e.vstart + e.vcount, e.nstart, e.nstart + e.ncount))
}
