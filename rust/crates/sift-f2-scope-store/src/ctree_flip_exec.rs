//! Safe Rust binary codecs and planners for chunk-tree opening, fast-flip
//! header patching/repacking, Phase-1 dimension selection, and handoff mpost
//! V3 partmap extraction (`f2b_pg_hooks3.c`, `f2b_pg_hooks10.c`, `f2b_pg_hooks12_ext.c`).

use crate::chunk_wire::{
    SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SCOPE_CTREE_VER,
    SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_CTREE_VER_V4, extent_slots_for_version,
};
use crate::dims_slot_ent_exec::{
    COLK_GROUP, COLK_SCALAR, COLS_INT, COLS_STR, COLT_BOOL, COLT_INT2, COLT_INT8, COLT_TEXT,
    DimColMeta, dim_col_eligible, is_key_dim,
};
use crate::lineage_handoff::HandoffPartSlot;
use crate::lineage_handoff_exec::{
    V3_PDIR_BYTES, V3_RUN_BYTES, V3PartDirEntry, V3RootHeader, decode_v3_run,
};

pub(crate) const SIFT_SCOPE_SECTIONS_CAP: usize = 32;

pub(crate) const CTREE_HDR_BYTES: usize = 64;
pub const PLANE_SPAN_BYTES: usize = 12;
pub const KEY_RANGE_CHUNK_BYTES: usize = 80;
pub(crate) const PACKED_RANGE_BYTES: usize = 32;
pub(crate) const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub(crate) const SIFT_F2S_DIM_MAX_CARD: u64 = 32;
pub(crate) const SIFT_F2S_DIM_STR_MAX: usize = 63;
pub(crate) const SIFT_DIM_RAW_CAP: usize = 16;
pub(crate) const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;
pub(crate) const SEC_SCOPE_HDR: u16 = 1025;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub(crate) const MAX_GENERIC_XLOG_PAGES: u64 = 4;

/// Decoded `ScopeChunkTreeHdr` (64 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CtreeHdrWire {
    pub magic: u32,
    pub version: u16,
    pub nchunks: u16,
    pub raw_total_len: u64,
    pub chunks_off: u64,
    pub hot_hdr_off: u32,
    pub hot_hdr_len: u32,
    pub hot_hdr_raw_len: u32,
    pub hot_hdr_crc: u32,
    pub cold_stream_off: u64,
    pub reserved: [u64; 2],
}

impl CtreeHdrWire {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < CTREE_HDR_BYTES {
            return None;
        }
        Some(Self {
            magic: u32::from_le_bytes(b[0..4].try_into().ok()?),
            version: u16::from_le_bytes(b[4..6].try_into().ok()?),
            nchunks: u16::from_le_bytes(b[6..8].try_into().ok()?),
            hot_hdr_off: u32::from_le_bytes(b[8..12].try_into().ok()?),
            hot_hdr_len: u32::from_le_bytes(b[12..16].try_into().ok()?),
            hot_hdr_raw_len: u32::from_le_bytes(b[16..20].try_into().ok()?),
            hot_hdr_crc: u32::from_le_bytes(b[20..24].try_into().ok()?),
            cold_stream_off: u64::from_le_bytes(b[24..32].try_into().ok()?),
            raw_total_len: u64::from_le_bytes(b[32..40].try_into().ok()?),
            chunks_off: u64::from_le_bytes(b[40..48].try_into().ok()?),
            reserved: [
                u64::from_le_bytes(b[48..56].try_into().ok()?),
                u64::from_le_bytes(b[56..64].try_into().ok()?),
            ],
        })
    }

    pub fn encode(&self) -> [u8; CTREE_HDR_BYTES] {
        let mut o = [0u8; CTREE_HDR_BYTES];
        o[0..4].copy_from_slice(&self.magic.to_le_bytes());
        o[4..6].copy_from_slice(&self.version.to_le_bytes());
        o[6..8].copy_from_slice(&self.nchunks.to_le_bytes());
        o[8..12].copy_from_slice(&self.hot_hdr_off.to_le_bytes());
        o[12..16].copy_from_slice(&self.hot_hdr_len.to_le_bytes());
        o[16..20].copy_from_slice(&self.hot_hdr_raw_len.to_le_bytes());
        o[20..24].copy_from_slice(&self.hot_hdr_crc.to_le_bytes());
        o[24..32].copy_from_slice(&self.cold_stream_off.to_le_bytes());
        o[32..40].copy_from_slice(&self.raw_total_len.to_le_bytes());
        o[40..48].copy_from_slice(&self.chunks_off.to_le_bytes());
        o[48..56].copy_from_slice(&self.reserved[0].to_le_bytes());
        o[56..64].copy_from_slice(&self.reserved[1].to_le_bytes());
        o
    }
}

