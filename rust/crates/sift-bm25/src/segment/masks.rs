use crate::{SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};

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

/// The rows that are set, ascending.
pub fn rows_of(rows: &OffsetMask) -> impl Iterator<Item = usize> {
    rows.iter().enumerate().flat_map(|(at, &word)| bits_of(word).map(move |bit| at * 64 + bit))
}

/// The pages that are set, ascending.
#[inline]
pub fn pages_of(pages: PageMask) -> impl Iterator<Item = usize> {
    pages.into_iter().enumerate().flat_map(|(at, word)| bits_of(word).map(move |bit| at * 64 + bit))
}

pub fn docmap_pages(chunk: &[u8]) -> Result<PageMask, sift_host::SiftError> {
    crate::bitmap::chunk::chunk_check(chunk)?;
    let pages = crate::bitmap::chunk::chunk_pagemask(chunk);
    if SIFT_SB_PAGES < SIFT_PAGEMASK_WORDS * 64 && pages_of(pages).any(|page| page >= SIFT_SB_PAGES) {
        return Err(sift_host::SiftError::corrupt_index("DOCMAP page exceeds superblock width."));
    }
    Ok(pages)
}

/// The rows of one superblock: a mask for each of its pages that has any.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageMasks {
    pages: PageMask,
    rows: Vec<OffsetMask>,
}

impl PageMasks {
    pub const fn new() -> Self {
        Self { pages: [0; SIFT_PAGEMASK_WORDS], rows: Vec::new() }
    }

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

    /// The masks of the pages, in page order.
    pub fn rows(&self) -> &[OffsetMask] {
        &self.rows
    }

    pub fn page(&self, page: u8) -> Option<&OffsetMask> {
        let page = usize::from(page);
        has_page(&self.pages, page).then(|| &self.rows[pages_before(&self.pages, page)])
    }

    /// Slices the stored `OffsetMask` rows that fall inside block `b` (16 pages), paired with their page mask.
    /// Avoids calling `pages_before` per page inside inner loops.
    #[inline]
    pub fn block_slice(&self, b: usize) -> (u16, &[OffsetMask]) {
        let first_pg = b * crate::SIFT_BLK_PAGES;
        let word_idx = b >> 2;
        let shift = (b & 3) * crate::SIFT_BLK_PAGES;
        let bm = ((self.pages[word_idx] >> shift) & 0xFFFF) as u16;
        if bm == 0 {
            return (0, &[]);
        }
        let start = pages_before(&self.pages, first_pg);
        let count = bm.count_ones() as usize;
        (bm, &self.rows[start..start + count])
    }

    pub fn iter(&self) -> impl Iterator<Item = (u8, &OffsetMask)> {
        pages_of(self.pages).map(|page| page as u8).zip(&self.rows)
    }

    /// Replaces everything with the rows of these pages, in page order.
    pub fn load(&mut self, pages: PageMask, rows: impl Iterator<Item = OffsetMask>) {
        self.pages = pages;
        self.rows.clear();
        self.rows.extend(rows);
    }

