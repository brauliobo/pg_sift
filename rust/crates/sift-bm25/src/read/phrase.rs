use sift_host::SiftError;
use sift_page::ByteSource;
use sift_simd::bits::bits_count;

use super::cursor::Term;
use crate::rank::pos_gallop;
use crate::segment::masks::{OffsetMask, PageMasks, bits_of, pages_before, pages_of};

/// Which terms stand where in a phrase, the rarest first.
#[derive(Debug)]
pub(super) struct PhraseCheck {
    /// A term, by its number among the terms of the cursor, and how far it stands after the start of the phrase.
    pub(super) parts: Vec<(usize, u32)>,
    starts: Vec<u32>,
}

/// The documents of a term before a page of its group.
#[derive(Copy, Clone, Debug)]
pub(super) struct Before {
    row: usize,
    documents: u32,
}

impl Before {
    pub(super) const fn new() -> Self {
        Self { row: 0, documents: 0 }
    }

    /// The number of a document in the group of its term. Pages are asked for in ascending order.
    fn number(&mut self, rows: &PageMasks, page: usize, offset: usize) -> u32 {
        let row = pages_before(rows.pages(), page);
        self.documents += bits_count(rows.rows()[self.row..row].as_flattened()) as u32;
        self.row = row;
        let on_page: &OffsetMask = &rows.rows()[row];
        let words = on_page[..offset / 64].iter().map(|word| word.count_ones()).sum::<u32>();
        self.documents + words + (on_page[offset / 64] & ((1 << (offset % 64)) - 1)).count_ones()
    }
}

impl PhraseCheck {
    pub(super) const fn new(parts: Vec<(usize, u32)>) -> Self {
        Self { parts, starts: Vec::new() }
    }

    /// Clears the documents in `rows` that do not have the phrase. All terms are at the superblock of `rows`.
    pub(super) fn filter<B: ByteSource>(
        &mut self,
        terms: &mut [Term<B>],
        rows: &mut PageMasks,
    ) -> Result<(), SiftError> {
        terms.iter_mut().for_each(|term| term.before = Before::new());
        rows.edit(|pages, masks| {
            for (page, mask) in pages_of(*pages).zip(masks) {
                for (at, word) in mask.iter_mut().enumerate() {
                    for bit in bits_of(*word) {
                        if !self.holds(terms, page, at * 64 + bit)? {
                            *word &= !(1 << bit);
                        }
                    }
                }
            }
            Ok(())
        })
    }

    pub(super) fn holds<B: ByteSource>(
        &mut self,
        terms: &mut [Term<B>],
        page: usize,
        offset: usize,
    ) -> Result<bool, SiftError> {
        let Self { parts, starts } = self;
        for (i, &(term, after)) in parts.iter().enumerate() {
            let Term { postings, rows, before, .. } = &mut terms[term];
            let number = before.number(rows, page, offset);
            let mut group = postings.here();
            let at = group.positions(number)?;
            if i == 0 {
                starts.clear();
                starts.extend(at.iter().filter_map(|at| at.checked_sub(after)));
            } else {
                let mut from = 0;
                starts.retain(|start| {
                    let wanted = start.saturating_add(after);
                    from = pos_gallop(at, from, wanted);
                    at.get(from) == Some(&wanted)
                });
            }
            if starts.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