/// Decoded `ScopeKeyRangeChunk` (80 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CtreeChunkWire {
    pub key_lo: i64,
    pub key_hi: i64,
    pub hot_off: u64,
    pub cold_off: u64,
    pub key_first: u32,
    pub key_count: u32,
    pub l1_first: u32,
    pub l1_count: u32,
    pub l0_first: u32,
    pub l0_count: u32,
    pub hot_len: u32,
    pub hot_raw_len: u32,
    pub hot_crc: u32,
    pub cold_len: u32,
    pub cold_raw_len: u32,
    pub cold_crc: u32,
}

impl CtreeChunkWire {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < KEY_RANGE_CHUNK_BYTES {
            return None;
        }
        Some(Self {
            key_lo: i64::from_le_bytes(b[0..8].try_into().ok()?),
            key_hi: i64::from_le_bytes(b[8..16].try_into().ok()?),
            hot_off: u64::from_le_bytes(b[16..24].try_into().ok()?),
            cold_off: u64::from_le_bytes(b[24..32].try_into().ok()?),
            key_first: u32::from_le_bytes(b[32..36].try_into().ok()?),
            key_count: u32::from_le_bytes(b[36..40].try_into().ok()?),
            l1_first: u32::from_le_bytes(b[40..44].try_into().ok()?),
            l1_count: u32::from_le_bytes(b[44..48].try_into().ok()?),
            l0_first: u32::from_le_bytes(b[48..52].try_into().ok()?),
            l0_count: u32::from_le_bytes(b[52..56].try_into().ok()?),
            hot_len: u32::from_le_bytes(b[56..60].try_into().ok()?),
            hot_raw_len: u32::from_le_bytes(b[60..64].try_into().ok()?),
            hot_crc: u32::from_le_bytes(b[64..68].try_into().ok()?),
            cold_len: u32::from_le_bytes(b[68..72].try_into().ok()?),
            cold_raw_len: u32::from_le_bytes(b[72..76].try_into().ok()?),
            cold_crc: u32::from_le_bytes(b[76..80].try_into().ok()?),
        })
    }

    pub fn encode(&self) -> [u8; KEY_RANGE_CHUNK_BYTES] {
        let mut o = [0u8; KEY_RANGE_CHUNK_BYTES];
        o[0..8].copy_from_slice(&self.key_lo.to_le_bytes());
        o[8..16].copy_from_slice(&self.key_hi.to_le_bytes());
        o[16..24].copy_from_slice(&self.hot_off.to_le_bytes());
        o[24..32].copy_from_slice(&self.cold_off.to_le_bytes());
        o[32..36].copy_from_slice(&self.key_first.to_le_bytes());
        o[36..40].copy_from_slice(&self.key_count.to_le_bytes());
        o[40..44].copy_from_slice(&self.l1_first.to_le_bytes());
        o[44..48].copy_from_slice(&self.l1_count.to_le_bytes());
        o[48..52].copy_from_slice(&self.l0_first.to_le_bytes());
        o[52..56].copy_from_slice(&self.l0_count.to_le_bytes());
        o[56..60].copy_from_slice(&self.hot_len.to_le_bytes());
        o[60..64].copy_from_slice(&self.hot_raw_len.to_le_bytes());
        o[64..68].copy_from_slice(&self.hot_crc.to_le_bytes());
        o[68..72].copy_from_slice(&self.cold_len.to_le_bytes());
        o[72..76].copy_from_slice(&self.cold_raw_len.to_le_bytes());
        o[76..80].copy_from_slice(&self.cold_crc.to_le_bytes());
        o
    }
}

/// Decoded `ScopePackedRange` (32 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PackedRangeWire {
    pub raw_off: u64,
    pub raw_len: u64,
    pub blob_off: u64,
    pub blob_len: u64,
}

impl PackedRangeWire {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < PACKED_RANGE_BYTES {
            return None;
        }
        Some(Self {
            raw_off: u64::from_le_bytes(b[0..8].try_into().ok()?),
            raw_len: u64::from_le_bytes(b[8..16].try_into().ok()?),
            blob_off: u64::from_le_bytes(b[16..24].try_into().ok()?),
            blob_len: u64::from_le_bytes(b[24..32].try_into().ok()?),
        })
    }

    pub fn encode(&self) -> [u8; PACKED_RANGE_BYTES] {
        let mut o = [0u8; PACKED_RANGE_BYTES];
        o[0..8].copy_from_slice(&self.raw_off.to_le_bytes());
        o[8..16].copy_from_slice(&self.raw_len.to_le_bytes());
        o[16..24].copy_from_slice(&self.blob_off.to_le_bytes());
        o[24..32].copy_from_slice(&self.blob_len.to_le_bytes());
        o
    }
}

