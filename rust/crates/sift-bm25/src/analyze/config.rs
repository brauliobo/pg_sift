//! Analyzer configuration, stemmer selection, field validation, and configuration hash
//! (`src/bm25/analyze/config.c`).

use sift_host::SiftError;

use crate::analyze::{SIFT_ANALYZER_VERSION, SIFT_FIELDS_BYTES};
use crate::varint::term_hash;
use crate::{SIFT_MAX_FIELDS, SIFT_MAX_PREFIX_INDEX};

/// Stemmer selection matching `enum SiftStemmer`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Stemmer {
    #[default]
    None,
    En,
    Ts(String),
}

impl Stemmer {
    pub const fn code(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::En => 1,
            Self::Ts(_) => 2,
        }
    }

    pub fn from_name(name: &str) -> Self {
        if name.is_empty() || name.eq_ignore_ascii_case("none") {
            Self::None
        } else if name.eq_ignore_ascii_case("en")
            || name.eq_ignore_ascii_case("english")
            || name.eq_ignore_ascii_case("english_stem")
        {
            Self::En
        } else {
            Self::Ts(name.to_owned())
        }
    }
}

/// Analyzer configuration matching `SiftAnalyzerConfig` in `src/bm25/analyze/analyze.h`.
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
        let mut cfg = Self {
            case_fold,
            accent_fold,
            stemmer,
            prefix_len: 0,
            fields: Vec::new(),
            keyword: false,
            hash: 0,
        };
        cfg.refresh_hash();
        cfg
    }

    pub fn with_synthetic(mut self, prefix_len: u8, fields_csv: &str) -> Result<Self, SiftError> {
        if usize::from(prefix_len) > SIFT_MAX_PREFIX_INDEX {
            return Err(SiftError::InvalidParam {
                msg: format!("prefix_index {prefix_len} exceeds maximum {SIFT_MAX_PREFIX_INDEX}"),
            });
        }
        self.prefix_len = prefix_len;
        self.fields = parse_and_validate_fields(fields_csv)?;
        self.refresh_hash();
        Ok(self)
    }

    pub fn with_keyword(mut self, keyword: bool) -> Result<Self, SiftError> {
        if keyword
            && (self.stemmer != Stemmer::None || self.prefix_len > 0 || !self.fields.is_empty())
        {
            return Err(SiftError::InvalidParam {
                msg: "analyzer = keyword cannot be combined with stemmer, prefix_index or fields"
                    .to_owned(),
            });
        }
        self.keyword = keyword;
        self.refresh_hash();
        Ok(self)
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

    /// True when two configurations answer every query identically (prefix_len only accelerates
    /// prefix queries).
    pub fn agrees(&self, other: &Self) -> bool {
        self.case_fold == other.case_fold
            && self.accent_fold == other.accent_fold
            && self.stemmer == other.stemmer
            && self.keyword == other.keyword
            && self.fields == other.fields
    }

    /// Resolves a field name (case-insensitive) to its 1-based index, or `None`.
    pub fn field_index(&self, name: &str) -> Option<u8> {
        self.fields
            .iter()
            .position(|f| f.eq_ignore_ascii_case(name))
            .map(|i| (i + 1) as u8)
    }

    #[inline]
    pub fn nfields(&self) -> usize {
        self.fields.len()
    }
}

/// Validates comma-separated lowercase field names with a configurable field limit.
pub fn parse_and_validate_fields_max(
    names: &str,
    max_fields: usize,
) -> Result<Vec<String>, SiftError> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in names.split(',') {
        let bytes = part.as_bytes();
        if bytes.is_empty()
            || !(bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
            || !bytes
                .iter()
                .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid sift field names \"{names}\""),
            });
        }
        if out.iter().any(|existing: &String| existing == part) {
            return Err(SiftError::InvalidParam {
                msg: format!("duplicate sift field \"{part}\""),
            });
        }
        out.push(part.to_owned());
    }
    if out.len() > max_fields || names.len() >= SIFT_FIELDS_BYTES {
        return Err(SiftError::Limit {
            msg: format!(
                "a sift index has at most {max_fields} fields of at most {} bytes of names",
                SIFT_FIELDS_BYTES - 1
            ),
            detail: String::new(),
            hint: "Index fewer sections, or give them shorter names; sift.field_query weighs the ones that remain.".to_owned(),
        });
    }
    Ok(out)
}

/// Validates comma-separated lowercase field names (`sift_analyze_validate_fields`).
pub fn parse_and_validate_fields(names: &str) -> Result<Vec<String>, SiftError> {
    parse_and_validate_fields_max(names, SIFT_MAX_FIELDS)
}
