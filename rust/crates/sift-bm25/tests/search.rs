mod pages;

use std::collections::BTreeMap;

use pages::{Dead, Pages, Work};
use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, DocBagScratch, Stemmer};
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::query::{QueryLimits, read_query};
use sift_bm25::read::{Filter, Matches, Search, SearchOptions, Segment, SegmentMeta, Verify};
use sift_bm25::segment::masks::{OffsetMask, PageMask, PageMasks, bits_of, pages_of};
use sift_bm25::write::{InvertedBuffer, SegmentSpec, WriteLimits};
use sift_host::SiftError;

const WORDS: [&str; 14] = [
    "apple", "apply", "april", "bear", "beer", "bees", "cart", "cat", "cats", "every", "maple", "rare", "zebra", "über",
];
const FIELD_SEPARATOR: char = '\u{1d}';
const DOCS_PER_SEGMENT: u64 = 1500;
const PAGES_PER_SEGMENT: u64 = 1200;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    fn word(&mut self) -> &'static str {
        WORDS[self.below(WORDS.len())]
    }
}

/// A query and what it means, word by word.
#[derive(Debug)]
enum Q {
    Word(String),
    Prefix(String),
    Pattern(String),
    Fuzzy(String),
    Regex(&'static str, fn(&str) -> bool),
    Phrase(Vec<String>),
    In(&'static str, Box<Q>),
    Not(Box<Q>),
    And(Vec<Q>),
    Or(Vec<Q>),
}

fn similar(a: &str, b: &str) -> bool {
    let (a, b): (Vec<_>, Vec<_>) = (a.chars().collect(), b.chars().collect());
    let start = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    start > 0 && a.len() - start - end <= 1 && b.len() - start - end <= 1
}

fn fits(pattern: &[char], word: &[char]) -> bool {
    match pattern.split_first() {
        None => word.is_empty(),
        Some(('*', rest)) => (0..=word.len()).any(|skip| fits(rest, &word[skip..])),
        Some((c, rest)) => word.split_first().is_some_and(|(w, word)| (*c == '?' || c == w) && fits(rest, word)),
    }
}

impl Q {
    fn random(random: &mut Random, depth: usize, fields: bool) -> Self {
        let some = |random: &mut Random| {
            (0..2 + random.below(2)).map(|_| Self::random(random, depth - 1, fields)).collect::<Vec<_>>()
        };
        match random.below(if depth == 0 { 9 } else { 15 }) {
            0..=2 => Self::Word(random.word().into()),
            3 => Self::Prefix(random.word().chars().take(1 + random.below(3)).collect()),
            4 => Self::Pattern(["*pp*", "b?e*", "*a?", "c*t", "?ber"][random.below(5)].into()),
            5 => Self::Fuzzy(random.word().into()),
            6 => [
                Self::Regex("be.*", |w| w.starts_with("be")),
                Self::Regex("(ma|ap)ple", |w| w == "maple" || w == "apple"),
                Self::Regex("[^c].*s", |w| !w.starts_with('c') && w.ends_with('s')),
            ]
            .into_iter()
            .nth(random.below(3))
            .unwrap(),
            7 if fields => Self::In(["title", "body"][random.below(2)], Box::new(Self::Word(random.word().into()))),
            7 | 8 => {
                let phrase = Self::Phrase((0..2 + random.below(2)).map(|_| random.word().into()).collect());
                if fields && random.below(2) == 0 { Self::In("body", Box::new(phrase)) } else { phrase }
            }
            9 | 10 => Self::Not(Box::new(Self::random(random, depth - 1, fields))),
            11 | 12 => Self::And(some(random)),
            _ => Self::Or(some(random)),
        }
    }

    fn text(&self) -> String {
        let join =
            |parts: &[Self], with: &str| format!("({})", parts.iter().map(Self::text).collect::<Vec<_>>().join(with));
        match self {
            Self::Word(word) => word.clone(),
            Self::Prefix(start) => format!("{start}*"),
            Self::Pattern(pattern) => pattern.clone(),
            Self::Fuzzy(word) => format!("{word}~1"),
            Self::Regex(pattern, _) => format!("/{pattern}/"),
            Self::Phrase(words) => format!("\"{}\"", words.join(" ")),
            Self::In(field, part) => format!("{field}:{}", part.text()),
            Self::Not(part) => format!("(NOT {})", part.text()),
            Self::And(parts) => join(parts, " AND "),
            Self::Or(parts) => join(parts, " OR "),
        }
    }

    fn matches(&self, fields: &[Vec<&str>]) -> bool {
        let any = |accepts: &dyn Fn(&str) -> bool| fields.iter().flatten().any(|word| accepts(word));
        match self {
            Self::Word(wanted) => any(&|word| word == wanted),
            Self::Prefix(start) => any(&|word| word.starts_with(start.as_str())),
            Self::Pattern(pattern) => {
                let pattern: Vec<_> = pattern.chars().collect();
                any(&|word| fits(&pattern, &word.chars().collect::<Vec<_>>()))
            }
            Self::Fuzzy(wanted) => any(&|word| word == wanted || similar(wanted, word)),
            Self::Regex(_, accepts) => any(&|word| accepts(word)),
            Self::Phrase(words) => fields.iter().any(|field| field.windows(words.len()).any(|here| here == words)),
            Self::In(name, part) => part.matches(&fields[usize::from(*name == "body")..][..1]),
            Self::Not(part) => !part.matches(fields),
            Self::And(parts) => parts.iter().all(|part| part.matches(fields)),
            Self::Or(parts) => parts.iter().any(|part| part.matches(fields)),
        }
    }
}

type Texts = BTreeMap<u64, String>;

struct Allowed(Vec<u64>);

impl Filter for Allowed {
    fn next(&self, sb: u32) -> Option<u32> {
        self.0
            .get(self.0.partition_point(|key| key >> pages::KEY_SHIFT < u64::from(sb)))
            .map(|key| (key >> pages::KEY_SHIFT) as u32)
    }

    fn retain(&self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        for (page, row) in pages_of(*pages).zip(rows) {
            for (at, word) in row.iter_mut().enumerate() {
                for bit in bits_of(*word) {
                    let key =
                        (u64::from(sb) << sift_bm25::SIFT_SB_SHIFT | page as u64) << 16 | (at * 64 + bit + 1) as u64;
                    *word &= !(u64::from(self.0.binary_search(&key).is_err()) << bit);
                }
            }
        }
        Ok(())
    }
}

struct Table<'t> {
    texts: &'t Texts,
    asked: usize,
}

impl Verify for Table<'_> {
    fn row(&mut self, key: u64, matches: &mut dyn FnMut(&[u8]) -> Result<bool, SiftError>) -> Result<bool, SiftError> {
        self.asked += 1;
        matches(self.texts[&key].as_bytes())
    }
}

