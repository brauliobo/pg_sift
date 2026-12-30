//! Pair-journal directory page (`SiftPairJrnlDirPage`): a lane page whose records are 56-byte journal page summaries.

use crate::tomb::{PAGE_PD_LOWER_OFF, PairJournalSummary, SIFT_PAGE_DATA_OFF, SIFT_WBUFPAGE_PJDIR};
use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

const DATA: usize = SIFT_PAGE_DATA_OFF;
const NEXT: usize = DATA;
const NRECS: usize = DATA + 4;
const FLAGS: usize = DATA + 6;
const MAGIC: usize = DATA + 8;
const VERSION: usize = DATA + 12;
const CRC: usize = DATA + 16;
const RESERVED2: usize = DATA + 20;
const ENTRY: usize = 56;
const V1: (u32, u16) = (0x504A_4431, 1);
const V2: (u32, u16) = (0x504A_4432, 2);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PjdirError {
    Damaged,
    BadChecksum,
}

/// A validated directory page: `nrecs` entries lie inside the page and match the checksum.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Pjdir {
    pub v2: bool,
    pub next: u32,
    pub nrecs: u16,
}

const fn header_bytes(v2: bool) -> usize {
    if v2 { 24 } else { 16 }
}

const fn capacity(v2: bool) -> usize {
    (SIFT_PAGE_PAYLOAD - header_bytes(v2)) / ENTRY
}

const fn entry_at(v2: bool, i: usize) -> usize {
    DATA + header_bytes(v2) + i * ENTRY
}

fn crc(page: &PageBytes, nrecs: u16) -> u32 {
    sift_simd::agg::crc32c(&page[entry_at(true, 0)..entry_at(true, usize::from(nrecs))])
}

fn seal(page: &mut PageBytes, v2: bool, nrecs: u16) {
    if v2 {
        let sum = crc(page, nrecs);
        put_u32_at(page, CRC, sum);
        put_u32_at(page, RESERVED2, 0);
    }
}

impl Pjdir {
    pub fn is_dir(page: &PageBytes) -> bool {
        u16_at(page, FLAGS) & SIFT_WBUFPAGE_PJDIR != 0
    }

    pub fn read(page: &PageBytes) -> Result<Self, PjdirError> {
        let v2 = match (u32_at(page, MAGIC), u16_at(page, VERSION)) {
            V2 => true,
            V1 => false,
            _ => return Err(PjdirError::Damaged),
        };
        let nrecs = u16_at(page, NRECS);
        let count = usize::from(nrecs);
        if !Self::is_dir(page)
            || count > capacity(v2)
            || usize::from(u16_at(page, PAGE_PD_LOWER_OFF)) < entry_at(v2, count)
        {
            return Err(PjdirError::Damaged);
        }
        if v2 && (u32_at(page, RESERVED2) != 0 || u32_at(page, CRC) != crc(page, nrecs)) {
            return Err(PjdirError::BadChecksum);
        }
        Ok(Self { v2, next: u32_at(page, NEXT), nrecs })
    }

    /// Makes `page` the directory page that holds `first`.
    pub fn create(page: &mut PageBytes, v2: bool, first: &PairJournalSummary) {
        page[DATA..entry_at(v2, 0)].fill(0);
        let (magic, version) = if v2 { V2 } else { V1 };
        put_u32_at(page, NEXT, INVALID_BLOCK_NUMBER);
        put_u16_at(page, FLAGS, SIFT_WBUFPAGE_PJDIR);
        put_u32_at(page, MAGIC, magic);
        put_u16_at(page, VERSION, version);
        let mut dir = Self { v2, next: INVALID_BLOCK_NUMBER, nrecs: 0 };
        dir.push(page, first);
    }

    pub const fn is_full(&self) -> bool {
        self.nrecs as usize >= capacity(self.v2)
    }

    pub fn entries<'a>(&self, page: &'a PageBytes) -> impl Iterator<Item = PairJournalSummary> + 'a {
        let v2 = self.v2;
        page[entry_at(v2, 0)..entry_at(v2, usize::from(self.nrecs))].chunks_exact(ENTRY).map(decode)
    }

    /// Appends one entry to a page that is not full.
    pub fn push(&mut self, page: &mut PageBytes, sum: &PairJournalSummary) {
        let at = entry_at(self.v2, usize::from(self.nrecs));
        encode(sum, &mut page[at..at + ENTRY]);
        self.nrecs += 1;
        put_u16_at(page, NRECS, self.nrecs);
        put_u16_at(page, PAGE_PD_LOWER_OFF, (at + ENTRY) as u16);
        seal(page, self.v2, self.nrecs);
    }

    pub fn remap<E>(&self, page: &mut PageBytes, mut remap: impl FnMut(u32) -> Result<u32, E>) -> Result<(), E> {
        let ents = entry_at(self.v2, 0)..entry_at(self.v2, usize::from(self.nrecs));
        for e in page[ents].chunks_exact_mut(ENTRY) {
            for off in [0, 4] {
                let blk = remap(u32_at(e, off))?;
                put_u32_at(e, off, blk);
            }
        }
        seal(page, self.v2, self.nrecs);
        Ok(())
    }
}

fn decode(e: &[u8]) -> PairJournalSummary {
    PairJournalSummary {
        block: u32_at(e, 0),
        next: u32_at(e, 4),
        min_xid: u32_at(e, 8),
        max_xid: u32_at(e, 12),
        nent: u16_at(e, 16),
        jcount: u16_at(e, 18),
        flags: u32_at(e, 20),
        tag_bits: core::array::from_fn(|i| u64_at(e, 24 + i * 8)),
    }
}

fn encode(s: &PairJournalSummary, e: &mut [u8]) {
    put_u32_at(e, 0, s.block);
    put_u32_at(e, 4, s.next);
    put_u32_at(e, 8, s.min_xid);
    put_u32_at(e, 12, s.max_xid);
    put_u16_at(e, 16, s.nent);
    put_u16_at(e, 18, s.jcount);
    put_u32_at(e, 20, s.flags);
    for (i, &w) in s.tag_bits.iter().enumerate() {
        put_u64_at(e, 24 + i * 8, w);
    }
}
