use std::collections::HashMap;
use std::mem::size_of;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, DocBagScratch};
use sift_bm25::segment::batch::{DocBatch, Positions, PostingBatch};
use sift_bm25::write::{SegmentSpec, SegmentWriter};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF};
use sift_host::SiftError;

use crate::merge::{Work, Written};
use crate::store::{NewPages, NewRows};

const DOC_BATCH: usize = 1024;
const MAX_DOC_TERMS: usize = 1 << 24;

#[derive(Copy, Clone, Debug)]
struct Posting {
    ord: u32,
    poff: u32,
    plen: u32,
    tf: u8,
}

#[derive(Debug)]
struct Term {
    bytes: Vec<u8>,
    sorted: bool,
    has_pos: bool,
    postings: Vec<Posting>,
}

/// In-memory inverted buffer for pending inserts/updates/deletes before flushing into an immutable segment.
#[derive(Debug, Default)]
pub struct Pending {
    analyzer: Option<Analyzer>,
    scratch: DocBagScratch,
    positions: bool,
    keys: Vec<u64>,
    dl: Vec<u16>,
    dead: Vec<bool>,
    dead_count: usize,
    docs_sorted: bool,
    doc_map: HashMap<u64, u32>,
    term_map: HashMap<Vec<u8>, usize>,
    terms: Vec<Term>,
    pos: Vec<u8>,
    npost: u64,
}

