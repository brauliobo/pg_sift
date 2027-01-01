mod pages;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use pages::{Dead, Pages, Work};
use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::{AnalyzedTermSpan, Analyzer, AnalyzerConfig, DocBagScratch, Stemmer};
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::query::{QueryLimits, read_query};
use sift_bm25::read::{
    DocCache, Hit, RankOptions, RankVerify, Ranked, Scoring, SearchOptions, Segment, SegmentMeta, Verdict,
};
use sift_bm25::write::{InvertedBuffer, SegmentSpec, WriteLimits};
use sift_host::SiftError;

const FIELD_SEPARATOR: char = '\u{1d}';

struct Corpus {
    analyzer: Analyzer,
    segments: Vec<(Pages, CSiftSegEntry, SegmentMeta)>,
    texts: BTreeMap<u64, String>,
    dead: BTreeSet<u64>,
    k1: f32,
    b: f32,
}

impl Corpus {
    fn build(docs: &[(u64, String)], positions: bool, fields: &[&str], dead: Vec<u64>) -> Self {
        let mut config = AnalyzerConfig::new(true, true, Stemmer::builtin(b"").unwrap());
        config.accent_fold = false;
        config.fields = fields.iter().map(|&f| f.to_owned()).collect();
        config.refresh_hash();
        let mut analyzer = Analyzer::new(config);
        analyzer.set_positions(positions);
        let (k1, b) = (1.2_f32, 0.75_f32);
        let spec = SegmentSpec {
            superblock: sift_bm25::write::SuperblockSize::<{ sift_bm25::SIFT_SB_SHIFT }>,
            generation: 1,
            format: 11,
            positions,
            k1,
            b,
            fields: fields.len(),
            attributes: Default::default(),
            limits: WriteLimits::for_format(11),
        };

        // Split documents across two segments so multi-segment IDF/avgdl/merging is always exercised.
        let mid = docs.len() / 2;
        let mut segments = Vec::new();
        let mut texts = BTreeMap::new();
        for (idx, chunk) in [&docs[..mid], &docs[mid..]].iter().enumerate() {
            if chunk.is_empty() {
                continue;
            }
            let mut seg_spec = spec;
            seg_spec.generation = (idx + 1) as u64;
            let work = Work::new(64 << 20);
            let mut words = DocBagScratch::default();
            let mut buf = InvertedBuffer::new(&seg_spec, work.budget).unwrap();
            for (key, text) in *chunk {
                texts.insert(*key, text.clone());
                let none = None::<&mut fn(&mut [u8], usize) -> i32>;
                let length = analyzer
                    .analyze_doc_into_scratch(text.as_bytes(), none, 1 << 20, 255, 255, 65_535, &mut words)
                    .unwrap();
                let DocBagScratch { term_bytes, pos_bytes, out, .. } = &words;
                let term = |word: &AnalyzedTermSpan| InvTermInput {
                    term: &term_bytes[word.term_off as usize..][..usize::from(word.term_len)],
                    hash: word.hash,
                    tf: word.tf,
                    pos: positions.then(|| &pos_bytes[word.pos_off as usize..][..word.pos_len as usize]),
                    r#ref: 0,
                };
                buf.add(*key, &mut out.iter().map(term).collect::<Vec<_>>(), length.into()).unwrap();
            }
            let (entry, pages) = buf.write(Pages::default(), seg_spec, &work).unwrap();
            let meta = SegmentMeta::open(&pages, &entry).unwrap();
            segments.push((pages, entry, meta));
        }

        Self { analyzer, segments, texts, dead: dead.into_iter().collect(), k1, b }
    }

