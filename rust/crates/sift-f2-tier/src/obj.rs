//! `.siftpart` v1 (`SFP2`/`SFPF`) and Format 2.4 v2 (`SFR2`/`SF2T`/`SF2I`,
//! compat bit 49 `SIFT_F24_REMOTE_OBJECT_V2`) streaming writer, root/index
//! parser, upload verifier, and full integrity `check`.
//!
//! Matches `src/col/f2/tier/{obj.c,tier.c}` byte-for-byte.

use sift_f2_wire::page::BLCKSZ;

use crate::crypto::{crc32c_extend, sha256};
use crate::wire::{
    RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader, RemoteRange, RemoteRootMeta,
    RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC, SIFT_REMOTE_IDX_BLK_MAGIC, SIFT_REMOTE_MAX_BYTES,
    SIFT_REMOTE_MAX_RANGES_BASE, SIFT_REMOTE_PART_MAGIC, SIFT_REMOTE_PART_VERSION,
    SIFT_REMOTE_PART_VERSION_V2, SIFT_REMOTE_TRAILER_V2_MAGIC, SIFT_REMOTE_V2_INLINE_RANGES,
    SIFT_REMOTE_V2_INT_FANOUT, SIFT_REMOTE_V2_LEAF_RANGES, SIFT_REMOTE_V2_MAX_LEVELS,
    SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_MAX_RUN_BYTES, TierPartRef,
};
use crate::{TierError, TierResult, le};

/// Computes v2 hierarchical index geometry: `(levels, idx_bytes, root_nentries)`
/// matching `v2_index_plan()` in `src/col/f2/tier/obj.c`.
pub fn v2_index_plan(nranges: u32) -> (u16, u64, u32) {
    if nranges <= SIFT_REMOTE_V2_INLINE_RANGES {
        return (0, 0, nranges);
    }
    let mut cur = nranges.div_ceil(SIFT_REMOTE_V2_LEAF_RANGES);
    let mut idx_bytes = u64::from(cur) * RemoteIdxBlockHdr::WIRE_SIZE as u64
        + u64::from(nranges) * RemoteRange::WIRE_SIZE as u64;
    let mut level: u16 = 1;
    while cur > SIFT_REMOTE_V2_INT_FANOUT {
        let parents = cur.div_ceil(SIFT_REMOTE_V2_INT_FANOUT);
        idx_bytes += u64::from(parents) * RemoteIdxBlockHdr::WIRE_SIZE as u64
            + u64::from(cur) * RemoteIdxEntry::WIRE_SIZE as u64;
        cur = parents;
        level += 1;
    }
    (level, idx_bytes, cur)
}

pub(crate) use sift_abi::bytes::range_within;

pub(crate) fn validate_ranges(
    ranges: &[RemoteRange],
    stream_len: u64,
    as_corrupt: bool,
) -> TierResult<()> {
    let mut end = 0u64;
    for (i, r) in ranges.iter().enumerate() {
        if r.len == 0
            || r.len > SIFT_TIER_MAX_RUN_BYTES
            || r.off < end
            || !range_within(r.off, u64::from(r.len), stream_len)
        {
            return Err(if as_corrupt {
                TierError::corrupt(format!(
                    "range {i} of the object is empty, oversized, overlaps, or lies outside its stream"
                ))
            } else {
                TierError::arg(format!(
                    "range {i} of the part is empty, longer than a read run, overlaps the one before or ends past the stream"
                ))
            });
        }
        end = r.end();
    }
    Ok(())
}