/// Validates a `ScopeChunkTreeHdr` prefix before reading the full header buffer
/// (`sift_f2b_hook_ctree_open_run` pre-check). Returns `Some((hdr, nspans))`.
pub fn validate_ctree_hdr_prefix(
    first: &[u8],
    packed_len: u64,
    has_cow: bool,
    nextents: u32,
) -> Option<(CtreeHdrWire, u32)> {
    let hdr = CtreeHdrWire::decode(first)?;
    let ver = hdr.version;
    if hdr.magic != SIFT_SCOPE_CTREE_MAGIC
        || (ver != SIFT_SCOPE_CTREE_VER_OPT_SPLIT
            && ver != SIFT_SCOPE_CTREE_VER
            && ver != SIFT_SCOPE_CTREE_VER_V4)
        || hdr.nchunks == 0
        || usize::from(hdr.nchunks) > SIFT_SCOPE_CTREE_MAX_CHUNKS
    {
        return None;
    }
    let extra_ranges: u64 = if ver >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
        3
    } else if ver >= SIFT_SCOPE_CTREE_VER {
        2
    } else {
        0
    } + u64::from(has_cow);
    let need = hdr.chunks_off
        + u64::from(hdr.nchunks) * (KEY_RANGE_CHUNK_BYTES as u64)
        + 10 * 8
        + 4
        + extra_ranges * (PACKED_RANGE_BYTES as u64);
    let hot_hdr_off = u64::from(hdr.hot_hdr_off);
    if hdr.chunks_off < (CTREE_HDR_BYTES as u64)
        || hdr.chunks_off > hot_hdr_off
        || !(hdr.chunks_off - (CTREE_HDR_BYTES as u64)).is_multiple_of(PLANE_SPAN_BYTES as u64)
        || hot_hdr_off < need
        || hot_hdr_off > packed_len
        || hot_hdr_off > MAX_ALLOC_SIZE
    {
        return None;
    }
    let nspans = ((hdr.chunks_off - (CTREE_HDR_BYTES as u64)) / (PLANE_SPAN_BYTES as u64)) as u32;
    let exp_ext = extent_slots_for_version(ver, hdr.nchunks);
    if (nspans as usize) > SIFT_SCOPE_SECTIONS_CAP || (nextents != 0 && nextents != exp_ext) {
        return None;
    }
    Some((hdr, nspans))
}

/// Parsed tail directory fields + derived key-chunk search arrays for `ScopeChunkReader`.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCtreeMeta {
    pub cold_end: u64,
    pub hot_hdr_start: u64,
    pub route_start: u64,
    pub tail_start: u64,
    pub em_start: u64,
    pub em_off: u64,
    pub em_len: u64,
    pub dict_start: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub monthmap: PackedRangeWire,
    pub dset_stream: PackedRangeWire,
    pub lazy_groups: PackedRangeWire,
    pub opt_dir: PackedRangeWire,
    pub hot_start: Vec<u64>,
    pub cold_start: Vec<u64>,
    pub key_chunks: Vec<u16>,
    pub key_chunk_max_hi: Vec<i64>,
}

