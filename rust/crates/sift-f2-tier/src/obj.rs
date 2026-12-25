//! `.siftpart` v1 (`SFP2`/`SFPF`) and Format 2.4 v2 (`SFR2`/`SF2T`/`SF2I`,
//! compat bit 49 `SIFT_F24_REMOTE_OBJECT_V2`) streaming writer, root/index
//! parser, upload verifier, and full integrity `check`.
//!
//! Matches `src/col/f2/tier/{obj.c,tier.c}` byte-for-byte.

use sift_f2_wire::page::BLCKSZ;

use crate::crypto::{SHA256_LEN, Sha256, crc32c_extend, hex_encode, sha256};
use crate::store::ObjectStore;
use crate::wire::{
    RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader, RemoteRange, RemoteRootMeta,
    RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC, SIFT_REMOTE_IDX_BLK_MAGIC, SIFT_REMOTE_MAX_BYTES,
    SIFT_REMOTE_MAX_RANGES_BASE, SIFT_REMOTE_PART_MAGIC, SIFT_REMOTE_PART_VERSION,
    SIFT_REMOTE_PART_VERSION_V2, SIFT_REMOTE_TRAILER_V2_MAGIC, SIFT_REMOTE_V2_INLINE_RANGES,
    SIFT_REMOTE_V2_INT_FANOUT, SIFT_REMOTE_V2_LEAF_RANGES, SIFT_REMOTE_V2_MAX_LEVELS,
    SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2,
    SIFT_TIER_REMOTE_ONLY, TierPartRef, TierRefTail, TierRefV2, key_ok,
};
use crate::{TierError, TierResult, le};

const DIGEST_CHUNK: u64 = 1 << 20;

/// `.siftpart` format version to emit.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftPartVersion {
    V1,
    V2,
}

/// Input describing a part to serialize into a `.siftpart` object (`SiftTierPartSrc`).
#[derive(Clone, Debug)]
pub struct PartBuildInput<'a> {
    pub part_gen: u64,
    pub part_id: u32,
    pub rel_number: u32,
    pub image: &'a [u8],
    pub stream: &'a [u8],
    /// Non-overlapping checksummed ranges in ascending `off` order (their
    /// `crc32c` fields are computed during build).
    pub ranges: &'a [RemoteRange],
}

/// Serialized `.siftpart` object together with its digests and v2 root locator.
#[derive(Clone, Debug)]
pub struct BuiltSiftPart {
    pub version: SiftPartVersion,
    pub header: RemotePartHeader,
    pub bytes: Vec<u8>,
    pub crc32c: u32,
    pub sha256: [u8; SHA256_LEN],
    pub sha256_hex: String,
    pub obj_hash: [u64; 2],
    pub v2_ref: Option<TierRefV2>,
}

/// Stream byte range request for `RemotePartReader::read_ranges` (`SiftByteRange`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ByteRange {
    pub off: u64,
    pub len: u64,
}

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

pub(crate) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

fn validate_ranges(ranges: &[RemoteRange], stream_len: u64, as_corrupt: bool) -> TierResult<()> {
    let mut end = 0u64;
    for (i, r) in ranges.iter().enumerate() {
        if r.len == 0
            || r.len > SIFT_TIER_MAX_RUN_BYTES
            || r.off < end
            || !range_within(r.off, u64::from(r.len), stream_len)
        {
            let msg = format!(
                "range {i} of the object is empty, oversized, overlaps, or lies outside its stream"
            );
            return Err(if as_corrupt {
                TierError::corrupt(msg)
            } else {
                TierError::arg(msg)
            });
        }
        end = r.end();
    }
    Ok(())
}

fn compute_work_ranges(ranges: &[RemoteRange], stream: &[u8]) -> Vec<RemoteRange> {
    ranges
        .iter()
        .map(|r| {
            let start = r.off as usize;
            let end = start + r.len as usize;
            RemoteRange {
                crc32c: crc32c_extend(0, &stream[start..end]),
                ..*r
            }
        })
        .collect()
}

fn sha256_prefix_u64x2(digest: &[u8; SHA256_LEN]) -> [u64; 2] {
    [le::u64_at(digest, 0), le::u64_at(digest, 8)]
}

