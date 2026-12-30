#[path = "pages/made.rs"]
mod made;
mod pages;
#[path = "pages/runs.rs"]
mod runs;

use core::ops::Range;

use made::{GEN, PART, damage, noise, put_payload, text};
use runs::Runs;
use sift_f2_part::wide::{SiftWideChunkLoc, SiftWideGranIdx, SiftWideNonGranSeg, SiftWideStreamLoc};
use sift_f2_part::{Codecs, INVALID_BLOCK_NUMBER, Part, PartAt, SiftWideMeta};
use sift_f2_wire::page::{SiftPageType, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_WIDE, SIFT_PARTHDR_MAGIC, SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_INLINE, SiftPartHeaderData,
    SiftSecDirEntry, SiftSectionTag as Tag,
};
use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource, Extent, MemPages, PageId, PageSource, StreamWriter};

const BLOCK: usize = 65_536;
const HEADER: u32 = 900;
const HEAD: usize = 32;
const DICTS: usize = 104;
const CHUNKS: [usize; 2] = [90_000, 120];
const GRANULE: usize = HEAD + CHUNKS[0] + 8 + CHUNKS[1];

fn seal(bytes: &mut [u8], at: usize) {
    let sum = crc32c(bytes);
    bytes[at..at + 4].copy_from_slice(&sum.to_le_bytes());
}

/// A stream as stored: its header, the directory of its blocks, the blocks.
fn stream(version: u32, id: u32, raw: &[u8], compress: bool) -> Result<Vec<u8>, SiftError> {
    let blocks = raw.chunks(BLOCK);
    let data = 40 + 24 * blocks.len();
    let (mut dir, mut body) = (Vec::new(), Vec::new());
    for block in blocks {
        let mut stored = vec![0; 2 * BLOCK];
        let (alg, len) = if compress {
            (1u16, Runs.lz4_compress(block, &mut stored)?)
        } else {
            stored[..block.len()].copy_from_slice(block);
            (0, block.len())
        };
        stored.truncate(len);
        dir.extend(((data + body.len()) as u64).to_le_bytes());
        dir.extend([len as u32, block.len() as u32, crc32c(&stored)].map(u32::to_le_bytes).concat());
        dir.extend([alg, 0].map(u16::to_le_bytes).concat());
        body.extend(stored);
    }
    let nblocks = (dir.len() / 24) as u32;
    let mut out = [0x5346_5753, version, id, BLOCK as u32, nblocks, 0].map(u32::to_le_bytes).concat();
    out.extend((raw.len() as u64).to_le_bytes());
    out.extend(((data + body.len()) as u64).to_le_bytes());
    if version == 1 {
        seal(&mut out, 20);
    }
    out.extend(dir);
    if version > 1 {
        seal(&mut out, 20);
    }
    out.extend(body);
    Ok(out)
}

fn encoded<T>(items: &[T], size: usize, encode: impl Fn(&T, &mut [u8])) -> Vec<u8> {
    let mut out = vec![0; items.len() * size];
    items.iter().zip(out.chunks_exact_mut(size)).for_each(|(item, dst)| encode(item, dst));
    out
}

struct Wide {
    pages: MemPages,
    logical: Vec<u8>,
    extents: Vec<Extent>,
    streams: Vec<SiftWideStreamLoc>,
}

/// Where the bytes of a wide part are.
struct Index {
    streams: Vec<SiftWideStreamLoc>,
    nongran: [SiftWideNonGranSeg; 1],
    granules: Vec<SiftWideGranIdx>,
    chunks: Vec<SiftWideChunkLoc>,
}

fn wide() -> Result<Wide, SiftError> {
    damaged(3, |_, _| ())
}