/// Parses and validates the full `hbuf[..hot_hdr_off]` of a chunk-tree summary
/// (`sift_f2b_hook_ctree_open_run`).
pub fn parse_ctree_directory(
    hbuf: &[u8],
    hdr: &CtreeHdrWire,
    packed_len: u64,
    has_cow: bool,
) -> Option<ParsedCtreeMeta> {
    let nc = usize::from(hdr.nchunks);
    let mut chunks = Vec::with_capacity(nc);
    let chunks_off = hdr.chunks_off as usize;
    for c in 0..nc {
        let o = chunks_off + c * KEY_RANGE_CHUNK_BYTES;
        chunks.push(CtreeChunkWire::decode(
            hbuf.get(o..o + KEY_RANGE_CHUNK_BYTES)?,
        )?);
    }
    let mut at = chunks_off + nc * KEY_RANGE_CHUNK_BYTES;
    let rd_u64 = |pos: &mut usize| -> Option<u64> {
        let v = u64::from_le_bytes(hbuf.get(*pos..*pos + 8)?.try_into().ok()?);
        *pos += 8;
        Some(v)
    };
    let cold_end = rd_u64(&mut at)?;
    let hot_hdr_start = rd_u64(&mut at)?;
    let route_start = rd_u64(&mut at)?;
    let tail_start = rd_u64(&mut at)?;
    at += 4; // skip nspans int
    let em_start = rd_u64(&mut at)?;
    let em_off = rd_u64(&mut at)?;
    let em_len = rd_u64(&mut at)?;
    let dict_start = rd_u64(&mut at)?;
    let dict_off = rd_u64(&mut at)?;
    let dict_len = rd_u64(&mut at)?;
    let mut monthmap = PackedRangeWire::default();
    if has_cow {
        monthmap = PackedRangeWire::decode(hbuf.get(at..at + PACKED_RANGE_BYTES)?)?;
        at += PACKED_RANGE_BYTES;
    }
    let mut dset_stream = PackedRangeWire::default();
    let mut lazy_groups = PackedRangeWire::default();
    let mut opt_dir = PackedRangeWire::default();
    if hdr.version >= SIFT_SCOPE_CTREE_VER {
        dset_stream = PackedRangeWire::decode(hbuf.get(at..at + PACKED_RANGE_BYTES)?)?;
        at += PACKED_RANGE_BYTES;
        lazy_groups = PackedRangeWire::decode(hbuf.get(at..at + PACKED_RANGE_BYTES)?)?;
        at += PACKED_RANGE_BYTES;
        if hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            opt_dir = PackedRangeWire::decode(hbuf.get(at..at + PACKED_RANGE_BYTES)?)?;
        }
    }
    let rawlen = hdr.raw_total_len;
    if !(cold_end <= hot_hdr_start
        && hot_hdr_start <= dict_start
        && dict_start <= em_start
        && em_start <= route_start
        && route_start <= tail_start
        && tail_start <= rawlen)
    {
        return None;
    }
    let mut hot_start = vec![0u64; nc + 1];
    let mut cold_start = vec![0u64; nc + 1];
    let mut key_chunks: Vec<u16> = Vec::with_capacity(nc);
    for (c, ch) in chunks.iter().enumerate() {
        hot_start[c + 1] = hot_start[c] + u64::from(ch.hot_raw_len);
        cold_start[c + 1] = cold_start[c] + u64::from(ch.cold_raw_len);
        if ch.key_count > 0 {
            let mut pos = key_chunks.len();
            key_chunks.push(c as u16);
            while pos > 0 && chunks[usize::from(key_chunks[pos - 1])].key_lo > ch.key_lo {
                key_chunks[pos] = key_chunks[pos - 1];
                pos -= 1;
            }
            key_chunks[pos] = c as u16;
        }
    }
    let mut key_chunk_max_hi: Vec<i64> = Vec::with_capacity(key_chunks.len());
    for (i, &kc) in key_chunks.iter().enumerate() {
        let hi = chunks[usize::from(kc)].key_hi;
        key_chunk_max_hi.push(if i == 0 {
            hi
        } else {
            key_chunk_max_hi[i - 1].max(hi)
        });
    }
    let hh_off = u64::from(hdr.hot_hdr_off);
    let hh_len = u64::from(hdr.hot_hdr_len);
    let hh_raw = u64::from(hdr.hot_hdr_raw_len);
    if hot_start[nc] != hot_hdr_start - cold_end
        || cold_start[nc] != cold_end
        || hh_len > MAX_ALLOC_SIZE
        || hh_raw > MAX_ALLOC_SIZE
        || hh_off > packed_len
        || hh_len > packed_len - hh_off
        || (dict_start - hot_hdr_start) + (rawlen - tail_start) != hh_raw
    {
        return None;
    }
    Some(ParsedCtreeMeta {
        cold_end,
        hot_hdr_start,
        route_start,
        tail_start,
        em_start,
        em_off,
        em_len,
        dict_start,
        dict_off,
        dict_len,
        monthmap,
        dset_stream,
        lazy_groups,
        opt_dir,
        hot_start,
        cold_start,
        key_chunks,
        key_chunk_max_hi,
    })
}

