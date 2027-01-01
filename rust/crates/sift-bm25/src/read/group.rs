use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use crate::bitmap::{
    PACKED_TYPE, decode_array_entry, group_width_ok, ld_upto8, packed_bytes, packed_w_of, pages_count, stn,
};
use crate::segment::masks::{OffsetMask, PageMask, PageMasks, bits_of, pages_of};
use crate::{SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT};

const ARRAY: u8 = 0x80;
const MASK_BYTES: usize = 32;
const PACKED_HEAD: usize = 1 + MASK_BYTES;
const MAX_WIDTH: usize = SIFT_OFFMASK_WORDS * 8;

/// The documents of a term in one superblock: a row of `width` bytes for each page set in `pages`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GroupRows<'a> {
    pub sb: u32,
    pub width: usize,
    pub pages: PageMask,
    pub rows: &'a [u8],
    /// Documents of the term before this superblock.
    pub rank: u32,
    pub count: u32,
}

fn corrupt(detail: &str) -> SiftError {
    SiftError::corrupt_data(detail)
}

/// Collects rows of offsets that arrive in page order.
pub(super) struct RowBuilder<'a> {
    pub(super) pages: PageMask,
    width: usize,
    last: u32,
    row_start: usize,
    rows: &'a mut Vec<u8>,
}

impl<'a> RowBuilder<'a> {
    pub(super) fn new(width: usize, rows: &'a mut Vec<u8>) -> Self {
        rows.clear();
        if rows.capacity() < 32 * width {
            rows.reserve(32 * width);
        }
        Self { pages: PageMask::default(), width, last: u32::MAX, row_start: 0, rows }
    }

    #[inline]
    pub(super) fn add(&mut self, page: u32, offset: u32) -> Result<(), SiftError> {
        if page as usize >= SIFT_SB_PAGES || offset as usize >= self.width * 8 {
            return Err(corrupt(crate::damage::GROUPED_ARRAY_ENTRY_LIES_OUTSIDE_ITS_PAGE_BITMAP));
        }
        if self.last != page {
            if self.last != u32::MAX && page < self.last {
                return Err(corrupt(&crate::damage::GROUP_ORDER.to_string_lossy()));
            }
            self.last = page;
            self.pages[page as usize / 64] |= 1 << (page % 64);
            self.row_start = self.rows.len();
            self.rows.resize(self.row_start + self.width, 0);
        }
        self.rows[self.row_start + (offset as usize >> 3)] |= 1 << (offset & 7);
        Ok(())
    }
}

impl<'a> GroupRows<'a> {
    /// The pages, each with the mask of its rows.
    pub fn pages(&self) -> impl Iterator<Item = (usize, &'a [u8])> + 'a {
        pages_of(self.pages).zip(self.rows.chunks_exact(self.width))
    }

    /// Copies the documents to `to`.
    pub(super) fn copy_to(&self, to: &mut PageMasks) {
        #[inline]
        fn mask(row: &[u8]) -> OffsetMask {
            let mut mask = OffsetMask::default();
            mask.iter_mut().zip(row.chunks(8)).for_each(|(word, bytes)| *word = ld_upto8(bytes));
            mask
        }
        fn load<const N: usize>(group: &GroupRows<'_>, to: &mut PageMasks) {
            to.load(group.pages, group.rows.as_chunks::<N>().0.iter().map(|row| mask(row)));
        }
        match self.width {
            1 => load::<1>(self, to),
            2 => load::<2>(self, to),
            4 => load::<4>(self, to),
            8 => load::<8>(self, to),
            16 => load::<16>(self, to),
            32 => load::<32>(self, to),
            64 => load::<64>(self, to),
            width => to.load(self.pages, self.rows.chunks_exact(width).map(mask)),
        }
    }

    /// The keys of the documents, ascending.
    pub fn keys(&self) -> impl Iterator<Item = u64> + 'a {
        let first = u64::from(self.sb) << SIFT_SB_SHIFT;
        self.pages().flat_map(move |(page, row)| {
            let set = row.iter().enumerate().flat_map(|(at, &byte)| bits_of(byte.into()).map(move |bit| at * 8 + bit));
            set.map(move |offset| (first + page as u64) << 16 | (offset as u64 + 1))
        })
    }

