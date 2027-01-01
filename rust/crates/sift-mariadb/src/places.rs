//! Where documents stand in the superblocks of a segment.
use sift_bm25::read::{Filter, Liveness};
use sift_bm25::segment::masks::{OffsetMask, PageMask, PageMasks, pages_of};
use sift_host::SiftError;

use crate::documents::DocId;

const PAGES_PER_SUPERBLOCK: u64 = 256;

/// Documents, ascending, by the page and the row that each has.
#[derive(Copy, Clone, Debug)]
pub struct Places<'d> {
    pub docs: &'d [DocId],
    pub docs_per_page: u32,
}

impl<'d> Places<'d> {
    fn docs_per_superblock(&self) -> u64 {
        PAGES_PER_SUPERBLOCK * u64::from(self.docs_per_page)
    }

    fn before(&self, sb: u64) -> usize {
        self.docs.partition_point(|doc| doc.cast_unsigned() < sb * self.docs_per_superblock())
    }

    /// Those in the superblocks from `first` to `last`.
    pub fn within(&self, first: u32, last: u32) -> &'d [DocId] {
        &self.docs[self.before(first.into())..self.before(u64::from(last) + 1)]
    }

    /// Shows those that are in `rows`, the masks of the pages set in `pages`: the mask, the word of it and the bit.
    pub fn each_in(&self, sb: u32, pages: &PageMask, mut each: impl FnMut(DocId, usize, usize, u64)) {
        let mut docs = self.within(sb, sb).iter().copied().peekable();
        let width = u64::from(self.docs_per_page);
        let base = u64::from(sb) * self.docs_per_superblock();
        for (index, page) in pages_of(*pages).enumerate() {
            let first = base + page as u64 * width;
            while let Some(doc) = docs.next_if(|doc| doc.cast_unsigned() < first + width) {
                if doc.cast_unsigned() >= first {
                    let row = (doc.cast_unsigned() - first) as usize;
                    each(doc, index, row / 64, 1 << (row % 64));
                }
            }
            if docs.peek().is_none() {
                break;
            }
        }
    }
}

impl Filter for Places<'_> {
    fn next(&self, sb: u32) -> Option<u32> {
        let doc = self.docs.get(self.before(sb.into()))?;
        Some((doc.cast_unsigned() / self.docs_per_superblock()) as u32)
    }

    fn retain(&self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        let mut allowed = vec![OffsetMask::default(); rows.len()];
        self.each_in(sb, pages, |_, page, word, bit| allowed[page][word] |= bit);
        rows.as_flattened_mut().iter_mut().zip(allowed.as_flattened()).for_each(|(word, allowed)| *word &= allowed);
        Ok(())
    }
}

/// The documents of a segment that do not count, in several lists.
#[derive(Debug)]
pub struct Dead<'d, const LISTS: usize> {
    pub lists: [Places<'d>; LISTS],
}

impl<const LISTS: usize> Liveness for Dead<'_, LISTS> {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.lists.iter().all(|list| list.within(sb, sb).is_empty()))
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        self.lists.iter().for_each(|list| list.each_in(sb, pages, |_, page, word, bit| rows[page][word] &= !bit));
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.lists.iter().map(|list| list.docs.len() as u64).sum())
    }
}

/// The document of a key of the segments.
pub const fn document(key: u64, docs_per_page: u32) -> DocId {
    ((key >> 16) * docs_per_page as u64 + (key & 0xFFFF) - 1).cast_signed()
}

/// The documents in the rows of a superblock, ascending.
pub fn documents(sb: u32, rows: &PageMasks, docs_per_page: u32) -> impl Iterator<Item = DocId> {
    let first = i64::from(sb) * PAGES_PER_SUPERBLOCK.cast_signed();
    rows.iter().flat_map(move |(page, mask)| {
        let on_page = (first + i64::from(page)) * i64::from(docs_per_page);
        sift_bm25::segment::masks::rows_of(mask).map(move |row| on_page + row as i64)
    })
}