/// Validates and parses a 64-byte `.siftpart` header (`sift_tier_obj_parse_header`).
pub fn parse_header(buf: &[u8]) -> TierResult<RemotePartHeader> {
    let hdr = RemotePartHeader::decode(buf)?;
    if hdr.magic != SIFT_REMOTE_PART_MAGIC {
        return Err(TierError::corrupt(
            "the object is not a .siftpart (wrong magic)",
        ));
    }
    if (hdr.version != SIFT_REMOTE_PART_VERSION && hdr.version != SIFT_REMOTE_PART_VERSION_V2)
        || usize::from(hdr.hdr_size) != RemotePartHeader::WIRE_SIZE
        || hdr.flags != 0
    {
        return Err(TierError::corrupt(
            "the object has a version or flags this build does not read",
        ));
    }
    if hdr.hdr_crc32c != hdr.compute_crc() {
        return Err(TierError::corrupt(
            "the header of the object has the wrong checksum",
        ));
    }
    if hdr.header_len == 0
        || hdr.header_len as usize > BLCKSZ
        || hdr.total_len > SIFT_REMOTE_MAX_BYTES
        || hdr.stream_len > SIFT_REMOTE_MAX_BYTES
    {
        return Err(TierError::corrupt(
            "the header of the object holds lengths that do not add up",
        ));
    }
    if hdr.version == SIFT_REMOTE_PART_VERSION {
        let expected_foot =
            RemotePartHeader::WIRE_SIZE as u64 + u64::from(hdr.header_len) + hdr.stream_len;
        let expected_total = expected_foot
            + u64::from(hdr.nranges) * RemoteRange::WIRE_SIZE as u64
            + RemoteFooter::WIRE_SIZE as u64;
        if hdr.nranges > SIFT_REMOTE_MAX_RANGES_BASE
            || hdr.footer_off != expected_foot
            || hdr.total_len != expected_total
        {
            return Err(TierError::corrupt(
                "the header of the object holds lengths that do not add up",
            ));
        }
    } else if hdr.footer_off < hdr.stream_len
        || hdr.total_len <= hdr.footer_off
        || hdr.total_len - hdr.footer_off > u64::from(SIFT_REMOTE_V2_ROOT_MAX)
    {
        return Err(TierError::corrupt(
            "the v2 header of the object holds invalid root offsets",
        ));
    }
    Ok(hdr)
}

/// Validates and parses the v1 range table + `SFPF` footer (`sift_tier_obj_parse_tail`).
pub fn parse_base_tail(hdr: &RemotePartHeader, tail: &[u8]) -> TierResult<Vec<RemoteRange>> {
    let table_len = hdr.nranges as usize * RemoteRange::WIRE_SIZE;
    if tail.len() != table_len + RemoteFooter::WIRE_SIZE {
        return Err(TierError::corrupt("v1 tail length mismatch"));
    }
    let foot = RemoteFooter::decode(&tail[table_len..])?;
    if foot.magic != SIFT_REMOTE_FOOTER_MAGIC
        || foot.nranges != hdr.nranges
        || foot.table_crc32c != crc32c_extend(0, &tail[..table_len])
    {
        return Err(TierError::corrupt(
            "the range table of the object has the wrong footer or checksum",
        ));
    }
    let ranges: Vec<_> = (tail[..table_len].chunks_exact(RemoteRange::WIRE_SIZE))
        .into_iter()
        .map(|chunk| RemoteRange::decode(chunk))
        .collect();
    validate_ranges(&ranges, hdr.stream_len, true)?;
    Ok(ranges)
}

/// Parsed v2 bounded metadata root (`sift_tier_obj_parse_v2_root`).
#[derive(Clone, Debug)]
pub struct ParsedV2Root {
    pub header: RemotePartHeader,
    pub image: Vec<u8>,
    pub root_meta: RemoteRootMeta,
    pub inline_ranges: Vec<RemoteRange>,
    pub root_entries: Vec<RemoteIdxEntry>,
}

