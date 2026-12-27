use std::time::Instant;

use sift_bm25::regex::{REG_ADVANCED, REG_NOSUB, RegMatch, Regex, RegexError, error_message};

fn compile_sift(pat: &str, flags: i32) -> Result<Regex, RegexError> {
    let _bare = Regex::compile_str(pat, flags)?;
    let bytes = pat.as_bytes();
    let mut opt = 0usize;
    if bytes.len() >= 2 && bytes[0] == b'(' && bytes[1] == b'?' {
        let mut k = 2;
        while k < bytes.len() && b"cimnpstw".contains(&bytes[k]) {
            k += 1;
        }
        if k < bytes.len() && bytes[k] == b')' {
            opt = k + 1;
        }
    }
    let anchored = format!("{}^(?:{})$", &pat[..opt], &pat[opt..]);
    Regex::compile_str(&anchored, flags)
}

#[test]
fn literals_classes_and_escapes() {
    let cases = [
        ("abc", "abc", true),
        ("abc", "abcd", false),
        ("a.c", "axc", true),
        ("a.c", "a\nc", true),
        ("(?n)a.c", "a\nc", false),
        ("(?i)ABC", "abc", true),
        ("(?i)É", "é", false), // C collation: ASCII-only case folding
        (r"\d+", "0123456789", true),
        (r"\d+", "12a", false),
        (r"\w+", "foo_bar_42", true),
        (r"\w+", "foo-bar", false),
        (r"\s+", " \t\n\r", true),
        (r"[[:alpha:]]+", "Hello", true),
        (r"[[:alpha:]]+", "café", false), // C collation: >127 is not alpha
        (r"[[:xdigit:]]+", "deadBEEF09", true),
        (r"[\x61-\x63]+", "abcba", true),
        (r"\u0061\U00000062\143", "abc", true),
        (r"[a-c]{2,3}", "abc", true),
        (r"[a-c]{2,3}", "a", false),
        (r"[]a]", "]", true),
        (r"[^]a]", "b", true),
        (r"[^]a]", "]", false),
        (r"[[.a.]]", "a", true),
        (r"[[=a=]]b", "ab", true),
        (r"a(?#comment)b", "ab", true),
        ("日本語", "日本語", true),
        ("日.語", "日本語", true),
    ];
    for (pat, word, want) in cases {
        let mut rx = compile_sift(pat, REG_ADVANCED | REG_NOSUB)
            .unwrap_or_else(|e| panic!("failed to compile {pat:?}: {e:?}"));
        let got = rx.is_match_str(word).expect("exec should succeed");
        assert_eq!(got, want, "pat={pat:?} word={word:?}");
    }
}

#[test]
fn anchors_boundaries_lookarounds_and_backrefs() {
    let cases = [
        (r"\mfoo", "foo", true),
        (r"foo\M", "foo", true),
        (r"\yhello\y.*", "hello world", true),
        (r"[[:<:]]foo[[:>:]]", "foo", true),
        (r"a(?=b).", "ab", true),
        (r"a(?!b).", "ac", true),
        (r"a(?!b).", "ab", false),
        (r"a(?<=a)b", "ab", true),
        (r".*(?<=a*b)c", "aaaaabc", true),
        (r"(a)\1", "aa", true),
        (r"(a)\1", "ab", false),
        (r"(.)(.)\2\1", "abba", true),
        (r"(?i)(a)\1", "aA", true),
        ("(?n)^b$", "b", true),
    ];
    for (pat, word, want) in cases {
        let mut rx = compile_sift(pat, REG_ADVANCED | REG_NOSUB)
            .unwrap_or_else(|e| panic!("failed to compile {pat:?}: {e:?}"));
        let got = rx.is_match_str(word).expect("exec should succeed");
        assert_eq!(got, want, "pat={pat:?} word={word:?}");
    }
}

#[test]
fn capture_groups_and_backref_flag() {
    let mut rx = Regex::compile_str(r"(a+)(b+)", REG_ADVANCED).expect("compile");
    assert!(!rx.has_backref());
    let wide: Vec<u32> = "xxaaabbyy".chars().map(u32::from).collect();
    let mut m = [RegMatch::default(); 3];
    rx.exec(&wide, 0, &mut m).expect("match");
    assert_eq!(m[0], RegMatch { rm_so: 2, rm_eo: 7 });
    assert_eq!(m[1], RegMatch { rm_so: 2, rm_eo: 5 });
    assert_eq!(m[2], RegMatch { rm_so: 5, rm_eo: 7 });

    let rx_br = Regex::compile_str(r"(a|b)x\1", REG_ADVANCED | REG_NOSUB).expect("compile");
    assert!(rx_br.has_backref());
}

