//! The records of a spill partition: a tag and bytes, one after the other in a file that is read in blocks.

use core::ops::Range;
use sift_host::SiftError;

/// What one read of the file asks for.
pub const SPILL_BLOCK_BYTES: usize = 8 * 1024;
const LONG: u32 = 127;
const HEADER_MAX: usize = 1 + 4 + 8;

/// What stands before the bytes of a record: whether it has a tag, its length, and the tag unless it is 0.
#[derive(Copy, Clone, Debug)]
pub struct RecordHeader {
    bytes: [u8; HEADER_MAX],
    len: u8,
}

impl RecordHeader {
    pub fn new(tag: u64, body: u32) -> Self {
        let mut header = Self { bytes: [0; HEADER_MAX], len: 0 };
        header.push([u8::from(tag != 0) | (body.min(LONG) as u8) << 1]);
        if body >= LONG {
            header.push(body.to_ne_bytes());
        }
        if tag != 0 {
            header.push(tag.to_ne_bytes());
        }
        header
    }

    fn push<const N: usize>(&mut self, bytes: [u8; N]) {
        let at = usize::from(self.len);
        self.bytes[at..at + N].copy_from_slice(&bytes);
        self.len += N as u8;
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// The tag and the place of the first record of `bytes`, or how many bytes must be there to say more.
fn first_record(bytes: &[u8]) -> Result<(u64, Range<usize>), usize> {
    let (&first, rest) = bytes.split_first().ok_or(1usize)?;
    let (short, tagged) = (u32::from(first >> 1), first & 1 != 0);
    let (long, tag_at) = if short == LONG { (rest.first_chunk().ok_or(5usize)?, 5) } else { (&[0; 4], 1) };
    let len = if short == LONG { u32::from_ne_bytes(*long) } else { short } as usize;
    let start = tag_at + if tagged { 8 } else { 0 };
    let end = start + len;
    if bytes.len() < end {
        return Err(end);
    }
    let tag = bytes[tag_at..start].first_chunk().map_or(0, |tag| u64::from_ne_bytes(*tag));
    Ok((tag, start..end))
}

/// Reads the records of a partition in blocks. The block grows to the longest record.
#[derive(Debug, Default)]
pub struct RecordReader {
    block: Vec<u8>,
    held: Range<usize>,
    last: usize,
    unread: u64,
}

impl RecordReader {
    /// Starts over, for a file of `bytes` bytes that is at its start.
    pub fn restart(&mut self, bytes: u64) {
        (self.held, self.last, self.unread) = (0..0, 0, bytes);
    }

    /// The next record. `read` fills its argument from the file.
    #[inline]
    pub fn next(
        &mut self,
        mut read: impl FnMut(&mut [u8]) -> Result<(), SiftError>,
    ) -> Result<Option<(u64, &[u8])>, SiftError> {
        if self.held.is_empty() && self.unread == 0 {
            return Ok(None);
        }
        let (tag, body) = loop {
            match first_record(&self.block[self.held.clone()]) {
                Ok(record) => break record,
                Err(need) => self.fill(need, &mut read)?,
            }
        };
        self.last = self.held.start;
        self.held.start += body.end;
        Ok(Some((tag, &self.block[self.last + body.start..self.last + body.end])))
    }

    /// Goes back before the record that `next` returned last.
    pub fn unread(&mut self) {
        self.held.start = self.last;
    }

    #[cold]
    fn fill(
        &mut self,
        need: usize,
        read: &mut impl FnMut(&mut [u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let held = self.held.len();
        let end = (need.max(SPILL_BLOCK_BYTES) as u64).min(held as u64 + self.unread) as usize;
        if end < need {
            return Err(SiftError::invariant("a spill partition ends inside a record"));
        }
        self.block.copy_within(self.held.clone(), 0);
        (self.held, self.last) = (0..held, 0);
        if let Some(more) = end.checked_sub(self.block.len()).filter(|&more| more > 0) {
            let full = |_| SiftError::oom("a spilled record does not fit the memory", "Free memory on the server.");
            self.block.try_reserve_exact(more).map_err(full)?;
            self.block.resize(end, 0);
        }
        read(&mut self.block[held..end])?;
        self.unread -= (end - held) as u64;
        self.held.end = end;
        Ok(())
    }
}
