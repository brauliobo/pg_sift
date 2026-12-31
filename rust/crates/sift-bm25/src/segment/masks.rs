use crate::{SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS};

/// The pages of a superblock, a bit each.
pub type PageMask = [u64; SIFT_PAGEMASK_WORDS];
/// The rows of a page, a bit each.
pub type OffsetMask = [u64; SIFT_OFFMASK_WORDS];

#[inline]
pub const fn has_page(pages: &PageMask, page: usize) -> bool {
    pages[page / 64] >> (page % 64) & 1 != 0
}

/// How many of the pages come before `page`.
#[inline]
pub fn pages_before(pages: &PageMask, page: usize) -> usize {
    let in_word = (pages[page / 64] & ((1 << (page % 64)) - 1)).count_ones();
    pages[..page / 64].iter().map(|word| word.count_ones()).sum::<u32>() as usize + in_word as usize
}

/// The bits that are set, ascending.
#[inline]
pub fn bits_of(mut word: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let bit = (word != 0).then(|| word.trailing_zeros() as usize)?;
        word &= word - 1;
        Some(bit)
    })
}

/// The pages that are set, ascending.
#[inline]
pub fn pages_of(pages: PageMask) -> impl Iterator<Item = usize> {
    pages.into_iter().enumerate().flat_map(|(at, word)| bits_of(word).map(move |bit| at * 64 + bit))
}

/// The rows of one superblock: a mask for each of its pages that has any.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageMasks {
    pages: PageMask,
    rows: Vec<OffsetMask>,
}

impl PageMasks {
    pub fn clear(&mut self) {
        self.pages = PageMask::default();
        self.rows.clear();
    }

    /// Adds the rows of a page after those already there. False when the page does not ascend.
    pub fn push(&mut self, page: u8, rows: OffsetMask) -> bool {
        let (word, bit) = (usize::from(page) / 64, page % 64);
        let ascends = self.pages[word] >> bit == 0 && self.pages[word + 1..].iter().all(|&later| later == 0);
        if ascends && rows != OffsetMask::default() {
            self.pages[word] |= 1 << bit;
            self.rows.push(rows);
        }
        ascends
    }

    pub const fn pages(&self) -> &PageMask {
        &self.pages
    }

    pub fn page(&self, page: u8) -> Option<&OffsetMask> {
        let page = usize::from(page);
        has_page(&self.pages, page).then(|| &self.rows[pages_before(&self.pages, page)])
    }

    pub fn iter(&self) -> impl Iterator<Item = (u8, &OffsetMask)> {
        pages_of(self.pages).map(|page| page as u8).zip(&self.rows)
    }

    /// Lets `keep` clear rows of each page. Pages without rows left go.
    pub fn retain<E>(&mut self, mut keep: impl FnMut(u8, &mut OffsetMask) -> Result<(), E>) -> Result<(), E> {
        let mut left = Self { pages: PageMask::default(), rows: Vec::with_capacity(self.rows.len()) };
        for (page, rows) in self.iter() {
            let mut rows = *rows;
            keep(page, &mut rows)?;
            left.push(page, rows);
        }
        *self = left;
        Ok(())
    }

    pub fn count(&self) -> u32 {
        self.rows.iter().flatten().map(|word| word.count_ones()).sum()
    }
}

/// What a segment knows of a stored column of a document. The values stand in an array of their own.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum AttributeState {
    #[default]
    Value = 0,
    Null = 1,
    /// The segment does not have it: the row must be read.
    Unknown = 2,
}
