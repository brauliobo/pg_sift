//! Safe deletion-vector granule decoding, union merge, and delta-tail parsing
//! algorithms (`r3_f2_gp_ffi/delvec_ffi/{dv_delta,dv_core}.rs`).

use crate::delvec::{
    DvKind, SIFT_DV_BITMAP_BYTES, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32, SIFT_DVG_RLE_MAX_UNIQ,
};

pub const DV_KIND_ARRAY16: u8 = DvKind::Array16 as u8;
pub const DV_KIND_BITMAP: u8 = DvKind::Bitmap as u8;
pub const DV_KIND_ALL_DEAD: u8 = DvKind::AllDead as u8;

/// Structured validation errors mapped to C error strings in `delvec_ffi`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DvDecodeErr {
    AllDeadCnt,
    BmExtra,
    BmCount,
    BadKind,
    BadRow,
    PalOob,
    PalSize,
    PalIdx,
    XmaxOob,
    TailCut,
    TailPad,
    TailBad,
    TailRow,
}

/// Merges two sorted `(row, (xmax, cmax))` arrays into `out_rows` and `out_xmax`,
/// keeping entries from `g` on duplicate row IDs. Returns the merged length.
pub fn dv_gran_merge_union(
    g_rows: &[u16],
    g_xmax: &[(u32, u32)],
    t_rows: &[u16],
    t_xmax: &[(u32, u32)],
    out_rows: &mut [u16],
    out_xmax: &mut [(u32, u32)],
) -> usize {
    let mut a = 0usize;
    let mut i = 0usize;
    let mut k = 0usize;
    while a < g_rows.len() || i < t_rows.len() {
        let take_g = i == t_rows.len() || (a < g_rows.len() && g_rows[a] <= t_rows[i]);
        if take_g {
            if i < t_rows.len() && g_rows[a] == t_rows[i] {
                i += 1;
            }
            out_rows[k] = g_rows[a];
            out_xmax[k] = g_xmax[a];
            a += 1;
        } else {
            out_rows[k] = t_rows[i];
            out_xmax[k] = t_xmax[i];
            i += 1;
        }
        k += 1;
    }
    k
}

/// Decodes a granule's dead row array from `bytes[..end]` (`ALL_DEAD`, `ARRAY16`,
/// or `BITMAP`) and validates strict ascending order within `[0, nr)`.
pub fn dv_decode_granule_rows(
    bytes: &[u8],
    kind: u8,
    payload_off: u32,
    ndead: usize,
    nr: u32,
    out_rows: &mut [u16],
) -> Result<(), DvDecodeErr> {
    let end = bytes.len() as u64;
    let poff = payload_off as usize;
    if kind == DV_KIND_ALL_DEAD {
        if ndead as u32 != nr {
            return Err(DvDecodeErr::AllDeadCnt);
        }
        for (r, dst) in out_rows.iter_mut().take(ndead).enumerate() {
            *dst = r as u16;
        }
    } else if kind == DV_KIND_ARRAY16 && (payload_off as u64) + (ndead as u64) * 2 <= end {
        let src = &bytes[poff..poff + ndead * 2];
        for (dst, ch) in out_rows.iter_mut().take(ndead).zip(src.chunks_exact(2)) {
            *dst = u16::from_ne_bytes([ch[0], ch[1]]);
        }
    } else if kind == DV_KIND_BITMAP && (payload_off as u64) + SIFT_DV_BITMAP_BYTES as u64 <= end {
        let src = &bytes[poff..poff + SIFT_DV_BITMAP_BYTES];
        let mut k = 0u32;
        let mut last = 0u32;
        for (wi, ch) in src.chunks_exact(8).enumerate() {
            let mut w =
                u64::from_ne_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
            while w != 0 {
                let bit = w.trailing_zeros();
                let row = (wi as u32) * 64 + bit;
                if (k as usize) < ndead {
                    out_rows[k as usize] = row as u16;
                }
                last = row;
                k += 1;
                w &= w - 1;
            }
        }
        if k != ndead as u32 || (k > 0 && last >= nr) {
            return Err(if k > ndead as u32 || (k > 0 && last >= nr) {
                DvDecodeErr::BmExtra
            } else {
                DvDecodeErr::BmCount
            });
        }
    } else {
        return Err(DvDecodeErr::BadKind);
    }

    for r in 0..ndead {
        let cur = out_rows[r];
        if (cur as u32) >= nr || (r > 0 && cur <= out_rows[r - 1]) {
            return Err(DvDecodeErr::BadRow);
        }
    }
    Ok(())
}

