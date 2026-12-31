#[path = "../../sift-bm25/tests/dictionary/mod.rs"]
mod dictionary;
#[path = "../../sift-bm25/tests/stored/mod.rs"]
#[allow(dead_code, reason = "the documents come from here")]
mod stored;
#[path = "../../sift-bm25/tests/written/mod.rs"]
#[allow(dead_code, reason = "the values come from here")]
mod written;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use dictionary::{Terms, sections, segment_of};
use sift_bm25::read::{Liveness, Segment, SegmentMeta};
use sift_bm25::segment::masks::{OffsetMask, PageMask};
use sift_host::SiftError;
use sift_page::MemPages;
use sift_sqlite::facets::{FacetSegment, Facets, Matches, facets};
use stored::{Docs, Rng, docmap};

type Doc = (u32, u8, u16);

struct Dead(BTreeSet<Doc>);

impl Liveness for Dead {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.0.range((sb, 0, 0)..(sb + 1, 0, 0)).next().is_none())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        let listed = (0..=255u8).filter(|p| pages[usize::from(*p) / 64] >> (p % 64) & 1 != 0);
        for (page, row) in listed.zip(rows) {
            for &(_, _, o) in self.0.range((sb, page, 0)..=(sb, page, u16::MAX)) {
                row[usize::from(o) / 64] &= !(1 << (o % 64));
            }
        }
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.0.len() as u64)
    }
}

/// One segment of a facet table: its documents have a value each, some of them are dead.
struct Stored {
    pages: MemPages,
    meta: SegmentMeta,
    values: BTreeMap<Doc, String>,
    dead: BTreeSet<Doc>,
}

fn random_segment(rng: &mut Rng, most: u64, format: u8, kill: u64) -> Stored {
    let (mut docs, mut values, mut terms) = (Docs::new(), BTreeMap::new(), Terms::new());
    for sb in [2, 3, 7] {
        for _ in 0..=rng.below(most) {
            let doc = (sb, rng.below(256) as u8, rng.below(32) as u16);
            let most = [3, 40, 2000][rng.below(3) as usize];
            let value = format!("v{}", rng.below(most));
            docs.insert(doc, [1, 1, 0]);
            values.insert(doc, value);
        }
    }
    for (&(sb, page, offset), value) in &values {
        let key = (u64::from(sb) << 8 | u64::from(page)) << 16 | (u64::from(offset) + 1);
        terms.entry(value.clone().into_bytes()).or_default().insert(key, (1, vec![0]));
    }
    let start = docmap(&docs, format > 5).len();
    let (pages, meta) = segment_of(&docs, &sections(&terms, format, start), format);
    let dead = docs.keys().copied().filter(|_| kill > 0 && rng.below(kill) == 0).collect();
    Stored { pages, meta, values, dead }
}

fn random_matches(rng: &mut Rng, share: u64) -> (Matches, BTreeSet<Doc>) {
    let (mut matches, mut found) = (Matches::default(), BTreeSet::new());
    for (sb, page) in [1, 2, 3, 5, 7, 9].into_iter().flat_map(|sb| (0..=255u8).map(move |page| (sb, page))) {
        let rows = if rng.below(share) == 0 { rng.below(1 << 32) as u32 } else { 0 };
        if rows != 0 {
            matches.add(sb << 8 | u32::from(page), rows);
            found.extend((0..32).filter(|o| rows >> o & 1 != 0).map(|o| (sb, page, o)));
        }
    }
    (matches, found)
}

fn expected(segments: &[Stored], found: &BTreeSet<Doc>) -> Vec<(Vec<u8>, u64)> {
    let mut counts = BTreeMap::<_, u64>::new();
    for segment in segments {
        for (doc, value) in segment.values.iter().filter(|(doc, _)| found.contains(doc)) {
            if !segment.dead.contains(doc) {
                *counts.entry(value.clone().into_bytes()).or_default() += 1;
            }
        }
    }
    let mut counts = counts.into_iter().collect::<Vec<_>>();
    counts.sort_by_key(|(_, count)| Reverse(*count));
    counts
}

fn count(
    segments: &[Stored],
    matches: &Matches,
    limit: Option<usize>,
    every: bool,
    budget: usize,
) -> Result<Facets, SiftError> {
    let mut opened = Vec::new();
    for Stored { pages, meta, dead, .. } in segments {
        opened.push(FacetSegment::new(Segment::new(pages.clone(), meta)?, Dead(dead.clone())));
    }
    facets(matches, &mut opened, limit, every, budget)
}

#[test]
fn values_are_counted_and_ranked_at_any_limit() {
    let mut rng = Rng(0xFACE);
    for (round, most) in [5, 300, 4000].into_iter().cycle().take(12).enumerate() {
        let format = [1, 6, 11][round / 3 % 3];
        let segments = (0..round % 4 + 1).map(|i| random_segment(&mut rng, most, format, i as u64 * 2));
        let segments = segments.collect::<Vec<_>>();
        for share in [1, 6, 200] {
            let (matches, found) = random_matches(&mut rng, share);
            assert_eq!(matches.total(), found.len() as u64);
            let want = expected(&segments, &found);
            let total = want.iter().map(|(_, count)| count).sum::<u64>();
            for limit in [None, Some(0), Some(1), Some(3), Some(100_000)] {
                for every in [false, true] {
                    let got = count(&segments, &matches, limit, every, 1 << 30).unwrap();
                    let kept = &want[..limit.unwrap_or(want.len()).min(want.len())];
                    assert!(got.values == kept, "round {round}, 1/{share}, {limit:?}, {every}");
                    if every || limit.is_none() {
                        assert_eq!(got.counted, total);
                    }
                }
            }
        }
    }
}

#[test]
fn too_little_memory_is_an_error_that_names_the_setting() {
    let segments = [random_segment(&mut Rng(4), 4000, 1, 0)];
    let (matches, _) = random_matches(&mut Rng(5), 1);
    let refused = count(&segments, &matches, Some(3), false, 64 << 10).unwrap_err().to_string();
    assert!(refused.contains("more than sift_work_mem() (64 kB)"), "{refused}");
}

#[test]
fn without_segments_or_matches_nothing_is_counted() {
    let (matches, _) = random_matches(&mut Rng(5), 6);
    assert_eq!(count(&[], &matches, None, true, 1 << 20).unwrap(), Facets::default());
    let segments = [random_segment(&mut Rng(4), 30, 11, 2)];
    assert_eq!(count(&segments, &Matches::default(), None, true, 1 << 20).unwrap(), Facets::default());
}
