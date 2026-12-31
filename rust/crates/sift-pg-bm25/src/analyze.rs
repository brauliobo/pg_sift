use crate::analyze_api::TokensForC;
use crate::consts::{SIFT_STEM_NONE, SIFT_STEM_TS, SIFT_UNIQUE_TERM_BYTES};
use crate::dispatch::sift_bm25_host_check_encoding;
use crate::query_api::{max_doc_length, max_fold_bytes};
use crate::terms::{SiftTermFreq, TermBuffer};
use crate::{SiftAnalyzerConfig, c_array_bytes, write_c_array};
use sift_bm25::analyze::{
    Analyzer, AnalyzerConfig, DocBagScratch, SIFT_ANALYZER_VERSION, Stemmer, Token, check_folded, field_term_index,
};
use sift_bm25::varint::term_hash;
use sift_bm25::{SIFT_MAX_DL, SIFT_PREFIX_SEP};
use sift_host::SiftError;

#[cfg(feature = "host-pg")]
pub use crate::index_access::ts::Lexemes;

const SIFT_STEM_EN: u8 = 1;
const KEEP_BYTES: usize = 1024 * 1024;

/// The dictionaries of a text search configuration, which only PostgreSQL has.
#[cfg(not(feature = "host-pg"))]
#[derive(Copy, Clone, Debug)]
pub enum Lexemes {}

#[cfg(not(feature = "host-pg"))]
impl Lexemes {
    const fn of(_config: &SiftAnalyzerConfig) -> Result<Option<Self>, SiftError> {
        Ok(None)
    }

    const fn begin(self) {
        match self {}
    }

    const fn stem(self, _word: &mut [u8], _length: usize) -> Result<i32, SiftError> {
        match self {}
    }
}

/// The options of a stemmer name, or `None` when it names a text search configuration.
pub(crate) fn builtin_stemmer(name: &[u8]) -> Option<u8> {
    Stemmer::builtin(name).map(|stemmer| stemmer.code())
}

impl SiftAnalyzerConfig {
    pub fn new(case_fold: bool, accent_fold: bool) -> Self {
        let mut config = Self {
            case_fold,
            accent_fold,
            stemmer: SIFT_STEM_NONE,
            prefix_len: 0,
            nfields: 0,
            field_names: [0; _],
            tsconfig: [0; _],
            keyword: false,
            hash: 0,
        };
        config.refresh_hash();
        config
    }

    pub fn set_keyword(&mut self, keyword: bool) {
        self.keyword = keyword;
        self.refresh_hash();
    }

    pub fn set_accent_fold(&mut self, accent_fold: bool) {
        self.accent_fold = accent_fold;
        self.refresh_hash();
    }

    pub fn set_stemmer(&mut self, name: &[u8]) {
        let builtin = builtin_stemmer(name);
        self.stemmer = builtin.unwrap_or(SIFT_STEM_TS);
        write_c_array(&mut self.tsconfig, if builtin.is_some() { &[] } else { name });
        self.refresh_hash();
    }

    pub fn set_prefix_len(&mut self, length: u8) {
        self.prefix_len = length;
        self.refresh_hash();
    }

    /// Sets the names of the sections, separated by commas.
    pub fn set_fields(&mut self, names: &[u8], limit: usize) -> Result<(), SiftError> {
        write_c_array(&mut self.field_names, names);
        let stored = c_array_bytes(&self.field_names);
        let count = if stored.is_empty() { 0 } else { stored.split(|&b| b == b',').count() };
        if count > limit || (count > 0 && stored.split(|&b| b == b',').any(<[u8]>::is_empty)) {
            let names = String::from_utf8_lossy(stored);
            return Err(SiftError::limit(
                format!("sift fields \"{names}\" name an empty section or more than {limit} sections"),
                format!("Recreate the index with at most {limit} field names and no empty one."),
            ));
        }
        self.nfields = count as u8;
        self.refresh_hash();
        Ok(())
    }

    pub fn clear_fields(&mut self) {
        self.field_names.fill(0);
        self.nfields = 0;
        self.refresh_hash();
    }