/// Two granules of two columns. The first column compresses, the second does not.
/// `harm` changes the streams and the index before the checksum of the index is taken.
fn damaged(version: u16, harm: impl FnOnce(&mut [u8], &mut Index)) -> Result<Wide, SiftError> {
    let dicts = noise(DICTS - 4);
    let mut heads = dicts.clone();
    let mut columns = [Vec::new(), Vec::new()];
    let (mut granules, mut chunks) = (Vec::new(), Vec::new());
    let mut logical = dicts.clone();
    logical.resize(DICTS, 0);
    for g in 0..2u8 {
        granules.push(SiftWideGranIdx {
            virt_off: logical.len() as u64,
            hdr_raw_off: heads.len() as u64,
            data_len: GRANULE as u32,
            hdr_len: HEAD as u32,
            chunk_base: chunks.len() as u32,
            nchunks_stored: 2,
        });
        heads.extend([g + 1; HEAD]);
        logical.extend([g + 1; HEAD]);
        let first: Vec<u8> = (0..CHUNKS[0]).map(|i| (i / 100) as u8 ^ g).collect();
        let second = noise(CHUNKS[1] + usize::from(g))[usize::from(g)..].to_vec();
        for (id, (column, chunk)) in columns.iter_mut().zip([first, second]).enumerate() {
            let virt_off = [HEAD, HEAD + CHUNKS[0] + 8][id];
            chunks.push(SiftWideChunkLoc {
                virt_off: virt_off as u32,
                len: chunk.len() as u32,
                raw_off: column.len() as u64,
                stream_id: id as u16,
                ..SiftWideChunkLoc::default()
            });
            logical.resize(DICTS + usize::from(g) * GRANULE + virt_off, 0);
            logical.extend(&chunk);
            column.extend(chunk);
        }
    }

    let mut phys = Vec::new();
    let mut streams = Vec::new();
    let [first, second] = &columns;
    for (id, raw, compress) in [(u32::MAX, &heads, false), (0, first, true), (1, second, false)] {
        let stored = stream(version.into(), id, raw, compress)?;
        streams.push(SiftWideStreamLoc { phys_off: phys.len() as u64, phys_len: stored.len() as u64 });
        phys.extend(stored);
    }
    let nongran = [SiftWideNonGranSeg { virt_off: 0, len: dicts.len() as u64, hdr_raw_off: 0 }];
    let mut at = Index { streams, nongran, granules, chunks };
    harm(&mut phys, &mut at);
    let Index { streams, nongran, granules, chunks } = at;
    let head = [0x5346_5749, version.into(), 2, 2, 1, chunks.len() as u32, 0, 0];
    let mut index = head.map(u32::to_le_bytes).concat();
    index.extend(encoded(&streams, 16, |s, dst| s.encode(dst)));
    index.extend(encoded(&nongran, 24, |s, dst| s.encode(dst)));
    index.extend(encoded(&granules, 32, |s, dst| s.encode(dst)));
    index.extend(encoded(&chunks, 24, |s, dst| s.encode(dst)));
    let sum = crc32c(&index[if version == 1 { 32 } else { 0 }..]);
    index[28..32].copy_from_slice(&sum.to_le_bytes());
    let index_at = phys.len();
    phys.extend(&index);

    let meta = SiftWideMeta {
        magic: 0x5346_5750,
        version,
        flags: 0,
        nstreams: 2,
        ngranules: 2,
        block_size: BLOCK as u32,
        granule_bytes_target: 0,
        n_adaptive_marks: 0,
        crc32c: 0,
        idx_phys_off: index_at as u64,
        idx_phys_len: index.len() as u64,
        phys_bytes: phys.len() as u64,
        granules_sec_off: DICTS as u64,
        granules_sec_len: (logical.len() - DICTS) as u64,
        stream_bytes: logical.len() as u64,
    };
    let mut meta_bytes = vec![0; SiftWideMeta::WIRE_SIZE];
    meta.encode(&mut meta_bytes)?;
    seal(&mut meta_bytes, 28);

    let pages = MemPages::new();
    let id = PageId::new(SiftPageType::Data as u16, GEN).in_part(PART);
    let mut writer = StreamWriter::new(pages.clone(), id);
    writer.write(&phys)?;
    let extents = writer.finish()?;
    put_header(&pages, &logical, &extents, &meta_bytes)?;
    Ok(Wide { pages, logical, extents, streams })
}