    fn rank(
        &self,
        query_text: &str,
        limit: Option<u64>,
        with_ties: bool,
        max_expansions: usize,
        reject: &HashSet<u64>,
    ) -> Vec<Hit> {
        let query = [read_query(query_text.as_bytes(), &self.analyzer, &QueryLimits::default()).unwrap()];
        let options = RankOptions {
            search: SearchOptions { max_expansions, budget: 1 << 20, filter: None },
            scoring: Scoring { k1: self.k1, b: self.b },
            limit,
            with_ties,
        };
        let caches: Vec<_> = self.segments.iter().map(|_| Arc::new(DocCache::new(1 << 20))).collect();
        let run = |cached: bool| {
            let parts: Vec<_> = self
                .segments
                .iter()
                .zip(&caches)
                .map(|((pages, _, meta), cache)| {
                    let seg = Segment::new(pages, meta).unwrap();
                    let seg = if cached { seg.with_doc_cache(Arc::clone(cache)) } else { seg };
                    (seg, Dead(self.dead.clone()))
                })
                .collect();
            let mut ranked = Ranked::new(parts, &query, &self.analyzer, &options).unwrap();
            let mut verify = MapVerify { texts: &self.texts, reject };
            let mut out = Vec::new();
            while let Some(hit) = ranked.next(&mut verify).unwrap() {
                out.push(hit);
            }
            ranked.release();
            out
        };
        let expected = run(false);
        assert_eq!(run(true), expected, "cold cache: {query_text}");
        assert_eq!(run(true), expected, "warm cache: {query_text}");
        expected
    }
}

struct MapVerify<'a> {
    texts: &'a BTreeMap<u64, String>,
    reject: &'a HashSet<u64>,
}

impl RankVerify for MapVerify<'_> {
    fn row(
        &mut self,
        key: u64,
        text: Option<&mut dyn FnMut(&[u8]) -> Result<bool, SiftError>>,
    ) -> Result<Verdict, SiftError> {
        if self.reject.contains(&key) {
            return Ok(Verdict::Reject);
        }
        if let Some(check) = text {
            let Some(doc) = self.texts.get(&key) else {
                return Ok(Verdict::Reject);
            };
            if !check(doc.as_bytes())? {
                return Ok(Verdict::Reject);
            }
        }
        Ok(Verdict::Keep(key))
    }
}

fn doc_key(sb: u32, page: u8, off: u16) -> u64 {
    ((u64::from(sb) << 8 | u64::from(page)) << 16) | u64::from(off)
}

#[test]
fn topk_matches_all_hits_prefix_and_widening() {
    let mut docs = Vec::new();
    let vocab = ["apple", "apply", "april", "banana", "berry", "cherry", "date", "fig"];
    for i in 0..400_u32 {
        let sb = i / 100;
        let page = ((i % 100) / 4) as u8;
        let off = ((i % 4) + 1) as u16;
        let mut words = Vec::new();
        words.push(vocab[(i as usize) % vocab.len()]);
        if i % 3 == 0 {
            words.push("apple");
            words.push("apple");
        }
        if i % 5 == 0 {
            words.push("banana");
        }
        if i % 7 == 0 {
            words.push("apple");
            words.push("banana");
        }
        if i % 11 == 0 {
            words.push("apply");
            words.push("april");
        }
        docs.push((doc_key(sb, page, off), words.join(" ")));
    }

    let dead = vec![docs[0].0, docs[15].0, docs[210].0];
    let corpus = Corpus::build(&docs, true, &[], dead);
    let none = HashSet::new();

    for q in [
        "apple",
        "apple AND banana",
        "apple OR banana",
        "apple^2 OR banana",
        "\"apple banana\"",
        "\"apple banana\" OR cherry",
        "app*",
        "apple NOT banana",
        "NOT apple",
    ] {
        let all = corpus.rank(q, None, false, 512, &none);
        let top10 = corpus.rank(q, Some(10), false, 512, &none);
        assert_eq!(top10.len(), all.len(), "widening must reach all hits for {q}");
        assert_eq!(top10, all, "order and scores must match for {q}");
        for w in all.windows(2) {
            assert!(
                w[0].score > w[1].score || (w[0].score == w[1].score && w[0].visible < w[1].visible),
                "hits not sorted for {q}: {:?} before {:?}",
                w[0],
                w[1]
            );
        }
        // Wide expansion (max_expansions = 1) must produce identical scores and order.
        let wide = corpus.rank(q, Some(10), false, 1, &none);
        assert_eq!(wide, all, "wide expansion must match for {q}");
    }

    // Rejected hits must be skipped cleanly and replaced by the next best hits.
    let all = corpus.rank("apple OR banana", None, false, 512, &none);
    let reject: HashSet<u64> = all.iter().take(5).map(|h| h.key).collect();
    let after = corpus.rank("apple OR banana", Some(3), false, 512, &reject);
    let expected: Vec<Hit> = all.into_iter().filter(|h| !reject.contains(&h.key)).collect();
    assert_eq!(after, expected);
}

