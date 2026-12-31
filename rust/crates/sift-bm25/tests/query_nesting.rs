//! A host that runs out of stack stops the parser and the analyzer at the next group of a query.

use sift_bm25::analyze::{Analyzer, AnalyzerConfig, Token};
use sift_bm25::query::{AnalyzeHooks, QueryLimits, analyze_query_with_hooks, parse_query_bytes_with_limits};
use sift_host::SiftError;

struct Plain;

impl AnalyzeHooks for Plain {
    fn tokenize(&mut self, a: &Analyzer, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        Ok(a.analyze_tokens(text))
    }
    fn fold(&mut self, _a: &Analyzer, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        Ok(text.to_vec())
    }
    fn validate_regex(&mut self, _pat: &[u8], _loc: usize) -> Result<bool, SiftError> {
        Ok(true)
    }
}

fn no_stack() -> Result<(), SiftError> {
    Err(SiftError::limit("no stack left", "Nest fewer groups."))
}

#[test]
fn a_group_needs_stack_and_a_word_does_not() {
    let (roomy, full) = (QueryLimits::default(), QueryLimits { check_stack: no_stack, ..QueryLimits::default() });
    let analyzer = Analyzer::new(AnalyzerConfig::default());
    for (query, grouped) in [("a", false), ("a b NOT c", true), ("(a OR b NOT (a OR b))", true)] {
        let parsed = parse_query_bytes_with_limits(query.as_bytes(), 0, roomy, true).unwrap();
        assert!(analyze_query_with_hooks(&parsed, &analyzer, &roomy, &mut Plain).is_ok(), "{query}");
        assert_eq!(analyze_query_with_hooks(&parsed, &analyzer, &full, &mut Plain).is_err(), grouped, "{query}");
        assert_eq!(
            parse_query_bytes_with_limits(query.as_bytes(), 0, full, true).is_err(),
            query.contains('('),
            "{query}"
        );
    }
}
