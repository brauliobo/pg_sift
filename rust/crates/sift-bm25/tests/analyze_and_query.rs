#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Analyzer, Unicode 16.0 folding, Snowball English stemmer, and SiftQL query engine tests.

use sift_bm25::analyze::stem::{stem_en, stem_en_in_place};
use sift_bm25::analyze::{
    Analyzer, AnalyzerConfig, SIFT_FIELD_GAP, SIFT_TERM_HEAD, SIFT_TERM_TAIL, Stemmer, field_byte,
    field_dl, parse_and_validate_fields, term_encode_field, utf8_decode,
};
use sift_bm25::query::{
    QKind, analyze_query, deparse_query, leaf_match, lev_within, match_doc, parse_any, parse_query,
    weigh_fields, wild_match,
};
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

#[test]
fn snowball_porter2_stemmer_and_fixpoint_invariant() {
    let cases = [
        ("running", "run"),
        ("skis", "ski"),
        ("skies", "sky"),
        ("early", "earli"),
        ("only", "onli"),
        ("gently", "gentl"),
        ("generalization", "general"),
        ("relational", "relat"),
        ("happily", "happili"),
        ("cats", "cat"),
        ("agreed", "agr"), // fixpoint: agreed -> agre -> agr
        ("caresses", "caress"),
        ("ponies", "poni"),
        ("tied", "tie"),
        ("dying", "die"),
        ("inning", "inning"),
        ("proceeded", "proceed"),
    ];
    for (input, expected) in cases {
        let stemmed = stem_en(input);
        assert_eq!(stemmed, expected, "stem_en({input})");
        // Fixpoint invariant: re-stemming must not change output
        assert_eq!(stem_en(&stemmed), stemmed, "fixpoint({stemmed})");
    }

    // Single-pass Porter2 check on "agreed" vs fixpoint
    let mut buf = *b"agreed";
    let n = stem_en_in_place(&mut buf, 6);
    assert_eq!(&buf[..n], b"agre");

    // Analyzer fixpoint invariant: every emitted token analyzes to exactly [token]
    let a = Analyzer::new(AnalyzerConfig::new(true, true, Stemmer::En));
    let sample = "Running generalizations agreed quickly on cafés and Straßen in Tokyo 東京!";
    let toks = a.analyze_tokens(sample.as_bytes());
    assert!(!toks.is_empty());
    for t in &toks {
        let again = a.analyze_tokens(&t.term);
        assert_eq!(
            again.len(),
            1,
            "token {:?} re-analyzed to {:?}",
            t.term,
            again
        );
        assert_eq!(again[0].term, t.term);
    }
}

#[test]
fn long_word_hashing_fields_prefixes_and_keyword_mode() {
    let a = Analyzer::new(AnalyzerConfig::default());
    let long_a = format!("{}a", "x".repeat(300));
    let long_b = format!("{}b", "x".repeat(300));
    let ta = a.analyze_tokens(long_a.as_bytes());
    let tb = a.analyze_tokens(long_b.as_bytes());
    assert_eq!(ta.len(), 1);
    assert_eq!(tb.len(), 1);
    assert_eq!(ta[0].term.len(), SIFT_MAX_TERM_BYTES);
    assert_eq!(
        &ta[0].term[SIFT_TERM_HEAD..SIFT_TERM_HEAD + 3],
        b"\xEF\xBF\xBF"
    );
    assert_eq!(ta[0].term.len() - SIFT_TERM_TAIL, SIFT_TERM_HEAD);
    assert_ne!(ta[0].term, tb[0].term);

    // Fields + prefix_index + positions
    let cfg = AnalyzerConfig::new(true, true, Stemmer::None)
        .with_synthetic(3, "title,body")
        .unwrap();
    assert_eq!(cfg.field_index("TITLE"), Some(1));
    assert_eq!(cfg.field_index("body"), Some(2));
    assert_eq!(cfg.field_index("unknown"), None);
    let mut fa = Analyzer::new(cfg);
    fa.set_positions(true);
    let doc = format!("Rust{}Engine Fast", SIFT_FIELD_SEP as char);
    let (bag, dl) = fa.analyze_doc(doc.as_bytes());
    assert_eq!(dl, 3);
    assert_eq!(field_dl(&bag, 2), vec![1, 2]);
    // Verify synthetic field terms and prefix terms exist
    assert!(
        bag.iter()
            .any(|t| t.term == term_encode_field(1, b"rust", true))
    );
    assert!(
        bag.iter()
            .any(|t| t.term == term_encode_field(2, b"engine", true))
    );
    assert!(
        bag.iter()
            .any(|t| t.term == vec![SIFT_PREFIX_SEP, b'r', b'u', b's'])
    );
    assert!(
        bag.iter()
            .any(|t| t.term == vec![field_byte(1), SIFT_PREFIX_SEP, b'r', b'u'])
    );
    // Verify SIFT_FIELD_GAP separates token positions across field boundary
    let toks = fa.analyze_tokens(doc.as_bytes());
    assert_eq!(toks[0].pos, 0);
    assert_eq!(toks[1].pos, 1 + SIFT_FIELD_GAP);
    assert_eq!(toks[2].pos, 2 + SIFT_FIELD_GAP);

    // Keyword mode
    let kcfg = AnalyzerConfig::new(true, true, Stemmer::None)
        .with_keyword(true)
        .unwrap();
    let ka = Analyzer::new(kcfg);
    let ktoks = ka.analyze_tokens("New York Café!".as_bytes());
    assert_eq!(ktoks.len(), 1);
    assert_eq!(
        std::str::from_utf8(&ktoks[0].term).unwrap(),
        "new york cafe!"
    );

    // Validation errors
    assert!(parse_and_validate_fields("title,title").is_err());
    assert!(parse_and_validate_fields("BadName").is_err());
    assert!(
        AnalyzerConfig::new(true, true, Stemmer::En)
            .with_keyword(true)
            .is_err()
    );
}

