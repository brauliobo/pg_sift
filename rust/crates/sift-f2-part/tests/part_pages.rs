#[path = "pages/made.rs"]
mod made;
mod pages;
#[path = "pages/runs.rs"]
mod runs;

use core::mem::offset_of;

use made::{GEN, PART, damage, noise, put_payload, text};
use pages::page_bytes;
use runs::Runs;
use sift_f2_part::{Part, PartAt, PartWriteOpts, PartWriteResult, SIFT_EXTLIST_CAP, SecInput, write_part};
use sift_f2_wire::abi_consts::derived_cube::SIFT_DERIVED_MAGIC;
use sift_f2_wire::abi_consts::preagg_scope::SIFT_PREAGG_MAGIC;
use sift_f2_wire::abi_structs_abi_types::{CSiftDerivedListHdr, CSiftPreaggSecHdr};
use sift_f2_wire::caps::{SIFT_F24_PAG2_COMPACT, SIFT_F24_SOA_PAG2, SIFT_F25_PAG2_SEEK};
use sift_f2_wire::page::{PageReader, SIFT_PART_ID_ANY, SiftPageType};
use sift_f2_wire::tags::{
    SIFT_PACKED_MAGIC, SIFT_PACKED_MAX_SLOTS, SIFT_PACKED_VERSION, SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED,
    SIFT_SEC_FLAG_INLINE, SiftPackedPageData, SiftPackedSlot, SiftSectionTag as Tag,
};
use sift_host::SiftError;
use sift_page::{ByteSource, MemPages, SIFT_PAGE_PAYLOAD};

type Sections = Vec<(Tag, Vec<u8>)>;

fn opts() -> PartWriteOpts {
    PartWriteOpts { part_id: PART, part_gen: GEN, nrows: 5, ..PartWriteOpts::default() }
}

fn store(pages: &MemPages, opts: &PartWriteOpts, data: &Sections) -> Result<PartWriteResult, SiftError> {
    let sections = data.iter().map(|(tag, bytes)| SecInput::new(*tag, bytes.clone())).collect();
    write_part(&mut pages.clone(), &Runs, opts, sections)
}

fn open(pages: &MemPages, header: u32) -> Result<Part<'_, MemPages, Runs>, SiftError> {
    Part::open(pages, &Runs, PartAt::new(header, GEN, PART))
}

fn payload_of(pages: &MemPages, block: u32) -> Result<Vec<u8>, SiftError> {
    Ok(PageReader::open(&*page_bytes(pages, block)?)?.payload().to_vec())
}

fn small() -> Sections {
    vec![(Tag::SecSchema, noise(300)), (Tag::SecGranules, noise(1001))]
}

fn large() -> Sections {
    vec![
        (Tag::SecSchema, noise(300)),
        (Tag::SecGranules, noise(SIFT_PAGE_PAYLOAD * 60 + 5)),
        (Tag::SecTidIndex, noise(SIFT_PAGE_PAYLOAD * 2)),
    ]
}

fn assert_same(part: &mut Part<'_, MemPages, Runs>, data: &Sections) -> Result<(), SiftError> {
    assert_eq!(part.sections().len(), data.len());
    for (tag, bytes) in data {
        assert!(part.read_section(*tag as u16)?.as_ref() == Some(bytes), "{tag:?}");
    }
    part.check()
}

fn refused(pages: &MemPages, header: u32) -> String {
    let found = open(pages, header).and_then(|mut part| part.check());
    text(&found.expect_err("damage was not seen"))
}

#[test]
fn a_small_part_is_one_page() {
    let pages = MemPages::new();
    let made = store(&pages, &opts(), &small()).unwrap();
    assert!(made.inline_stream);
    assert_eq!((made.data_pages, made.total_extents), (0, 0));
    let mut part = open(&pages, made.header_blk).unwrap();
    assert!(part.header().is_inline());
    assert_eq!((part.header().hdr.nrows, part.header().pack_slot), (5, None));
    assert_same(&mut part, &small()).unwrap();
    assert_eq!(part.read_section(Tag::SecDicts as u16).unwrap(), None);
    assert_eq!(pages.pinned(), 0);
}

#[test]
fn a_large_part_streams_its_big_sections_and_inlines_small_ones() {
    let pages = MemPages::with_runs_of(16);
    let made = store(&pages, &opts(), &large()).unwrap();
    assert!(!made.inline_stream && made.total_extents > 2);
    let mut part = open(&pages, made.header_blk).unwrap();
    let inline = |tag: Tag| part.section(tag as u16).map(|s| s.flags & SIFT_SEC_FLAG_INLINE != 0);
    assert_eq!(inline(Tag::SecSchema), Some(true));
    assert_eq!(inline(Tag::SecGranules), Some(false));
    assert_same(&mut part, &large()).unwrap();
    part.release();
    assert_eq!(pages.pinned(), 0);
}

