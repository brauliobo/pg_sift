use sift_abi::bytes::{push_u16_le, push_u32_le, push_u64_le};
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
use sift_f1_store::dirchain::{ChainPages, DirectorySnapshot, SIFT_DIR_CHAINED, read_chain};
use sift_f1_store::seg_header::{Extent, SegHeaderPage};
use sift_f1_store::wire::{SIFT_CHAIN_ROOT_CAP, SiftPageType};
use sift_host::{SiftError, SiftErrorKind};
use std::collections::BTreeMap;

const VERSION: u64 = 9;
const ROOT: u32 = 50;
const CAP: u32 = SIFT_CHAIN_ROOT_CAP as u32;

#[derive(Clone, Default)]
struct MemPages(BTreeMap<u32, (SiftPageType, Vec<u8>)>);

impl ChainPages for MemPages {
    fn page(
        &mut self,
        blk: u32,
        ptype: SiftPageType,
        generation: u64,
        dst: &mut [u8; SIFT_PAGE_PAYLOAD],
    ) -> Result<usize, SiftError> {
        let Some((found, payload)) = self.0.get(&blk).filter(|(found, _)| *found == ptype && generation == VERSION)
        else {
            return Err(self.corrupt(format!("no {ptype:?} page {blk} of version {generation}")));
        };
        assert_eq!(*found, ptype);
        dst[..payload.len()].copy_from_slice(payload);
        Ok(payload.len())
    }
    fn corrupt(&self, detail: String) -> SiftError {
        SiftError::new(SiftErrorKind::CorruptIndex { msg: String::new(), detail })
    }
}

fn detail<T>(res: Result<T, SiftError>) -> String {
    match res.err().expect("an error").into_kind() {
        SiftErrorKind::CorruptIndex { detail, .. } => detail,
        other => panic!("{other:?}"),
    }
}

fn entry(generation: u64) -> Vec<u8> {
    let mut b = Vec::new();
    push_u64_le(&mut b, generation);
    b.extend([1, 55]);
    push_u16_le(&mut b, 3);
    [generation as u32 + 1000, 2, 5, 0, 0].iter().for_each(|&v| push_u32_le(&mut b, v));
    [70, 80, 90].iter().for_each(|&v| push_u64_le(&mut b, v));
    b
}

fn leaf(gens: &[u64]) -> (SiftPageType, Vec<u8>) {
    let mut b = Vec::new();
    push_u32_le(&mut b, gens.len() as u32);
    push_u32_le(&mut b, 0);
    gens.iter().for_each(|&g| b.extend(entry(g)));
    (SiftPageType::DirLeaf, b)
}

/// Block, entries, first entry, partition and first byte of its lower bound.
type Ref = (u32, u16, u16, u64, u8);

fn refs(level: u32, nsegs: u32, refs: &[Ref]) -> (SiftPageType, Vec<u8>) {
    let mut b = Vec::new();
    [refs.len() as u32, nsegs, level, 0].iter().for_each(|&v| push_u32_le(&mut b, v));
    for &(blk, n, at, lineage, lo) in refs {
        push_u32_le(&mut b, blk);
        push_u16_le(&mut b, n);
        push_u16_le(&mut b, at);
        push_u64_le(&mut b, VERSION);
        push_u64_le(&mut b, lineage);
        b.push(lo);
        b.extend([0; SIFT_BOUND_BYTES - 1]);
    }
    (SiftPageType::DirRoot, b)
}

fn one_level() -> MemPages {
    MemPages(BTreeMap::from([
        (ROOT, refs(1, 6, &[(60, 2, 0, 0, 0), (60, 1, 2, 11, 1), (61, 3, 0, 12, 4)])),
        (60, leaf(&[1, 2, 3])),
        (61, leaf(&[4, 5, 6])),
    ]))
}

fn two_levels() -> MemPages {
    MemPages(BTreeMap::from([
        (ROOT, refs(2, 6, &[(51, 3, 0, 0, 0), (52, 3, 0, 0, 4)])),
        (51, refs(1, 3, &[(60, 2, 0, 0, 0), (60, 1, 2, 11, 1)])),
        (52, refs(1, 3, &[(61, 3, 0, 12, 4)])),
        (60, leaf(&[1, 2, 3])),
        (61, leaf(&[4, 5, 6])),
    ]))
}

#[test]
fn a_flat_directory_lists_its_entries() {
    let mut page = Vec::new();
    push_u32_le(&mut page, 7);
    push_u16_le(&mut page, 2);
    push_u16_le(&mut page, 0);
    page.extend([entry(5), entry(6)].concat());
    let dir = DirectorySnapshot::read(&page, &mut MemPages::default(), CAP).unwrap();
    assert_eq!((dir.version, dir.blocks.len(), dir.segs.len()), (7, 0, 2));
    let seg = dir.segs[1];
    assert_eq!((seg.generation, seg.kind, seg.format, seg.flags, seg.header_blk), (6, 1, 55, 3, 1006));
    assert_eq!((seg.sb_lo, seg.sb_hi, seg.ndocs, seg.sum_dl, seg.bytes), (2, 5, 70, 80, 90));
    for cut in [0, 7, 8, page.len() - 1] {
        assert!(DirectorySnapshot::read(&page[..cut], &mut MemPages::default(), CAP).is_err());
    }
}