#[derive(Debug)]
pub struct FastFlipInplaceSpanArgs<'a0, 'a1> {
    pub hdr: &'a0 CtreeHdrWire,
    pub chunks: &'a1 [CtreeChunkWire],
    pub em_off: u64,
    pub em_len: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub dset: PackedRangeWire,
    pub lazy: PackedRangeWire,
    pub opt_dir: PackedRangeWire,
    pub sec_off: u64,
    pub sec_len: u64,
    pub sec_inline: bool,
    pub part_inline: bool,
    pub total_extents: u32,
    pub stream_bytes: u64,
    pub new_len: u32,
}
/// Checks in-place fast-flip section bounds & WAL page budget (`f2b_fast_flip_inplace`).
/// Returns `Some(hsp)` if in-place patching is permitted.
pub fn fast_flip_inplace_span(
    FastFlipInplaceSpanArgs {
        hdr,
        chunks,
        em_off,
        em_len,
        dict_off,
        dict_len,
        dset,
        lazy,
        opt_dir,
        sec_off,
        sec_len,
        sec_inline,
        part_inline,
        total_extents,
        stream_bytes,
        new_len,
    }: FastFlipInplaceSpanArgs<'_, '_>,
) -> Option<u64> {
    let hh_off = u64::from(hdr.hot_hdr_off);
    if hh_off < (CTREE_HDR_BYTES as u64) || hh_off > sec_len {
        return None;
    }
    let mut send = sec_len.min(hdr.cold_stream_off);
    for ch in chunks {
        if ch.hot_len != 0 && ch.hot_off < send {
            send = ch.hot_off;
        }
        if ch.cold_len != 0 && ch.cold_off < send {
            send = ch.cold_off;
        }
    }
    for &(off, len) in &[
        (hdr.reserved[0], hdr.reserved[1]),
        (em_off, em_len),
        (dict_off, dict_len),
        (dset.blob_off, dset.blob_len),
        (lazy.blob_off, lazy.blob_len),
        (opt_dir.blob_off, opt_dir.blob_len),
    ] {
        if len != 0 && off < send {
            send = off;
        }
    }
    let hsp = u64::from(hdr.hot_hdr_len).max(u64::from(new_len));
    if send < hh_off || send > sec_len || hsp > send - hh_off {
        return None;
    }
    if part_inline {
        if !sec_inline || sec_len < (CTREE_HDR_BYTES as u64) {
            return None;
        }
    } else {
        if sec_inline || total_extents == 0 || sec_off + sec_len > stream_bytes {
            return None;
        }
        let payload = SIFT_PAGE_PAYLOAD as u64;
        let a0 = sec_off / payload;
        let na = (sec_off + (CTREE_HDR_BYTES as u64) - 1) / payload - a0 + 1;
        let b0 = (sec_off + hh_off) / payload;
        let nb = if hsp != 0 {
            (sec_off + hh_off + hsp - 1) / payload - b0 + 1
        } else {
            0
        };
        let sh = ((a0 + na).min(b0 + nb) as i64) - (a0.max(b0) as i64);
        let shared = if sh > 0 { sh as u64 } else { 0 };
        if na + nb - shared + 1 > MAX_GENERIC_XLOG_PAGES {
            return None;
        }
    }
    Some(hsp)
}

/// Validates trailer/dir inside `hraw` and locates the `SEC_SCOPE_HDR` byte
/// offset inside `hraw` (`f2b_fast_flip_write` header patching).
pub fn fast_flip_find_meta_hdr_in_hraw(
    hraw: &[u8],
    hot_hdr_start: u64,
    dict_start: u64,
    tail_start: u64,
    rawlen: u64,
    min_hdr_len: u64,
) -> Option<usize> {
    let hp = dict_start.checked_sub(hot_hdr_start)?;
    let tp = rawlen.checked_sub(tail_start)?;
    if hp + tp != hraw.len() as u64 || tp < 16 {
        return None;
    }
    let tr_off = hraw.len() - 16;
    let magic = u32::from_le_bytes(hraw[tr_off..tr_off + 4].try_into().ok()?);
    let nsec = u32::from_le_bytes(hraw[tr_off + 4..tr_off + 8].try_into().ok()?);
    let dir_off = u64::from_le_bytes(hraw[tr_off + 8..tr_off + 16].try_into().ok()?);
    if magic != SIFT_SCOPE_META_MAGIC
        || (nsec as usize) > SIFT_SCOPE_SECTIONS_CAP
        || dir_off < tail_start
        || (dir_off - tail_start) + u64::from(nsec) * 24 > tp - 16
    {
        return None;
    }
    let base = (hp + (dir_off - tail_start)) as usize;
    for i in 0..(nsec as usize) {
        let e = &hraw[base + i * 24..base + (i + 1) * 24];
        let tag = u16::from_le_bytes(e[0..2].try_into().ok()?);
        let off = u64::from_le_bytes(e[8..16].try_into().ok()?);
        let len = u64::from_le_bytes(e[16..24].try_into().ok()?);
        if tag == SEC_SCOPE_HDR
            && len >= min_hdr_len
            && off >= hot_hdr_start
            && off + min_hdr_len <= dict_start
        {
            return Some((off - hot_hdr_start) as usize);
        }
    }
    None
}

/// One verbatim span copied from the old packed stream during fast-flip rewrite.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FlipCopySpan {
    pub dst_off: u64,
    pub old_off: u64,
    pub len: u64,
}

/// Output of [`fast_flip_build_rewrite_prefix`].
#[derive(Clone, Debug, PartialEq)]
pub struct FlipRewritePlan {
    pub pfx: Vec<u8>,
    pub spans: Vec<FlipCopySpan>,
    pub total_pos: u64,
}

