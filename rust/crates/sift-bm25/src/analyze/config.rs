//! Analyzer configuration, stemmer selection, field validation, and configuration hash
//! (`src/bm25/analyze/config.c`).

use sift_host::SiftError;

use crate::analyze::tables::SIFT_FOLD_MAX_EXPAND;
use crate::analyze::{SIFT_ANALYZER_VERSION, SIFT_FIELDS_BYTES};
use crate::varint::term_hash;

/// Stemmer selection matching `enum SiftStemmer`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Stemmer {
    #[default]
    None,
    En,
    Ts(String),
}

impl Stemmer {
    /// The stemmer this crate has under a name. `None` when it has none.
    pub fn builtin(name: &[u8]) -> Option<Self> {
        let is = |known: &str| name.eq_ignore_ascii_case(known.as_bytes());
        if name.is_empty() || is("none") {
            return Some(Self::None);
        }
        ["en", "english", "english_stem"].into_iter().any(is).then_some(Self::En)
    }

    pub const fn code(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::En => 1,
            Self::Ts(_) => 2,
        }
    }
}

/// Analyzer configuration matching `SiftAnalyzerConfig` in `src/bm25/query/query.h`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnalyzerConfig {
    pub case_fold: bool,
    pub accent_fold: bool,
    pub stemmer: Stemmer,
    pub prefix_len: u8,
    pub fields: Vec<String>,
    pub keyword: bool,
    pub hash: u32,
}

impl Default for AnalyzerConfig {
    fn default() -> Self {
        Self::new(true, true, Stemmer::None)
    }
}

impl AnalyzerConfig {
    pub fn new(case_fold: bool, accent_fold: bool, stemmer: Stemmer) -> Self {
        let mut cfg =
            Self { case_fold, accent_fold, stemmer, prefix_len: 0, fields: Vec::new(), keyword: false, hash: 0 };
        cfg.refresh_hash();
        cfg
    }

    /// Recomputes `self.hash` using the exact byte layout of `config_hash` in `config.c`.
    pub fn refresh_hash(&mut self) {
        let mut key = Vec::with_capacity(16 + 128);
        key.push(SIFT_ANALYZER_VERSION);
        key.push(u8::from(self.case_fold));
        key.push(u8::from(self.accent_fold));
        key.push(self.stemmer.code());
        if let Stemmer::Ts(ref ts) = self.stemmer {
            key.extend_from_slice(ts.as_bytes());
            key.push(0);
        }
        if self.prefix_len > 0 {
            key.push(2);
            key.push(self.prefix_len);
        }
        if !self.fields.is_empty() {
            key.push(3);
            key.push(self.fields.len() as u8);
        }
        if self.keyword {
            key.push(4);
        }
        self.hash = term_hash(&key);
    }

    /// Resolves a field name (case-insensitive) to its 1-based index, or `None`.
    pub(crate) fn field_index(&self, name: &str) -> Option<u8> {
        self.fields.iter().position(|f| f.eq_ignore_ascii_case(name)).map(|i| (i + 1) as u8)
    }

    #[inline]
    pub(crate) fn nfields(&self) -> usize {
        self.fields.len()
    }
}

/// The most bytes a word or a keyword is folded from.
pub const MAX_FOLDED: usize = (i32::MAX as usize - 1) / SIFT_FOLD_MAX_EXPAND;

pub fn check_folded(len: usize, max: usize) -> Result<(), SiftError> {
    if len <= max {
        return Ok(());
    }
    Err(SiftError::limit(
        format!("sift: a text of {len} bytes is longer than the {max} bytes a word or a keyword can be folded from"),
        "Store the text in smaller values, or index it without case and accent folding.",
    ))
}

/// Validates comma-separated lowercase field names with a configurable field limit.
pub fn parse_and_validate_fields_max(names: &str, max_fields: usize) -> Result<Vec<String>, SiftError> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in names.split(',') {
        let bytes = part.as_bytes();
        if bytes.is_empty()
            || !(bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
            || !bytes.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(SiftError::invalid(format!("invalid sift field names \"{names}\"")));
        }
        if out.iter().any(|existing: &String| existing == part) {
            return Err(SiftError::invalid(format!("duplicate sift field \"{part}\"")));
        }
        out.push(part.to_owned());
    }
    if out.len() > max_fields || names.len() >= SIFT_FIELDS_BYTES {
        return Err(SiftError::limit(
            format!("a sift index has at most {max_fields} fields of at most {} bytes of names", SIFT_FIELDS_BYTES - 1),
            "Index fewer sections, or give them shorter names; sift.field_query weighs the ones that remain.",
        ));
    }
    Ok(out)
}