struct Index {
    analyzer: Analyzer,
    texts: Texts,
    segments: Vec<(CSiftSegEntry, Pages)>,
}

fn random_text(random: &mut Random, fields: bool) -> String {
    let mut words = |most| (0..random.below(most)).map(|_| random.word()).collect::<Vec<_>>().join(" ");
    let (title, body) = (words(3), words(9));
    if fields { format!("{title}{FIELD_SEPARATOR}{body}") } else { format!("{title} {body}") }
}

impl Index {
    fn new(positions: [bool; 3], fields: bool) -> Self {
        let mut config = AnalyzerConfig::new(true, true, Stemmer::builtin(b"").unwrap());
        config.accent_fold = false;
        config.fields = if fields { vec!["title".into(), "body".into()] } else { Vec::new() };
        config.refresh_hash();
        let mut analyzer = Analyzer::new(config);
        let (mut random, mut texts) = (Random(5), Texts::new());
        let segments = positions.iter().zip(0..).map(|(&positions, number)| {
            analyzer.set_positions(positions);
            let new = (0..DOCS_PER_SEGMENT).map(|doc| {
                // three rows of each page, and superblocks without any document
                let page = number * PAGES_PER_SEGMENT + doc / 3 + if doc > 1000 { 700 } else { 0 };
                (page << 16 | (doc % 3 * 77 + 1), random_text(&mut random, fields))
            });
            let new: Vec<_> = new.collect();
            let segment = write(&analyzer, &new, number + 1, positions);
            texts.extend(new);
            segment
        });
        let segments = segments.collect();
        Self { analyzer, texts, segments }
    }

