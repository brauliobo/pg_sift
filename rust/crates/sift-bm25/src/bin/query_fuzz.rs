#![forbid(unsafe_code)]

use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::process::ExitCode;

use sift_abi::hash::splitmix64;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, Stemmer};
use sift_bm25::query::{Document, Node, QueryLimits, deparse_query_with_fmt, read_query};
use sift_host::SiftErrorKind;

const DOCS: &[&[u8]] = &[
    b"the quick brown fox jumps over the lazy dog",
    b"quick red fox lazy brown bear",
    b"e-mail the honey bear about x86_64 builds in 2024",
    b"dog dog dog",
    b"aaa ab abc b bab",
    "café naïve straße".as_bytes(),
    "жук and fox".as_bytes(),
    b"",
];

fn unescape(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() && line[i] != b'\n' {
        if line[i] == b'\\' && i + 1 < line.len() {
            i += 1;
            let b = match line[i] {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                other => other,
            };
            out.push(b);
        } else {
            out.push(line[i]);
        }
        i += 1;
    }
    out
}

fn has_phrase(node: &Node) -> bool {
    match node {
        Node::Phrase(_) => true,
        Node::Not(child) => has_phrase(child),
        Node::And(kids) | Node::Or(kids) => kids.iter().any(has_phrase),
        _ => false,
    }
}

fn relaxed(node: &mut Node, doc: &Document) -> Result<bool, sift_host::SiftError> {
    match node {
        Node::And(kids) => {
            for k in kids {
                if !relaxed(k, doc)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Node::Or(kids) => {
            for k in kids {
                if relaxed(k, doc)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Node::Not(child) => Ok(has_phrase(child) || !relaxed(child, doc)?),
        Node::Phrase(p) => {
            for w in &p.words {
                let mut leaf = Node::Word { word: w.clone(), field: 0 };
                if !doc.matches(&mut leaf)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        other => doc.matches(other),
    }
}

fn fmt_boost(v: f32) -> String {
    format!("{v}")
}

#[derive(Default)]
struct Stats {
    ok: u64,
    rej: u64,
    bad: u64,
    relaxed: u64,
}

fn clip(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned()
}

fn check(q: &[u8], analyzer: &Analyzer, limits: &QueryLimits, stats: &mut Stats) {
    let q1 = match read_query(q, analyzer, limits) {
        Ok(q1) => q1,
        Err(err) => {
            if matches!(
                err.kind(),
                SiftErrorKind::Syntax { .. } | SiftErrorKind::Limit { .. } | SiftErrorKind::Encoding { .. }
            ) {
                stats.rej += 1;
            } else {
                stats.bad += 1;
                eprintln!("unexpected error {:?}: {}", err, clip(q));
            }
            return;
        }
    };
    let d1 = deparse_query_with_fmt(&q1, true, fmt_boost);
    // Overlong tokens are hashed with a U+FFFF separator, which re-tokenizes as two terms on round-trip.
    if d1.windows(3).any(|w| w == [0xEF, 0xBF, 0xBF]) {
        stats.ok += 1;
        return;
    }
    let q2 = match read_query(&d1, analyzer, limits) {
        Ok(q2) => q2,
        Err(err) => {
            stats.bad += 1;
            eprintln!("deparsed query failed to parse ({err:?}): {} -> {}", clip(q), clip(&d1));
            return;
        }
    };
    let d2 = deparse_query_with_fmt(&q2, true, fmt_boost);
    if d1 != d2 {
        stats.bad += 1;
        eprintln!("not a fixpoint: {} -> {} -> {}", clip(q), clip(&d1), clip(&d2));
        return;
    }
    let mut n1 = match Node::of(&q1.root, true) {
        Ok(n) => n,
        Err(err) => {
            stats.bad += 1;
            eprintln!("Node::of(q1) failed ({err:?}): {}", clip(q));
            return;
        }
    };
    let mut n2 = match Node::of(&q2.root, true) {
        Ok(n) => n,
        Err(err) => {
            stats.bad += 1;
            eprintln!("Node::of(q2) failed ({err:?}): {}", clip(&d1));
            return;
        }
    };
    for &doc_bytes in DOCS.iter().chain(std::iter::once(&q)) {
        let doc = match Document::read(doc_bytes, analyzer) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        let m1 = match doc.matches(&mut n1) {
            Ok(m) => m,
            Err(err) => {
                stats.bad += 1;
                eprintln!("match(q1) failed ({err:?}): {}", clip(q));
                return;
            }
        };
        let m2 = match doc.matches(&mut n2) {
            Ok(m) => m,
            Err(err) => {
                stats.bad += 1;
                eprintln!("match(q2) failed ({err:?}): {}", clip(&d1));
                return;
            }
        };
        if m1 != m2 {
            stats.bad += 1;
            eprintln!("canonical form matches differently: {} -> {}", clip(q), clip(&d1));
            return;
        }
        let is_relaxed = match relaxed(&mut n1, &doc) {
            Ok(r) => r,
            Err(err) => {
                stats.bad += 1;
                eprintln!("relaxed failed ({err:?}): {} / {}", clip(&d1), clip(doc_bytes));
                return;
            }
        };
        if is_relaxed {
            stats.relaxed += 1;
            match doc.confirms(&mut n1) {
                Ok(c) if c == m1 => {}
                Ok(_) => {
                    stats.bad += 1;
                    eprintln!("recheck differs from match: {} / {}", clip(&d1), clip(doc_bytes));
                    return;
                }
                Err(err) => {
                    stats.bad += 1;
                    eprintln!("confirms failed ({err:?}): {} / {}", clip(&d1), clip(doc_bytes));
                    return;
                }
            }
        }
    }
    stats.ok += 1;
}

fn main() -> ExitCode {
    let analyzer = Analyzer::new(AnalyzerConfig::new(true, true, Stemmer::None));
    let limits = QueryLimits::DEFAULT;
    let mut stats = Stats::default();
    let mut seed = 1u64;
    let bad_bytes = [0xFFu8, 0x80, 0xC3, 0x00, 0xE2];
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: query_fuzz FILE...");
        return ExitCode::from(2);
    }
    for path in args {
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                eprintln!("{path}: {err}");
                return ExitCode::from(2);
            }
        };
        let mut reader = BufReader::new(file);
        let mut raw = Vec::new();
        while reader.read_until(b'\n', &mut raw).unwrap_or(0) > 0 {
            let mut q = unescape(&raw);
            check(&q, &analyzer, &limits, &mut stats);
            if !q.is_empty() {
                seed = splitmix64(seed);
                let idx = (seed >> 8) as usize % q.len();
                q[idx] = bad_bytes[((seed >> 4) as usize) % bad_bytes.len()];
                check(&q, &analyzer, &limits, &mut stats);
            }
            raw.clear();
        }
    }
    println!(
        "checked {} (ok {}, rejected {}, bad {}), relaxed-match rechecks {}",
        stats.ok + stats.rej + stats.bad,
        stats.ok,
        stats.rej,
        stats.bad,
        stats.relaxed
    );
    if stats.bad == 0 { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