fn put_header(pages: &MemPages, logical: &[u8], extents: &[Extent], meta: &[u8]) -> Result<(), SiftError> {
    let extents_off = SiftPartHeaderData::WIRE_SIZE + 3 * SiftSecDirEntry::WIRE_SIZE;
    let meta_off = extents_off + 8 * extents.len();
    let header = SiftPartHeaderData {
        magic: SIFT_PARTHDR_MAGIC,
        version: SIFT_PARTHDR_VERSION_2_4,
        nsec: 3,
        part_gen: GEN,
        part_id: PART,
        stream_bytes: logical.len() as u64,
        ngranules: 2,
        total_extents: extents.len() as u32,
        ninline_extents: extents.len() as u32,
        extlist_blk: INVALID_BLOCK_NUMBER,
        inline_meta_off: meta_off as u32,
        inline_meta_len: meta.len() as u32,
        secdir_off: SiftPartHeaderData::WIRE_SIZE as u32,
        extents_off: extents_off as u32,
        fmt21_flags: SIFT_PART_F21_WIDE,
        ..SiftPartHeaderData::default()
    };
    let entry = |tag: Tag, flags, off: usize, data: &[u8]| SiftSecDirEntry {
        tag: tag as u16,
        flags,
        crc32c: crc32c(data),
        off: off as u64,
        len: data.len() as u64,
    };
    let sections = [
        entry(Tag::SecGranules, 0, DICTS, &logical[DICTS..]),
        entry(Tag::SecDicts, 0, 0, &logical[..DICTS - 4]),
        entry(Tag::SecWideStreams, SIFT_SEC_FLAG_INLINE, meta_off, meta),
    ];
    let mut payload = vec![0; extents_off];
    header.encode(&mut payload[..SiftPartHeaderData::WIRE_SIZE])?;
    let dir = payload[SiftPartHeaderData::WIRE_SIZE..].chunks_exact_mut(SiftSecDirEntry::WIRE_SIZE);
    for (section, dst) in sections.iter().zip(dir) {
        section.encode(dst)?;
    }
    for extent in extents {
        payload.extend([extent.start, extent.nblocks].map(u32::to_le_bytes).concat());
    }
    payload.extend(meta);
    put_payload(pages, HEADER, SiftPageType::PartHdr, (GEN, PART), &payload)
}

fn open(pages: &MemPages) -> Result<Part<'_, MemPages, Runs>, SiftError> {
    Part::open(pages, &Runs, PartAt::new(HEADER, GEN, PART))
}

fn read(part: &mut Part<'_, MemPages, Runs>, range: Range<usize>) -> Result<Vec<u8>, SiftError> {
    let mut out = vec![0xEE; range.len()];
    part.read(range.start as u64, &mut out)?;
    Ok(out)
}

const fn chunk(granule: usize, column: usize) -> Range<usize> {
    let start = DICTS + granule * GRANULE + [HEAD, HEAD + CHUNKS[0] + 8][column];
    start..start + CHUNKS[column]
}

#[test]
fn a_wide_part_reads_as_one_stream() {
    let wide = wide().unwrap();
    let mut part = open(&wide.pages).unwrap();
    let end = wide.logical.len();
    assert_eq!(part.len(), end as u64);
    let edges = [0, 1, DICTS - 4, DICTS, DICTS + HEAD, BLOCK, chunk(0, 1).start, chunk(1, 0).start, end];
    for (i, &from) in edges.iter().enumerate() {
        for &to in &edges[i..] {
            assert!(read(&mut part, from..to).unwrap() == wide.logical[from..to], "{from}..{to}");
        }
    }
    part.check().unwrap();
    assert!(read(&mut part, end..end + 1).is_err());
    part.release();
    assert_eq!(wide.pages.pinned(), 0);
}