#[derive(Debug)]
pub struct FastFlipBuildRewritePrefixArgs {
    pub route_start: u64,
    pub tail_start: u64,
    pub em_start: u64,
    pub em_off: u64,
    pub em_len: u64,
    pub dict_start: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub dr: PackedRangeWire,
    pub lr: PackedRangeWire,
    pub orng: PackedRangeWire,
    pub hlz4_len: u32,
    pub new_hot_hdr_crc: u32,
}
/// Computes the complete fast-flip rewrite prefix buffer and verbatim copy spans
/// (`f2b_fast_flip_write` non-in-place path).
pub fn fast_flip_build_rewrite_prefix(
    orig_hdr: &CtreeHdrWire,
    raw_spans_bytes: &[u8],
    nspans: i32,
    orig_chunks: &[CtreeChunkWire],
    cold_end: u64,
    hot_hdr_start: u64,
    FastFlipBuildRewritePrefixArgs {
        route_start,
        tail_start,
        em_start,
        em_off,
        em_len,
        dict_start,
        dict_off,
        dict_len,
        mut dr,
        mut lr,
        mut orng,
        hlz4_len,
        new_hot_hdr_crc,
    }: FastFlipBuildRewritePrefixArgs,
) -> Option<FlipRewritePlan> {
    let mut cth = *orig_hdr;
    cth.hot_hdr_crc = new_hot_hdr_crc;
    cth.hot_hdr_len = hlz4_len;
    let coff = (CTREE_HDR_BYTES as u64) + (nspans as u64) * (PLANE_SPAN_BYTES as u64);
    let extra_pr: u64 = if cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
        3
    } else if cth.version >= SIFT_SCOPE_CTREE_VER {
        2
    } else {
        0
    };
    let mend = coff
        + u64::from(cth.nchunks) * (KEY_RANGE_CHUNK_BYTES as u64)
        + 10 * 8
        + 4
        + extra_pr * (PACKED_RANGE_BYTES as u64);
    if mend >= MAX_ALLOC_SIZE {
        return None;
    }
    cth.chunks_off = coff;
    cth.hot_hdr_off = mend as u32;

    fn place_span(
        pos: &mut u64,
        spans: &mut Vec<FlipCopySpan>,
        old_off: u64,
        len: u64,
        align: bool,
    ) -> u64 {
        if len == 0 {
            return *pos;
        }
        let payload = SIFT_PAGE_PAYLOAD as u64;
        let npages = len.div_ceil(payload);
        if align && npages == 1 && (*pos + len - 1) / payload != *pos / payload {
            *pos = ((*pos / payload) + 1) * payload;
        }
        let at = *pos;
        spans.push(FlipCopySpan {
            dst_off: at,
            old_off,
            len,
        });
        *pos += len;
        at
    }

    let mut chs = orig_chunks.to_vec();
    let mut spans = Vec::with_capacity(2 * chs.len() + 5);
    let mut pos = mend + u64::from(hlz4_len);
    for c in 0..chs.len() {
        chs[c].hot_off = place_span(
            &mut pos,
            &mut spans,
            orig_chunks[c].hot_off,
            u64::from(orig_chunks[c].hot_len),
            true,
        );
    }
    cth.cold_stream_off = pos;
    for c in 0..chs.len() {
        chs[c].cold_off = place_span(
            &mut pos,
            &mut spans,
            orig_chunks[c].cold_off,
            u64::from(orig_chunks[c].cold_len),
            true,
        );
    }
    if orig_hdr.reserved[1] != 0 {
        cth.reserved[0] = place_span(
            &mut pos,
            &mut spans,
            orig_hdr.reserved[0],
            orig_hdr.reserved[1],
            false,
        );
        cth.reserved[1] = orig_hdr.reserved[1];
    } else {
        cth.reserved = [0, 0];
    }
    let (eo, el) = if em_len != 0 {
        (
            place_span(&mut pos, &mut spans, em_off, em_len, false),
            em_len,
        )
    } else {
        (0, 0)
    };
    let (d_o, d_l) = if dict_len != 0 {
        (
            place_span(&mut pos, &mut spans, dict_off, dict_len, false),
            dict_len,
        )
    } else {
        (0, 0)
    };
    if dr.blob_len != 0 {
        dr.blob_off = place_span(&mut pos, &mut spans, dr.blob_off, dr.blob_len, false);
    }
    if lr.blob_len != 0 {
        lr.blob_off = place_span(&mut pos, &mut spans, lr.blob_off, lr.blob_len, false);
    }
    if orng.blob_len != 0 {
        orng.blob_off = place_span(&mut pos, &mut spans, orng.blob_off, orng.blob_len, false);
    }

    let mut pfx = Vec::with_capacity(mend as usize);
    pfx.extend_from_slice(&cth.encode());
    if nspans > 0 {
        pfx.extend_from_slice(raw_spans_bytes);
    }
    for ch in &chs {
        pfx.extend_from_slice(&ch.encode());
    }
    pfx.extend_from_slice(&cold_end.to_le_bytes());
    pfx.extend_from_slice(&hot_hdr_start.to_le_bytes());
    pfx.extend_from_slice(&route_start.to_le_bytes());
    pfx.extend_from_slice(&tail_start.to_le_bytes());
    pfx.extend_from_slice(&nspans.to_le_bytes());
    pfx.extend_from_slice(&em_start.to_le_bytes());
    pfx.extend_from_slice(&eo.to_le_bytes());
    pfx.extend_from_slice(&el.to_le_bytes());
    pfx.extend_from_slice(&dict_start.to_le_bytes());
    pfx.extend_from_slice(&d_o.to_le_bytes());
    pfx.extend_from_slice(&d_l.to_le_bytes());
    if cth.version >= SIFT_SCOPE_CTREE_VER {
        pfx.extend_from_slice(&dr.encode());
        pfx.extend_from_slice(&lr.encode());
        if cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            pfx.extend_from_slice(&orng.encode());
        }
    }
    if pfx.len() as u64 != mend {
        return None;
    }
    Some(FlipRewritePlan {
        pfx,
        spans,
        total_pos: pos,
    })
}

