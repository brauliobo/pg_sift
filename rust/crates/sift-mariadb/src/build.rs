//! Texts into a segment.
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, DocBagScratch};
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::segment::attributes::AttributeLayout;
use sift_bm25::write::{Added, InvertedBuffer, Run, SegmentSpec, TemporaryFile, WriteLimits, merge_runs};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF};
use sift_host::SiftError;

use crate::documents::DocId;
use crate::files;
use crate::store::{Mapped, SegmentEntry, SegmentPages, Work};

/// The format of the segments: documents with their lengths, and a bit for each that lives.
const FORMAT: u8 = 1;
/// Fields whose lengths are stored. The format has none.
pub const FIELDS: usize = 0;
const MERGE_BUDGET: usize = 64 << 20;
const MAX_TERMS: usize = 1 << 24;
pub const WORK: Work = Work { budget: MERGE_BUDGET };

/// How an index reads texts and scores documents.
#[derive(Clone, Debug)]
pub struct Recipe {
    pub analyzer: AnalyzerConfig,
    pub docs_per_page: u32,
    pub positions: bool,
    pub k1: f32,
    pub b: f32,
}

impl Recipe {
    pub fn analyzer(&self) -> Analyzer {
        let mut analyzer = Analyzer::new(self.analyzer.clone());
        analyzer.set_positions(self.positions);
        analyzer
    }

    pub fn spec(&self, generation: u64) -> SegmentSpec {
        let Self { positions, k1, b, .. } = *self;
        SegmentSpec {
            superblock: sift_bm25::write::SuperblockSize::<{ sift_bm25::SIFT_SB_SHIFT }>,
            generation,
            format: FORMAT,
            positions,
            k1,
            b,
            fields: FIELDS,
            attributes: AttributeLayout::default(),
            limits: WriteLimits::for_format(FORMAT),
        }
    }

    /// The words the index makes of a text, in order.
    pub fn words(&self, text: &[u8]) -> Result<Vec<Vec<u8>>, SiftError> {
        let analyzer = self.analyzer();
        analyzer.check_length(text)?;
        let words = analyzer.analyze_tokens(text);
        Ok(words.into_iter().map(|word| word.term).collect())
    }
}

/// Documents on their way into a segment, ascending.
#[derive(Debug)]
pub struct Builder {
    analyzer: Analyzer,
    recipe: Recipe,
    spec: SegmentSpec,
    words: DocBagScratch,
    buffer: InvertedBuffer,
    runs: Vec<Run<TemporaryFile>>,
}

impl Builder {
    pub fn new(recipe: &Recipe, budget: usize) -> Result<Self, SiftError> {
        let spec = recipe.spec(0);
        Ok(Self {
            analyzer: recipe.analyzer(),
            recipe: recipe.clone(),
            spec,
            words: DocBagScratch::default(),
            buffer: InvertedBuffer::new(&spec, budget)?,
            runs: Vec::new(),
        })
    }

    pub fn add(&mut self, doc: DocId, text: &[u8]) -> Result<(), SiftError> {
        self.analyzer.check_length(text)?;
        let length = self.analyzer.analyze_doc_into_scratch::<fn(&mut [u8], usize) -> i32>(
            text,
            None,
            MAX_TERMS,
            SIFT_MAX_TERM_BYTES,
            u32::from(SIFT_MAX_TF),
            u64::from(SIFT_MAX_DL),
            &mut self.words,
        )?;
        let DocBagScratch { term_bytes, pos_bytes, out, .. } = &self.words;
        let mut terms: Vec<_> = out
            .iter()
            .map(|word| InvTermInput {
                term: &term_bytes[word.term_off as usize..][..usize::from(word.term_len)],
                hash: word.hash,
                tf: word.tf,
                pos: (word.pos_len > 0).then(|| &pos_bytes[word.pos_off as usize..][..word.pos_len as usize]),
                r#ref: 0,
            })
            .collect();
        let (doc, on_page) = (doc.cast_unsigned(), u64::from(self.recipe.docs_per_page));
        let key = (doc / on_page) << 16 | (doc % on_page + 1);
        if self.buffer.add(key, &mut terms, u32::from(length))? == Added::Full {
            self.runs.push(self.buffer.spill(&WORK)?);
            self.buffer.add(key, &mut terms, u32::from(length))?;
        }
        Ok(())
    }

    /// Writes the file, synced.
    pub fn write(self, generation: u64, slot: u32, path: &str) -> Result<SegmentEntry, SiftError> {
        let written = SegmentPages::in_file(path.to_owned(), slot).and_then(|pages| self.finish(generation, pages));
        written.map(|(entry, _)| entry).inspect_err(|_| files::remove(path))
    }

    pub fn into_memory(self, generation: u64, slot: u32) -> Result<Mapped, SiftError> {
        let (entry, pages) = self.finish(generation, SegmentPages::in_memory(slot))?;
        Mapped::of_memory(&pages, entry, slot)
    }

    fn finish(mut self, generation: u64, pages: SegmentPages) -> Result<(SegmentEntry, Vec<u8>), SiftError> {
        let spec = SegmentSpec { generation, ..self.spec };
        let (entry, pages) = if self.runs.is_empty() {
            self.buffer.write(pages, spec, &WORK)?
        } else {
            self.runs.push(self.buffer.spill(&WORK)?);
            drop(self.buffer);
            merge_runs(self.runs, pages, spec, &WORK)?
        };
        Ok((entry, pages.finish()?))
    }
}
