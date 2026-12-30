use crate::crypto::{Sha256, crc32c_extend, sha256};
use crate::obj::{v2_index_plan, validate_ranges};
use crate::wire::*;
use crate::{TierError, TierResult, TierStatus, le};
use sift_f2_wire::page::BLCKSZ;

pub const INVALID_PART: &str =
    "the part to tier has no image of at most a page, stream reader or generation";

pub fn valid_shape(part_gen: u64, image_len: usize, nranges: usize, v2: bool) -> bool {
    (1..=BLCKSZ).contains(&image_len)
        && part_gen != 0
        && (v2 || nranges <= SIFT_REMOTE_MAX_RANGES_BASE as usize)
}

pub fn plan_object(
    part_gen: u64,
    part_id: u32,
    image: &[u8],
    stream_len: u64,
    ranges: &[RemoteRange],
    v2: bool,
) -> TierResult<RemotePartHeader> {
    if !valid_shape(part_gen, image.len(), ranges.len(), v2) {
        return Err(TierError::arg(INVALID_PART));
    }
    let nranges = u32::try_from(ranges.len()).map_err(|_| TierError::arg(INVALID_PART))?;
    validate_ranges(ranges, stream_len, false)?;
    let prefix = (RemotePartHeader::WIRE_SIZE + image.len()) as u64;
    let (version, before_footer, footer_len) = if v2 {
        let (levels, index_len, count) = v2_index_plan(nranges);
        if levels > SIFT_REMOTE_V2_MAX_LEVELS {
            return Err(TierError::new(
                TierStatus::TooLarge,
                "the part exceeds the maximum Remote Object v2 index depth",
            ));
        }
        let width = if levels == 0 {
            RemoteRange::WIRE_SIZE
        } else {
            RemoteIdxEntry::WIRE_SIZE
        };
        let root_len = prefix
            + (RemoteRootMeta::WIRE_SIZE + RemoteTrailerV2::WIRE_SIZE) as u64
            + u64::from(count) * width as u64;
        if root_len > u64::from(SIFT_REMOTE_V2_ROOT_MAX) {
            return Err(TierError::new(
                TierStatus::TooLarge,
                format!(
                    "the v2 metadata root ({root_len} bytes) exceeds {SIFT_REMOTE_V2_ROOT_MAX} bytes"
                ),
            ));
        }
        (SIFT_REMOTE_PART_VERSION_V2, index_len, root_len)
    } else {
        let table_len = ranges.len() * RemoteRange::WIRE_SIZE;
        (
            SIFT_REMOTE_PART_VERSION,
            prefix,
            (table_len + RemoteFooter::WIRE_SIZE) as u64,
        )
    };
    if stream_len > SIFT_REMOTE_MAX_BYTES
        || before_footer + footer_len > SIFT_REMOTE_MAX_BYTES - stream_len
    {
        return Err(TierError::new(
            TierStatus::TooLarge,
            format!("the part is larger than one object ({SIFT_REMOTE_MAX_BYTES} bytes) can hold"),
        ));
    }
    let footer_off = stream_len + before_footer;
    let mut hdr = RemotePartHeader {
        magic: SIFT_REMOTE_PART_MAGIC,
        version,
        hdr_size: RemotePartHeader::WIRE_SIZE as u16,
        flags: 0,
        header_len: image.len() as u32,
        part_gen,
        part_id,
        nranges,
        stream_len,
        footer_off,
        total_len: footer_off + footer_len,
        image_crc32c: crc32c_extend(0, image),
        hdr_crc32c: 0,
    };
    hdr.hdr_crc32c = hdr.compute_crc();
    Ok(hdr)
}

pub fn feed_ranges(ranges: &mut [RemoteRange], off: u64, buf: &[u8]) -> usize {
    let end = off + buf.len() as u64;
    let mut consumed = 0;
    for range in ranges {
        if range.off >= end {
            break;
        }
        let from = off.max(range.off);
        let to = end.min(range.end());
        range.crc32c = crc32c_extend(
            range.crc32c,
            &buf[(from - off) as usize..(to - off) as usize],
        );
        if to < range.end() {
            break;
        }
        consumed += 1;
    }
    consumed
}

fn encode_ranges(ranges: &[RemoteRange], dst: &mut [u8]) {
    for (range, chunk) in ranges
        .iter()
        .zip(dst.chunks_exact_mut(RemoteRange::WIRE_SIZE))
    {
        range.encode(chunk);
    }
}

fn encode_entries(entries: &[RemoteIdxEntry], dst: &mut [u8]) {
    for (entry, chunk) in entries
        .iter()
        .zip(dst.chunks_exact_mut(RemoteIdxEntry::WIRE_SIZE))
    {
        entry.encode(chunk);
    }
}

pub fn tail_size(hdr: &RemotePartHeader) -> u64 {
    hdr.total_len
        - if hdr.version == SIFT_REMOTE_PART_VERSION_V2 {
            hdr.stream_len
        } else {
            hdr.footer_off
        }
}

pub fn initialize_buffers(
    hdr: &RemotePartHeader,
    work: &mut [RemoteRange],
    tail: &mut [u8],
) -> TierResult<()> {
    if work.len() != hdr.nranges as usize || tail.len() as u64 != tail_size(hdr) {
        return Err(TierError::arg("out of memory"));
    }
    if hdr.version == SIFT_REMOTE_PART_VERSION {
        write_base_tail(work, tail, false);
    }
    for range in work {
        range.crc32c = 0;
    }
    Ok(())
}

