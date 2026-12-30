//! Parts written by the extension: `scripts/compat/part-fixtures.sh` makes the files.

mod pages;
#[path = "pages/recorded.rs"]
mod recorded;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use pages::{page_bytes, put_page};
use recorded::Recorded;
use sift_abi::bytes::u32_at;
use sift_f2_part::{INVALID_BLOCK_NUMBER, Part, PartAt, PartWriteOpts, SecInput, write_part};
use sift_f2_wire::page::{PageReader, PageWriter, SiftPageType, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_WIDE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED,
    SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED, SiftPartHeaderData, SiftSecDirEntry, SiftSectionTag as Tag,
};
use sift_host::{BlockNo, SiftError};
use sift_page::{ByteSource, Extent, MemPages, PageBytes, PageSink};

const PAGE: usize = 8192;
const CHECKED_FROM: usize = 10;

fn file(name: &str) -> Result<Vec<u8>, SiftError> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/parts");
    std::fs::read(dir.join(name)).map_err(|e| SiftError::invalid(format!("{name}: {e}")))
}

fn load(kind: &str) -> Result<(MemPages, Vec<u32>), SiftError> {
    let (pages, mut blocks) = (MemPages::new(), Vec::new());
    for record in file(&format!("{kind}.pages"))?.as_chunks::<{ 4 + PAGE }>().0 {
        let (block, page) = record.split_at(4);
        let mut bytes = pages.clone().new_page()?;
        bytes.copy_from_slice(page);
        blocks.push(u32::from_le_bytes([block[0], block[1], block[2], block[3]]));
        put_page(&pages, blocks[blocks.len() - 1], bytes)?;
    }
    Ok((pages, blocks))
}

struct Known {
    tag: u16,
    flags: u16,
    stored: u64,
    len: u64,
    sum: u32,
}

type Parts = BTreeMap<(u64, u32, u32), Vec<Known>>;

/// The sections of each part, by generation, number and header block, as the extension reads them.
fn known(kind: &str) -> Result<Parts, SiftError> {
    let mut parts = Parts::new();
    for line in String::from_utf8_lossy(&file(&format!("{kind}.sections"))?).lines() {
        let row: Result<Vec<u64>, _> = line.split('\t').map(str::parse).collect();
        let row = row.map_err(|e| SiftError::invalid(format!("{line}: {e}")))?;
        let [generation, part, header, tag, flags, stored, len, sum] = row[..] else {
            return Err(SiftError::invalid(format!("{line}: 8 numbers expected")));
        };
        let known = Known { tag: tag as u16, flags: flags as u16, stored, len, sum: sum as u32 };
        parts.entry((generation, part as u32, header as u32)).or_default().push(known);
    }
    Ok(parts)
}

fn assert_read(kind: &str) -> Result<Vec<SiftPartHeaderData>, SiftError> {
    let (pages, _) = load(kind)?;
    let codecs =
        Recorded::new(&file(&format!("{kind}.frames"))?).ok_or_else(|| SiftError::invalid("a frame is cut"))?;
    let mut headers = Vec::new();
    for ((generation, id, header), sections) in known(kind)? {
        let mut part = Part::open(&pages, &codecs, PartAt::new(header, generation, id))?;
        assert_eq!(part.sections().len(), sections.len());
        for (want, got) in sections.iter().zip(part.sections().to_vec()) {
            assert_eq!((want.tag, want.flags, want.stored), (got.tag, got.flags, got.len));
            let data = part.read_section(want.tag)?.unwrap_or_default();
            assert_eq!((want.len, want.sum), (data.len() as u64, crc32c(&data)), "{kind} 0x{:04x}", want.tag);
        }
        part.check()?;
        part.release();
        headers.push(part.header().hdr);
    }
    assert_eq!(pages.pinned(), 0);
    assert!(!headers.is_empty());
    Ok(headers)
}

fn has_flag(kind: &str, flag: u16) -> Result<bool, SiftError> {
    Ok(known(kind)?.values().flatten().any(|section| section.flags & flag != 0))
}