/// Validates and parses a v2 bounded metadata root against `r`.
pub fn parse_v2_root(buf: &[u8], r: &TierPartRef) -> TierResult<ParsedV2Root> {
    let v2 = r
        .v2()
        .ok_or_else(|| TierError::mismatch("ref does not carry a v2 metadata locator"))?;
    let min_len =
        RemotePartHeader::WIRE_SIZE + RemoteRootMeta::WIRE_SIZE + RemoteTrailerV2::WIRE_SIZE;
    if buf.len() < min_len
        || buf.len() > SIFT_REMOTE_V2_ROOT_MAX as usize
        || buf.len() != v2.root_len as usize
    {
        return Err(TierError::corrupt(format!(
            "the v2 metadata root length {} is invalid",
            buf.len()
        )));
    }
    if crc32c_extend(0, buf) != v2.root_crc32c {
        return Err(TierError::corrupt(
            "the v2 metadata root CRC32C does not match the directory ref",
        ));
    }
    let root_sha = sha256(buf);
    if le::u64_at(&root_sha, 0) != v2.root_digest {
        return Err(TierError::corrupt(
            "the v2 metadata root digest does not match the directory ref",
        ));
    }
    let tr_off = buf.len() - RemoteTrailerV2::WIRE_SIZE;
    let tr = RemoteTrailerV2::decode(&buf[tr_off..])?;
    if tr.magic != SIFT_REMOTE_TRAILER_V2_MAGIC
        || tr.version != u32::from(SIFT_REMOTE_PART_VERSION_V2)
        || tr.root_off != v2.root_off
        || tr.root_len != v2.root_len
        || tr.total_len != r.byte_len
        || tr.root_crc32c != crc32c_extend(0, &buf[..tr_off])
    {
        return Err(TierError::corrupt(
            "the v2 metadata trailer is corrupt or mismatched",
        ));
    }
    let hdr = parse_header(&buf[..RemotePartHeader::WIRE_SIZE])?;
    if hdr.version != SIFT_REMOTE_PART_VERSION_V2
        || hdr.footer_off != tr.root_off
        || hdr.total_len != tr.total_len
    {
        return Err(TierError::corrupt(
            "the v2 metadata header disagrees with its trailer",
        ));
    }
    let img_start = RemotePartHeader::WIRE_SIZE;
    let img_end = img_start + hdr.header_len as usize;
    let rmeta_end = img_end + RemoteRootMeta::WIRE_SIZE;
    if rmeta_end > tr_off {
        return Err(TierError::corrupt("the v2 metadata root is truncated"));
    }
    let image = &buf[img_start..img_end];
    if crc32c_extend(0, image) != hdr.image_crc32c {
        return Err(TierError::corrupt(
            "the v2 header image has the wrong checksum",
        ));
    }
    let rmeta = RemoteRootMeta::decode(&buf[img_end..rmeta_end])?;
    if rmeta.magic != SIFT_REMOTE_V2_ROOT_MAGIC
        || rmeta.index_levels > SIFT_REMOTE_V2_MAX_LEVELS
        || rmeta.idx_off != hdr.stream_len
        || rmeta.idx_off.saturating_add(rmeta.idx_len) != tr.root_off
    {
        return Err(TierError::corrupt("the v2 root metadata header is invalid"));
    }
    let entries_slice = &buf[rmeta_end..tr_off];
    if rmeta.index_levels == 0 {
        if rmeta.nentries != hdr.nranges
            || rmeta.nentries as usize * RemoteRange::WIRE_SIZE != entries_slice.len()
        {
            return Err(TierError::corrupt(
                "the v2 inline range count disagrees with root size",
            ));
        }
    } else if rmeta.nentries == 0
        || rmeta.nentries > SIFT_REMOTE_V2_INT_FANOUT
        || rmeta.nentries as usize * RemoteIdxEntry::WIRE_SIZE != entries_slice.len()
    {
        return Err(TierError::corrupt(
            "the v2 index directory count disagrees with root size",
        ));
    }
    if !entries_slice.is_empty() && crc32c_extend(0, entries_slice) != rmeta.entries_crc32c {
        return Err(TierError::corrupt("the v2 root entries checksum is wrong"));
    }

    let mut inline_ranges = Vec::new();
    let mut root_entries = Vec::new();
    if rmeta.index_levels == 0 {
        for chunk in entries_slice.chunks_exact(RemoteRange::WIRE_SIZE) {
            inline_ranges.push(RemoteRange::decode(chunk));
        }
        validate_ranges(&inline_ranges, hdr.stream_len, true)?;
    } else {
        for chunk in entries_slice.chunks_exact(RemoteIdxEntry::WIRE_SIZE) {
            root_entries.push(RemoteIdxEntry::decode(chunk));
        }
        validate_idx_entries(
            &root_entries,
            hdr.stream_len,
            Some((rmeta.idx_off, tr.root_off)),
        )?;
    }

    Ok(ParsedV2Root {
        header: hdr,
        image: image.to_vec(),
        root_meta: rmeta,
        inline_ranges,
        root_entries,
    })
}