#[test]
fn phrases_without_positions_and_fields_agree() {
    let mut docs = Vec::new();
    for i in 0..120_u32 {
        let key = doc_key(i / 60, ((i % 60) / 4) as u8, ((i % 4) + 1) as u16);
        let title = if i % 4 == 0 {
            "red fox"
        } else if i % 4 == 1 {
            "fox red"
        } else {
            "blue bird"
        };
        let body = if i % 3 == 0 { "red fox jumps" } else { "green tree" };
        docs.push((key, format!("{title}{FIELD_SEPARATOR}{body}")));
    }

    let with_pos = Corpus::build(&docs, true, &["title", "body"], Vec::new());
    let no_pos = Corpus::build(&docs, false, &["title", "body"], Vec::new());
    let none = HashSet::new();

    for q in ["title:\"red fox\"", "\"red fox\" OR bird", "title:red^3 OR body:tree"] {
        let a = with_pos.rank(q, None, false, 512, &none);
        let b = no_pos.rank(q, None, false, 512, &none);
        assert_eq!(a.len(), b.len(), "count mismatch for {q}");
        for (ha, hb) in a.iter().zip(&b) {
            assert_eq!(ha.key, hb.key, "key order mismatch for {q}");
            assert!((ha.score - hb.score).abs() < 1e-5, "score mismatch for {q}: {ha:?} vs {hb:?}");
        }
    }
}

#[test]
fn optional_phrase_missing_word_and_out_of_order_units() {
    // Segment 1 (sb 0) has "alpha" + "beta" (not adjacent) and "gamma".
    // Segment 2 (sb 5) has "alpha", "beta", "delta" (high tf so its unit sorts first, but no "gamma").
    let mut docs = Vec::new();
    docs.push((doc_key(0, 0, 1), "alpha beta gamma".to_owned()));
    docs.push((doc_key(0, 0, 2), "alpha other beta".to_owned()));
    docs.push((doc_key(5, 0, 1), "alpha alpha alpha delta".to_owned()));
    docs.push((doc_key(5, 0, 2), "alpha beta".to_owned()));
    let corpus = Corpus::build(&docs, true, &[], Vec::new());
    let none = HashSet::new();

    // Phrase "alpha beta gamma" only exists in sb 0, even though sb 5 has higher tf for "alpha".
    let hits = corpus.rank("\"alpha beta gamma\"", Some(5), false, 512, &none);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key, doc_key(0, 0, 1));

    // Optional phrase "beta nonexistent" must contribute 0 score (never match docs containing only "beta").
    let with_opt = corpus.rank("alpha AND (delta OR \"beta nonexistent\")", None, false, 512, &none);
    let plain = corpus.rank("alpha AND delta", None, false, 512, &none);
    assert_eq!(with_opt, plain);
}

#[test]
fn opened_postings_count_each_list_once_across_segments() {
    let docs = [(1, "red red blue".into()), (2, "red".into()), (3, "blue".into()), (4, "red green".into())];
    for positions in [false, true] {
        let corpus = Corpus::build(&docs, positions, &[], vec![]);
        let options = RankOptions {
            search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None },
            scoring: Scoring::default(),
            limit: Some(1),
            with_ties: false,
        };
        for (text, total) in [("red", 3), ("red OR blue", 5), ("red NOT blue", 5), ("r*", 3), ("\"red blue\"", 5)] {
            let query = read_query(text.as_bytes(), &corpus.analyzer, &QueryLimits::default()).unwrap();
            let parts = corpus
                .segments
                .iter()
                .map(|(pages, _, meta)| (Segment::new(pages, meta).unwrap(), Dead(BTreeSet::new())));
            let ranked = Ranked::new(parts, &[query], &corpus.analyzer, &options).unwrap();
            assert_eq!(ranked.postings(), total, "{text}, positions={positions}");
        }
    }
}