#[test]
fn a_column_reads_without_the_others() {
    let wide = wide().unwrap();
    let first = &wide.streams[1];
    let page = first.phys_off as usize / sift_page::SIFT_PAGE_PAYLOAD;
    let at = first.phys_off as usize % sift_page::SIFT_PAGE_PAYLOAD + 40 + 24 * 3 + 10;
    damage(&wide.pages, wide.extents[0].start + page as u32, 24 + at).unwrap();

    let mut part = open(&wide.pages).unwrap();
    for g in 0..2 {
        assert!(read(&mut part, chunk(g, 1)).unwrap() == wide.logical[chunk(g, 1)]);
    }
    let found = read(&mut part, chunk(0, 0)).unwrap_err();
    assert!(text(&found).contains("CRC mismatch"), "{found:?}");
    assert!(part.check().is_err());
}

#[test]
fn neighbouring_reads_decode_a_block_once() {
    let wide = wide().unwrap();
    let mut part = open(&wide.pages).unwrap();
    let at = chunk(0, 0).start;
    read(&mut part, at..at + 10).unwrap();
    wide.pages.evict();
    let before = wide.pages.misses();
    assert_eq!(read(&mut part, at + 500..at + 900).unwrap(), wide.logical[at + 500..at + 900]);
    assert_eq!(wide.pages.misses(), before);
}

/// Every read of the part, each of which may fail and none of which may panic.
fn read_all(wide: &Wide) -> Result<(), SiftError> {
    let mut part = open(&wide.pages)?;
    let end = wide.logical.len();
    for range in [0..1, 0..end, DICTS..DICTS + HEAD, chunk(0, 0), chunk(0, 1), chunk(1, 1), end - 1..end] {
        read(&mut part, range)?;
    }
    Ok(())
}

#[test]
fn a_part_of_the_first_wide_version_reads() {
    let wide = damaged(1, |_, _| ()).unwrap();
    let mut part = open(&wide.pages).unwrap();
    assert!(read(&mut part, 0..wide.logical.len()).unwrap() == wide.logical);
    part.check().unwrap();
}

#[test]
fn an_index_that_overflows_is_refused() {
    let harms: [fn(&mut Index); 8] = [
        |at| at.nongran[0].virt_off = u64::MAX - 8,
        |at| at.nongran[0].len = u64::MAX,
        |at| at.nongran[0].hdr_raw_off = u64::MAX - 8,
        |at| at.granules[1].virt_off = u64::MAX - 8,
        |at| at.granules[1].hdr_raw_off = u64::MAX - 8,
        |at| at.chunks[1].virt_off = u32::MAX - 8,
        |at| at.chunks[1].raw_off = u64::MAX - 8,
        |at| at.streams[1].phys_off = u64::MAX - 8,
    ];
    for (i, harm) in harms.into_iter().enumerate() {
        for version in [1, 3] {
            let wide = damaged(version, |_, at| harm(at)).unwrap();
            assert!(read_all(&wide).is_err(), "harm {i} of version {version}");
        }
    }
}

/// The first version keeps no checksum of the blocks of a stream.
#[test]
fn a_damaged_block_directory_without_checksum_is_refused() {
    for (at, bytes) in [(0, u64::MAX - 8), (0, 1 << 40), (8, u64::MAX), (8, 1), (16, u64::MAX), (0, 0)] {
        let wide = damaged(1, |phys, index| {
            let from = index.streams[1].phys_off as usize + 40 + at;
            phys[from..from + 8].copy_from_slice(&bytes.to_le_bytes());
        });
        assert!(read_all(&wide.unwrap()).is_err(), "{bytes:#x} at {at}");
    }
}