    /// Tells if both make the same words of a text.
    pub fn agrees(&self, other: &Self) -> bool {
        self.case_fold == other.case_fold
            && self.accent_fold == other.accent_fold
            && self.stemmer == other.stemmer
            && c_array_bytes(&self.tsconfig) == c_array_bytes(&other.tsconfig)
            && self.keyword == other.keyword
            && c_array_bytes(&self.field_names) == c_array_bytes(&other.field_names)
    }

    pub fn text_search_config(&self) -> Option<&[u8]> {
        (self.stemmer == SIFT_STEM_TS).then(|| c_array_bytes(&self.tsconfig))
    }

    /// The name that [`Self::set_stemmer`] takes.
    pub fn stemmer_name(&self) -> &[u8] {
        if self.stemmer == SIFT_STEM_EN { b"en" } else { c_array_bytes(&self.tsconfig) }
    }

    fn refresh_hash(&mut self) {
        let flags = [SIFT_ANALYZER_VERSION, self.case_fold.into(), self.accent_fold.into(), self.stemmer];
        let mut key = Vec::with_capacity(16 + self.tsconfig.len());
        key.extend_from_slice(&flags);
        if let Some(name) = self.text_search_config() {
            key.extend_from_slice(name);
            key.push(0);
        }
        if self.prefix_len != 0 {
            key.extend_from_slice(&[2, self.prefix_len]);
        }
        if self.nfields != 0 {
            key.extend_from_slice(&[3, self.nfields]);
        }
        if self.keyword {
            key.push(4);
        }
        self.hash = term_hash(&key);
    }

    fn to_analyzer(self) -> AnalyzerConfig {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let stemmer = match self.stemmer {
            SIFT_STEM_EN => Stemmer::En,
            SIFT_STEM_TS => Stemmer::Ts(text(c_array_bytes(&self.tsconfig))),
            _ => Stemmer::None,
        };
        let names = text(c_array_bytes(&self.field_names));
        let mut config = AnalyzerConfig {
            case_fold: self.case_fold,
            accent_fold: self.accent_fold,
            stemmer,
            prefix_len: self.prefix_len,
            fields: if names.is_empty() { Vec::new() } else { names.split(',').map(str::to_owned).collect() },
            keyword: self.keyword,
            hash: self.hash,
        };
        config.refresh_hash();
        config
    }
}

impl Default for SiftAnalyzerConfig {
    fn default() -> Self {
        Self::new(true, true)
    }
}

/// Makes words and terms of texts. The buffers stay from one text to the next.
#[derive(Debug)]
pub struct RsAnalyzer {
    pub(crate) inner: Analyzer,
    pub(crate) config: SiftAnalyzerConfig,
    pub(crate) prefix_bytes: Vec<u8>,
    pub(crate) document: DocBagScratch,
    pub(crate) terms: TermBuffer,
    pub(crate) key_term: [u8; SIFT_UNIQUE_TERM_BYTES],
    pub(crate) budget: Option<usize>,
    pub(crate) tokens_for_c: TokensForC,
    lexemes: Option<Lexemes>,
}

/// A place in a text, whose next word [`RsAnalyzer::next_word`] reads.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct WordStream {
    pub at: usize,
    pub position: u32,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct Word {
    pub position: u32,
    pub start: usize,
    pub end: usize,
}

impl RsAnalyzer {
    pub fn new(config: SiftAnalyzerConfig, utf8: bool, lexemes: Option<Lexemes>) -> Self {
        Self {
            inner: Analyzer::with_encoding(config.to_analyzer(), utf8),
            config,
            prefix_bytes: Vec::new(),
            document: DocBagScratch::default(),
            terms: TermBuffer::default(),
            key_term: [0; _],
            budget: None,
            tokens_for_c: TokensForC::default(),
            lexemes,
        }
    }

    /// An analyzer for texts of this database.
    pub fn open(config: SiftAnalyzerConfig) -> Result<Self, SiftError> {
        Ok(Self::new(config, sift_bm25_host_check_encoding()?, Lexemes::of(&config)?))
    }