    /// Decodes a stored group. `key` holds the superblock and the kind and width of the payload.
    pub fn decode(
        key: u32,
        rank: u32,
        count: u32,
        payload: &'a [u8],
        scratch: &'a mut Vec<u8>,
    ) -> Result<Self, SiftError> {
        let (sb, kind) = (key >> 8, key as u8);
        let width = if kind >= PACKED_TYPE { packed_w_of(kind) } else { usize::from(kind & !ARRAY) };
        if !group_width_ok(width) || width > MAX_WIDTH || count == 0 || payload.is_empty() {
            return Err(corrupt(crate::damage::GROUPED_GROUP_EXTENTS_ARE_OUT_OF_ORDER));
        }
        let (pages, rows) = if kind >= PACKED_TYPE {
            (unpack(width, count, payload, scratch)?, &scratch[..])
        } else if kind & ARRAY != 0 {
            if payload.len() as u64 != u64::from(count) * if width <= 32 { 2 } else { 4 } {
                return Err(corrupt(crate::damage::GROUPED_ARRAY_GROUP_HAS_THE_WRONG_SIZE));
            }
            let mut built = RowBuilder::new(width, scratch);
            for k in 0..count as usize {
                let (page, offset) = decode_array_entry(payload, k, width);
                built.add(page, offset)?;
            }
            (built.pages, &scratch[..])
        } else {
            let (mask, rows) = payload
                .split_at_checked(MASK_BYTES)
                .ok_or_else(|| corrupt(crate::damage::GROUPED_BITMAP_GROUP_IS_SHORTER_THAN_ITS_PAGE_MASK))?;
            let pages = mask_at(mask);
            if rows.len() != pages_count(&pages) as usize * width {
                return Err(corrupt(crate::damage::GROUPED_BITMAP_GROUP_DOES_NOT_MATCH_ITS_PAGE_MASK));
            }
            (pages, rows)
        };
        Ok(Self { sb, width, pages, rows, rank, count })
    }
}

fn mask_at(bytes: &[u8]) -> PageMask {
    core::array::from_fn(|w| u64_at(bytes, 8 * w))
}

/// Offsets of a fixed number of bits, then a bit for each posting that ends its page.
fn unpack(width: usize, count: u32, payload: &[u8], rows: &mut Vec<u8>) -> Result<PageMask, SiftError> {
    let bits = u32::from(payload[0]);
    let fits = payload.len() >= PACKED_HEAD && (1..=16).contains(&bits) && bits as usize <= 8 * width;
    if !fits || payload.len() != packed_bytes(count, bits) {
        return Err(corrupt(crate::damage::GROUPED_PACKED_GROUP_HAS_THE_WRONG_SIZE));
    }
    let mismatch = || corrupt(crate::damage::GROUPED_PACKED_GROUP_DOES_NOT_MATCH_ITS_PAGE_MASK);
    let pages = mask_at(&payload[1..PACKED_HEAD]);
    let offsets_len = (u64::from(count) * u64::from(bits)).div_ceil(8) as usize;
    let (offsets, ends) = payload[PACKED_HEAD..].split_at(offsets_len);
    rows.clear();
    rows.resize(pages_count(&pages) as usize * width, 0);
    let mut row = rows.chunks_exact_mut(width);
    let mut current = row.next().ok_or_else(mismatch)?;
    let (mut words, mut open) = ([0u64; SIFT_OFFMASK_WORDS], true);
    for k in 0..count as usize {
        if !open {
            current = row.next().ok_or_else(|| corrupt("GROUPED packed group has more postings than pages"))?;
            (words, open) = ([0; SIFT_OFFMASK_WORDS], true);
        }
        let at = k as u64 * u64::from(bits);
        let offset = (ld_upto8(&offsets[(at / 8) as usize..]) >> (at % 8)) as usize & ((1 << bits) - 1);
        if offset >= 8 * width {
            return Err(mismatch());
        }
        words[offset / 64] |= 1 << (offset % 64);
        if ends[k / 8] >> (k % 8) & 1 != 0 || k + 1 == count as usize {
            store_row(current, &words);
            open = false;
        }
    }
    if row.next().is_some() { Err(mismatch()) } else { Ok(pages) }
}

fn store_row(row: &mut [u8], words: &[u64; SIFT_OFFMASK_WORDS]) {
    if row.len() <= 8 {
        return stn(row, row.len(), words[0]);
    }
    row.chunks_exact_mut(8).zip(words).for_each(|(out, word)| out.copy_from_slice(&word.to_le_bytes()));
}
