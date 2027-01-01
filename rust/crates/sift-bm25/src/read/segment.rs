use core::fmt;
use core::ops::Deref;
use std::sync::Arc;

use sift_host::SiftError;
use sift_host::pg_consts_shared::SIFT_PT_DATA;
use sift_page::{ByteSource, PageId, PageSource, StreamReader};

use super::docs::{BlockRows, CachedSb, DocBuffers, DocCache, SbDocs};
use super::meta::SegmentMeta;
use super::postings::{Postings, TermInfo};
use super::terms::{self, DictPages, Terms, term_info};
use crate::dict::driver::DictReaderState;
use crate::segment::header::SegmentHeader;

/// One reader of a segment. What it shares with other readers is in `M`.
pub struct Segment<S: PageSource, M> {
    source: S,
    stream: StreamReader<S>,
    meta: M,
    docs: Option<DocBuffers>,
    doc_cache: Option<Arc<DocCache>>,
    dict: Option<DictReaderState>,
}

impl<S: PageSource, M: Deref<Target = SegmentMeta>> fmt::Debug for Segment<S, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Segment").field("generation", &self.meta.header.generation).finish_non_exhaustive()
    }
}

pub(super) fn stream_of<S: PageSource>(source: S, header: &SegmentHeader) -> Result<StreamReader<S>, SiftError> {
    StreamReader::open(source, header.extents.clone(), PageId::new(SIFT_PT_DATA, header.generation))
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>> Segment<S, M> {
    pub fn new(source: S, meta: M) -> Result<Self, SiftError> {
        let stream = stream_of(source.clone(), &meta.header)?;
        Ok(Self { source, stream, meta, docs: None, doc_cache: None, dict: None })
    }

    /// Attaches a shared, memory-bounded document-length cache owned by the open index or segment.
    pub fn with_doc_cache(mut self, cache: Arc<DocCache>) -> Self {
        self.doc_cache = Some(cache);
        self
    }

    /// Cached decoded document lengths for exact superblock `sb`, when a `DocCache` is attached.
    pub(super) fn cached_sb(&mut self, sb: u32) -> Result<Option<Arc<CachedSb>>, SiftError> {
        let Some(cache) = self.doc_cache.clone() else {
            return Ok(None);
        };
        if let Some(hit) = cache.get(sb) {
            return Ok(Some(hit));
        }
        let Some(docs) = self.docs_from(sb)?.filter(|d| d.sb == sb) else {
            return Ok(None);
        };
        let ndocs = docs.ndocs;
        let (built, bytes) = self.docs.get_or_insert_default().build_cached(&self.meta, ndocs)?;
        Ok(Some(cache.insert(sb, built, bytes)))
    }

    pub(super) fn cached_field<'a>(
        &mut self,
        cached: &'a CachedSb,
        sb: u32,
        field: usize,
        block: usize,
        pages: u16,
    ) -> Result<BlockRows<'a>, SiftError> {
        if let Some(rows) = cached.block_field_lengths(field, block, pages) {
            return Ok(rows);
        }
        let docs = self
            .docs_from(sb)?
            .filter(|d| d.sb == sb)
            .ok_or_else(|| SiftError::corrupt_data("A posting lies in a superblock without docs."))?;
        let ndocs = docs.ndocs;
        let buffers = self.docs.get_or_insert_default();
        cached.store_field(field, buffers.load_field_vec(&self.meta, &mut self.stream, field, ndocs)?);
        cached
            .block_field_lengths(field, block, pages)
            .ok_or_else(|| SiftError::invariant(format!("the segment has no field {field}")))
    }

    pub fn meta(&self) -> &SegmentMeta {
        &self.meta
    }

    /// The documents of the first superblock at or after `sb`.
    pub fn docs_from(&mut self, sb: u32) -> Result<Option<SbDocs<'_, StreamReader<S>>>, SiftError> {
        let found = SbDocs::load(&self.meta, &mut self.stream, self.docs.get_or_insert_default(), sb);
        found.map_err(|e| self.source.refuse(None, PageId::new(SIFT_PT_DATA, self.meta.header.generation), e))
    }

    /// What the dictionary knows of a term, when the segment has it.
    pub fn term(&mut self, term: &[u8]) -> Result<Option<TermInfo>, SiftError> {
        let (dict, mut pages) = self.dictionary()?;
        let entry = dict.lookup(&mut pages, term)?;
        Ok(entry.map(|entry| term_info(&entry, &dict.blk_buf)))
    }

    pub fn terms(&mut self) -> Result<Terms<'_, S>, SiftError> {
        let (dict, pages) = self.dictionary()?;
        Terms::new(dict, pages, None)
    }

    pub(super) fn terms_from(&mut self, first: &[u8]) -> Result<Terms<'_, S>, SiftError> {
        let (dict, pages) = self.dictionary()?;
        Terms::new(dict, pages, Some(first))
    }

    /// The bytes of the segment, read apart from it.
    pub(super) fn bytes(&self) -> Result<StreamReader<S>, SiftError> {
        stream_of(self.source.clone(), &self.meta.header)
    }

    fn dictionary(&mut self) -> Result<(&mut DictReaderState, DictPages<'_, S>), SiftError> {
        let mut pages = DictPages(&mut self.stream);
        let dict = match self.dict.take() {
            Some(dict) => dict,
            None => terms::open(&mut pages, &self.meta.header, self.meta.format)?,
        };
        Ok((self.dict.insert(dict), pages))
    }

    /// The documents of a term, read through this segment: terms read one after the other share its pinned pages.
    pub fn postings_here(&mut self, term: TermInfo) -> Result<Postings<&mut StreamReader<S>>, SiftError> {
        Postings::new(&mut self.stream, term)
    }

    /// The documents of a term, read apart from the segment, so that several terms can be open at once.
    pub fn postings(&self, term: TermInfo) -> Result<Postings<StreamReader<S>>, SiftError> {
        Postings::new(self.bytes()?, term)
    }

    /// Lets go of pinned pages. The segment stays usable.
    pub fn release(&mut self) {
        self.stream.release();
    }
}