#[test]
fn a_chained_directory_lists_the_entries_of_its_leaves() {
    let mut page = Vec::new();
    push_u32_le(&mut page, VERSION as u32);
    push_u16_le(&mut page, 0);
    push_u16_le(&mut page, SIFT_DIR_CHAINED);
    push_u32_le(&mut page, ROOT);
    for (mut pages, blocks) in [(one_level(), vec![50, 60, 61]), (two_levels(), vec![50, 51, 52, 60, 61])] {
        let dir = DirectorySnapshot::read(&page, &mut pages, CAP).unwrap();
        assert_eq!(dir.segs.iter().map(|s| s.generation).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(dir.blocks, blocks);
    }
    assert!(DirectorySnapshot::read(&page[..11], &mut one_level(), CAP).is_err());
}

#[test]
fn a_key_range_reads_only_the_partitions_it_needs() {
    for (mut pages, unread) in [(one_level(), vec![60]), (two_levels(), vec![52, 61])] {
        let last = |refs: &[_]| Ok(refs.len() - 1..refs.len());
        let first = |_: &[_]| Ok(0..0);
        let chain = read_chain(&mut pages, ROOT, VERSION, CAP, Some(&last)).unwrap();
        assert_eq!(chain.nall, 6);
        assert_eq!(chain.segs.last().unwrap().generation, 6);
        let chain = read_chain(&mut pages, ROOT, VERSION, CAP, Some(&first)).unwrap();
        assert_eq!(chain.segs.iter().map(|s| s.generation).collect::<Vec<_>>(), [1, 2]);
        assert!(unread.iter().filter(|b| **b != 60).all(|b| !chain.blocks.contains(b)));
    }
}

#[test]
fn damaged_chains_are_reported() {
    let cases: [(u32, (SiftPageType, Vec<u8>), &str); 14] = [
        (ROOT, refs(3, 6, &[(60, 1, 0, 0, 0)]), "Directory root 50 is of level 3, this build reads up to level 2."),
        (
            ROOT,
            refs(2, 6, &[]),
            "Directory page 50 is of level 2 and holds 0 references and 6 entries in 16 bytes, this build reads level 2.",
        ),
        (
            ROOT,
            refs(2, 7, &[(51, 3, 0, 0, 0), (52, 3, 0, 0, 4)]),
            "Directory root 50 says 7 entries, its interior pages hold 6.",
        ),
        (
            ROOT,
            refs(2, 6, &[(51, 3, 0, 0, 0), (52, 3, 0, 8, 4)]),
            "Directory interior reference 1 of root 50 has the lineage 8.",
        ),
        (
            51,
            refs(2, 3, &[(60, 3, 0, 0, 0)]),
            "Directory page 51 is of level 2 and holds 1 references and 3 entries in 80 bytes, this build reads level 1.",
        ),
        (
            51,
            refs(1, 4, &[(60, 3, 0, 0, 0)]),
            "Directory interior page 51 holds 4 entries from another bound, its root says 3.",
        ),
        (
            51,
            refs(1, 3, &[(60, 3, 0, 0, 0), (60, 0, 3, 11, 1)]),
            "Directory interior page 51 has an empty reference 1.",
        ),
        (51, refs(1, 3, &[(60, 2, 0, 0, 0)]), "Directory interior page 51 says 3 entries, its leaves hold 2."),
        (
            51,
            refs(1, 3, &[(60, 2, 0, 0, 0), (60, 1, 2, 0, 1)]),
            "Directory reference 1 of root 50 breaks the order of its partitions (lineage 0).",
        ),
        (
            51,
            refs(1, 3, &[(60, 2, 0, 0, 0), (60, 1, 2, 11, 9)]),
            "Directory reference 2 of root 50 breaks the order of its partitions (lineage 12).",
        ),
        (51, refs(1, 3, &[(60, 2, 0, 0, 0), (60, 1, 2, 12, 1)]), "Directory root 50 lists the partition 12 twice."),
        (
            51,
            refs(1, 3, &[(60, 2, 1, 0, 0), (60, 1, 2, 11, 1)]),
            "Directory leaf 60 of root 50 holds 3 entries, a reference takes 2 from 1.",
        ),
        (60, leaf(&[1, 2, 3, 4]), "Directory leaf 60 holds 4 entries, its references take 3."),
        (60, leaf(&[1, 2]), "Directory leaf 60 of root 50 holds 2 entries, a reference takes 1 from 2."),
    ];
    for (blk, page, want) in cases {
        let mut pages = two_levels();
        pages.0.insert(blk, page);
        assert_eq!(detail(read_chain(&mut pages, ROOT, VERSION, CAP, None)), want);
    }
}

#[test]
fn an_entry_count_that_overflows_the_used_bytes_is_reported() {
    let mut pages = one_level();
    let wraps = (1 << 29) + 3_u32;
    pages.0.get_mut(&60).unwrap().1[..4].copy_from_slice(&wraps.to_le_bytes());
    let want = format!("Directory leaf 60 holds {wraps} entries in 176 bytes.");
    assert_eq!(detail(read_chain(&mut pages, ROOT, VERSION, CAP, None)), want);
}

#[test]
fn a_segment_header_lists_its_extents_or_is_refused() {
    let mut page = vec![0; 128];
    [2, 10, 4, 90, 1].iter().for_each(|&v| push_u32_le(&mut page, v));
    let extents: Vec<_> = SegHeaderPage::parse(&page).unwrap().extents().collect();
    assert_eq!(extents, [Extent { start: 10, nblocks: 4 }, Extent { start: 90, nblocks: 1 }]);
    page.extend([7; 4]);
    assert_eq!(SegHeaderPage::parse(&page).unwrap().extents().count(), 2);
    assert!([0, 131, 132, 147].iter().all(|&cut| SegHeaderPage::parse(&page[..cut]).is_none()));
    page[128..132].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(SegHeaderPage::parse(&page).is_none());
}
