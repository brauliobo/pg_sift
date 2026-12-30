use core::cell::RefCell;

use sift_abi::bytes::{u16_at, u64_at};
use sift_f2_cube::section::Section;
use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource, MemPages, PageId, SIFT_PAGE_PAYLOAD, StreamReader, StreamWriter};

const ID: PageId = PageId::new(5, 77);

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn stored(data: &[u8]) -> Result<RefCell<StreamReader<MemPages>>, SiftError> {
    let pages = MemPages::with_runs_of(3);
    let mut writer = StreamWriter::new(pages.clone(), ID);
    writer.write(data)?;
    let extents = writer.finish()?;
    StreamReader::open(pages, extents, ID).map(RefCell::new)
}

fn on_both(data: &[u8], check: impl Fn(Section<'_>)) {
    check(Section::from(data));
    let source = stored(data).unwrap();
    check(Section::stream(&source, data.len() as u64).unwrap());
}

#[test]
fn every_range_reads_the_bytes_of_the_object() {
    let data = sample(SIFT_PAGE_PAYLOAD * 5 + 17);
    on_both(&data, |all| {
        assert_eq!(all.len(), data.len() as u64);
        let mut scratch = Vec::new();
        for (off, len) in [(0, 0), (3, 40), (SIFT_PAGE_PAYLOAD - 4, 8), (100, SIFT_PAGE_PAYLOAD * 3), (data.len(), 0)] {
            let part = all.range(off as u64, len as u64).unwrap();
            assert_eq!(part.start(), off as u64);
            assert_eq!(part.view(0, len, &mut scratch).unwrap(), &data[off..off + len]);
            assert_eq!(part.memory().is_some(), all.memory().is_some());
        }
        let inner = all.range(100, 1000).unwrap().range(50, 60).unwrap();
        assert_eq!(inner.array::<60>(0).unwrap(), data[150..210]);
    });
}

#[test]
fn reads_past_the_section_fail_even_when_the_object_has_the_bytes() {
    on_both(&sample(4096), |all| {
        let part = all.range(1000, 100).unwrap();
        let mut scratch = Vec::new();
        assert!(part.array::<8>(92).is_ok());
        assert!(part.array::<8>(93).is_err());
        assert!(part.array::<1>(u64::MAX).is_err());
        assert!(part.nth::<8>(0, 12).is_err());
        assert!(part.nth::<8>(8, u64::MAX / 8 + 1).is_err());
        assert!(part.nth::<8>(u64::MAX, 1).is_err());
        assert!(part.view(1, 100, &mut scratch).is_err());
        assert!(part.range(101, 0).is_err());
        assert!(part.range(1, u64::MAX).is_err());
        let error = part.read(100, &mut [0]).unwrap_err();
        assert!(format!("{error:?}").contains("corrupt scope object: bytes lie outside section"));
    });
}

#[test]
fn a_stream_shorter_than_its_object_is_damage() {
    let data = sample(SIFT_PAGE_PAYLOAD + 1);
    let source = stored(&data).unwrap();
    assert!(Section::stream(&source, SIFT_PAGE_PAYLOAD as u64 * 2).is_ok());
    let error = Section::stream(&source, SIFT_PAGE_PAYLOAD as u64 * 2 + 1).unwrap_err();
    assert!(format!("{error:?}").contains("corrupt scope object"));
}

#[test]
fn records_decode_with_the_shared_byte_readers() {
    let mut data = vec![0xAA; 6];
    for i in 0..500u64 {
        data.extend_from_slice(&(i as u16).to_le_bytes());
        data.extend_from_slice(&(i * i).to_le_bytes());
    }
    on_both(&data, |all| {
        for i in [0u64, 1, 250, 499] {
            let record = all.nth::<10>(6, i).unwrap();
            assert_eq!((u16_at(&record, 0), u64_at(&record, 2)), (i as u16, i * i));
        }
        let last = all.tail::<10>().unwrap().unwrap();
        assert_eq!(u64_at(&last, 2), 499 * 499);
        assert!(all.range(0, 9).unwrap().tail::<10>().unwrap().is_none());
    });
}

#[test]
fn only_neighbours_of_one_object_join() {
    let data = sample(300);
    let twin = data.clone();
    on_both(&data, |all| {
        let part = |off, len| all.range(off, len).unwrap();
        let joined = part(10, 20).join(&part(30, 70)).unwrap();
        assert!(joined.is_same(&part(10, 90)));
        assert_eq!(joined.array::<90>(0).unwrap(), data[10..100]);
        assert!(part(10, 20).join(&part(31, 5)).is_none());
        assert!(part(30, 5).join(&part(10, 20)).is_none());
        assert!(part(10, 20).join(&Section::from(&twin[..]).range(30, 5).unwrap()).is_none());
        assert!(!all.is_same(&Section::from(&twin[..])));
    });
}

#[test]
fn a_section_appends_to_a_sink() {
    let data = sample(SIFT_PAGE_PAYLOAD * 9);
    on_both(&data, |all| {
        let mut out = vec![1, 2, 3];
        ByteSink::append(&mut out, &mut Section::default()).unwrap();
        ByteSink::append(&mut out, &mut all.range(5, data.len() as u64 - 9).unwrap()).unwrap();
        assert_eq!(out[..3], [1, 2, 3]);
        assert_eq!(out[3..], data[5..data.len() - 4]);
    });
}

struct Failing(u32);

impl ByteSource for Failing {
    fn len(&self) -> u64 {
        64
    }

    fn read(&mut self, _: u64, _: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::invariant("disk gone"))
    }

    fn release(&mut self) {
        self.0 += 1;
    }
}

#[test]
fn source_errors_and_nested_reads_are_reported() {
    let source = RefCell::new(Failing(0));
    let mut all = Section::stream(&source, 64).unwrap();
    assert!(format!("{:?}", all.array::<4>(0).unwrap_err()).contains("disk gone"));
    all.release();
    assert_eq!(source.borrow().0, 1);
    let reading = source.borrow_mut();
    assert!(format!("{:?}", all.array::<4>(0).unwrap_err()).contains("reads itself"));
    assert!(Section::stream(&source, 64).is_err());
    drop(reading);
}