pub fn write_base_tail(ranges: &[RemoteRange], tail: &mut [u8], finalized: bool) {
    let (table, footer) = tail.split_at_mut(ranges.len() * RemoteRange::WIRE_SIZE);
    encode_ranges(ranges, table);
    RemoteFooter {
        magic: SIFT_REMOTE_FOOTER_MAGIC,
        nranges: ranges.len() as u32,
        table_crc32c: if finalized {
            crc32c_extend(0, table)
        } else {
            0
        },
        pad: 0,
    }
    .encode(footer);
}

struct IndexWriter<'a> {
    bytes: &'a mut [u8],
    stream_len: u64,
    pos: usize,
}

impl IndexWriter<'_> {
    fn block(
        &mut self,
        level: u16,
        count: usize,
        first_off: u64,
        last_end: u64,
        encode: impl FnOnce(&mut [u8]),
    ) -> RemoteIdxEntry {
        let width = if level == 0 {
            RemoteRange::WIRE_SIZE
        } else {
            RemoteIdxEntry::WIRE_SIZE
        };
        let len = RemoteIdxBlockHdr::WIRE_SIZE + count * width;
        let block = &mut self.bytes[self.pos..self.pos + len];
        let (header, payload) = block.split_at_mut(RemoteIdxBlockHdr::WIRE_SIZE);
        encode(payload);
        RemoteIdxBlockHdr {
            magic: SIFT_REMOTE_IDX_BLK_MAGIC,
            level,
            pad: 0,
            nentries: count as u32,
            payload_crc32c: crc32c_extend(0, payload),
        }
        .encode(header);
        let blk_off = self.stream_len + self.pos as u64;
        self.pos += len;
        RemoteIdxEntry {
            first_off,
            last_end,
            blk_off,
            blk_len: len as u32,
            blk_crc32c: crc32c_extend(0, block),
        }
    }

    fn write(&mut self, ranges: &[RemoteRange], levels: u16) -> Vec<RemoteIdxEntry> {
        let mut entries: Vec<_> = ranges
            .chunks(SIFT_REMOTE_V2_LEAF_RANGES as usize)
            .map(|leaf| {
                self.block(
                    0,
                    leaf.len(),
                    leaf[0].off,
                    leaf[leaf.len() - 1].end(),
                    |dst| encode_ranges(leaf, dst),
                )
            })
            .collect();
        for level in 1..levels {
            entries = entries
                .chunks(SIFT_REMOTE_V2_INT_FANOUT as usize)
                .map(|group| {
                    self.block(
                        level,
                        group.len(),
                        group[0].first_off,
                        group[group.len() - 1].last_end,
                        |dst| encode_entries(group, dst),
                    )
                })
                .collect();
        }
        entries
    }
}

pub fn write_v2_tail(
    hdr: &RemotePartHeader,
    image: &[u8],
    ranges: &[RemoteRange],
    tail: &mut [u8],
) -> TierRefV2 {
    let (levels, idx_len, nentries) = v2_index_plan(hdr.nranges);
    let (index, root) = tail.split_at_mut(idx_len as usize);
    let root_len = root.len() as u32;
    let (body, trailer) = root.split_at_mut(root.len() - RemoteTrailerV2::WIRE_SIZE);
    let (header, rest) = body.split_at_mut(RemotePartHeader::WIRE_SIZE);
    hdr.encode(header);
    let (img, rest) = rest.split_at_mut(image.len());
    img.copy_from_slice(image);
    let (meta, entries) = rest.split_at_mut(RemoteRootMeta::WIRE_SIZE);
    if levels == 0 {
        encode_ranges(ranges, entries);
    } else {
        let mut writer = IndexWriter {
            bytes: index,
            stream_len: hdr.stream_len,
            pos: 0,
        };
        encode_entries(&writer.write(ranges, levels), entries);
    }
    RemoteRootMeta {
        magic: SIFT_REMOTE_V2_ROOT_MAGIC,
        index_levels: levels,
        pad: 0,
        nentries,
        entries_crc32c: crc32c_extend(0, entries),
        idx_off: hdr.stream_len,
        idx_len,
    }
    .encode(meta);
    RemoteTrailerV2 {
        magic: SIFT_REMOTE_TRAILER_V2_MAGIC,
        version: u32::from(SIFT_REMOTE_PART_VERSION_V2),
        root_off: hdr.footer_off,
        root_len,
        root_crc32c: crc32c_extend(0, body),
        total_len: hdr.total_len,
    }
    .encode(trailer);
    TierRefV2 {
        root_off: hdr.footer_off,
        root_len,
        root_crc32c: crc32c_extend(0, root),
        root_digest: le::u64_at(&sha256(root), 0),
    }
}

const DIGEST_CHUNK: u64 = 1 << 20;

pub fn hash_stream<E>(
    stream_len: u64,
    ranges: &mut [RemoteRange],
    hasher: &mut Sha256,
    mut crc: u32,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
) -> Result<u32, E> {
    for range in &mut *ranges {
        range.crc32c = 0;
    }
    let mut cursor = 0;
    let mut buf = vec![0u8; DIGEST_CHUNK as usize];
    for off in (0..stream_len).step_by(DIGEST_CHUNK as usize) {
        let n = DIGEST_CHUNK.min(stream_len - off) as usize;
        let chunk = &mut buf[..n];
        read(off, chunk)?;
        hasher.update(chunk);
        crc = crc32c_extend(crc, chunk);
        cursor += feed_ranges(&mut ranges[cursor..], off, chunk);
    }
    Ok(crc)
}