#[test]
fn prefix_and_exact_extraction() {
    let rx_exact = compile_sift("abc", REG_ADVANCED | REG_NOSUB).expect("compile");
    let p = rx_exact.prefix().expect("prefix");
    assert!(p.exact);
    assert_eq!(p.chars, &[b'a' as u32, b'b' as u32, b'c' as u32]);

    let rx_pfx = compile_sift("foo.*", REG_ADVANCED | REG_NOSUB).expect("compile");
    let p = rx_pfx.prefix().expect("prefix");
    assert!(!p.exact);
    assert_eq!(p.chars, &[b'f' as u32, b'o' as u32, b'o' as u32]);

    let rx_alt = compile_sift("foobar|foobaz", REG_ADVANCED | REG_NOSUB).expect("compile");
    let p = rx_alt.prefix().expect("prefix");
    assert!(!p.exact);
    assert_eq!(
        p.chars,
        &[
            b'f' as u32,
            b'o' as u32,
            b'o' as u32,
            b'b' as u32,
            b'a' as u32
        ]
    );

    let rx_icase = compile_sift("(?i)abc", REG_ADVANCED | REG_NOSUB).expect("compile");
    assert!(rx_icase.prefix().is_none());

    let rx_icase_digits = compile_sift("(?i)123a", REG_ADVANCED | REG_NOSUB).expect("compile");
    let p = rx_icase_digits.prefix().expect("prefix");
    assert!(!p.exact);
    assert_eq!(p.chars, &[b'1' as u32, b'2' as u32, b'3' as u32]);
}

#[test]
fn compile_errors_and_messages() {
    assert_eq!(
        Regex::compile_str("abc", 0).unwrap_err(),
        RegexError::InvArg
    );
    assert_eq!(
        Regex::compile_str("[a", REG_ADVANCED).unwrap_err(),
        RegexError::EBrack
    );
    assert_eq!(
        Regex::compile_str("(a", REG_ADVANCED).unwrap_err(),
        RegexError::EParen
    );
    assert_eq!(
        Regex::compile_str("a)", REG_ADVANCED).unwrap_err(),
        RegexError::EParen
    );
    assert_eq!(
        Regex::compile_str("a{2,1}", REG_ADVANCED).unwrap_err(),
        RegexError::BadBr
    );
    assert_eq!(
        Regex::compile_str("a{256}", REG_ADVANCED).unwrap_err(),
        RegexError::BadBr
    );
    assert_eq!(
        Regex::compile_str("[z-a]", REG_ADVANCED).unwrap_err(),
        RegexError::ERange
    );
    assert_eq!(
        Regex::compile_str("[[:foo:]]", REG_ADVANCED).unwrap_err(),
        RegexError::ECType
    );
    assert_eq!(
        Regex::compile_str("[[.ab.]]", REG_ADVANCED).unwrap_err(),
        RegexError::ECollate
    );
    assert_eq!(
        Regex::compile_str("(?x)a b", REG_ADVANCED).unwrap_err(),
        RegexError::BadOpt
    );
    assert_eq!(
        Regex::compile_str(r"\1", REG_ADVANCED).unwrap_err(),
        RegexError::ESubReg
    );
    assert_eq!(
        Regex::compile_str("*a", REG_ADVANCED).unwrap_err(),
        RegexError::BadRpt
    );
    assert_eq!(
        Regex::compile_str("a**", REG_ADVANCED).unwrap_err(),
        RegexError::BadRpt
    );
    assert_eq!(error_message(0), "no errors detected");
    assert_eq!(error_message(19), "regular expression is too complex");
    assert_eq!(error_message(999), "unknown error");
}

#[test]
fn redos_linear_scaling() {
    let cases: [(&str, fn(usize) -> String, bool); 9] = [
        ("(a+)+b", |n| "a".repeat(n), false),
        ("^(a|aa)+$", |n| format!("{}b", "a".repeat(n)), false),
        ("(?=(a+)+b)x", |n| "a".repeat(n), false),
        ("(?<=(a+)+b)x", |n| format!("{}x", "a".repeat(n)), false),
        ("(?!(a*)*c)a*d", |n| "a".repeat(n), false),
        ("^abc", |n| format!("{}abc", "x".repeat(n)), false),
        ("(a|b)*c$", |n| "ab".repeat(n / 2), false),
        ("(?<=a*b)c", |n| format!("{}c", "a".repeat(n)), false),
        (".*(?<=a*b)c", |n| format!("{}bc", "a".repeat(n)), true),
    ];

    for (pat, make_word, want) in cases {
        let mut rx = compile_sift(pat, REG_ADVANCED | REG_NOSUB).expect("compile");
        let w64: Vec<u32> = make_word(64).chars().map(u32::from).collect();
        let w256: Vec<u32> = make_word(256).chars().map(u32::from).collect();

        let t0 = Instant::now();
        for _ in 0..20 {
            let matched = match rx.exec(&w64, 0, &mut []) {
                Ok(()) => true,
                Err(RegexError::NoMatch) => false,
                Err(e) => panic!("unexpected error on {pat:?} L=64: {e:?}"),
            };
            assert_eq!(matched, want, "pat={pat:?} L=64");
        }
        let d64 = t0.elapsed().as_secs_f64();

        let t1 = Instant::now();
        for _ in 0..20 {
            let matched = match rx.exec(&w256, 0, &mut []) {
                Ok(()) => true,
                Err(RegexError::NoMatch) => false,
                Err(e) => panic!("unexpected error on {pat:?} L=256: {e:?}"),
            };
            assert_eq!(matched, want, "pat={pat:?} L=256");
        }
        let d256 = t1.elapsed().as_secs_f64();

        // Allow generous slack for tiny sub-millisecond timings, while catching exponential blowup.
        assert!(
            d256 < d64.max(1e-3) * 16.0,
            "super-linear growth on {pat:?}: L=64 {:.3}ms, L=256 {:.3}ms",
            d64 * 1e3,
            d256 * 1e3
        );
    }
}
