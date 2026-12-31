use sift_host::SiftError;
use sift_page::{ByteSink, PageSource};

use super::output::{Output, RunOutput};
use super::runs::{Run, RunInfo};
use super::workspace::Workspace;
use crate::read::{Liveness, SegmentMeta, SegmentSink, stream};
use crate::segment::batch::{DocBatch, PostingBatch};

impl<S: ByteSink> Run<S> {
    /// The documents of a stored segment that live, with their terms. `None` when no document lives. `fields` is how
    /// many the index has.
    pub fn from_segment<P: PageSource + Clone, W: Workspace<Spool = S>>(
        source: P,
        meta: &SegmentMeta,
        fields: usize,
        live: &mut impl Liveness,
        work: &W,
    ) -> Result<Option<Self>, SiftError> {
        let out = RunOutput::new(work.run()?, fields, work.budget());
        let mut copy = Copy { out, work, docs: 0, term: Vec::new(), documents: 0, announced: false };
        stream(source, meta, fields, live, work.budget() / 2, &mut copy)?;
        if copy.docs == 0 {
            return Ok(None);
        }
        Ok(Some(Self { info: RunInfo { docs: copy.docs, fields }, bytes: copy.out.finish()? }))
    }
}

/// Writes what is read of a segment into a run. Only the first postings of a term tell whether it has positions.
struct Copy<'w, S, W> {
    out: RunOutput<S>,
    work: &'w W,
    docs: u64,
    term: Vec<u8>,
    documents: u32,
    announced: bool,
}

impl<S: ByteSink, W: Workspace> SegmentSink for Copy<'_, S, W> {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        self.docs += docs.keys.len() as u64;
        self.out.docs(docs)?;
        self.work.check()
    }

    fn term(&mut self, term: &[u8], documents: u32) -> Result<(), SiftError> {
        self.term.clear();
        self.term.extend_from_slice(term);
        (self.documents, self.announced) = (documents, false);
        self.work.check()
    }

    fn postings(&mut self, postings: &PostingBatch<'_>) -> Result<(), SiftError> {
        if !self.announced {
            self.out.begin_term(&self.term, u64::from(self.documents), postings.positions.is_some())?;
            self.announced = true;
        }
        let mut records = postings.positions.map_or(&[][..], |positions| positions.records);
        for (i, (&key, &tf)) in postings.keys.iter().zip(postings.tf).enumerate() {
            let (record, rest) = records.split_at(postings.positions.map_or(0, |p| p.lengths[i] as usize));
            self.out.posting(key, tf, postings.lengths[i], record)?;
            records = rest;
        }
        self.work.check()
    }
}
