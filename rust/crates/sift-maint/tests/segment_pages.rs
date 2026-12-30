//! Pair journal directory pages and the relocation of segment pages.

use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, u16_at, u32_at, u64_at};
use sift_abi::ffi::CSiftExtent;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_maint::pjdir::{Pjdir, PjdirError};
use sift_maint::relocate::{RelocMap, relocate_lane_header, relocate_lane_link, relocate_segment_header};
use sift_maint::tomb::PairJournalSummary;

const DATA: usize = 24;

fn page() -> PageBytes {
    let mut p = [0u8; 8192];
    put_u16_at(&mut p, 12, 24);
    put_u16_at(&mut p, 14, 8176);
    put_u16_at(&mut p, 16, 8176);
    p
}

fn summary(block: u32) -> PairJournalSummary {
    PairJournalSummary {
        block,
        next: block + 1,
        min_xid: 100,
        max_xid: 200,
        nent: 12,
        jcount: 11,
        flags: 1,
        tag_bits: [1, 2, 4, 8],
    }
}

fn dir_page(v2: bool, n: u32) -> PageBytes {
    let mut p = page();
    Pjdir::create(&mut p, v2, &summary(10));
    let mut dir = Pjdir::read(&p).unwrap();
    for i in 1..n {
        dir.push(&mut p, &summary(10 + i));
    }
    p
}

fn map() -> RelocMap {
    let ext = |start, nblocks| CSiftExtent { start, nblocks };
    RelocMap::new(vec![ext(50, 10), ext(10, 20)], vec![ext(5, 10), ext(200, 20)])
}

#[test]
fn directory_page_keeps_its_disk_layout() {
    for (v2, magic, version, first) in [(false, *b"1DJP", 1, 16), (true, *b"2DJP", 2, 24)] {
        let p = dir_page(v2, 2);
        assert_eq!(p[DATA..DATA + 4], [0xFF; 4]);
        assert_eq!((u16_at(&p, DATA + 4), u16_at(&p, DATA + 6)), (2, 0x0040));
        assert_eq!(p[DATA + 8..DATA + 12], magic);
        assert_eq!(u16_at(&p, DATA + 12), version);
        assert_eq!(usize::from(u16_at(&p, 12)), DATA + first + 2 * 56);
        let e = &p[DATA + first + 56..];
        assert_eq!([u32_at(e, 0), u32_at(e, 4), u32_at(e, 8), u32_at(e, 12)], [11, 12, 100, 200]);
        assert_eq!((u16_at(e, 16), u16_at(e, 18), u32_at(e, 20)), (12, 11, 1));
        assert_eq!([0, 1, 2, 3].map(|i| u64_at(e, 24 + i * 8)), [1, 2, 4, 8]);
        let dir = Pjdir::read(&p).unwrap();
        assert!(dir.entries(&p).eq([summary(10), summary(11)]));
        if v2 {
            assert_eq!(u32_at(&p, DATA + 16), sift_simd::agg::crc32c(&p[DATA + 24..DATA + 136]));
        }
    }
}

#[test]
fn full_directory_page_reads_back() {
    for v2 in [false, true] {
        let mut p = dir_page(v2, 1);
        let mut dir = Pjdir::read(&p).unwrap();
        while !dir.is_full() {
            let next = summary(10 + u32::from(dir.nrecs));
            dir.push(&mut p, &next);
        }
        assert_eq!(dir.nrecs, 145);
        assert_eq!(Pjdir::read(&p), Ok(dir));
    }
}

#[test]
fn corrupt_directory_page_is_refused_before_its_entries_are_read() {
    let cases: [(&str, fn(&mut PageBytes), PjdirError); 7] = [
        ("count", |p| put_u16_at(p, DATA + 4, u16::MAX), PjdirError::Damaged),
        ("count past the used bytes", |p| put_u16_at(p, DATA + 4, 3), PjdirError::Damaged),
        ("magic", |p| put_u32_at(p, DATA + 8, 7), PjdirError::Damaged),
        ("version", |p| put_u16_at(p, DATA + 12, 1), PjdirError::Damaged),
        ("used", |p| put_u16_at(p, 12, 0), PjdirError::Damaged),
        ("entry", |p| p[DATA + 24] ^= 1, PjdirError::BadChecksum),
        ("reserved word", |p| p[DATA + 20] = 1, PjdirError::BadChecksum),
    ];
    for (what, damage, want) in cases {
        let mut p = dir_page(true, 2);
        damage(&mut p);
        assert_eq!(Pjdir::read(&p), Err(want), "{what}");
    }
}

#[test]
fn directory_relocation_moves_blocks_and_seals_the_page() {
    let mut p = dir_page(true, 2);
    let dir = Pjdir::read(&p).unwrap();
    dir.remap(&mut p, |b| map().remap(b)).unwrap();
    let moved: Vec<_> = Pjdir::read(&p).unwrap().entries(&p).map(|e| (e.block, e.next)).collect();
    assert_eq!(moved, [(200, 201), (201, 202)]);
}

#[test]
fn map_follows_extents_and_refuses_foreign_blocks() {
    let map = map();
    for (old, new) in [(10, 200), (29, 219), (50, 5), (59, 14)] {
        assert_eq!(map.remap(old).unwrap(), new);
    }
    assert_eq!(map.remap(INVALID_BLOCK_NUMBER).unwrap(), INVALID_BLOCK_NUMBER);
    for foreign in [0, 9, 30, 49, 60, INVALID_BLOCK_NUMBER - 1] {
        assert!(map.remap(foreign).is_err(), "{foreign}");
    }
}

#[test]
fn segment_header_takes_new_extents_and_live_run() {
    let mut p = page();
    put_u32_at(&mut p, DATA + 44, 50);
    put_u32_at(&mut p, DATA + 48, 2);
    let data = [CSiftExtent { start: 200, nblocks: 20 }];
    relocate_segment_header(&mut p, 77, &data, &map()).unwrap();
    assert_eq!(u64_at(&p, DATA), 77);
    assert_eq!([44, 128, 132, 136].map(|o| u32_at(&p, DATA + o)), [5, 1, 200, 20]);
    assert_eq!(usize::from(u16_at(&p, 12)), DATA + 140);

    put_u32_at(&mut p, DATA + 44, 1000);
    assert!(relocate_segment_header(&mut p, 77, &data, &map()).is_err());
    put_u32_at(&mut p, DATA + 48, 0);
    relocate_segment_header(&mut p, 77, &data, &map()).unwrap();
    assert_eq!(u32_at(&p, DATA + 44), 1000);
}

#[test]
fn lane_pages_move_every_lane_and_link() {
    let mut p = page();
    for lane in 0..8 {
        put_u32_at(&mut p, DATA + 8 + lane * 12, 10 + lane as u32);
        put_u32_at(&mut p, DATA + 12 + lane * 12, 50 + lane as u32);
        put_u32_at(&mut p, DATA + 16 + lane * 12, 3);
    }
    relocate_lane_header(&mut p, 77, &map()).unwrap();
    assert_eq!(u64_at(&p, DATA), 77);
    for lane in 0..8 {
        let at = |o| u32_at(&p, DATA + o + lane * 12);
        assert_eq!((at(8), at(12), at(16)), (200 + lane as u32, 5 + lane as u32, 3));
    }
    put_u32_at(&mut p, DATA, 20);
    relocate_lane_link(&mut p, &map()).unwrap();
    assert_eq!(u32_at(&p, DATA), 210);
    put_u32_at(&mut p, DATA, 1000);
    assert!(relocate_lane_link(&mut p, &map()).is_err());
}