/// Builds a `.siftpart` v1 or v2 object (`sift_tier_obj_build` / `sift_tier_obj_build_v2`).
pub fn build_siftpart(
    input: &PartBuildInput<'_>,
    version: SiftPartVersion,
) -> TierResult<BuiltSiftPart> {
    if input.image.is_empty() || input.image.len() > BLCKSZ || input.part_gen == 0 {
        return Err(TierError::arg(
            "the part to tier requires a non-empty image (<= 8192 B) and non-zero part_gen",
        ));
    }
    let nranges = u32::try_from(input.ranges.len())
        .map_err(|_| TierError::too_large("too many ranges for .siftpart"))?;
    if version == SiftPartVersion::V1 && nranges > SIFT_REMOTE_MAX_RANGES_BASE {
        return Err(TierError::arg("too many ranges for v1 .siftpart"));
    }
    let stream_len = input.stream.len() as u64;
    validate_ranges(input.ranges, stream_len, false)?;
    let work_ranges = compute_work_ranges(input.ranges, input.stream);

    match version {
        SiftPartVersion::V1 => build_base(input, &work_ranges),
        SiftPartVersion::V2 => build_v2(input, &work_ranges),
    }
}

fn make_part_header(
    input: &PartBuildInput<'_>,
    version: u16,
    nranges: u32,
    footer_off: u64,
    total_len: u64,
) -> RemotePartHeader {
    let mut hdr = RemotePartHeader {
        magic: SIFT_REMOTE_PART_MAGIC,
        version,
        hdr_size: RemotePartHeader::WIRE_SIZE as u16,
        flags: 0,
        header_len: input.image.len() as u32,
        part_gen: input.part_gen,
        part_id: input.part_id,
        nranges,
        stream_len: input.stream.len() as u64,
        footer_off,
        total_len,
        image_crc32c: crc32c_extend(0, input.image),
        hdr_crc32c: 0,
    };
    hdr.hdr_crc32c = hdr.compute_crc();
    hdr
}

fn finalize_built_part(
    version: SiftPartVersion,
    header: RemotePartHeader,
    bytes: Vec<u8>,
    v2_ref: Option<TierRefV2>,
) -> BuiltSiftPart {
    let crc = crc32c_extend(0, &bytes);
    let digest = sha256(&bytes);
    BuiltSiftPart {
        version,
        header,
        bytes,
        crc32c: crc,
        sha256: digest,
        sha256_hex: hex_encode(&digest),
        obj_hash: sha256_prefix_u64x2(&digest),
        v2_ref,
    }
}

fn build_base(
    input: &PartBuildInput<'_>,
    work_ranges: &[RemoteRange],
) -> TierResult<BuiltSiftPart> {
    let nranges = work_ranges.len() as u32;
    let table_len = work_ranges.len() * RemoteRange::WIRE_SIZE;
    let tail_len = table_len + RemoteFooter::WIRE_SIZE;
    let footer_off =
        RemotePartHeader::WIRE_SIZE as u64 + input.image.len() as u64 + input.stream.len() as u64;
    let total_len = footer_off + tail_len as u64;
    if total_len > SIFT_REMOTE_MAX_BYTES {
        return Err(TierError::too_large(
            "the part is larger than one .siftpart object can hold",
        ));
    }

    let hdr = make_part_header(
        input,
        SIFT_REMOTE_PART_VERSION,
        nranges,
        footer_off,
        total_len,
    );

    let mut bytes = Vec::with_capacity(total_len as usize);
    let mut hdr_raw = [0u8; RemotePartHeader::WIRE_SIZE];
    hdr.encode(&mut hdr_raw);
    bytes.extend_from_slice(&hdr_raw);
    bytes.extend_from_slice(input.image);
    bytes.extend_from_slice(input.stream);

    let table_start = bytes.len();
    bytes.resize(table_start + table_len, 0);
    for (i, r) in work_ranges.iter().enumerate() {
        let off = table_start + i * RemoteRange::WIRE_SIZE;
        r.encode(&mut bytes[off..off + RemoteRange::WIRE_SIZE]);
    }
    let table_crc = crc32c_extend(0, &bytes[table_start..table_start + table_len]);
    let foot = RemoteFooter {
        magic: SIFT_REMOTE_FOOTER_MAGIC,
        nranges,
        table_crc32c: table_crc,
        pad: 0,
    };
    let mut foot_raw = [0u8; RemoteFooter::WIRE_SIZE];
    foot.encode(&mut foot_raw);
    bytes.extend_from_slice(&foot_raw);

    Ok(finalize_built_part(SiftPartVersion::V1, hdr, bytes, None))
}

fn encode_idx_block(level: u16, nentries: u32, payload: &[u8]) -> Vec<u8> {
    let mut blk = Vec::with_capacity(RemoteIdxBlockHdr::WIRE_SIZE + payload.len());
    let bh = RemoteIdxBlockHdr {
        magic: SIFT_REMOTE_IDX_BLK_MAGIC,
        level,
        pad: 0,
        nentries,
        payload_crc32c: crc32c_extend(0, payload),
    };
    let mut bh_raw = [0u8; RemoteIdxBlockHdr::WIRE_SIZE];
    bh.encode(&mut bh_raw);
    blk.extend_from_slice(&bh_raw);
    blk.extend_from_slice(payload);
    blk
}