    /// The keys that a search finds, checked against its count, whole and in parts, and how many texts it asked for.
    fn find(&self, query: &str, dead: &Dead, options: &SearchOptions<'_>) -> (Vec<u64>, usize) {
        let query = [read_query(query.as_bytes(), &self.analyzer, &QueryLimits::default()).expect(query)];
        let metas: Vec<_> =
            self.segments.iter().map(|(entry, pages)| SegmentMeta::open(pages, entry).unwrap()).collect();
        let search = || {
            let segments = metas
                .iter()
                .zip(&self.segments)
                .map(|(meta, (_, pages))| (Segment::new(pages, meta).unwrap(), Dead(dead.0.clone())));
            Search::new(segments, &query, &self.analyzer, options).unwrap()
        };
        let (mut one_by_one, mut from, mut opened) = (Vec::new(), 0, search());
        while let Some(Matches { sb, rows, open }) = opened.next(from).unwrap() {
            let (rows, open): (Vec<_>, Vec<_>) = (keys(sb, rows).collect(), keys(sb, open).collect());
            assert!(open.is_empty() || !opened.is_decided());
            let sure = |key| open.binary_search(key).is_err();
            one_by_one
                .extend(rows.iter().filter(|key| sure(key) || opened.confirms(self.texts[*key].as_bytes()).unwrap()));
            from = sb + 1;
        }
        let mut table = Table { texts: &self.texts, asked: 0 };
        let (mut found, mut from, mut searched) = (Vec::new(), 0, search());
        while let Some((sb, rows)) = searched.next_verified(from, &mut table).unwrap() {
            assert!(sb >= from);
            found.extend(keys(sb, rows));
            from = sb + 1;
        }
        assert_eq!(found, one_by_one);
        let asked = table.asked;
        let count = found.len() as u64;
        assert_eq!(search().count(0..u32::MAX, &mut table).unwrap(), count);
        let mut parts = search();
        let ranges = [0..2, 2..3, 3..5, 5..u32::MAX].map(|range| parts.count(range, &mut table).unwrap());
        assert_eq!(ranges.iter().sum::<u64>(), count);
        assert_eq!(table.asked, 3 * asked, "each count verifies each candidate once");
        (found, asked)
    }

    fn expect(&self, query: &Q, counts: impl Fn(u64) -> bool) -> Vec<u64> {
        let split = |text: &str| -> bool {
            let fields: Vec<Vec<_>> =
                text.split(FIELD_SEPARATOR).map(|field| field.split_whitespace().collect()).collect();
            query.matches(&fields)
        };
        self.texts.iter().filter(|(key, text)| counts(**key) && split(text)).map(|(&key, _)| key).collect()
    }
}

fn keys(sb: u32, rows: &PageMasks) -> impl Iterator<Item = u64> {
    rows.iter().flat_map(move |(page, row)| {
        let set = row.iter().enumerate().flat_map(|(at, &word)| bits_of(word).map(move |bit| at * 64 + bit));
        set.map(move |row| (u64::from(sb) << sift_bm25::SIFT_SB_SHIFT | u64::from(page)) << 16 | (row as u64 + 1))
    })
}

fn write(analyzer: &Analyzer, docs: &[(u64, String)], generation: u64, positions: bool) -> (CSiftSegEntry, Pages) {
    let spec = SegmentSpec {
        superblock: sift_bm25::write::SuperblockSize::<{ sift_bm25::SIFT_SB_SHIFT }>,
        generation,
        format: 1,
        positions,
        k1: 1.2,
        b: 0.75,
        fields: 0,
        attributes: Default::default(),
        limits: WriteLimits::for_format(1),
    };
    let (work, mut words) = (Work::new(64 << 20), DocBagScratch::default());
    let mut buffer = InvertedBuffer::new(&spec, work.budget).unwrap();
    for (key, text) in docs {
        let none = None::<&mut fn(&mut [u8], usize) -> i32>;
        let length =
            analyzer.analyze_doc_into_scratch(text.as_bytes(), none, 1 << 20, 255, 255, 65_535, &mut words).unwrap();
        let DocBagScratch { term_bytes, pos_bytes, out, .. } = &words;
        let term = |word: &sift_bm25::analyze::AnalyzedTermSpan| InvTermInput {
            term: &term_bytes[word.term_off as usize..][..usize::from(word.term_len)],
            hash: word.hash,
            tf: word.tf,
            pos: positions.then(|| &pos_bytes[word.pos_off as usize..][..word.pos_len as usize]),
            r#ref: 0,
        };
        buffer.add(*key, &mut out.iter().map(term).collect::<Vec<_>>(), length.into()).unwrap();
    }
    buffer.write(Pages::default(), spec, &work).unwrap()
}