#[test]
fn reads_the_sections_the_extension_reads() {
    let inline = |h: &SiftPartHeaderData| h.flags & SIFT_PART_FLAG_INLINE_STREAM != 0;
    let wide = |h: &SiftPartHeaderData| h.fmt21_flags & SIFT_PART_F21_WIDE != 0;
    assert!(assert_read("inline_page").unwrap().iter().all(inline));
    assert!(assert_read("streamed").unwrap().iter().all(|h| !inline(h) && !wide(h)));
    assert!(assert_read("compressed").unwrap().iter().all(|h| !inline(h)));
    assert!(assert_read("wide").unwrap().iter().all(wide));
    assert!(assert_read("packed").unwrap().len() > 4);
    assert!(has_flag("compressed", SIFT_SEC_FLAG_BLOCKED).unwrap());
    assert!(has_flag("compressed", SIFT_SEC_FLAG_COMPRESSED).unwrap());
}

#[test]
fn packed_parts_share_pages() {
    let (pages, _) = load("packed").unwrap();
    let parts = known("packed").unwrap();
    let codecs = Recorded::default();
    let slot = |&(generation, id, header): &(u64, u32, u32)| {
        Part::open(&pages, &codecs, PartAt::new(header, generation, id)).unwrap().header().pack_slot
    };
    assert!(parts.keys().all(|part| slot(part).is_some()));
}

/// The sections `sift._test_f2_sections` writes, in the order it gives them. Only test builds of the extension write the tag of the last one.
fn extent_list_sections() -> Vec<SecInput> {
    let section = |tag, flags, data, inline_in_header| SecInput { tag, flags, data, inline_in_header };
    vec![
        section(0x0001, SIFT_SEC_FLAG_REQUIRED, vec![b'S'; 64], true),
        section(Tag::SecLeafStats as u16, 0, vec![b'T'; 40], true),
        section(0x0003, SIFT_SEC_FLAG_REQUIRED, (0..20_000).map(|i| (i * 31 + 7) as u8).collect(), false),
        section(Tag::SecZones as u16, 0, (0..100).collect(), false),
        section(0x02FF, 0, vec![0x5A; 50], false),
    ]
}

fn header_of(pages: &MemPages, blocks: &[u32]) -> Result<(u32, SiftPartHeaderData), SiftError> {
    for &block in blocks {
        let page = page_bytes(pages, block)?;
        let page = PageReader::open(&page)?;
        if page.page_type() == Some(SiftPageType::PartHdr) {
            return Ok((block, SiftPartHeaderData::decode(page.payload())?));
        }
    }
    Err(SiftError::invalid("no part header"))
}

#[test]
fn reads_a_chain_of_extents() {
    let (pages, blocks) = load("extent_list").unwrap();
    let (header, hdr) = header_of(&pages, &blocks).unwrap();
    assert!(hdr.total_extents > hdr.ninline_extents);
    let codecs = Recorded::default();
    let mut part = Part::open(&pages, &codecs, PartAt::new(header, hdr.part_gen, hdr.part_id)).unwrap();
    for section in extent_list_sections() {
        assert!(part.read_section(section.tag).unwrap() == Some(section.data), "0x{:04x}", section.tag);
    }
    part.check().unwrap();
}

/// Hands out the blocks of a part again, in the order the extension took them.
struct Again {
    pages: MemPages,
    blocks: VecDeque<Extent>,
}

