use sift_abi::bytes::put_u16_at;
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, PageBytes, PageSink};

const PAGE: usize = size_of::<PageBytes>();
const PAGE_SIZE_AT: usize = 18;

/// Takes the rows that hold new pages.
pub trait NewRows {
    fn insert(&mut self, row: i64, bytes: &[u8]) -> Result<(), SiftError>;
}

/// The pages of a new segment. They start at a row of their own, so no row holds pages of two segments.
#[derive(Debug)]
pub struct NewPages<W> {
    rows: W,
    row_bytes: usize,
    first: u32,
    next: u32,
    /// The unit that is being filled, and its bytes up to the last page written.
    unit: u32,
    filled: Vec<u8>,
}

impl<W: NewRows> NewPages<W> {
    /// `row_bytes` is a power of two. `blocks` is how many blocks the table has now.
    pub fn new(rows: W, row_bytes: usize, blocks: u32) -> Result<Self, SiftError> {
        let first = blocks.checked_next_multiple_of(pages_per_unit(row_bytes)).ok_or_else(full)?;
        Ok(Self { rows, row_bytes, first, next: first, unit: 0, filled: Vec::new() })
    }

    pub const fn first(&self) -> u32 {
        self.first
    }

    /// Writes the last row. Returns how many blocks the table has now.
    pub fn finish(mut self) -> Result<u32, SiftError> {
        self.end_unit()?;
        Ok(self.next)
    }

    fn end_unit(&mut self) -> Result<(), SiftError> {
        let rows_per_unit = i64::from(pages_per_unit(self.row_bytes)) * PAGE as i64 / self.row_bytes as i64;
        for (row, bytes) in (i64::from(self.unit) * rows_per_unit..).zip(self.filled.chunks(self.row_bytes)) {
            self.rows.insert(row, bytes)?;
        }
        self.filled.clear();
        Ok(())
    }
}

const fn pages_per_unit(row_bytes: usize) -> u32 {
    if row_bytes > PAGE { (row_bytes / PAGE) as u32 } else { 1 }
}

fn full() -> SiftError {
    SiftError::limit("sift: the table has no block numbers left", "Rebuild the table.")
}

impl<W: NewRows> PageSink for NewPages<W> {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, _min: u32) -> Result<Extent, SiftError> {
        let start = self.next;
        self.next = start.checked_add(want).ok_or_else(full)?;
        Ok(Extent { start, nblocks: want })
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.next -= unused.nblocks;
        Ok(())
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(Box::new([0; PAGE]))
    }

    /// Pages come in the order of their blocks.
    fn write(&mut self, block: BlockNo, mut page: Self::Page) -> Result<(), SiftError> {
        // these tables hold the size of a page without the version of its layout
        put_u16_at(&mut page[..], PAGE_SIZE_AT, PAGE as u16);
        let pages = pages_per_unit(self.row_bytes);
        let (unit, at) = (block.as_u32() / pages, (block.as_u32() % pages) as usize * PAGE);
        if unit != self.unit {
            self.end_unit()?;
            self.unit = unit;
        }
        if at < self.filled.len() {
            return Err(SiftError::invariant(format!("sift: block {} written out of order", block.as_u32())));
        }
        self.filled.resize(at, 0);
        self.filled.extend_from_slice(&page[..]);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}