    pub fn set_positions(&mut self, on: bool) {
        self.inner.set_positions(on);
    }

    /// Limits the memory of the terms of one text.
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = Some(bytes);
    }

    /// Gives back what a long text needed.
    pub fn reset(&mut self) {
        if self.prefix_bytes.capacity() > KEEP_BYTES {
            self.prefix_bytes = Vec::new();
        }
        self.terms.shrink_if_over(KEEP_BYTES);
        self.tokens_for_c = TokensForC::default();
        self.document.shrink_if_over(KEEP_BYTES);
    }

    /// Prepares the cache of the dictionaries for one text.
    pub(crate) fn begin(&self) {
        if let Some(lexemes) = self.lexemes {
            lexemes.begin();
        }
    }

    /// Runs `scan` with the dictionaries, whose first error becomes the result.
    pub(crate) fn with_lexemes<R>(
        lexemes: Option<Lexemes>,
        scan: impl FnOnce(Option<&mut dyn FnMut(&mut [u8], usize) -> i32>) -> R,
    ) -> Result<R, SiftError> {
        let Some(lexemes) = lexemes else {
            return Ok(scan(None));
        };
        let mut failed = None;
        let mut stem = |word: &mut [u8], length: usize| match failed {
            Some(_) => length as i32,
            None => lexemes.stem(word, length).unwrap_or_else(|error| {
                failed = Some(error);
                0
            }),
        };
        let result = scan(Some(&mut stem));
        failed.map_or(Ok(result), Err)
    }

    pub(crate) const fn lexemes(&self) -> Option<Lexemes> {
        self.lexemes
    }

    fn folds_whole_text(&self) -> bool {
        self.config.keyword && (self.config.case_fold || self.config.accent_fold)
    }

    pub(crate) fn check_length(&self, length: usize) -> Result<(), SiftError> {
        if self.folds_whole_text() { check_folded(length, max_fold_bytes()) } else { Ok(()) }
    }

    pub fn fold(&self, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        check_folded(text.len(), max_fold_bytes())?;
        Ok(self.inner.analyze_fold(text))
    }

    pub fn tokens(&self, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        self.check_length(text.len())?;
        if self.lexemes.is_none() {
            return Ok(self.inner.analyze_tokens(text));
        }
        self.begin();
        let (mut tokens, mut stream, mut term) = (Vec::new(), WordStream::default(), Vec::with_capacity(64));
        while let Some(word) = self.next_word(text, &mut stream, &mut term)? {
            tokens.push(Token { term: term.clone(), pos: word.position, start: word.start, end: word.end });
        }
        Ok(tokens)
    }

    /// Reads the next word of `text` into `term`.
    pub(crate) fn next_word(
        &self,
        text: &[u8],
        stream: &mut WordStream,
        term: &mut Vec<u8>,
    ) -> Result<Option<Word>, SiftError> {
        let (before, mut gap) = (stream.at, 0);
        let start = Self::with_lexemes(self.lexemes, |mut stem| {
            self.inner.scan_token_with_ts(text, &mut stream.at, term, &mut gap, stem.as_mut())
        })?;
        let Some(start) = start else {
            return Ok(None);
        };
        gap = gap.wrapping_add(self.inner.section_gap_bytes(&text[before..start]));
        let position = stream.position.wrapping_add(gap);
        stream.position = position.wrapping_add(1);
        Ok(Some(Word { position, start, end: stream.at }))
    }
}

/// Counts the words of each section in `lengths`.
pub fn field_lengths(terms: &[SiftTermFreq<'_>], lengths: &mut [u16]) {
    if lengths.is_empty() {
        return;
    }
    let limit = max_doc_length().min(u32::from(SIFT_MAX_DL));
    lengths.fill(0);
    for term in terms {
        if let &[field, first, ..] = term.term()
            && first != SIFT_PREFIX_SEP
            && let Some(field) = field_term_index(field, lengths.len())
        {
            lengths[field] = (u32::from(lengths[field]) + u32::from(term.tf)).min(limit) as u16;
        }
    }
}