/// Decodes a granule's `(xmax, cmax)` entries from `bytes[..end]` supporting RLE
/// palette, single-xmax, and dense encodings.
pub fn dv_decode_granule_xmax(
    bytes: &[u8],
    xmax_off: u32,
    single: bool,
    rle: bool,
    ndead: usize,
    out_xmax: &mut [(u32, u32)],
) -> Result<(), DvDecodeErr> {
    if xmax_off == 0 {
        return Ok(());
    }
    let end = bytes.len() as u64;
    let xoff = xmax_off as usize;
    if rle {
        if (xmax_off as u64) + 4 > end {
            return Err(DvDecodeErr::PalOob);
        }
        let nu = u16::from_ne_bytes([bytes[xoff], bytes[xoff + 1]]);
        if nu < 2
            || (nu as usize) > SIFT_DVG_RLE_MAX_UNIQ
            || (xmax_off as u64) + 4 + (nu as u64) * 8 + (ndead as u64) > end
        {
            return Err(DvDecodeErr::PalSize);
        }
        let mut uniq = [(0u32, 0u32); SIFT_DVG_RLE_MAX_UNIQ];
        let pal_start = xoff + 4;
        for (dst, ch) in uniq
            .iter_mut()
            .take(nu as usize)
            .zip(bytes[pal_start..pal_start + (nu as usize) * 8].chunks_exact(8))
        {
            *dst = (
                u32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]),
                u32::from_ne_bytes([ch[4], ch[5], ch[6], ch[7]]),
            );
        }
        let idx_start = pal_start + (nu as usize) * 8;
        for (dst, &ix) in out_xmax
            .iter_mut()
            .take(ndead)
            .zip(&bytes[idx_start..idx_start + ndead])
        {
            if (ix as u16) >= nu {
                return Err(DvDecodeErr::PalIdx);
            }
            *dst = uniq[ix as usize];
        }
        return Ok(());
    }
    let cnt = if single { 1u64 } else { ndead as u64 };
    if (xmax_off as u64) + cnt * 8 > end {
        return Err(DvDecodeErr::XmaxOob);
    }
    if single {
        let s = &bytes[xoff..xoff + 8];
        let entry = (
            u32::from_ne_bytes([s[0], s[1], s[2], s[3]]),
            u32::from_ne_bytes([s[4], s[5], s[6], s[7]]),
        );
        for dst in out_xmax.iter_mut().take(ndead) {
            *dst = entry;
        }
    } else {
        for (dst, ch) in out_xmax
            .iter_mut()
            .take(ndead)
            .zip(bytes[xoff..xoff + ndead * 8].chunks_exact(8))
        {
            *dst = (
                u32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]),
                u32::from_ne_bytes([ch[4], ch[5], ch[6], ch[7]]),
            );
        }
    }
    Ok(())
}

/// Parsed DV delta chunk header normalized to 32-bit granule IDs.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvDeltaChunkParsed {
    pub magic: u16,
    pub nmarks: u16,
    pub granule_id: u32,
    pub chunk_flags: u16,
    pub xmax: u32,
    pub cmax: u32,
    pub hdr_bytes: usize,
    pub total_bytes: u32,
}

#[inline]
const fn dv_chunk16_bytes(nmarks: u16) -> u32 {
    16 + ((((nmarks as u32) * 2) + 3) & !3)
}

#[inline]
const fn dv_chunk32_bytes(nmarks: u16) -> u32 {
    20 + ((((nmarks as u32) * 2) + 3) & !3)
}

#[inline]
fn ne_u16(b: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([b[off], b[off + 1]])
}

