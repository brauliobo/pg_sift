#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Analyzer, Unicode 16.0 folding, Snowball English stemmer, and SiftQL query engine tests.

use sift_bm25::analyze::stem::stem_en_in_place;
use sift_bm25::analyze::{
    Analyzer, AnalyzerConfig, SIFT_FIELD_GAP, SIFT_TERM_HEAD, SIFT_TERM_TAIL, Stemmer, field_byte,
    utf8_decode,
};
use sift_bm25::query::{QKind, match_doc, wild_match};
use sift_bm25::{SIFT_FIELD_SEP, SIFT_MAX_TERM_BYTES, SIFT_PREFIX_SEP};

#[test]
fn unicode16_tokenization_case_and_accent_folding() {
    let a = Analyzer::new(AnalyzerConfig::default());
    let toks = a.analyze_tokens("Straße Café naïve Łódź don't e-mail 3.14".as_bytes());
    let terms: Vec<&str> = toks
        .iter()
        .map(|t| std::str::from_utf8(&t.term).unwrap())
        .collect();
    assert_eq!(
        terms,
        vec![
            "strasse", "cafe", "naive", "lodz", "don", "t", "e", "mail", "3", "14"
        ]
    );

    // Preserve mode (both foldings off)
    let preserve = Analyzer::new(AnalyzerConfig::new(false, false, Stemmer::None));
    let ptoks = preserve.analyze_tokens("Café Straße".as_bytes());
    let pterms: Vec<&str> = ptoks
        .iter()
        .map(|t| std::str::from_utf8(&t.term).unwrap())
        .collect();
    assert_eq!(pterms, vec!["Café", "Straße"]);

    // Han ideographs and Hiragana: one token per character
    let cjk = a.analyze_tokens("東京ひらがな".as_bytes());
    let cjk_terms: Vec<&str> = cjk
        .iter()
        .map(|t| std::str::from_utf8(&t.term).unwrap())
        .collect();
    assert_eq!(cjk_terms, vec!["東", "京", "ひ", "ら", "が", "な"]);

    // Default ignorable (soft hyphen U+00AD) does not break word; ZWSP (U+200B) separates.
    let ign = a.analyze_tokens("co\u{00AD}op foo\u{200B}bar".as_bytes());
    let ign_terms: Vec<&str> = ign
        .iter()
        .map(|t| std::str::from_utf8(&t.term).unwrap())
        .collect();
    assert_eq!(ign_terms, vec!["coop", "foo", "bar"]);

    // Regional indicator flag pair is one token; emoji drops trailing VS16.
    let emoji = a.analyze_tokens("🇧🇷 ☀️".as_bytes());
    assert_eq!(emoji.len(), 2);
    assert_eq!(std::str::from_utf8(&emoji[0].term).unwrap(), "🇧🇷");
    assert_eq!(std::str::from_utf8(&emoji[1].term).unwrap(), "☀");
}

#[test]
fn utf8_decoder_enforces_postgresql_rules() {
    // Valid 2, 3, 4-byte sequences
    assert_eq!(utf8_decode("é".as_bytes()), Some((0xE9, 2)));
    assert_eq!(utf8_decode("東".as_bytes()), Some((0x6771, 3)));
    assert_eq!(utf8_decode("😀".as_bytes()), Some((0x1F600, 4)));
    // Overlong 2-byte NUL / slash
    assert_eq!(utf8_decode(&[0xC0, 0x80]), None);
    assert_eq!(utf8_decode(&[0xC1, 0xBF]), None);
    // Overlong 3-byte
    assert_eq!(utf8_decode(&[0xE0, 0x80, 0xAF]), None);
    // UTF-16 surrogate U+D800
    assert_eq!(utf8_decode(&[0xED, 0xA0, 0x80]), None);
    // Above U+10FFFF
    assert_eq!(utf8_decode(&[0xF4, 0x90, 0x80, 0x80]), None);
    // Truncated
    assert_eq!(utf8_decode(&[0xE2, 0x82]), None);
}