impl PageSink for Again {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, _: u32) -> Result<Extent, SiftError> {
        let next = self.blocks.pop_front().filter(|run| run.nblocks <= want);
        next.ok_or_else(|| SiftError::invalid(format!("{want} blocks are not what the extension took")))
    }

    fn give_back(&mut self, _: Extent) -> Result<(), SiftError> {
        Err(SiftError::invalid("the extension used these blocks"))
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        self.pages.new_page()
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.pages.write(block, page)
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

/// The extents of the data of a part, and the pages that list those which do not fit its header.
fn blocks_of(
    pages: &MemPages,
    header: u32,
    hdr: &SiftPartHeaderData,
) -> Result<(VecDeque<Extent>, Vec<u32>), SiftError> {
    let extents = |bytes: &[u8]| -> Vec<Extent> {
        let cells = bytes.as_chunks::<8>().0.iter();
        cells.map(|cell| Extent { start: u32_at(cell, 0), nblocks: u32_at(cell, 4) }).collect()
    };
    let page = page_bytes(pages, header)?;
    let at = hdr.extents_off as usize;
    let inline = &PageReader::open(&page)?.payload()[at..at + 8 * hdr.ninline_extents as usize];
    let (mut data, mut lists) = (VecDeque::from(extents(inline)), Vec::new());
    let mut next = hdr.extlist_blk;
    while next != INVALID_BLOCK_NUMBER {
        lists.push(next);
        let page = page_bytes(pages, next)?;
        let list = PageReader::open(&page)?.payload();
        data.extend(extents(&list[24..]));
        next = u32_at(list, 12);
    }
    Ok((data, lists))
}

/// Gives the section `from` of a header page another tag.
fn retag(pages: &MemPages, header: u32, hdr: &SiftPartHeaderData, from: u16, to: Tag) -> Result<(), SiftError> {
    let mut page = page_bytes(pages, header)?;
    let mut payload = PageReader::open(&page)?.payload().to_vec();
    let directory = &mut payload[hdr.secdir_off as usize..hdr.extents_off as usize];
    let mut entries = directory.chunks_exact_mut(SiftSecDirEntry::WIRE_SIZE);
    let entry = entries.find(|entry| entry[..2] == from.to_le_bytes());
    entry.ok_or_else(|| SiftError::invalid("no such section"))?[..2].copy_from_slice(&(to as u16).to_le_bytes());
    let mut writer = PageWriter::init(&mut page, SiftPageType::PartHdr, hdr.part_gen, hdr.part_id);
    writer.write_payload_at(0, &payload)?;
    writer.seal()?;
    put_page(pages, header, page)
}

/// Writes the part again on the same blocks and compares every byte after the LSN and the checksum of a page.
fn assert_written(
    pages: &MemPages,
    header: u32,
    hdr: &SiftPartHeaderData,
    sections: Vec<SecInput>,
) -> Result<(), SiftError> {
    let (mut blocks, lists) = blocks_of(pages, header, hdr)?;
    let one = |start| Extent { start, nblocks: 1 };
    blocks.extend(lists.iter().rev().copied().map(one));
    blocks.push_back(one(header));
    let used: Vec<u32> = blocks.iter().flat_map(|run| run.start..run.start + run.nblocks).collect();

    let opts = PartWriteOpts {
        version: hdr.version,
        part_id: hdr.part_id,
        part_gen: hdr.part_gen,
        level: hdr.level,
        ncols: hdr.ncols,
        flags: hdr.flags & !SIFT_PART_FLAG_INLINE_STREAM,
        nrows: hdr.nrows,
        ngranules: hdr.ngranules,
        granule_rows: hdr.granule_rows,
        min_xid: hdr.min_xid,
        max_xid: hdr.max_xid,
        fmt21_flags: hdr.fmt21_flags,
        inline_extent_cap: (!lists.is_empty()).then_some(hdr.ninline_extents),
        ..PartWriteOpts::default()
    };
    let mut again = Again { pages: MemPages::new(), blocks };
    write_part(&mut again, &Recorded::default(), &opts, sections)?;
    assert!(again.blocks.is_empty());
    for block in used {
        let (want, got) = (page_bytes(pages, block)?, page_bytes(&again.pages, block)?);
        let differs = (CHECKED_FROM..PAGE).find(|&at| want[at] != got[at]);
        assert_eq!(differs, None, "block {block} of the part on {header}");
    }
    Ok(())
}

#[test]
fn writes_the_bytes_the_extension_writes() {
    for kind in ["inline_page", "streamed", "compressed"] {
        let (pages, _) = load(kind).unwrap();
        let codecs = Recorded::default();
        for (generation, id, header) in known(kind).unwrap().into_keys() {
            let mut part = Part::open(&pages, &codecs, PartAt::new(header, generation, id)).unwrap();
            let mut sections = Vec::new();
            for sec in part.sections().to_vec() {
                let mut data = vec![0; sec.len as usize];
                part.read_stored(&sec, 0, &mut data).unwrap();
                sections.push(SecInput {
                    tag: sec.tag,
                    flags: sec.flags & !SIFT_SEC_FLAG_INLINE,
                    data,
                    inline_in_header: false,
                });
            }
            assert_written(&pages, header, &part.header().hdr, sections).unwrap();
        }
    }
    let (pages, blocks) = load("extent_list").unwrap();
    let (header, hdr) = header_of(&pages, &blocks).unwrap();
    let mut sections = extent_list_sections();
    let refused = assert_written(&pages, header, &hdr, sections.clone()).unwrap_err();
    assert!(format!("{refused:?}").contains("unknown section tag 0x02ff"));
    retag(&pages, header, &hdr, sections[4].tag, Tag::SecUniqueFilter).unwrap();
    sections[4].tag = Tag::SecUniqueFilter as u16;
    assert_written(&pages, header, &hdr, sections).unwrap();
}