#[inline]
fn ne_u32(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Parses a DV delta tail chunk header (16-bit or 32-bit granule ID form) from `buf`.
pub fn dv_decode_delta_chunk_hdr(buf: &[u8]) -> Result<DvDeltaChunkParsed, DvDecodeErr> {
    if buf.len() < 2 {
        return Err(DvDecodeErr::TailCut);
    }
    let magic = ne_u16(buf, 0);
    let is32 = match magic {
        SIFT_DV_DELTA_MAGIC => false,
        SIFT_DV_DELTA_MAGIC32 => true,
        _ => return Err(DvDecodeErr::TailBad),
    };
    let hdr_bytes = if is32 { 20 } else { 16 };
    if buf.len() < hdr_bytes {
        return Err(DvDecodeErr::TailCut);
    }
    let (nmarks, granule_id, chunk_flags, pad, xmax, cmax, total_bytes) = if is32 {
        let nm = ne_u16(buf, 2);
        (
            nm,
            ne_u32(buf, 4),
            ne_u16(buf, 8),
            ne_u16(buf, 10),
            ne_u32(buf, 12),
            ne_u32(buf, 16),
            dv_chunk32_bytes(nm),
        )
    } else {
        let gid = ne_u16(buf, 2) as u32;
        let nm = ne_u16(buf, 4);
        (
            nm,
            gid,
            ne_u16(buf, 6),
            0,
            ne_u32(buf, 8),
            ne_u32(buf, 12),
            dv_chunk16_bytes(nm),
        )
    };
    if pad != 0 {
        return Err(DvDecodeErr::TailPad);
    }
    Ok(DvDeltaChunkParsed {
        magic,
        nmarks,
        granule_id,
        chunk_flags,
        xmax,
        cmax,
        hdr_bytes,
        total_bytes,
    })
}

/// Decodes and validates strictly increasing row indices of a delta chunk.
pub fn dv_decode_delta_chunk_rows(
    row_bytes: &[u8],
    nmarks: usize,
    grows: u16,
) -> Result<Vec<u16>, DvDecodeErr> {
    if row_bytes.len() < nmarks * 2 {
        return Err(DvDecodeErr::TailCut);
    }
    let mut rows = Vec::with_capacity(nmarks);
    for (r, ch) in row_bytes[..nmarks * 2].chunks_exact(2).enumerate() {
        let v = u16::from_ne_bytes([ch[0], ch[1]]);
        if v >= grows || (r > 0 && v <= rows[r - 1]) {
            return Err(DvDecodeErr::TailRow);
        }
        rows.push(v);
    }
    Ok(rows)
}

/// Minimum delta-tail bytes before consolidation triggers (`SIFT_DV_CONSOLIDATE_TAIL_BYTES`).
pub const DV_CONSOLIDATE_TAIL_BYTES: u32 = 1024;

/// Checks whether a DV delta tail is valid and warrants consolidation (`r3_tail_stamp`).
/// Returns `None` if corrupt, `Some(true)` if consolidation is due, `Some(false)` otherwise.
#[inline]
pub const fn dv_tail_needs_consolidate(
    magic_ok: bool,
    ver_ok: bool,
    has_tail: bool,
    pad: u32,
    stream_len: u32,
    dv_nblocks: u32,
) -> Option<bool> {
    if !magic_ok || !ver_ok || (has_tail && (pad < 72 || pad > stream_len || (pad & 3) != 0)) {
        return None;
    }
    if !has_tail {
        return Some(false);
    }
    let payload_cap = (dv_nblocks as u64) * 8152;
    Some(
        stream_len - pad >= DV_CONSOLIDATE_TAIL_BYTES
            || (stream_len as u64) > (payload_cap / 4) * 3,
    )
}

/// Computes `(time_min, time_max)` over dirty granules of a deletion vector (`sift_r3_dv_set_meta_try`).
pub fn dv_dirty_zone_bounds(
    dirty_gids: &[u32],
    ngranules: u32,
    zone_at: impl Fn(u32) -> (i64, i64, u32),
    zone_none_flag: u32,
) -> (i64, i64) {
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for &g in dirty_gids {
        if g < ngranules {
            let (zmin, zmax, flags) = zone_at(g);
            if (flags & zone_none_flag) == 0 {
                if zmin < lo {
                    lo = zmin;
                }
                if zmax > hi {
                    hi = zmax;
                }
            }
        }
    }
    (lo, hi)
}