#[test]
fn binding_live_statistics_and_pending_terms_matches_a_compacted_index() {
    use sift_bm25::read::{PendingHit, RankBinding};
    let a = doc_key(0, 1, 1);
    let b = doc_key(0, 2, 1);
    let c = doc_key(1, 1, 1);
    let d = doc_key(1, 2, 1);
    let first = (a, "apple banana".to_owned());
    let last = (d, "apricot".to_owned());
    let stored =
        Corpus::build(&[first.clone(), (b, "apple apple apple apple".into()), last.clone()], true, &[], vec![b]);
    let compact = Corpus::build(&[first, (c, "apple apple banana".into()), last], true, &[], vec![]);
    let reject = HashSet::new();
    for q in ["apple", "ap*"] {
        let queries = [read_query(q.as_bytes(), &stored.analyzer, &QueryLimits::default()).unwrap()];
        let parts = stored
            .segments
            .iter()
            .map(|(pages, _, meta)| (Segment::new(pages, meta).unwrap(), Dead(stored.dead.clone())));
        let options = RankOptions {
            search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None },
            scoring: Scoring::default(),
            limit: Some(1),
            with_ties: false,
        };
        let binding = RankBinding {
            documents: 3,
            sum_dl: 6,
            field_documents: 0,
            field_sums: &[],
            frequencies: &[(b"apple", 2), (b"apricot", 1)],
            pending: &[PendingHit { key: c, length: 3, fields: &[], terms: &[(0, 2)], needs_text: false }],
        };
        let mut ranked = Ranked::bind(parts, &queries, &stored.analyzer, &options, Some(&binding), ()).unwrap();
        let mut verify = MapVerify { texts: &stored.texts, reject: &reject };
        let mut hits = Vec::new();
        while let Some(hit) = ranked.next(&mut verify).unwrap() {
            hits.push(hit);
        }
        assert_eq!(hits, compact.rank(q, Some(1), false, 512, &reject), "{q}");
    }
}

#[test]
fn binding_live_pending_phrase_filters_and_visibility() {
    use sift_bm25::read::{Filter, PendingHit, RankBinding};
    use sift_bm25::segment::masks::{OffsetMask, PageMask};

    struct FirstPage;
    impl Filter for FirstPage {
        fn next(&self, sb: u32) -> Option<u32> {
            (sb == 0).then_some(0)
        }
        fn retain(&self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
            assert_eq!(sb, 0);
            assert_eq!(pages[0], 6);
            assert_eq!(rows[0][0], 7);
            rows[1].fill(0);
            Ok(())
        }
    }

    let keys = [doc_key(0, 1, 1), doc_key(0, 1, 2), doc_key(0, 1, 3), doc_key(0, 2, 1), doc_key(1, 1, 1)];
    let docs: Vec<_> = keys
        .iter()
        .enumerate()
        .map(|(i, &key)| {
            let title = if i == 1 { "fox red" } else { "red fox" };
            (key, format!("{title}{FIELD_SEPARATOR}in the woods"))
        })
        .collect();
    let compact = Corpus::build(&docs, true, &["title", "body"], vec![]);
    let queries = [read_query(b"title:\"red fox\"", &compact.analyzer, &QueryLimits::default()).unwrap()];
    let options = RankOptions {
        search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: Some(&FirstPage) },
        scoring: Scoring::default(),
        limit: Some(1),
        with_ties: true,
    };
    let pending =
        keys.map(|key| PendingHit { key, length: 5, fields: &[2, 3], terms: &[(0, 1), (1, 1)], needs_text: true });
    let encoded = |term| sift_bm25::analyze::term_encode_field_lim(1, term, true, 255);
    let binding = RankBinding {
        documents: 5,
        sum_dl: 25,
        field_documents: 5,
        field_sums: &[10, 15],
        frequencies: &[(&encoded(b"fox"), 5), (&encoded(b"red"), 5)],
        pending: &pending,
    };
    let empty = std::iter::empty::<(Segment<&Pages, &SegmentMeta>, Dead)>();
    let mut ranked = Ranked::bind(empty, &queries, &compact.analyzer, &options, Some(&binding), ()).unwrap();
    assert!(!ranked.is_decided());
    let mut verify = MapVerify { texts: &compact.texts, reject: &HashSet::from([keys[0]]) };
    let expected = compact.rank("title:\"red fox\"", None, false, 512, &HashSet::from([keys[0], keys[3], keys[4]]));
    assert_eq!(expected.len(), 1);
    assert_eq!(ranked.next(&mut verify).unwrap(), Some(expected[0]));
    assert_eq!(ranked.next(&mut verify).unwrap(), None);
}