#[test]
fn reads_part_of_a_section_and_nothing_past_it() {
    let pages = MemPages::new();
    let data = large();
    let made = store(&pages, &opts(), &data).unwrap();
    let mut part = open(&pages, made.header_blk).unwrap();
    for (tag, bytes) in &data {
        let sec = *part.section(*tag as u16).unwrap();
        let mut out = vec![0; 200];
        part.read_stored(&sec, 90, &mut out).unwrap();
        assert_eq!(out, bytes[90..290]);
        let past = part.read_stored(&sec, bytes.len() as u64 - 199, &mut out);
        assert!(text(&past.unwrap_err()).contains("exceeds"));
    }
    let end = part.len();
    assert!(text(&part.read(end, &mut [0]).unwrap_err()).contains("past"));
}

#[test]
fn extents_past_the_header_go_to_a_chain_of_pages() {
    let pages = MemPages::with_runs_of(1);
    let npages = SIFT_EXTLIST_CAP + 40;
    let data = vec![(Tag::SecGranules, noise(SIFT_PAGE_PAYLOAD * npages))];
    let opts = PartWriteOpts { inline_extent_cap: Some(3), ..opts() };
    let made = store(&pages, &opts, &data).unwrap();
    assert_eq!((made.total_extents as usize, made.extlist_pages), (npages, 2));
    let mut part = open(&pages, made.header_blk).unwrap();
    assert_same(&mut part, &data).unwrap();

    let (head, id) = (part.header().hdr.extlist_blk, (GEN, PART));
    let mut list = payload_of(&pages, head).unwrap();
    list[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    put_payload(&pages, head, SiftPageType::ExtList, id, &list).unwrap();
    assert!(refused(&pages, made.header_blk).contains("header says"));
    list[12..16].copy_from_slice(&head.to_le_bytes());
    put_payload(&pages, head, SiftPageType::ExtList, id, &list).unwrap();
    assert!(refused(&pages, made.header_blk).contains("is damaged"));
}

#[test]
fn compressed_sections_come_back_whole() {
    let pages = MemPages::new();
    let mut blocks = vec![7; 200_000];
    blocks[70_000..140_000].copy_from_slice(&noise(70_000));
    let data =
        vec![(Tag::SecGranules, noise(20_000)), (Tag::SecPreagg, blocks), (Tag::SecTransformEvent, vec![3; 9000])];
    let opts = PartWriteOpts { compress_sections: true, ..opts() };
    let made = store(&pages, &opts, &data).unwrap();
    let mut part = open(&pages, made.header_blk).unwrap();
    let flags = |tag: Tag| part.section(tag as u16).map_or(0, |s| s.flags);
    assert_ne!(flags(Tag::SecPreagg) & SIFT_SEC_FLAG_BLOCKED, 0);
    assert_ne!(flags(Tag::SecTransformEvent) & SIFT_SEC_FLAG_COMPRESSED, 0);
    assert_same(&mut part, &data).unwrap();

    let sec = *part.section(Tag::SecPreagg as u16).unwrap();
    let mut dir = part.open_blocks(&sec).unwrap();
    let mut out = vec![0; 80_000];
    dir.read_slice(&Runs, &sec, 65_000, &mut out, |off, dst| part.read_stored(&sec, off, dst)).unwrap();
    assert!(out == data[1].1[65_000..145_000]);
}

#[test]
fn the_wrong_part_is_refused() {
    let pages = MemPages::new();
    let made = store(&pages, &opts(), &large()).unwrap();
    let at = |generation, part| Part::open(&pages, &Runs, PartAt::new(made.header_blk, generation, part)).map(drop);
    assert!(at(GEN + 1, PART).is_err());
    assert!(at(GEN, PART + 1).is_err());
    at(GEN, SIFT_PART_ID_ANY).unwrap();
    assert_eq!(pages.pinned(), 0);
}

#[test]
fn damaged_pages_are_refused() {
    let pages = MemPages::new();
    let made = store(&pages, &opts(), &large()).unwrap();
    let first_data = {
        let part = open(&pages, made.header_blk).unwrap();
        let at = part.header().hdr.extents_off as usize;
        let header = payload_of(&pages, made.header_blk).unwrap();
        u32::from_le_bytes(header[at..at + 4].try_into().unwrap())
    };
    damage(&pages, first_data, 4000).unwrap();
    assert!(refused(&pages, made.header_blk).contains("CRC32C"));
    damage(&pages, first_data, 4000).unwrap();
    open(&pages, made.header_blk).unwrap().check().unwrap();

    damage(&pages, made.header_blk, 300).unwrap();
    assert!(open(&pages, made.header_blk).is_err());
    assert_eq!(pages.pinned(), 0);
}

#[test]
fn an_inconsistent_header_is_refused() {
    let pages = MemPages::new();
    let made = store(&pages, &opts(), &large()).unwrap();
    let good = payload_of(&pages, made.header_blk).unwrap();
    let first = 104;
    for (what, at, value, expect) in [
        ("magic", 0, 1, "magic"),
        ("version", 4, 99, "version 99"),
        ("directory start", 92, 96, "inconsistent"),
        ("number of extents", 72, 0, "inconsistent"),
        ("stream length", 40, u32::MAX, "extents of the part hold"),
        ("section offset", first + 24 + 8, 3, "outside its bytes"),
        ("tag order", first + 24, 1, "tag order"),
    ] {
        let mut bad = good.clone();
        let width = if matches!(what, "version" | "tag order") { 2 } else { 4 };
        bad[at..at + width].copy_from_slice(&u32::to_le_bytes(value)[..width]);
        put_payload(&pages, made.header_blk, SiftPageType::PartHdr, (GEN, PART), &bad).unwrap();
        let found = refused(&pages, made.header_blk);
        assert!(found.contains(expect), "{what}: {found}");
    }
}

fn pack(pages: &MemPages, block: u32, parts: &[(u64, u32, Vec<u8>)]) -> Result<(), SiftError> {
    let mut payload = vec![0; SiftPackedPageData::WIRE_SIZE];
    let mut slots = [SiftPackedSlot::default(); SIFT_PACKED_MAX_SLOTS];
    for (slot, (part_gen, part_id, bytes)) in slots.iter_mut().zip(parts) {
        payload.resize(payload.len().next_multiple_of(8), 0);
        *slot = SiftPackedSlot {
            part_gen: *part_gen,
            part_id: *part_id,
            off: payload.len() as u16,
            len: bytes.len() as u16,
        };
        payload.extend_from_slice(bytes);
    }
    let head = SiftPackedPageData {
        magic: SIFT_PACKED_MAGIC,
        version: SIFT_PACKED_VERSION,
        nslots: parts.len() as u16,
        crc32c: 0,
        used_end: payload.len() as u16,
        reserved: 0,
        slots,
    };
    head.encode(&mut payload[..SiftPackedPageData::WIRE_SIZE])?;
    put_payload(pages, block, SiftPageType::PackedPart, (0, 0), &payload)
}

#[test]
fn packed_parts_are_found_by_generation() {
    let pages = MemPages::new();
    let mut parts = Vec::new();
    for i in 0..3 {
        let opts = PartWriteOpts { part_gen: GEN + i, nrows: i, ..opts() };
        let data = vec![(Tag::SecGranules, vec![i as u8; 100 + i as usize])];
        let made = store(&pages, &opts, &data).unwrap();
        parts.push((GEN + i, PART, payload_of(&pages, made.header_blk).unwrap()));
    }
    let block = 500;
    pack(&pages, block, &parts).unwrap();
    for i in 0..3 {
        let mut part = Part::open(&pages, &Runs, PartAt::new(block, GEN + i, PART)).unwrap();
        assert_eq!((part.header().pack_slot, part.header().hdr.nrows), (Some(i as u8), i));
        let bytes = part.read_section(Tag::SecGranules as u16).unwrap();
        assert_eq!(bytes, Some(vec![i as u8; 100 + i as usize]));
    }
    assert!(Part::open(&pages, &Runs, PartAt::new(block, GEN + 3, PART)).is_err());
    assert!(Part::open(&pages, &Runs, PartAt::new(block, GEN, PART + 1)).is_err());

    let mut page = payload_of(&pages, block).unwrap();
    let mut head = SiftPackedPageData::decode(&page).unwrap();
    head.slots[0].len = head.used_end;
    head.encode(&mut page[..SiftPackedPageData::WIRE_SIZE]).unwrap();
    put_payload(&pages, block, SiftPageType::PackedPart, (0, 0), &page).unwrap();
    assert!(refused(&pages, block).contains("outside its bytes"));
}

/// A derived list whose preaggregates of this version start at `at`.
fn derived_list(at: usize, version: u16) -> Vec<u8> {
    let mut list = vec![0; at + size_of::<CSiftPreaggSecHdr>()];
    let len = (list.len() - at) as u32;
    list[..4].copy_from_slice(&SIFT_DERIVED_MAGIC.to_le_bytes());
    list[offset_of!(CSiftDerivedListHdr, preagg_off)..][..4].copy_from_slice(&(at as u32).to_le_bytes());
    list[offset_of!(CSiftDerivedListHdr, preagg_len)..][..4].copy_from_slice(&len.to_le_bytes());
    list[at..at + 4].copy_from_slice(&SIFT_PREAGG_MAGIC.to_le_bytes());
    list[at + 4..at + 6].copy_from_slice(&version.to_le_bytes());
    list
}

#[test]
fn preaggregates_in_a_derived_list_need_the_same_readers() {
    let after_header = size_of::<CSiftDerivedListHdr>();
    let seekable = SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2 | SIFT_F25_PAG2_SEEK;
    for (list, want) in [
        (derived_list(after_header, 9), seekable),
        (derived_list(after_header + 8, 5), SIFT_F24_PAG2_COMPACT),
        (derived_list(after_header, 4), 0),
        (vec![0; after_header], 0),
        (vec![1; 5], 0),
    ] {
        let made = store(&MemPages::new(), &opts(), &vec![(Tag::SecDerivedList, list)]).unwrap();
        assert_eq!(made.req_compat, want);
    }
}
