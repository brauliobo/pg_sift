use std::collections::BTreeMap;

use sift_host::{BlockNo, SiftError};
use sift_page::{PageBytes, PageSink};
use sift_sqlite::store::{NewPages, NewRows};

const PAGE: usize = size_of::<PageBytes>();

#[derive(Default)]
struct Memory(BTreeMap<i64, Vec<u8>>);

impl NewRows for &mut Memory {
    fn insert(&mut self, row: i64, bytes: &[u8]) -> Result<(), SiftError> {
        assert!(self.0.insert(row, bytes.to_vec()).is_none(), "row {row} is written twice");
        Ok(())
    }
}

/// A page of this block, as it is stored.
fn stored(block: u32) -> [u8; PAGE] {
    let mut page = [block as u8; PAGE];
    page[18..20].copy_from_slice(&(PAGE as u16).to_le_bytes());
    page
}

fn write<W: NewRows>(pages: &mut NewPages<W>, block: u32) -> Result<(), SiftError> {
    pages.write(BlockNo::new(block), Box::new([block as u8; PAGE]))
}

#[test]
fn rows_of_every_size_hold_the_pages_in_order() {
    for (row_bytes, first) in [(4096, 3), (8192, 3), (16_384, 4), (65_536, 8)] {
        let mut rows = Memory::default();
        let mut pages = NewPages::new(&mut rows, row_bytes, 3).unwrap();
        assert_eq!(pages.first(), first);
        let taken = pages.reserve(16, 16).unwrap();
        assert_eq!((taken.start, taken.nblocks), (first, 16));
        (first..first + 11).for_each(|block| write(&mut pages, block).unwrap());
        pages.give_back(sift_page::Extent { start: first + 11, nblocks: 5 }).unwrap();
        assert_eq!(pages.finish().unwrap(), first + 11);

        let start = i64::from(first) * PAGE as i64 / row_bytes as i64;
        assert_eq!(rows.0.keys().next(), Some(&start), "rows of {row_bytes}");
        assert_eq!(rows.0.len(), (11 * PAGE).div_ceil(row_bytes));
        let bytes = rows.0.into_values().flatten().collect::<Vec<_>>();
        let want = (first..first + 11).flat_map(stored).collect::<Vec<_>>();
        assert!(bytes == want, "rows of {row_bytes}");
    }
}

#[test]
fn a_page_behind_the_last_one_is_refused() {
    let mut rows = Memory::default();
    let mut pages = NewPages::new(&mut rows, 65_536, 0).unwrap();
    write(&mut pages, 2).unwrap();
    let error = write(&mut pages, 1).unwrap_err().to_string();
    assert!(error.contains("block 1 written out of order"), "{error}");
}

#[test]
fn a_table_without_free_blocks_says_so() {
    let mut rows = Memory::default();
    assert!(NewPages::new(&mut rows, 65_536, u32::MAX).is_err());
    assert!(NewPages::new(&mut rows, 8192, u32::MAX - 3).unwrap().reserve(4, 4).is_err());
}