#[test]
fn siftql_parser_normalizer_deparser_and_doc_match() {
    let cfg = AnalyzerConfig::new(true, true, Stemmer::None)
        .with_synthetic(0, "title,body")
        .unwrap();
    let a = Analyzer::new(cfg);

    // Parse complex SiftQL query with field qualifiers, phrases, fuzzy, wildcard, regex, boosts, boolean ops
    let raw = parse_query(
        r#"title:(rust^2 OR "fast search"^1.5) AND body:{eng* ?est} AND /foo[0-9]+/ AND NOT legacy~1"#,
    )
    .unwrap();
    let analyzed = analyze_query(&raw, &a).unwrap();
    assert!(analyzed.analyzed);
    assert!(analyzed.needs_recheck);

    let deparsed = deparse_query(&analyzed);
    let reparsed = analyze_query(&parse_query(&deparsed).unwrap(), &a).unwrap();
    assert_eq!(deparse_query(&reparsed), deparsed);

    // Contradiction folding: x AND NOT x -> Nothing
    let contra = analyze_query(&parse_query("alpha AND NOT alpha").unwrap(), &a).unwrap();
    assert_eq!(contra.root.kind, QKind::Nothing);

    // Double negation: NOT NOT alpha -> alpha
    let dbl = analyze_query(&parse_query("NOT NOT alpha").unwrap(), &a).unwrap();
    assert_eq!(dbl.root.kind, QKind::Term);
    assert_eq!(dbl.root.text, b"alpha");

    // Duplicate boost merging: alpha^2 AND alpha^3 -> alpha^5
    let dup = analyze_query(&parse_query("alpha^2 alpha^3").unwrap(), &a).unwrap();
    assert_eq!(dup.root.kind, QKind::Term);
    assert!((dup.root.boost - 5.0).abs() < 1e-6);

    // parse_any combines queries as OR
    let any_q = analyze_query(&parse_any(&["alpha", "beta"]).unwrap(), &a).unwrap();
    assert_eq!(any_q.root.kind, QKind::Or);
    assert_eq!(any_q.root.children.len(), 2);

    // Per-field weighing
    let mut wraw = parse_query("rust").unwrap();
    weigh_fields(&mut wraw, &[("title", 3.0), ("body", 1.0)]);
    let wan = analyze_query(&wraw, &a).unwrap();
    assert_eq!(wan.root.kind, QKind::Or);
    assert_eq!(wan.root.children.len(), 2);

    // Document matching with fields, phrases, wildcards, fuzzy, regex
    let doc_ok = format!("Fast Search{}engine foo42", SIFT_FIELD_SEP as char);
    let doc_bad_not = format!("Fast Search{}engine foo42 legacx", SIFT_FIELD_SEP as char);
    let doc_bad_phrase = format!("Search Fast{}engine foo42", SIFT_FIELD_SEP as char);
    assert!(match_doc(&analyzed, &a, doc_ok.as_bytes()));
    assert!(!match_doc(&analyzed, &a, doc_bad_not.as_bytes()));
    assert!(!match_doc(&analyzed, &a, doc_bad_phrase.as_bytes()));

    // Direct matchers
    assert!(!wild_match(b"a*c?e", b"abbbcdXe"));
    assert!(wild_match(b"a*c?e", b"abbbcde"));
    assert!(lev_within(&['c', 'a', 't'], &['c', 'u', 't'], 1));
    assert!(!lev_within(&['c', 'a', 't'], &['d', 'o', 'g'], 2));

    let fuzz = analyze_query(&parse_query("search~1").unwrap(), &a).unwrap();
    assert!(leaf_match(&fuzz.root, b"serch"));
    assert!(leaf_match(&fuzz.root, b"searchs"));
    assert!(!leaf_match(&fuzz.root, b"xearch")); // first char fixed

    // Syntax error checks
    assert!(parse_query("").is_err());
    assert!(parse_query("(unclosed").is_err());
    assert!(parse_query("\"unterminated").is_err());
    assert!(parse_query("foo~3").is_err());
    assert!(
        parse_query("unknown_field:hello")
            .and_then(|q| analyze_query(&q, &a))
            .is_err()
    );
    // Field-qualified regex is rejected per analyze.c:461
    assert!(
        parse_query("body:{/foo[0-9]+/}")
            .and_then(|q| analyze_query(&q, &a))
            .is_err()
    );
}