fn build_v2_index_blocks(
    work_ranges: &[RemoteRange],
    levels: u16,
    bytes: &mut Vec<u8>,
) -> Vec<RemoteIdxEntry> {
    let nranges = work_ranges.len() as u32;
    let nleaves = nranges.div_ceil(SIFT_REMOTE_V2_LEAF_RANGES);
    let mut cur_entries = Vec::with_capacity(nleaves as usize);
    for i in 0..nleaves {
        let first = (i * SIFT_REMOTE_V2_LEAF_RANGES) as usize;
        let cnt = (SIFT_REMOTE_V2_LEAF_RANGES as usize).min(work_ranges.len() - first);
        let mut pay = vec![0u8; cnt * RemoteRange::WIRE_SIZE];
        for (k, r) in work_ranges[first..first + cnt].iter().enumerate() {
            r.encode(&mut pay[k * RemoteRange::WIRE_SIZE..(k + 1) * RemoteRange::WIRE_SIZE]);
        }
        let blk = encode_idx_block(0, cnt as u32, &pay);
        let blk_off = bytes.len() as u64;
        let blk_crc = crc32c_extend(0, &blk);
        cur_entries.push(RemoteIdxEntry {
            first_off: work_ranges[first].off,
            last_end: work_ranges[first + cnt - 1].end(),
            blk_off,
            blk_len: blk.len() as u32,
            blk_crc32c: blk_crc,
        });
        bytes.extend_from_slice(&blk);
    }
    for lvl in 1..levels {
        let np = (cur_entries.len() as u32).div_ceil(SIFT_REMOTE_V2_INT_FANOUT);
        let mut next = Vec::with_capacity(np as usize);
        for i in 0..np {
            let first = (i * SIFT_REMOTE_V2_INT_FANOUT) as usize;
            let cnt = (SIFT_REMOTE_V2_INT_FANOUT as usize).min(cur_entries.len() - first);
            let mut pay = vec![0u8; cnt * RemoteIdxEntry::WIRE_SIZE];
            for (k, e) in cur_entries[first..first + cnt].iter().enumerate() {
                e.encode(
                    &mut pay[k * RemoteIdxEntry::WIRE_SIZE..(k + 1) * RemoteIdxEntry::WIRE_SIZE],
                );
            }
            let blk = encode_idx_block(lvl, cnt as u32, &pay);
            let blk_off = bytes.len() as u64;
            let blk_crc = crc32c_extend(0, &blk);
            next.push(RemoteIdxEntry {
                first_off: cur_entries[first].first_off,
                last_end: cur_entries[first + cnt - 1].last_end,
                blk_off,
                blk_len: blk.len() as u32,
                blk_crc32c: blk_crc,
            });
            bytes.extend_from_slice(&blk);
        }
        cur_entries = next;
    }
    cur_entries
}

