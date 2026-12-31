use crate::analyze::RsAnalyzer;
use crate::query_api::read_doc_analyze_limits;
use crate::terms::SiftTermFreq;
use sift_bm25::analyze::field_term_index;
use sift_bm25::varint::term_hash;
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF, SIFT_PREFIX_SEP};
use sift_host::SiftError;
use std::collections::HashMap;

/// The terms of one text, in the order of their hashes. They live until the analyzer reads the next one.
#[derive(Debug)]
pub struct DocTerms<'t> {
    pub terms: &'t mut [SiftTermFreq<'t>],
    pub length: u32,
}

/// The term that stands for the hash of the keys of a row.
pub(crate) fn unique_term(key: u64) -> [u8; crate::consts::SIFT_UNIQUE_TERM_BYTES] {
    let mut term = [0; _];
    term[1..].copy_from_slice(&key.to_be_bytes());
    term
}

fn is_prefix_term(term: &[u8], fields: usize) -> bool {
    match *term {
        [SIFT_PREFIX_SEP, ..] => true,
        [field, SIFT_PREFIX_SEP, ..] => field_term_index(field, fields).is_some(),
        _ => false,
    }
}

impl RsAnalyzer {
    /// The terms of `text`, and the one of the unique `key` of its row. Returns `None` when they need more
    /// memory than the budget.
    pub fn document(&mut self, text: &[u8], key: Option<u64>) -> Result<Option<DocTerms<'_>>, SiftError> {
        self.check_length(text.len())?;
        let budget = self.budget.unwrap_or(usize::MAX);
        if text.len() > budget {
            return Ok(None);
        }
        self.begin();
        let limits = read_doc_analyze_limits();
        let words = Self::with_lexemes(self.lexemes(), |mut stem| {
            self.inner.analyze_doc_into_scratch(
                text,
                stem.as_mut(),
                limits.doc_terms.max(1) as usize,
                (limits.term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES),
                limits.term_tf.min(u32::from(SIFT_MAX_TF)),
                u64::from(limits.doc_length.min(u32::from(SIFT_MAX_DL))),
                &mut self.document,
            )
        })??;
        let (scratch, count) = (&self.document, self.document.out.len() + usize::from(key.is_some()));
        if scratch.term_bytes.len() + scratch.pos_bytes.len() + count * size_of::<SiftTermFreq<'_>>() > budget {
            return Ok(None);
        }
        let terms = self.terms.start();
        terms.reserve(count);
        terms.extend(scratch.out.iter().map(|span| {
            let term = &scratch.term_bytes[span.term_off as usize..][..usize::from(span.term_len)];
            let positions = &scratch.pos_bytes[span.pos_off as usize..][..span.pos_len as usize];
            SiftTermFreq::new(term, span.hash, span.tf, positions)
        }));
        let mut length = u32::from(words);
        if let Some(key) = key {
            self.key_term = unique_term(key);
            let term = SiftTermFreq::new(&self.key_term, term_hash(&self.key_term), 1, &[]);
            let at = terms.partition_point(|other| (other.hash, other.term()) < (term.hash, term.term()));
            terms.insert(at, term);
            length = length.max(1);
        }
        Ok(Some(DocTerms { terms, length }))
    }

    /// Adds the prefixes of the words in `terms`, which it makes anew.
    pub fn expand_prefixes<'t>(
        &'t mut self,
        terms: &'t mut [SiftTermFreq<'t>],
    ) -> Result<&'t mut [SiftTermFreq<'t>], SiftError> {
        if self.config.prefix_len == 0 || terms.is_empty() {
            return Ok(terms);
        }
        let limits = read_doc_analyze_limits();
        let (max_terms, max_tf) = (limits.doc_terms.max(1) as usize, limits.term_tf.min(u32::from(SIFT_MAX_TF)));
        let fields = usize::from(self.config.nfields);
        let words = || terms.iter().filter(|term| !term.term().is_empty() && !is_prefix_term(term.term(), fields));
        let (mut seen, mut prefixes): (HashMap<Vec<u8>, usize>, Vec<(usize, u32)>) = Default::default();
        self.prefix_bytes.clear();
        for word in words() {
            self.inner.for_each_prefix(word.term(), |prefix| {
                if let Some(&at) = seen.get(prefix) {
                    prefixes[at].1 = prefixes[at].1.saturating_add(u32::from(word.tf));
                } else {
                    seen.insert(prefix.to_vec(), prefixes.len());
                    self.prefix_bytes.extend_from_slice(prefix);
                    prefixes.push((self.prefix_bytes.len(), u32::from(word.tf)));
                }
            });
        }
        let expanded = self.terms.start();
        expanded.extend(words());
        if expanded.len() + prefixes.len() > max_terms {
            return Err(SiftError::limit(
                format!("sift: document has more than {max_terms} distinct terms"),
                "Index smaller documents.",
            ));
        }
        let mut start = 0;
        expanded.extend(prefixes.iter().map(|&(end, tf)| {
            let prefix = &self.prefix_bytes[start..end];
            start = end;
            SiftTermFreq::new(prefix, term_hash(prefix), tf.min(max_tf) as u8, &[])
        }));
        Ok(expanded)
    }
}