#[test]
fn binding_live_interrupts_during_expansion_and_search() {
    use sift_bm25::read::RankControl;
    use std::cell::Cell;

    struct Stop<'a>(&'a Cell<usize>);
    impl RankControl for Stop<'_> {
        type Spill = core::convert::Infallible;
        fn spill(&self) -> Option<Self::Spill> {
            None
        }
        fn check(&self) -> Result<(), SiftError> {
            if self.0.get() == 0 {
                return Err(SiftError::invalid("cancelled"));
            }
            self.0.set(self.0.get() - 1);
            Ok(())
        }
    }
    let corpus = Corpus::build(&[(1, "apple apricot".into()), (2, "apples apple".into())], true, &[], vec![]);
    let options = RankOptions {
        search: SearchOptions { max_expansions: 1, budget: 1 << 20, filter: None },
        scoring: Scoring::default(),
        limit: Some(1),
        with_ties: false,
    };
    let query = [read_query(b"ap*", &corpus.analyzer, &QueryLimits::default()).unwrap()];
    let remaining = Cell::new(1);
    let open = || {
        let segments =
            corpus.segments.iter().map(|(pages, _, meta)| (Segment::new(pages, meta).unwrap(), Dead(BTreeSet::new())));
        Ranked::bind(segments, &query, &corpus.analyzer, &options, None, Stop(&remaining))
    };
    assert!(open().is_err());
    remaining.set(usize::MAX);
    let mut ranked = open().unwrap();
    remaining.set(0);
    let mut verify = MapVerify { texts: &corpus.texts, reject: &HashSet::new() };
    assert!(ranked.next(&mut verify).is_err());
    ranked.release();
}

#[test]
fn binding_live_spill_keeps_ties_and_widens_after_in_memory_round() {
    use sift_bm25::read::{RankControl, RankSpill};
    use std::cell::Cell;
    struct Budget<'a>(&'a Cell<usize>);
    struct Sort<'a>(&'a Cell<usize>, Vec<Hit>);
    impl<'a> RankControl for Budget<'a> {
        type Spill = Sort<'a>;
        fn check(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn spill(&self) -> Option<Self::Spill> {
            Some(Sort(self.0, vec![]))
        }
    }
    impl RankSpill for Sort<'_> {
        fn capacity(&self) -> usize {
            3
        }
        fn put(&mut self, hits: &[Hit]) -> Result<(), SiftError> {
            assert!(hits.len() <= self.capacity());
            self.0.set(self.0.get() + hits.len());
            self.1.extend_from_slice(hits);
            Ok(())
        }
        fn finish(&mut self) -> Result<(), SiftError> {
            self.1.sort_unstable_by(|a, b| a.score.total_cmp(&b.score).then(b.visible.cmp(&a.visible)));
            Ok(())
        }
        fn next(&mut self) -> Result<Option<Hit>, SiftError> {
            Ok(self.1.pop())
        }
    }
    let docs: Vec<_> = (1..=40).map(|i| (i, if i % 3 == 0 { "red red".into() } else { "red".into() })).collect();
    let corpus = Corpus::build(&docs, true, &[], vec![]);
    let queries = [read_query(b"red", &corpus.analyzer, &QueryLimits::default()).unwrap()];
    let reject = HashSet::from([3, 5]);
    for (limit, with_ties) in [(None, false), (Some(2), false), (Some(2), true), (Some(8), true)] {
        let expected = corpus.rank("red", limit, with_ties, 512, &reject);
        let options = RankOptions {
            search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None },
            scoring: Scoring::default(),
            limit,
            with_ties,
        };
        let written = Cell::new(0);
        let parts = corpus.segments.iter().map(|(p, _, m)| (Segment::new(p, m).unwrap(), Dead(BTreeSet::new())));
        let mut ranked = Ranked::bind(parts, &queries, &corpus.analyzer, &options, None, Budget(&written)).unwrap();
        let mut verify = MapVerify { texts: &corpus.texts, reject: &reject };
        assert_eq!(ranked.max_score(&mut verify).unwrap(), expected[0].score);
        let mut hits = vec![];
        while let Some(hit) = ranked.next(&mut verify).unwrap() {
            hits.push(hit);
        }
        assert!(written.get() > 0);
        assert_eq!(hits, expected);
    }
}