/// Extracts flat `(partmap, owners)` arrays from a serialized `v3_part_dir` buffer
/// (`sift_f2b_hook_handoff_rewrite_mpost_run`).
pub fn mpost_extract_v3_partmap(
    v3_part_dir: &[u8],
    new_nparts: usize,
) -> Option<(Vec<HandoffPartSlot>, Vec<u64>)> {
    let rt = V3RootHeader::decode(v3_part_dir)?;
    let dir_off = rt.directory_off as usize;
    let np_dir = rt.npartitions as usize;
    let ro = dir_off + np_dir * V3_PDIR_BYTES;
    let mut parts = vec![HandoffPartSlot::default(); new_nparts];
    let mut owners = vec![0u64; new_nparts];
    for p in 0..np_dir {
        let pdir = V3PartDirEntry::decode(
            v3_part_dir.get(dir_off + p * V3_PDIR_BYTES..dir_off + (p + 1) * V3_PDIR_BYTES)?,
        )?;
        let r0 = ((pdir.generation_runs_off as usize) - ro) / V3_RUN_BYTES;
        let rcnt = pdir.generation_runs_count as usize;
        for r in 0..rcnt {
            let run_off = ro + (r0 + r) * V3_RUN_BYTES;
            let run = decode_v3_run(v3_part_dir.get(run_off..run_off + V3_RUN_BYTES)?)?;
            if r0 + r < new_nparts {
                parts[r0 + r] = HandoffPartSlot {
                    part_gen: run.part_gen,
                    base_granule_idx: run.local_base as u32,
                    ngranules: run.granule_count,
                };
                owners[r0 + r] = pdir.partition_id;
            }
        }
    }
    Some((parts, owners))
}

/// Checks whether `gen_id` is unchanged after following `swaps` (`f2b_gen_stays`).
pub fn handoff_gen_stays(swaps: &[(u64, u64)], gen_id: u64) -> bool {
    let mut g = gen_id;
    for _ in 0..swaps.len() {
        let mut mv = false;
        for &(old_g, new_g) in swaps {
            if old_g == g {
                g = new_g;
                mv = true;
                break;
            }
        }
        if !mv {
            break;
        }
    }
    g == gen_id
}

/// Phase-1 column statistics for `dims_from_p1_select` (`sift_f2b_hook_dims_from_p1_run`).
#[derive(Clone, Debug, Default)]
pub struct P1DimColStats {
    pub non_null: u64,
    pub has_int_range: bool,
    pub int_overflow: bool,
    pub int_min: i64,
    pub int_max: i64,
    pub int_ndist: u32,
    pub has_exc: bool,
    pub any_key_present: bool,
    pub any_key_absent: bool,
    pub dict_overflow: bool,
    pub dict_vals: Vec<(Vec<u8>, u64)>,
}

/// Dimension candidate produced by [`select_p1_dim_candidates`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum P1DimCandidate {
    Int {
        leaf: i16,
        card: u32,
    },
    Dict {
        leaf: i16,
        items: Vec<(Vec<u8>, u64)>,
    },
    KeyExists {
        leaf: i16,
    },
    ArrFlags {
        leaf: i16,
        top: Vec<(Vec<u8>, u64)>,
    },
}

fn flag_better(sa: &[u8], fa: u64, sb: &[u8], fb: u64) -> bool {
    if fa != fb {
        return fa > fb;
    }
    sa < sb
}

