use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;
use sift_page::PageSink;

use super::output::{Output, RunOutput, SegmentOutput};
use super::runs::{Run, RunInfo};
use super::segment::{SegmentSpec, SegmentWriter, largest_part};
use super::workspace::Workspace;
use crate::inv_buf::InvTermInput;
use crate::inv_driver::{InvDriver, InvHost, POOL_MAX_BLOCKS};
use crate::seg_abi_consts::SIFT_SEGFMT_F21;
use crate::seg_read_plan::sift_rs_seg_postings;
use crate::segment::attributes::AttributeLayout;
use crate::segment::batch::{AttributeBatch, DocBatch};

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
    attributes: AttributeLayout,
}

impl InvertedBuffer {
    pub fn new(spec: &SegmentSpec, budget: usize) -> Result<Self, SiftError> {
        let large = spec.format >= SIFT_SEGFMT_F21;
        let largest = largest_part(large);
        let postings = sift_rs_seg_postings(budget.min(BUDGET_MAX), 0);
        let mut driver = InvDriver::new(budget, spec.positions, postings, largest, POOL_MAX_BLOCKS);
        driver.set_f21(large, postings, largest);
        driver.set_fields(spec.fields as i32)?;
        Ok(Self { driver, largest, attributes: AttributeLayout::default() })
    }

    /// Lets the documents of an empty buffer bring the values of their stored columns.
    pub fn with_attributes(mut self, layout: AttributeLayout) -> Result<Self, SiftError> {
        self.driver.set_attrs(layout.columns() as u16)?;
        self.attributes = layout;
        Ok(self)
    }

    pub const fn is_empty(&self) -> bool {
        self.driver.ndocs == 0
    }

    /// Adds a document of `length` words. An empty buffer takes a document of any size.
    pub fn add(&mut self, key: u64, terms: &mut [InvTermInput<'_>], length: u32) -> Result<Added, SiftError> {
        self.add_with_attributes(key, terms, length, &[], 0)
    }

    /// Adds a document with a value for each stored column. A bit in `nulls` says that there is none.
    pub fn add_with_attributes(
        &mut self,
        key: u64,
        terms: &mut [InvTermInput<'_>],
        length: u32,
        values: &[i64],
        nulls: u8,
    ) -> Result<Added, SiftError> {
        if values.len() != self.attributes.columns() {
            return Err(SiftError::invariant("sift: a document without a value for each stored column"));
        }
        if !self.is_empty() && (self.driver.is_full(POOL_MAX_BLOCKS, u32::MAX, self.largest) || !self.fits(terms)) {
            return Ok(Added::Full);
        }
        self.driver.resolve_only(terms);
        self.driver.add_attrs(
            &mut Unlimited,
            key,
            terms,
            length,
            values,
            nulls,
            POOL_MAX_BLOCKS,
            u32::MAX,
            self.largest,
        )?;
        Ok(Added::Yes)
    }

    /// Writes the documents as a segment and empties the buffer.
    pub fn write<K: PageSink, W: Workspace>(
        &mut self,
        sink: K,
        spec: SegmentSpec,
        work: &W,
    ) -> Result<(CSiftSegEntry, K), SiftError> {
        self.driver.write_to_segment(sink, spec, work)
    }

    /// Writes the documents as a run and empties the buffer.
    pub fn spill<W: Workspace>(&mut self, work: &W) -> Result<Run<W::Spool>, SiftError> {
        let fields = self.driver.nf as usize;
        let info = RunInfo { docs: u64::from(self.driver.ndocs), fields, attributes: self.attributes };
        let mut sorted = Sorted { out: RunOutput::new(work.run()?, info, work.budget()), work };
        self.driver.write_segment(&mut sorted)?;
        Ok(Run { info, bytes: sorted.out.finish()? })
    }

    fn fits(&self, terms: &[InvTermInput<'_>]) -> bool {
        let text = terms.iter().map(|t| t.term.len() + t.pos.map_or(0, <[u8]>::len)).sum();
        self.driver.fits(terms.len() as i32, text, POOL_MAX_BLOCKS)
    }
}

impl InvDriver {
    /// Writes a build buffer with its existing admission budget and term references.
    pub fn write_to_segment<K: PageSink, W: Workspace>(
        &mut self,
        sink: K,
        spec: SegmentSpec,
        work: &W,
    ) -> Result<(CSiftSegEntry, K), SiftError> {
        let mut writer = SegmentWriter::new(sink, spec, work)?;
        self.write_segment(&mut Sorted { out: SegmentOutput::new(&mut writer, work.budget()), work })?;
        writer.finish()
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
        attrs: Option<&[i64]>,
        nulls: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        let attributes = attrs.zip(nulls).map(|(values, nulls)| AttributeBatch { values, nulls });
        self.out.docs(&DocBatch { keys, lengths: dl, field_lengths: fdl.unwrap_or_default(), attributes })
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
