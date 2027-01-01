//! The skip section that a part gets from the streams of its columns.

use sift_f2_part::skip_streams::{SectionCaps, SkipStream, encode_section, stream_meta_bytes};
use sift_granule::skip::{
    SKIP_DESC_EXPLICIT, SKIP_GRAN_NONE, SKIP_GRAN_PRESENT, SkipColDesc, SkipIndexHeader, SkipIndexReader, SkipKind,
};

const NG: usize = 5;
const NO_CAPS: SectionCaps = SectionCaps { auto: 1 << 20, explicit: 1 << 20, offset: 1 << 20 };

fn stream(col: u16, kind: SkipKind, is_explicit: bool, puts: &[(usize, usize)]) -> SkipStream {
    let mut stream = SkipStream { is_explicit, ..SkipStream::new(NG, col, kind as u8, 10) };
    for &(g, bytes) in puts {
        stream.put(g, &vec![g as u8 + 1; bytes]);
    }
    stream
}

fn kept(section: &[u8]) -> Vec<(u16, u8)> {
    let reader = SkipIndexReader::open(section, 8, NG as u32).expect("a valid section");
    reader.descriptors().iter().map(|d| (d.col, d.flags)).collect()
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize
}

#[test]
fn section_holds_each_payload_at_its_granule() {
    let mut streams = [
        stream(3, SkipKind::BloomSb, false, &[(0, 32), (2, 64)]),
        stream(1, SkipKind::TrigramSb, true, &[(4, 32)]),
        stream(1, SkipKind::ExactSet, false, &[(1, 16)]),
        stream(2, SkipKind::BloomSb, false, &[]),
    ];
    let section = encode_section(&mut streams, NG, NO_CAPS).expect("streams");
    assert_eq!(kept(&section), [(1, 0), (1, SKIP_DESC_EXPLICIT), (3, 0)]);
    let reader = SkipIndexReader::open(&section, 8, NG as u32).expect("a valid section");
    let bloom = reader.descriptors()[2];
    let (meta, data) = (bloom.meta_off as usize, bloom.data_off as usize);
    assert_eq!((0..=NG).map(|g| u32_at(&section, meta + g * 4)).collect::<Vec<_>>(), [0, 32, 32, 96, 96, 96]);
    let (yes, no) = (SKIP_GRAN_PRESENT, SKIP_GRAN_NONE);
    assert_eq!(section[meta + (NG + 1) * 4..][..NG], [yes, no, yes, no, no]);
    assert_eq!(section[data..], [vec![1u8; 32], vec![3u8; 64]].concat());
}

#[test]
fn stream_that_stops_early_has_no_entry_for_later_granules() {
    let mut short = [SkipStream::new(2, 0, SkipKind::BloomSb as u8, 8)];
    let mut full = [SkipStream::new(NG, 0, SkipKind::BloomSb as u8, 8)];
    short[0].put(1, &[7; 32]);
    full[0].put(1, &[7; 32]);
    assert_eq!(encode_section(&mut short, NG, NO_CAPS), encode_section(&mut full, NG, NO_CAPS));
}

#[test]
fn caps_drop_whole_streams_and_only_automatic_ones_count_as_automatic() {
    let make = || [stream(0, SkipKind::BloomSb, true, &[(0, 320)]), stream(1, SkipKind::BloomSb, false, &[(0, 32)])];
    let base = (SkipIndexHeader::SIZE + 2 * SkipColDesc::SIZE) as u64;
    let (explicit, auto) = (stream_meta_bytes(NG) + 320, stream_meta_bytes(NG) + 32);
    let columns =
        |caps| encode_section(&mut make(), NG, caps).map(|s| kept(&s).iter().map(|k| k.0).collect::<Vec<_>>());
    let all = base + explicit + auto;
    assert_eq!(columns(SectionCaps { auto: base + auto, explicit: all, offset: all }), Some(vec![0, 1]));
    assert_eq!(columns(SectionCaps { auto: base + auto - 1, explicit: all, offset: all }), Some(vec![0]));
    assert_eq!(columns(SectionCaps { auto: all, explicit: all, offset: all - 1 }), Some(vec![0]));
    assert_eq!(columns(SectionCaps { auto: all, explicit: base + explicit - 1, offset: all }), Some(vec![1]));
    assert_eq!(columns(SectionCaps { auto: 0, explicit: base, offset: all }), None);
}
