//! Byte-plane transposition, plane-span extraction, and L1 exact-member delta
//! transposition for Format 2 scope chunk streams matching
//! `src/col/f2/scope/{chunk_planes.c,chunk_plane_spans.c,chunk_pack.c,chunk_part_pack.c}`.

use sift_f2_cube::shape::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_META_MAGIC, SIFT_SMETA_TOPK_WIDE,
};
use sift_f2_cube::wire::{
    L1_NODE_SIZE, L2_ROOT_SIZE, META_HEADER_SIZE, SEC_ENTRY_SIZE, SiftScopeSecEntry,
    SiftScopeTrailer, TRAILER_SIZE,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::{corrupt, le, range_within};

pub const SIFT_SCOPE_SECTIONS_CAP: usize = 32;
pub const SIFT_SEC_FOOTER_OFF64: u32 = 1u32 << 0;
pub const SIFT_SEC_TOPK_BLOCKS: u16 = 1u16 << 1;

const L0_SLICE_ENTRY_SIZE: u32 = 32;
const TOPK_ENTRY_SIZE: u32 = 12;
const TOPK_ENTRY_WIDE_SIZE: u32 = 16;
const TOPK_BLOCK_SIZE: u64 = 16;
const ENT_ROUTE_HDR_SIZE: usize = 32;
const SIFT_ENT_ROUTE_MAGIC: u32 = 0x4552_5436; // "ERT6"
const SIFT_ENT_ROUTE_VER: u16 = 1;

/// 12-byte on-disk plane-transposition span descriptor (`ScopePlaneSpan`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}

impl ScopePlaneSpan {
    pub const WIRE_SIZE: usize = 12;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.nrec.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopePlaneSpan"));
        }
        Ok(Self {
            off: le::u32_at(bytes, 0),
            nrec: le::u32_at(bytes, 4),
            width: le::u32_at(bytes, 8),
        })
    }
}

/// Validates that every plane span has non-zero width and lies within `rawlen`
/// (`sift_scope_spans_valid`).
pub fn spans_valid(spans: &[ScopePlaneSpan], rawlen: u64) -> bool {
    for s in spans {
        if s.width == 0 {
            return false;
        }
        let Some(bytes) = u64::from(s.nrec).checked_mul(u64::from(s.width)) else {
            return false;
        };
        if !range_within(u64::from(s.off), bytes, rawlen) {
            return false;
        }
    }
    true
}

/// Byte-plane transposition matching `sift_scope_planes_move`.
///
/// - `put == true`: transposes `(nrec rows x width cols)` -> `(width planes x nrec bytes)`.
/// - `put == false`: inverse transposes `(width planes x nrec bytes)` -> `(nrec rows x width cols)`.
pub fn planes_move(dst: &mut [u8], src: &[u8], nrec: usize, width: usize, put: bool) {
    let rows = if put { nrec } else { width };
    let cols = if put { width } else { nrec };
    let total = rows * cols;
    if total == 0 {
        return;
    }
    if rows == 1 || cols == 1 {
        dst[..total].copy_from_slice(&src[..total]);
        return;
    }
    for r in 0..rows {
        let srow = &src[r * cols..(r + 1) * cols];
        for (c, &b) in srow.iter().enumerate() {
            dst[c * rows + r] = b;
        }
    }
}

fn clip_span(s: ScopePlaneSpan, off: u64, len: u32) -> Option<(u32, u32)> {
    let s_off = u64::from(s.off);
    let s_width = u64::from(s.width);
    let s_end = s_off.checked_add(u64::from(s.nrec).checked_mul(s_width)?)?;
    let end_off = off.checked_add(u64::from(len))?;
    if end_off <= s_off || off >= s_end || s.width == 0 {
        return None;
    }
    let first = if off <= s_off {
        0u32
    } else {
        ((off - s_off).div_ceil(s_width)) as u32
    };
    let end = u64::from(s.nrec).min((end_off - s_off) / s_width) as u32;
    if end > first && end - first >= 2 {
        Some((first, end))
    } else {
        None
    }
}

