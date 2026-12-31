use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;
use sift_page::PageSink;

use super::output::{Output, RunOutput, SegmentOutput};
use super::runs::{Run, RunInfo};
use super::segment::{SegmentSpec, SegmentWriter};
use super::workspace::Workspace;
use crate::inv_buf::InvTermInput;
use crate::inv_driver::{InvDriver, InvHost};
use crate::seg_abi_consts::SIFT_SEGFMT_F21;
use crate::seg_read_plan::sift_rs_seg_postings;
use crate::segment::batch::DocBatch;

const POOL_BLOCKS: u32 = 60_000;
const BUDGET_MAX: usize = 2 << 30;

/// Whether the buffer took a document.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Added {
    Yes,
    /// The buffer is full and did not take it. Write or spill the buffer and add the document again.
    Full,
}

/// Documents in memory, by term. They come in ascending order of their keys.
#[derive(Debug)]
pub struct InvertedBuffer {
    driver: InvDriver,
    largest: u64,
}

impl InvertedBuffer {
    pub fn new(spec: &SegmentSpec, budget: usize) -> Result<Self, SiftError> {
        let large = spec.format >= SIFT_SEGFMT_F21;
        let largest = if large { 256 << 30 } else { u64::from(u32::MAX) };
        let postings = sift_rs_seg_postings(budget.min(BUDGET_MAX), 0);
        let mut driver = InvDriver::new(budget, spec.positions, postings, largest, POOL_BLOCKS);
        driver.set_f21(large, postings, largest);
        driver.set_fields(spec.fields as i32)?;
        Ok(Self { driver, largest })
    }

    pub const fn is_empty(&self) -> bool {
        self.driver.ndocs == 0
    }

    pub fn memory(&self) -> usize {
        self.driver.allocated_bytes()
    }

    pub fn last_key(&self) -> Option<u64> {
        self.driver.docs[..self.driver.ndocs as usize].last().map(|doc| doc >> 16)
    }

    /// Adds a document of `length` words. An empty buffer takes a document of any size.
    pub fn add(&mut self, key: u64, terms: &mut [InvTermInput<'_>], length: u32) -> Result<Added, SiftError> {
        if !self.is_empty() && (self.is_full() || !self.fits(terms)) {
            return Ok(Added::Full);
        }
        self.driver.resolve_only(terms);
        self.driver.add_attrs(&mut Unlimited, key, terms, length, &[], 0, POOL_BLOCKS, u32::MAX, self.largest)?;
        Ok(Added::Yes)
    }

    /// Writes the documents as a segment and empties the buffer.
    pub fn write<K: PageSink, W: Workspace>(
        &mut self,
        sink: K,
        spec: SegmentSpec,
        work: &W,
    ) -> Result<(CSiftSegEntry, K), SiftError> {
        let mut writer = SegmentWriter::new(sink, spec, work)?;
        self.write_to(SegmentOutput::new(&mut writer, work.budget()), work)?;
        writer.finish()
    }

    /// Writes the documents as a run and empties the buffer.
    pub fn spill<W: Workspace>(&mut self, work: &W) -> Result<Run<W::Spool>, SiftError> {
        let info = RunInfo { docs: u64::from(self.driver.ndocs), fields: self.driver.nf as usize };
        let out = self.write_to(RunOutput::new(work.run()?, info.fields, work.budget()), work)?;
        Ok(Run { info, bytes: out.finish()? })
    }

    fn write_to<O: Output, W: Workspace>(&mut self, out: O, work: &W) -> Result<O, SiftError> {
        let mut sorted = Sorted { out, work };
        self.driver.write_segment(&mut sorted)?;
        Ok(sorted.out)
    }

    fn is_full(&self) -> bool {
        self.driver.is_full(POOL_BLOCKS, u32::MAX, self.largest)
    }

    fn fits(&self, terms: &[InvTermInput<'_>]) -> bool {
        let text = terms.iter().map(|t| t.term.len() + t.pos.map_or(0, <[u8]>::len)).sum();
        self.driver.fits(terms.len() as i32, text, POOL_BLOCKS)
    }
}

/// Lets the buffer grow as far as its own limits allow.
struct Unlimited;

impl InvHost for Unlimited {}

/// Takes the sorted documents and terms of the buffer.
struct Sorted<'a, O, W> {
    out: O,
    work: &'a W,
}

impl<O: Output, W: Workspace> InvHost for Sorted<'_, O, W> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        self.work.check()
    }

    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        dl: &[u16],
        fdl: Option<&[u16]>,
        _attrs: Option<&[i64]>,
        _nulls: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        self.out.docs(&DocBatch { keys, lengths: dl, field_lengths: fdl.unwrap_or_default() })
    }

    fn segw_begin_term(&mut self, term: &[u8], df: u32, haspos: bool) -> Result<(), SiftError> {
        self.out.begin_term(term, u64::from(df), haspos)
    }

    fn segw_put_postings(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: &[u8],
        plen: &[u32],
        haspos: bool,
    ) -> Result<(), SiftError> {
        let mut records = pos;
        for i in 0..keys.len() {
            let (record, rest) = records.split_at(if haspos { plen[i] as usize } else { 0 });
            self.out.posting(keys[i], tf[i], dl[i], record)?;
            records = rest;
        }
        Ok(())
    }

    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        self.out.end_term()
    }
}