fn build_v2(input: &PartBuildInput<'_>, work_ranges: &[RemoteRange]) -> TierResult<BuiltSiftPart> {
    let nranges = work_ranges.len() as u32;
    let (levels, idx_bytes, root_n) = v2_index_plan(nranges);
    if levels > SIFT_REMOTE_V2_MAX_LEVELS {
        return Err(TierError::too_large(
            "the part exceeds the maximum Remote Object v2 index depth",
        ));
    }
    let entries_bytes = if levels == 0 {
        root_n as usize * RemoteRange::WIRE_SIZE
    } else {
        root_n as usize * RemoteIdxEntry::WIRE_SIZE
    };
    let root_len = (RemotePartHeader::WIRE_SIZE
        + input.image.len()
        + RemoteRootMeta::WIRE_SIZE
        + entries_bytes
        + RemoteTrailerV2::WIRE_SIZE) as u32;
    if root_len > SIFT_REMOTE_V2_ROOT_MAX {
        return Err(TierError::too_large(format!(
            "the v2 metadata root ({root_len} bytes) exceeds {SIFT_REMOTE_V2_ROOT_MAX} bytes"
        )));
    }
    let stream_len = input.stream.len() as u64;
    let root_off = stream_len + idx_bytes;
    let total_len = root_off + u64::from(root_len);
    if total_len > SIFT_REMOTE_MAX_BYTES {
        return Err(TierError::too_large(
            "the part is larger than one .siftpart object can hold",
        ));
    }

    let hdr = make_part_header(
        input,
        SIFT_REMOTE_PART_VERSION_V2,
        nranges,
        root_off,
        total_len,
    );

    let mut bytes = Vec::with_capacity(total_len as usize);
    bytes.extend_from_slice(input.stream);
    let root_idx_entries = if levels > 0 {
        build_v2_index_blocks(work_ranges, levels, &mut bytes)
    } else {
        Vec::new()
    };

    let root_start = bytes.len();
    let mut hdr_raw = [0u8; RemotePartHeader::WIRE_SIZE];
    hdr.encode(&mut hdr_raw);
    bytes.extend_from_slice(&hdr_raw);
    bytes.extend_from_slice(input.image);

    let mut entries_raw = vec![0u8; entries_bytes];
    if levels == 0 {
        for (i, r) in work_ranges.iter().enumerate() {
            r.encode(
                &mut entries_raw[i * RemoteRange::WIRE_SIZE..(i + 1) * RemoteRange::WIRE_SIZE],
            );
        }
    } else {
        for (i, e) in root_idx_entries.iter().enumerate() {
            e.encode(
                &mut entries_raw
                    [i * RemoteIdxEntry::WIRE_SIZE..(i + 1) * RemoteIdxEntry::WIRE_SIZE],
            );
        }
    }
    let rmeta = RemoteRootMeta {
        magic: SIFT_REMOTE_V2_ROOT_MAGIC,
        index_levels: levels,
        pad: 0,
        nentries: root_n,
        entries_crc32c: if entries_raw.is_empty() {
            0
        } else {
            crc32c_extend(0, &entries_raw)
        },
        idx_off: stream_len,
        idx_len: idx_bytes,
    };
    let mut rmeta_raw = [0u8; RemoteRootMeta::WIRE_SIZE];
    rmeta.encode(&mut rmeta_raw);
    bytes.extend_from_slice(&rmeta_raw);
    bytes.extend_from_slice(&entries_raw);

    let pre_trailer_crc = crc32c_extend(0, &bytes[root_start..]);
    let trailer = RemoteTrailerV2 {
        magic: SIFT_REMOTE_TRAILER_V2_MAGIC,
        version: u32::from(SIFT_REMOTE_PART_VERSION_V2),
        root_off,
        root_len,
        root_crc32c: pre_trailer_crc,
        total_len,
    };
    let mut tr_raw = [0u8; RemoteTrailerV2::WIRE_SIZE];
    trailer.encode(&mut tr_raw);
    bytes.extend_from_slice(&tr_raw);

    let root_slice = &bytes[root_start..];
    let root_crc_full = crc32c_extend(0, root_slice);
    let root_sha = sha256(root_slice);
    let v2_ref = TierRefV2 {
        root_off,
        root_len,
        root_crc32c: root_crc_full,
        root_digest: le::u64_at(&root_sha, 0),
    };
    Ok(finalize_built_part(
        SiftPartVersion::V2,
        hdr,
        bytes,
        Some(v2_ref),
    ))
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
    let mut ranges = Vec::with_capacity(hdr.nranges as usize);
    for chunk in tail[..table_len].chunks_exact(RemoteRange::WIRE_SIZE) {
        ranges.push(RemoteRange::decode(chunk));
    }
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

pub(crate) fn header_names_ref(
    hdr: &RemotePartHeader,
    r: &TierPartRef,
    key: &str,
) -> TierResult<()> {
    if hdr.total_len != r.byte_len
        || hdr.header_len != r.header_len
        || hdr.part_gen != r.part_gen
        || hdr.part_id != r.part_id
    {
        return Err(TierError::mismatch(format!(
            "object {key} is not part {} of the directory",
            r.part_gen
        )));
    }
    Ok(())
}

/// Uploads a `.siftpart` (v1 or v2) to `store`, verifies read-back metadata,
/// and returns its `TierPartRef` (`sift_tier_upload_opts`).
pub fn upload_part(
    store: &dyn ObjectStore,
    key: &str,
    input: &PartBuildInput<'_>,
    policy_id: u32,
    now_us: i64,
    version: SiftPartVersion,
) -> TierResult<TierPartRef> {
    if !key_ok(key) {
        return Err(TierError::arg(format!("{key} is not an object name")));
    }
    let built = build_siftpart(input, version)?;
    let put_info = store.put(key, &built.bytes, &built.sha256_hex)?;
    let head_info = store.head(key)?;
    if head_info.len != built.bytes.len() as u64
        || (!put_info.etag.is_empty()
            && !head_info.etag.is_empty()
            && head_info.etag != put_info.etag)
    {
        return Err(TierError::mismatch(format!(
            "store holds {} bytes, {} were put",
            head_info.len,
            built.bytes.len()
        )));
    }
    if let Some(v2) = built.v2_ref {
        let got = store.get_range(key, v2.root_off, u64::from(v2.root_len))?;
        let off = v2.root_off as usize;
        if got != built.bytes[off..off + v2.root_len as usize] {
            return Err(TierError::mismatch("stored v2 root differs from put bytes"));
        }
    } else {
        let got_hdr = store.get_range(key, 0, RemotePartHeader::WIRE_SIZE as u64)?;
        if got_hdr != built.bytes[..RemotePartHeader::WIRE_SIZE] {
            return Err(TierError::mismatch(
                "stored v1 header differs from put bytes",
            ));
        }
        let tail_off = built.header.footer_off as usize;
        let tail_len = built.bytes.len() - tail_off;
        let got_tail = store.get_range(key, built.header.footer_off, tail_len as u64)?;
        if got_tail != built.bytes[tail_off..] {
            return Err(TierError::mismatch("stored v1 tail differs from put bytes"));
        }
    }
    if store.is_local() {
        let (got_crc, got_sha) = digest_stored(store, key, built.bytes.len() as u64)?;
        if got_crc != built.crc32c || got_sha != built.sha256 {
            return Err(TierError::mismatch(
                "local object read-back digest differs from object put",
            ));
        }
    }

    let tail = match built.v2_ref {
        Some(v2) => TierRefTail::V2(v2),
        None => {
            let mut etag = [0u8; 24];
            let raw = put_info.etag.as_bytes();
            let n = raw.len().min(etag.len());
            etag[..n].copy_from_slice(&raw[..n]);
            TierRefTail::BaseEtag(etag)
        }
    };
    Ok(TierPartRef {
        part_gen: input.part_gen,
        part_id: input.part_id,
        flags: SIFT_TIER_REMOTE_ONLY
            | if version == SiftPartVersion::V2 {
                SIFT_TIER_OBJ_V2
            } else {
                0
            },
        byte_len: built.bytes.len() as u64,
        header_len: input.image.len() as u32,
        stream_crc32c: built.crc32c,
        obj_hash: built.obj_hash,
        policy_id,
        rel_number: input.rel_number,
        tiered_at: now_us,
        expires_at: 0,
        tail,
    })
}

fn digest_stored(
    store: &dyn ObjectStore,
    key: &str,
    total_len: u64,
) -> TierResult<(u32, [u8; SHA256_LEN])> {
    let mut sha = Sha256::new();
    let mut crc = 0u32;
    let mut off = 0u64;
    while off < total_len {
        let take = DIGEST_CHUNK.min(total_len - off);
        let chunk = store.get_range(key, off, take)?;
        sha.update(&chunk);
        crc = crc32c_extend(crc, &chunk);
        off += take;
    }
    Ok((crc, sha.finalize()))
}

/// Full object integrity check (`sift_tier_check_object` in `tier.c`).
pub fn check_object(store: &dyn ObjectStore, key: &str, r: &TierPartRef) -> TierResult<()> {
    let info = store.head(key)?;
    if info.len != r.byte_len {
        return Err(TierError::mismatch(format!(
            "object {key} holds {} bytes, directory says {}",
            info.len, r.byte_len
        )));
    }
    if r.is_v2() {
        let v2 = r
            .v2()
            .ok_or_else(|| TierError::mismatch("v2 ref missing root locator"))?;
        if v2.root_len > SIFT_REMOTE_V2_ROOT_MAX
            || v2.root_off.saturating_add(u64::from(v2.root_len)) != r.byte_len
        {
            return Err(TierError::mismatch(format!(
                "v2 object {key} has invalid root locator"
            )));
        }
        let root = store.get_range(key, v2.root_off, u64::from(v2.root_len))?;
        let parsed = parse_v2_root(&root, r)?;
        header_names_ref(&parsed.header, r, key)?;
    } else {
        if info.len < RemotePartHeader::WIRE_SIZE as u64 {
            return Err(TierError::mismatch(format!(
                "object {key} is shorter than its header"
            )));
        }
        let first = store.get_range(key, 0, RemotePartHeader::WIRE_SIZE as u64)?;
        let hdr = parse_header(&first)?;
        header_names_ref(&hdr, r, key)?;
    }
    let (crc, sha) = digest_stored(store, key, info.len)?;
    let hash = sha256_prefix_u64x2(&sha);
    if crc != r.stream_crc32c || hash != r.obj_hash {
        return Err(TierError::mismatch(format!(
            "object {key} checksum or SHA-256 differs from directory"
        )));
    }
    Ok(())
}
