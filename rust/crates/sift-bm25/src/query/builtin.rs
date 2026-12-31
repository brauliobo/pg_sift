//! Queries for a host that has no text functions of its own: the stemmers and the regular expressions of this crate.
use sift_host::{SiftError, SiftErrorKind};

use super::{AnalyzeHooks, Query, QueryLimits, analyze_query_with_hooks, code_points, parse_query_bytes_with_limits};
use crate::SIFT_MAX_TERM_BYTES;
use crate::analyze::{Analyzer, MAX_FOLDED, Token, check_folded};
use crate::regex::{REG_ADVANCED, REG_NOSUB, Regex};

const OPTIONS: &[u8] = b"cimnpstw";

struct Builtin;

impl AnalyzeHooks for Builtin {
    fn tokenize(&mut self, analyzer: &Analyzer, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        analyzer.check_length(text)?;
        Ok(analyzer.analyze_tokens(text))
    }

    fn fold(&mut self, analyzer: &Analyzer, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        check_folded(text.len(), MAX_FOLDED)?;
        Ok(analyzer.analyze_fold(text))
    }

    fn validate_regex(&mut self, pattern: &[u8], at: usize) -> Result<bool, SiftError> {
        if compile(pattern, true, at)?.has_backref() {
            return Err(SiftError::syntax(format!(
                "sift query: back-references are not supported in a regular expression at position {at}"
            )));
        }
        Ok(literal_start(&whole_word(pattern, true, at)?).len() <= SIFT_MAX_TERM_BYTES)
    }
}

fn compile(pattern: &[u8], utf8: bool, at: usize) -> Result<Regex, SiftError> {
    Regex::compile(&code_points(pattern, utf8), REG_ADVANCED | REG_NOSUB).map_err(|why| {
        SiftError::syntax(format!("sift query: invalid regular expression: {} at position {at}", why.message()))
    })
}

/// The expression for a word that `pattern` matches from its start to its end. Its options stay in front.
pub(super) fn whole_word(pattern: &[u8], utf8: bool, at: usize) -> Result<Regex, SiftError> {
    let options = pattern.strip_prefix(b"(?").and_then(|rest| {
        let len = rest.iter().position(|b| !OPTIONS.contains(b))?;
        (rest[len] == b')').then_some(len + 3)
    });
    let (options, pattern) = pattern.split_at(options.unwrap_or(0));
    compile(&[options, b"^(?:", pattern, b")$"].concat(), utf8, at)
}

/// What every word that the expression matches starts with.
pub(super) fn literal_start(regex: &Regex) -> String {
    regex.prefix().map(|start| start.chars.iter().filter_map(|&c| char::from_u32(c)).collect()).unwrap_or_default()
}

/// Reads the text of a query for an index with this analyzer.
pub fn read_query(text: &[u8], analyzer: &Analyzer, limits: &QueryLimits) -> Result<Query, SiftError> {
    if text.len() <= limits.query_bytes && core::str::from_utf8(text).is_err() {
        return Err(SiftError::new(SiftErrorKind::Encoding {
            msg: "invalid byte sequence for encoding \"UTF8\"".to_owned(),
        }));
    }
    let parsed = parse_query_bytes_with_limits(text, 0, *limits, true)?;
    analyze_query_with_hooks(&parsed, analyzer, limits, &mut Builtin)
}