/// Safe Rust replacement for `sift_f2b_hook_dims_from_p1_run` candidate discovery.
pub fn select_p1_dim_candidates(
    cols: &[DimColMeta],
    p1: &[P1DimColStats],
    total_rows: u64,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
) -> Vec<P1DimCandidate> {
    let mut out = Vec::new();
    let mut deferred_kex: Vec<i16> = Vec::new();
    for i in 0..cols.len() {
        if out.len() >= SIFT_DIM_RAW_CAP {
            break;
        }
        let d = &cols[i];
        let sc = &p1[i];
        let i_i32 = i as i32;
        if i_i32 == member_leaf
            || i_i32 == time_leaf
            || i_i32 == excl_leaf
            || d.is_key_order
            || !dim_col_eligible(d)
        {
            continue;
        }
        let is_jkey = is_key_dim(d);
        if d.plain_leaf && d.col_type == COLT_BOOL {
            out.push(P1DimCandidate::Int {
                leaf: i as i16,
                card: 3,
            });
            continue;
        }
        if d.plain_leaf && d.store == COLS_INT && d.col_type >= COLT_INT2 && d.col_type <= COLT_INT8
        {
            let nn = sc.non_null.min(total_rows);
            let nl = total_rows - nn;
            if total_rows > 0 && nn > 0 {
                if sc.has_int_range
                    && sc.int_max >= sc.int_min
                    && (sc.int_max as u64).wrapping_sub(sc.int_min as u64) < SIFT_F2S_DIM_MAX_CARD
                {
                    let card = ((sc.int_max as u64).wrapping_sub(sc.int_min as u64) + 1) as u32
                        + u32::from(nl > 0);
                    out.push(P1DimCandidate::Int {
                        leaf: i as i16,
                        card,
                    });
                } else if !sc.int_overflow
                    && sc.int_ndist > 0
                    && !(nn >= 32 && u64::from(sc.int_ndist) * 4 > nn)
                {
                    let card = sc.int_ndist + u32::from(nl > 0);
                    out.push(P1DimCandidate::Int {
                        leaf: i as i16,
                        card,
                    });
                }
            }
            continue;
        }
        if d.parent < 0 && d.kind == COLK_SCALAR && d.store == COLS_STR && d.col_type == COLT_TEXT {
            let exact = !d.has_path || !sc.has_exc;
            let sel_kex = is_jkey && sc.any_key_present && sc.any_key_absent;
            let mut items: Vec<(Vec<u8>, u64)> = Vec::new();
            let mut okv = false;
            if exact
                && !sc.dict_overflow
                && !sc.dict_vals.is_empty()
                && (sc.dict_vals.len() as u64) <= SIFT_F2S_DIM_MAX_CARD
            {
                okv = true;
                for (s, f) in &sc.dict_vals {
                    if s.len() > SIFT_F2S_DIM_STR_MAX {
                        okv = false;
                        break;
                    }
                    if let Some(pos) = items.iter().position(|(prev, _)| prev == s) {
                        items[pos].1 += *f;
                        continue;
                    }
                    if (items.len() as u64) >= SIFT_F2S_DIM_MAX_CARD
                        || (!s.is_empty() && core::str::from_utf8(s).is_err())
                    {
                        okv = false;
                        break;
                    }
                    items.push((s.clone(), *f));
                }
                okv = okv && !items.is_empty();
            }
            if okv && (!is_jkey || items.len() >= 2 || !sel_kex) {
                out.push(P1DimCandidate::Dict {
                    leaf: i as i16,
                    items,
                });
                if sel_kex && deferred_kex.len() < SIFT_DIM_RAW_CAP {
                    deferred_kex.push(i as i16);
                }
            } else if sel_kex {
                out.push(P1DimCandidate::KeyExists { leaf: i as i16 });
            }
            continue;
        }
        if is_jkey && sc.any_key_present && sc.any_key_absent {
            out.push(P1DimCandidate::KeyExists { leaf: i as i16 });
            continue;
        }
        if d.parent >= 0
            && d.parent_kind == COLK_GROUP
            && d.kind == COLK_SCALAR
            && d.store == COLS_STR
            && d.col_type == COLT_TEXT
            && !d.is_map_key
            && !p1[d.parent as usize].has_exc
            && !sc.has_exc
        {
            let mut top: Vec<(Vec<u8>, u64)> = Vec::with_capacity(3);
            for (s, f) in &sc.dict_vals {
                if *f == 0
                    || s.len() > SIFT_F2S_DIM_STR_MAX
                    || (!s.is_empty() && core::str::from_utf8(s).is_err())
                {
                    continue;
                }
                let mut pos = 0usize;
                while pos < top.len() && !flag_better(s, *f, &top[pos].0, top[pos].1) {
                    pos += 1;
                }
                if pos >= 3 {
                    continue;
                }
                if top.len() < 3 {
                    top.push((s.clone(), *f));
                }
                for j in (pos + 1..top.len()).rev() {
                    top.swap(j, j - 1);
                }
                top[pos] = (s.clone(), *f);
            }
            if !top.is_empty() {
                out.push(P1DimCandidate::ArrFlags {
                    leaf: i as i16,
                    top,
                });
            }
        }
    }
    for leaf in deferred_kex {
        if out.len() >= SIFT_DIM_RAW_CAP {
            break;
        }
        out.push(P1DimCandidate::KeyExists { leaf });
    }
    out
}