const AMPLE: SearchOptions<'_> = SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None };
/// Every prefix and pattern is gathered, two superblocks at a time.
const SCARCE: SearchOptions<'_> = SearchOptions { max_expansions: 0, budget: 32 << 10, filter: None };

#[test]
fn a_search_finds_what_reading_every_text_finds() {
    for (positions, fields) in [([true; 3], false), ([true, false, true], false), ([true; 3], true), ([false; 3], true)]
    {
        let index = Index::new(positions, fields);
        let mut random = Random(11);
        let dead = Dead(index.texts.keys().copied().filter(|_| random.below(9) == 0).collect());
        let allowed: Vec<_> =
            index.texts.keys().copied().filter(|key| key >> pages::KEY_SHIFT != 1 && random.below(4) == 0).collect();
        let filter = Allowed(allowed);
        let (mut asked, mut found) = (0, 0);
        for i in 0..250 {
            let query = Q::random(&mut random, 1 + i % 3, fields);
            let text = query.text();
            for options in [AMPLE, SCARCE] {
                let (keys, texts) = index.find(&text, &Dead(Default::default()), &options);
                assert_eq!(keys, index.expect(&query, |_| true), "{text}");
                (asked, found) = (asked + texts, found + keys.len());
                let options = SearchOptions { filter: Some(&filter), ..options };
                let (keys, _) = index.find(&text, &dead, &options);
                let counts = |key| !dead.0.contains(&key) && filter.0.binary_search(&key).is_ok();
                assert_eq!(keys, index.expect(&query, counts), "{text}, filtered, with dead documents");
            }
        }
        assert!(found > 100_000, "{found}");
        assert_eq!(asked == 0, positions == [true; 3], "{asked} texts");
    }
}

#[test]
fn common_terms_count_live_keys_once_across_overlapping_segments() {
    let analyzer = Analyzer::new(AnalyzerConfig::new(true, true, Stemmer::builtin(b"").unwrap()));
    let mut texts = Texts::new();
    let segments = [0, 8192].map(|start| {
        let docs: Vec<_> = (start..start + 16384)
            .map(|n: u64| {
                let key = (n / 32) << 16 | (n % 32 + 1);
                (key, "apple bear cat".to_owned())
            })
            .collect();
        let segment = write(&analyzer, &docs, start + 1, false);
        texts.extend(docs);
        segment
    });
    let index = Index { analyzer, texts, segments: segments.into() };
    let dead = Dead([1, (256 << 16) | 3].into_iter().collect());
    for query in ["apple", "apple OR bear OR cat"] {
        assert_eq!(index.find(query, &Dead(Default::default()), &AMPLE).0.len(), 24576);
        let (found, asked) = index.find(query, &dead, &AMPLE);
        assert_eq!(found.len(), 24576 - 2);
        assert_eq!(asked, 0);
    }
}

#[test]
fn texts_are_read_only_where_the_words_of_a_phrase_meet() {
    let index = Index::new([true, false, true], false);
    let none = Dead(Default::default());
    let (phrase, asked) = index.find("\"rare zebra\"", &none, &AMPLE);
    let (both, no_text) = index.find("rare AND zebra", &none, &AMPLE);
    let in_second = |keys: &[u64]| {
        keys.iter().filter(|&&key| index.segments[1].0.sb_lo <= (key >> pages::KEY_SHIFT) as u32).count()
    };
    assert!(!phrase.is_empty() && asked >= in_second(&phrase) / 3 && asked < both.len());
    assert_eq!(no_text, 0);
}

#[test]
fn queries_that_cannot_be_read_say_why() {
    let index = Index::new([true; 3], true);
    let read =
        |query: &[u8]| read_query(query, &index.analyzer, &QueryLimits::default()).map(|_| ()).unwrap_err().to_string();
    for (query, why) in [
        (&b"(apple"[..], "sift query"),
        (b"/a(b/", "invalid regular expression: parentheses () not balanced at position 1"),
        (b"/(a)\\1/", "back-references are not supported in a regular expression at position 1"),
        (b"nope:apple", "unknown field \"nope\""),
        (b"\xff", "invalid byte sequence for encoding \"UTF8\""),
    ] {
        assert!(read(query).contains(why), "{}", read(query));
    }
}