fn validate_idx_entries(
    entries: &[RemoteIdxEntry],
    stream_len: u64,
    blk_bounds: Option<(u64, u64)>,
) -> TierResult<()> {
    for (i, e) in entries.iter().enumerate() {
        let out_of_order = i > 0 && e.first_off < entries[i - 1].last_end;
        let bad_blk_bounds = match blk_bounds {
            Some((idx_off, root_off)) => {
                e.blk_off < idx_off || !range_within(e.blk_off, u64::from(e.blk_len), root_off)
            }
            None => false,
        };
        if e.first_off >= e.last_end
            || e.last_end > stream_len
            || out_of_order
            || (e.blk_len as usize) < RemoteIdxBlockHdr::WIRE_SIZE
            || e.blk_len > SIFT_REMOTE_V2_ROOT_MAX
            || bad_blk_bounds
        {
            return Err(TierError::corrupt(format!("v2 index entry {i} is invalid")));
        }
    }
    Ok(())
}

/// Decoded `SF2I` v2 index block.
#[derive(Clone, Debug)]
pub enum ParsedV2IdxBlock {
    Leaf(Vec<RemoteRange>),
    Interior(Vec<RemoteIdxEntry>),
}

fn decode_idx_items<T>(
    pay: &[u8],
    nentries: u32,
    max_entries: u32,
    item_size: usize,
    decode: impl Fn(&[u8]) -> T,
    kind: &str,
) -> TierResult<Vec<T>> {
    if nentries > max_entries || nentries as usize * item_size != pay.len() {
        return Err(TierError::corrupt(format!(
            "v2 {kind} index block size mismatch"
        )));
    }
    Ok(pay.chunks_exact(item_size).map(decode).collect())
}

/// Validates and parses an external v2 `SF2I` index block (`sift_tier_obj_parse_v2_idx_block`).
pub fn parse_v2_idx_block(
    buf: &[u8],
    expected_level: u16,
    expected_crc: u32,
    stream_len: u64,
) -> TierResult<ParsedV2IdxBlock> {
    if buf.len() < RemoteIdxBlockHdr::WIRE_SIZE || buf.len() > SIFT_REMOTE_V2_ROOT_MAX as usize {
        return Err(TierError::corrupt(format!(
            "v2 index block length {} is invalid",
            buf.len()
        )));
    }
    if crc32c_extend(0, buf) != expected_crc {
        return Err(TierError::corrupt("v2 index block CRC32C mismatch"));
    }
    let bh = RemoteIdxBlockHdr::decode(&buf[..RemoteIdxBlockHdr::WIRE_SIZE])?;
    let pay = &buf[RemoteIdxBlockHdr::WIRE_SIZE..];
    if bh.magic != SIFT_REMOTE_IDX_BLK_MAGIC
        || bh.level != expected_level
        || bh.nentries == 0
        || crc32c_extend(0, pay) != bh.payload_crc32c
    {
        return Err(TierError::corrupt(
            "v2 index block header or payload checksum is invalid",
        ));
    }
    if expected_level == 0 {
        let ranges = decode_idx_items(
            pay,
            bh.nentries,
            SIFT_REMOTE_V2_LEAF_RANGES,
            RemoteRange::WIRE_SIZE,
            RemoteRange::decode,
            "leaf",
        )?;
        validate_ranges(&ranges, stream_len, true)?;
        Ok(ParsedV2IdxBlock::Leaf(ranges))
    } else {
        let ents = decode_idx_items(
            pay,
            bh.nentries,
            SIFT_REMOTE_V2_INT_FANOUT,
            RemoteIdxEntry::WIRE_SIZE,
            RemoteIdxEntry::decode,
            "interior",
        )?;
        validate_idx_entries(&ents, stream_len, None)?;
        Ok(ParsedV2IdxBlock::Interior(ents))
    }
}

/// Returns `(first, count)` of ranges intersecting `[off, off + len)` (`sift_tier_ranges_cover`).
pub fn ranges_cover(ranges: &[RemoteRange], off: u64, len: u64) -> (usize, usize) {
    let first = ranges.partition_point(|r| r.end() <= off);
    let mut cnt = 0usize;
    if len > 0 {
        let end = off.saturating_add(len);
        while first + cnt < ranges.len() && ranges[first + cnt].off < end {
            cnt += 1;
        }
    }
    (first, cnt)
}