    /// Builder that inserts `(page, offset)` pairs in ascending page order directly into `self`.
    pub fn start_build(&mut self) -> PageMasksBuilder<'_> {
        self.clear();
        PageMasksBuilder { target: self, last_page: u32::MAX, cur_row: OffsetMask::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Lets `edit` clear rows. It gets the pages and a mask for each, in page order. Pages without rows left go.
    pub fn edit<E>(&mut self, edit: impl FnOnce(&PageMask, &mut [OffsetMask]) -> Result<(), E>) -> Result<(), E> {
        edit(&self.pages, &mut self.rows)?;
        self.drop_empty();
        Ok(())
    }

    fn drop_empty(&mut self) {
        let (mut left, mut kept) = (PageMask::default(), 0);
        for (at, page) in pages_of(self.pages).enumerate() {
            if self.rows[at] != OffsetMask::default() {
                self.rows[kept] = self.rows[at];
                left[page / 64] |= 1 << (page % 64);
                kept += 1;
            }
        }
        self.rows.truncate(kept);
        self.pages = left;
    }

    fn combine(&mut self, other: &Self, combine: impl Fn(u64, u64) -> u64) {
        let same = self.pages == other.pages;
        for (at, page) in pages_of(self.pages).enumerate() {
            let rows = if same { Some(&other.rows[at]) } else { other.page(page as u8) };
            let rows = rows.unwrap_or(&[0; SIFT_OFFMASK_WORDS]);
            self.rows[at].iter_mut().zip(rows).for_each(|(word, &other)| *word = combine(*word, other));
        }
        self.drop_empty();
    }

    /// Keeps the rows that `other` has too.
    pub fn intersect(&mut self, other: &Self) {
        self.combine(other, |word, other| word & other);
    }

    /// Clears the rows that `other` has.
    pub fn subtract(&mut self, other: &Self) {
        self.combine(other, |word, other| word & !other);
    }

    pub fn count(&self) -> u64 {
        sift_simd::bits::bits_count(self.rows.as_flattened())
    }
}

/// Rows of one superblock that come from several places, with room for every page.
#[derive(Clone, Debug, Default)]
pub struct PageUnion {
    pages: PageMask,
    rows: Vec<OffsetMask>,
}

impl PageUnion {
    pub const MEMORY: usize = size_of::<[OffsetMask; SIFT_SB_PAGES]>();

    pub fn add(&mut self, from: &PageMasks) {
        if self.rows.is_empty() && !from.is_empty() {
            self.rows.resize(SIFT_SB_PAGES, OffsetMask::default());
        }
        for (page, rows) in from.iter() {
            let into = &mut self.rows[usize::from(page)];
            if has_page(&self.pages, page.into()) {
                into.iter_mut().zip(rows).for_each(|(word, other)| *word |= other);
            } else {
                *into = *rows;
            }
        }
        self.pages.iter_mut().zip(from.pages).for_each(|(word, other)| *word |= other);
    }

    pub fn copy_to(&self, to: &mut PageMasks) {
        to.load(self.pages, pages_of(self.pages).map(|page| self.rows[page]));
    }

    pub fn clear(&mut self) {
        self.pages = PageMask::default();
    }
}

/// Incremental builder for [`PageMasks`] receiving `(page, offset)` pairs in ascending page order.
#[derive(Debug)]
pub struct PageMasksBuilder<'a> {
    target: &'a mut PageMasks,
    last_page: u32,
    cur_row: OffsetMask,
}

impl PageMasksBuilder<'_> {
    #[inline(always)]
    pub fn add(&mut self, page: u32, offset: u32) -> bool {
        if page as usize >= SIFT_SB_PAGES || offset as usize >= SIFT_OFFMASK_WORDS * 64 {
            return false;
        }
        if self.last_page != page {
            if self.last_page != u32::MAX {
                if page < self.last_page {
                    return false;
                }
                self.target.rows.push(self.cur_row);
                self.cur_row = OffsetMask::default();
            }
            self.last_page = page;
            self.target.pages[page as usize >> 6] |= 1_u64 << (page & 63);
        }
        self.cur_row[offset as usize >> 6] |= 1_u64 << (offset & 63);
        true
    }
}

impl Drop for PageMasksBuilder<'_> {
    fn drop(&mut self) {
        if self.last_page != u32::MAX {
            self.target.rows.push(self.cur_row);
            self.last_page = u32::MAX;
        }
    }
}

/// Adds a page's row mask at its first slot in a packed bitmap.
pub fn insert_rows(bits: &mut [u8], slot: usize, rows: u64) {
    let mut chunk = u128::from(rows) << (slot % 8);
    let mut at = slot / 8;
    while chunk != 0 {
        bits[at] |= chunk as u8;
        chunk >>= 8;
        at += 1;
    }
}