impl Pending {
    pub fn new() -> Self {
        Self { docs_sorted: true, ..Self::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.len() == self.dead_count
    }

    pub const fn postings(&self) -> u64 {
        self.npost
    }

    pub fn bytes(&self) -> u64 {
        let postings = self.npost * size_of::<Posting>() as u64;
        let docs = self.keys.capacity() as u64 * (size_of::<u64>() + size_of::<u16>() + 1) as u64;
        let maps = (self.doc_map.capacity() * size_of::<(u64, u32)>()
            + self.term_map.capacity() * size_of::<(Vec<u8>, usize)>()) as u64;
        let terms = self.terms.len() as u64 * (size_of::<Term>() as u64 + 16);
        postings + self.pos.capacity() as u64 + docs + maps + terms
    }

    pub fn clear(&mut self) {
        self.keys = Vec::new();
        self.dl = Vec::new();
        self.dead = Vec::new();
        self.dead_count = 0;
        self.docs_sorted = true;
        self.doc_map = HashMap::new();
        self.term_map = HashMap::new();
        self.terms = Vec::new();
        self.pos = Vec::new();
        self.npost = 0;
        self.scratch.shrink_if_over(64 << 10);
    }

    pub fn remove(&mut self, key: u64) -> bool {
        let Some(ord) = self.doc_map.remove(&key) else {
            return false;
        };
        self.dead[ord as usize] = true;
        self.dead_count += 1;
        true
    }

    pub fn add(
        &mut self,
        key: u64,
        text: &[u8],
        positions: bool,
        make_analyzer: impl FnOnce() -> Result<AnalyzerConfig, SiftError>,
    ) -> Result<(), SiftError> {
        let analyzer = match &self.analyzer {
            Some(analyzer) => analyzer,
            None => {
                let mut analyzer = Analyzer::new(make_analyzer()?);
                analyzer.set_positions(positions);
                self.positions = positions;
                self.analyzer.insert(analyzer)
            }
        };
        analyzer.check_length(text)?;
        let dl = analyzer.analyze_doc_into_scratch::<fn(&mut [u8], usize) -> i32>(
            text,
            None,
            MAX_DOC_TERMS,
            SIFT_MAX_TERM_BYTES,
            u32::from(SIFT_MAX_TF),
            u64::from(SIFT_MAX_DL),
            &mut self.scratch,
        )?;
        let ord =
            u32::try_from(self.keys.len()).map_err(|_| SiftError::invalid("sift: too many buffered documents"))?;
        if ord > 0 && key <= self.keys[ord as usize - 1] {
            self.docs_sorted = false;
        }
        self.keys.push(key);
        self.dl.push(dl);
        self.dead.push(false);
        self.doc_map.insert(key, ord);

        let DocBagScratch { term_bytes, pos_bytes, out, .. } = &self.scratch;
        for word in out {
            let bytes = &term_bytes[word.term_off as usize..][..usize::from(word.term_len)];
            let idx = if let Some(&idx) = self.term_map.get(bytes) {
                idx
            } else {
                let idx = self.terms.len();
                let owned = bytes.to_vec();
                self.term_map.insert(owned.clone(), idx);
                self.terms.push(Term { bytes: owned, sorted: true, has_pos: false, postings: Vec::new() });
                idx
            };
            let term = &mut self.terms[idx];
            if let Some(last) = term.postings.last()
                && ord <= last.ord
            {
                term.sorted = false;
            }
            let (poff, plen) = if self.positions && word.pos_len > 0 {
                let poff = u32::try_from(self.pos.len())
                    .map_err(|_| SiftError::invalid("sift: buffered positions exceed 4 GiB"))?;
                let slice = &pos_bytes[word.pos_off as usize..][..word.pos_len as usize];
                self.pos.extend_from_slice(slice);
                term.has_pos = true;
                (poff, word.pos_len)
            } else {
                (0, 0)
            };
            let tf = word.tf.min(SIFT_MAX_TF);
            term.postings.push(Posting { ord, poff, plen, tf });
            self.npost += 1;
        }
        Ok(())
    }

    /// Writes the live buffered documents as one immutable segment and clears the buffer.
    pub fn write<W: NewRows>(
        &mut self,
        spec: SegmentSpec,
        rows: W,
        row_bytes: usize,
        blocks: u32,
        budget: usize,
    ) -> Result<Option<Written>, SiftError> {
        if self.is_empty() {
            self.clear();
            return Ok(None);
        }
        let mut order: Vec<u32> = (0..self.keys.len() as u32).filter(|&i| !self.dead[i as usize]).collect();
        if !self.docs_sorted {
            order.sort_unstable_by_key(|&ord| self.keys[ord as usize]);
        }
        let mut rank = vec![u32::MAX; self.keys.len()];
        for (i, &ord) in order.iter().enumerate() {
            rank[ord as usize] = i as u32;
        }

        let work = Work { budget };
        let pages = NewPages::new(rows, row_bytes, blocks)?;
        let first = pages.first();
        let mut writer = SegmentWriter::new(pages, spec, &work)?;

        let mut keys = Vec::with_capacity(DOC_BATCH);
        let mut dls = Vec::with_capacity(DOC_BATCH);
        for chunk in order.chunks(DOC_BATCH) {
            keys.clear();
            dls.clear();
            for &ord in chunk {
                keys.push(self.keys[ord as usize]);
                dls.push(self.dl[ord as usize]);
            }
            writer.add_docs(&DocBatch { keys: &keys, lengths: &dls, field_lengths: &[] })?;
        }

        let mut live_terms: Vec<usize> = self
            .terms
            .iter()
            .enumerate()
            .filter_map(|(i, term)| term.postings.iter().any(|p| !self.dead[p.ord as usize]).then_some(i))
            .collect();
        live_terms.sort_unstable_by(|&a, &b| self.terms[a].bytes.cmp(&self.terms[b].bytes));

        let mut tfs = Vec::with_capacity(DOC_BATCH);
        let mut plens = Vec::with_capacity(DOC_BATCH);
        let mut pbuf = Vec::new();
        for idx in live_terms {
            let term = &mut self.terms[idx];
            if !term.sorted || !self.docs_sorted {
                term.postings.sort_unstable_by_key(|p| rank[p.ord as usize]);
            }
            let df = term.postings.iter().filter(|p| !self.dead[p.ord as usize]).count() as u64;
            writer.begin_term(&term.bytes, df)?;
            keys.clear();
            tfs.clear();
            dls.clear();
            plens.clear();
            pbuf.clear();
            for p in &term.postings {
                let ord = p.ord as usize;
                if self.dead[ord] {
                    continue;
                }
                keys.push(self.keys[ord]);
                tfs.push(p.tf);
                dls.push(self.dl[ord]);
                if term.has_pos {
                    let start = p.poff as usize;
                    pbuf.extend_from_slice(&self.pos[start..start + p.plen as usize]);
                    plens.push(p.plen);
                }
                if keys.len() == DOC_BATCH {
                    let positions = term.has_pos.then_some(Positions { records: &pbuf, lengths: &plens });
                    writer.add_postings(&PostingBatch { keys: &keys, tf: &tfs, lengths: &dls, positions })?;
                    keys.clear();
                    tfs.clear();
                    dls.clear();
                    plens.clear();
                    pbuf.clear();
                }
            }
            if !keys.is_empty() {
                let positions = term.has_pos.then_some(Positions { records: &pbuf, lengths: &plens });
                writer.add_postings(&PostingBatch { keys: &keys, tf: &tfs, lengths: &dls, positions })?;
            }
            writer.end_term()?;
            term.postings = Vec::new();
        }
        let (entry, pages) = writer.finish()?;
        let blocks = pages.finish()?;
        self.clear();
        Ok(Some(Written { entry: CSiftSegEntry { reserved: first, ..entry }, blocks }))
    }
}