#[test]
fn binding_live_workers_share_units_and_resume_without_duplicates() {
    use sift_bm25::read::RankWork;
    let docs: Vec<_> =
        (0..96).map(|i| (doc_key(i, 0, 1), if i % 3 == 0 { "red red".into() } else { "red".into() })).collect();
    let corpus = Corpus::build(&docs, true, &[], vec![docs[0].0]);
    let reject = HashSet::from([docs[3].0, docs[6].0]);
    let expected = corpus.rank("red", None, false, 512, &reject);
    for workers in [1, 4] {
        let work = RankWork::default();
        let open = || {
            let analyzer = &corpus.analyzer;
            let options = RankOptions {
                search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None },
                scoring: Scoring::default(),
                limit: Some(7),
                with_ties: false,
            };
            let query = [read_query(b"red", analyzer, &QueryLimits::default()).unwrap()];
            let parts =
                corpus.segments.iter().map(|(p, _, m)| (Segment::new(p, m).unwrap(), Dead(corpus.dead.clone())));
            Ranked::new(parts, &query, analyzer, &options).unwrap()
        };
        let run = || {
            let mut ranked = open();
            assert!(ranked.can_share());
            let mut verify = MapVerify { texts: &corpus.texts, reject: &reject };
            ranked.first_round(&mut verify, &work).unwrap()
        };
        let mut hits: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..workers).map(|_| s.spawn(run)).collect();
            jobs.into_iter().flat_map(|job| job.join().unwrap()).collect()
        });
        hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.visible.cmp(&b.visible)));
        hits.truncate(7);
        assert_eq!(hits, expected[..7]);
        let mut leader = open();
        leader.resume(hits).unwrap();
        let mut verify = MapVerify { texts: &corpus.texts, reject: &reject };
        let mut all = vec![];
        while let Some(hit) = leader.next(&mut verify).unwrap() {
            all.push(hit);
        }
        assert_eq!(all, expected);
    }
}

#[test]
fn ranked_phrase_skips_position_pages_after_top_k_is_decided() {
    use sift_host::BlockNo;
    use sift_page::{Fork, PageAt, PageSource};
    use std::cell::Cell;

    #[derive(Clone, Copy)]
    struct Counted<'a>(&'a Pages, &'a Cell<usize>);
    impl<'a> PageSource for Counted<'a> {
        type Page = pages::Page<'a>;
        fn blocks(&self, fork: Fork) -> Result<u32, SiftError> {
            self.0.blocks(fork)
        }
        fn first_block(&self) -> u32 {
            self.0.first_block()
        }
        fn pin(&self, at: PageAt) -> Result<Self::Page, SiftError> {
            self.1.set(self.1.get() + 1);
            self.0.pin(at)
        }
        fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError> {
            self.0.prefetch(fork, blocks)
        }
        fn misses(&self) -> u64 {
            0
        }
    }
    let docs: Vec<_> =
        (0..30000).map(|i| (doc_key(0, (i / 150) as u8, (i % 150 + 1) as u16), "c1 c2 c3 c4".to_owned())).collect();
    let corpus = Corpus::build(&docs, true, &[], vec![]);
    let query = [read_query(b"\"c1 c2 c3 c4\"", &corpus.analyzer, &QueryLimits::default()).unwrap()];
    let run = |limit| {
        let pins = Cell::new(0);
        let segments = corpus
            .segments
            .iter()
            .map(|(pages, _, meta)| (Segment::new(Counted(pages, &pins), meta).unwrap(), Dead(BTreeSet::new())));
        let options = RankOptions {
            search: SearchOptions { max_expansions: 512, budget: 1 << 20, filter: None },
            scoring: Scoring::default(),
            limit,
            with_ties: false,
        };
        let mut ranked = Ranked::new(segments, &query, &corpus.analyzer, &options).unwrap();
        let mut verify = MapVerify { texts: &corpus.texts, reject: &HashSet::new() };
        let hits: Vec<_> = (0..25).map(|_| ranked.next(&mut verify).unwrap().unwrap()).collect();
        (hits, pins.get())
    };
    let (all, full) = run(None);
    let (top, bounded) = run(Some(25));
    assert_eq!(top, all);
    assert!(bounded < full, "top-k pinned {bounded} pages, full scan pinned {full}");
}