/// Applies forward (`put = true`) or inverse (`put = false`) byte-plane
/// transposition for all spans intersecting `[off, off + len)`.
/// Returns `true` iff at least one span was transposed (in which case `dst`
/// holds the complete transformed slice).
pub fn chunk_planes(
    dst: &mut [u8],
    src: &[u8],
    off: u64,
    len: u32,
    spans: &[ScopePlaneSpan],
    put: bool,
) -> bool {
    let mut moved = false;
    let len_usize = len as usize;
    for &s in spans {
        let Some((first, end)) = clip_span(s, off, len) else {
            continue;
        };
        if !moved {
            dst[..len_usize].copy_from_slice(&src[..len_usize]);
            moved = true;
        }
        let at = (u64::from(s.off) + u64::from(first) * u64::from(s.width) - off) as usize;
        let nrec = (end - first) as usize;
        let width = s.width as usize;
        let bytes = nrec * width;
        planes_move(
            &mut dst[at..at + bytes],
            &src[at..at + bytes],
            nrec,
            width,
            put,
        );
    }
    moved
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct ClipSpan {
    at: u32,
    nrec: u32,
    width: u32,
}

fn collect_clipped_spans(off: u64, len: u32, spans: &[ScopePlaneSpan]) -> Vec<ClipSpan> {
    let mut out = Vec::new();
    for &s in spans {
        if let Some((first, end)) = clip_span(s, off, len) {
            let at = (u64::from(s.off) + u64::from(first) * u64::from(s.width) - off) as u32;
            out.push(ClipSpan {
                at,
                nrec: end - first,
                width: s.width,
            });
        }
    }
    out
}

/// Checks whether two raw ranges have identical relative clipped plane-span
/// layouts, enabling verbatim compressed chunk reuse across refreshes.
pub fn spans_match_relative(
    old_off: u64,
    new_off: u64,
    len: u32,
    old_spans: &[ScopePlaneSpan],
    new_spans: &[ScopePlaneSpan],
) -> bool {
    collect_clipped_spans(old_off, len, old_spans) == collect_clipped_spans(new_off, len, new_spans)
}

/// Applies forward (`put = true`) or inverse (`put = false`) delta + 8-plane
/// transposition to sorted exact-member arrays referenced by `SEC_SCOPE_L1`
/// nodes (`sift_scope_l1_exact_delta`).
pub fn l1_exact_delta(
    dst: &mut [u8],
    src: &[u8],
    off: u64,
    len: u32,
    cold_end: u64,
    spans: &[ScopePlaneSpan],
    put: bool,
) -> bool {
    let Some(l1_span) = spans
        .iter()
        .copied()
        .find(|s| s.width == L1_NODE_SIZE as u32 && u64::from(s.off) < cold_end)
    else {
        return false;
    };
    if l1_span.nrec == 0 {
        return false;
    }
    let l1_span_off = u64::from(l1_span.off);
    let footer_off = l1_span_off + u64::from(l1_span.nrec) * (L1_NODE_SIZE as u64);
    let end_off = off + u64::from(len);
    if l1_span_off < off || footer_off + 16 > end_off {
        return false;
    }
    let f_rel = (footer_off - off) as usize;
    let footer_nrec = le::u32_at(src, f_rel);
    let footer_flags = le::u32_at(src, f_rel + 4);
    let pool_len = le::u64_at(src, f_rel + 8);
    if footer_nrec != l1_span.nrec
        || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0
        || pool_len > l1_span_off
    {
        return false;
    }
    let padded_pool = (pool_len + 7) & !7;
    if padded_pool > l1_span_off {
        return false;
    }
    let l1_off = l1_span_off - padded_pool;
    if l1_off < off {
        return false;
    }

    let len_usize = len as usize;
    let mut moved = false;
    let mut tmp = Vec::<u64>::new();
    for r in 0..l1_span.nrec {
        let nd_rel = (l1_span_off - off) as usize + (r as usize) * L1_NODE_SIZE;
        // SiftScopeL1Node layout: flags @ 8, bloom_off @ 32, bloom_len @ 36
        let nd_flags = le::u32_at(src, nd_rel + 8);
        let bloom_off = le::u32_at(src, nd_rel + 32);
        let bloom_len = le::u32_at(src, nd_rel + 36);
        if bloom_len == 0 || (nd_flags & SIFT_L1_HAS_BLOOM) != 0 || (bloom_len & 7) != 0 {
            continue;
        }
        let nm = (bloom_len / 8) as usize;
        if nm <= 1 || u64::from(bloom_off) + u64::from(bloom_len) > pool_len {
            continue;
        }
        if !moved {
            dst[..len_usize].copy_from_slice(&src[..len_usize]);
            moved = true;
        }
        let at = (l1_off + u64::from(bloom_off) - off) as usize;
        tmp.clear();
        tmp.resize(nm, 0);
        if put {
            let mut prev = 0u64;
            for (j, slot) in tmp.iter_mut().enumerate() {
                let v = le::u64_at(src, at + j * 8);
                *slot = v.wrapping_sub(prev);
                prev = v;
            }
            for (j, &val) in tmp.iter().enumerate() {
                let bytes = val.to_le_bytes();
                for (b, &byte) in bytes.iter().enumerate() {
                    dst[at + b * nm + j] = byte;
                }
            }
        } else {
            let mut acc = 0u64;
            for (j, slot) in tmp.iter_mut().enumerate() {
                let mut bytes = [0u8; 8];
                for (b, byte) in bytes.iter_mut().enumerate() {
                    *byte = src[at + b * nm + j];
                }
                *slot = u64::from_le_bytes(bytes);
            }
            for (j, &delta) in tmp.iter().enumerate() {
                acc = acc.wrapping_add(delta);
                le::put_u64_at(dst, at + j * 8, acc);
            }
        }
    }
    moved
}

fn footer_span_sec(
    raw_obj: &[u8],
    e: SiftScopeSecEntry,
    width: u32,
) -> Result<Option<ScopePlaneSpan>, SiftError> {
    if e.len < 16 {
        return Err(corrupt("scope footer section shorter than 16 bytes"));
    }
    let foot_at = (e.off + e.len - 16) as usize;
    let nrec = le::u32_at(raw_obj, foot_at);
    let flags = le::u32_at(raw_obj, foot_at + 4);
    let extra = if (flags & SIFT_SEC_FOOTER_OFF64) != 0 {
        u64::from(nrec) * 4
    } else {
        0
    };
    let span_bytes = u64::from(nrec) * u64::from(width);
    if span_bytes > e.len - 16 || extra > e.len - 16 - span_bytes {
        return Err(corrupt("scope footer span exceeds section length"));
    }
    let span_off = e.off + e.len - 16 - extra - span_bytes;
    if span_off <= u64::from(u32::MAX) && span_bytes <= u64::from(u32::MAX) - span_off {
        Ok(Some(ScopePlaneSpan {
            off: span_off as u32,
            nrec,
            width,
        }))
    } else {
        Ok(None)
    }
}

/// Parses and validates an `SCM6` trailer and returns `(trailer, section_entries)`.
pub(crate) fn parse_raw_scope_sections(
    raw_obj: &[u8],
) -> Result<(SiftScopeTrailer, Vec<SiftScopeSecEntry>), SiftError> {
    if raw_obj.len() < TRAILER_SIZE {
        return Err(corrupt("scope object truncated before trailer"));
    }
    let tr = SiftScopeTrailer::decode(&raw_obj[raw_obj.len() - TRAILER_SIZE..])?;
    let total = raw_obj.len() as u64;
    if tr.magic != SIFT_SCOPE_META_MAGIC
        || (tr.nsec as usize) > SIFT_SCOPE_SECTIONS_CAP
        || tr.dir_off > total - (TRAILER_SIZE as u64)
        || total - (TRAILER_SIZE as u64) - tr.dir_off
            != u64::from(tr.nsec) * (SEC_ENTRY_SIZE as u64)
    {
        return Err(corrupt("invalid scope object trailer or section directory"));
    }
    let mut entries = Vec::with_capacity(tr.nsec as usize);
    for i in 0..tr.nsec as usize {
        let at = tr.dir_off as usize + i * SEC_ENTRY_SIZE;
        let e = SiftScopeSecEntry::decode(&raw_obj[at..at + SEC_ENTRY_SIZE])?;
        if !range_within(e.off, e.len, tr.dir_off) {
            return Err(corrupt("scope section out of bounds"));
        }
        entries.push(e);
    }
    Ok((tr, entries))
}

/// Extracts sorted byte-plane transposition spans from a flat `SCM6` scope object
/// (`sift_scope_plane_spans`).
pub fn extract_plane_spans(raw_obj: &[u8]) -> Result<Vec<ScopePlaneSpan>, SiftError> {
    let (_tr, dir) = parse_raw_scope_sections(raw_obj)?;
    let mut hdr_flags = 0u32;
    let mut hdr_nkeys = 0u32;
    let mut have_hdr = false;
    for e in &dir {
        if e.tag == SiftSectionTag::SecScopeHdr as u16 && e.len >= 16 {
            let h = &raw_obj[e.off as usize..(e.off + e.len) as usize];
            if le::u32_at(h, 0) == SIFT_SCOPE_META_MAGIC {
                have_hdr = true;
                if h.len() >= META_HEADER_SIZE {
                    hdr_flags = le::u32_at(h, 8);
                    hdr_nkeys = le::u32_at(h, 24);
                } else {
                    hdr_flags = if le::u16_at(h, 6) != 0 {
                        SIFT_SMETA_TOPK_WIDE
                    } else {
                        0
                    };
                    hdr_nkeys = le::u32_at(h, 8);
                }
            }
        }
    }
    if !have_hdr {
        return Err(corrupt("missing SEC_SCOPE_HDR in scope object"));
    }

    let ring_width = if (hdr_flags & SIFT_SMETA_TOPK_WIDE) != 0 {
        TOPK_ENTRY_WIDE_SIZE
    } else {
        TOPK_ENTRY_SIZE
    };

    let mut spans = Vec::new();
    for e in dir {
        match SiftSectionTag::from_u16(e.tag) {
            Some(SiftSectionTag::SecScopeL0Slice) => {
                if let Some(sp) = footer_span_sec(raw_obj, e, L0_SLICE_ENTRY_SIZE)? {
                    spans.push(sp);
                }
            }
            Some(SiftSectionTag::SecScopeL1) => {
                if let Some(sp) = footer_span_sec(raw_obj, e, L1_NODE_SIZE as u32)? {
                    spans.push(sp);
                }
            }
            Some(SiftSectionTag::SecScopeL2) => {
                // Only extract L2 footer span when it uses the full 104-byte L2Root layout.
                if e.len >= 16 {
                    let foot_at = (e.off + e.len - 16) as usize;
                    let nrec = le::u32_at(raw_obj, foot_at);
                    let flags = le::u32_at(raw_obj, foot_at + 4);
                    let extra = if (flags & SIFT_SEC_FOOTER_OFF64) != 0 {
                        u64::from(nrec) * 4
                    } else {
                        0
                    };
                    let need = u64::from(nrec) * (L2_ROOT_SIZE as u64) + extra + 16;
                    if need <= e.len
                        && let Some(sp) = footer_span_sec(raw_obj, e, L2_ROOT_SIZE as u32)?
                    {
                        spans.push(sp);
                    }
                }
            }
            Some(SiftSectionTag::SecScopeTopk) => {
                if e.flags == 0 {
                    let nrec = e.len / u64::from(ring_width);
                    if e.off <= u64::from(u32::MAX)
                        && nrec <= u64::from(u32::MAX)
                        && nrec * u64::from(ring_width) <= u64::from(u32::MAX) - e.off
                    {
                        spans.push(ScopePlaneSpan {
                            off: e.off as u32,
                            nrec: nrec as u32,
                            width: ring_width,
                        });
                    }
                } else if e.flags == SIFT_SEC_TOPK_BLOCKS && e.len >= TOPK_BLOCK_SIZE {
                    let nblocks = u64::from(hdr_nkeys).div_ceil(SIFT_SCOPE_KEY_BLOCK as u64) + 1;
                    let dir_bytes = nblocks * TOPK_BLOCK_SIZE;
                    if e.len >= dir_bytes {
                        let body = e.len - dir_bytes;
                        let end_at = (e.off + e.len - TOPK_BLOCK_SIZE) as usize;
                        let end_raw = le::u64_at(raw_obj, end_at);
                        let end_stored = le::u64_at(raw_obj, end_at + 8);
                        let nrec = body / u64::from(ring_width);
                        if end_raw == body
                            && end_stored == body
                            && e.off <= u64::from(u32::MAX)
                            && nrec <= u64::from(u32::MAX)
                            && nrec * u64::from(ring_width) <= u64::from(u32::MAX) - e.off
                        {
                            spans.push(ScopePlaneSpan {
                                off: e.off as u32,
                                nrec: nrec as u32,
                                width: ring_width,
                            });
                        }
                    }
                }
            }
            Some(SiftSectionTag::SecScopeEntRoute | SiftSectionTag::SecScopeMemberKeys)
                if (e.len as usize) >= ENT_ROUTE_HDR_SIZE
                    && spans.len() + 2 <= SIFT_SCOPE_SECTIONS_CAP =>
            {
                let h = &raw_obj[e.off as usize..(e.off + e.len) as usize];
                let magic = le::u32_at(h, 0);
                let ver = le::u16_at(h, 4);
                let nhome = le::u32_at(h, 8);
                let nfences = le::u32_at(h, 12);
                let nentities = le::u32_at(h, 16);
                if magic == SIFT_ENT_ROUTE_MAGIC && ver == SIFT_ENT_ROUTE_VER && nentities > 0 {
                    let ids_off = e.off
                        + (ENT_ROUTE_HDR_SIZE as u64)
                        + 8 * u64::from(nhome)
                        + 8 * u64::from(nfences);
                    let refs_off = ids_off + 8 * u64::from(nentities);
                    let refs_end = refs_off + 4 * u64::from(nentities);
                    if refs_end <= e.off + e.len && refs_end <= u64::from(u32::MAX) {
                        spans.push(ScopePlaneSpan {
                            off: ids_off as u32,
                            nrec: nentities,
                            width: 8,
                        });
                        spans.push(ScopePlaneSpan {
                            off: refs_off as u32,
                            nrec: nentities,
                            width: 4,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    spans.sort_by_key(|s| s.off);
    Ok(spans)
}
