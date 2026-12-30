use crate::{SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};

/// The pages of a superblock, a bit each.
pub type PageMask = [u64; SIFT_PAGEMASK_WORDS];
/// The rows of a page, a bit each.
pub type OffsetMask = [u64; SIFT_OFFMASK_WORDS];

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
        let (word, bit) = (usize::from(page) / 64, page % 64);
        let before = self.pages[..word].iter().map(|w| w.count_ones()).sum::<u32>()
            + (self.pages[word] & ((1 << bit) - 1)).count_ones();
        (self.pages[word] >> bit & 1 != 0).then(|| &self.rows[before as usize])
    }

    pub fn iter(&self) -> impl Iterator<Item = (u8, &OffsetMask)> {
        let set = (0..SIFT_SB_PAGES).filter(|page| self.pages[page / 64] >> (page % 64) & 1 != 0);
        set.map(|page| page as u8).zip(&self.rows)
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
