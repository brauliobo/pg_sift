use core::cmp::Reverse;
use core::fmt;
use core::ops::Range;
use std::collections::BinaryHeap;

use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::read::{GroupRows, Liveness, Segment, SegmentMeta, TermInfo};
use sift_bm25::segment::masks::{OffsetMask, PageMask, has_page};
use sift_host::SiftError;
use sift_page::PageSource;

/// The documents a query found, by superblock. A page of a table holds rows 1 to 32, so its mask has 32 bits.
#[derive(Debug, Default)]
pub struct Matches {
    superblocks: Vec<MatchedPages>,
    rows: Vec<u32>,
    total: u64,
}

#[derive(Debug)]
struct MatchedPages {
    sb: u32,
    pages: PageMask,
    /// How many of its pages come before each word of `pages`.
    before: [u16; 4],
    rows: Range<usize>,
}

impl Matches {
    /// Adds the matches of a page. Pages come in ascending order.
    pub fn add(&mut self, block: u32, rows: u32) {
        let (sb, page) = (block >> 8, block as usize % 256);
        if self.superblocks.last().is_none_or(|last| last.sb != sb) {
            let rows = self.rows.len()..self.rows.len();
            self.superblocks.push(MatchedPages { sb, pages: PageMask::default(), before: [0; 4], rows });
        }
        self.rows.push(rows);
        self.total += u64::from(rows.count_ones());
        if let Some(last) = self.superblocks.last_mut() {
            last.pages[page / 64] |= 1 << (page % 64);
            last.before[page / 64 + 1..].iter_mut().for_each(|before| *before += 1);
            last.rows.end = self.rows.len();
        }
    }

    pub const fn total(&self) -> u64 {
        self.total
    }

    pub fn memory(&self) -> usize {
        size_of_val(&self.superblocks[..]) + size_of_val(&self.rows[..])
    }
}

/// The matches of a superblock that a segment has: all of them, or those that live in it.
enum View {
    NotRead,
    All,
    Live(Box<[u32]>),
}

/// A segment of the facet table, whose terms are the values.
pub struct FacetSegment<'m, S: PageSource, L> {
    segment: Segment<S, &'m SegmentMeta>,
    live: L,
    views: Vec<View>,
}

impl<S: PageSource, L> fmt::Debug for FacetSegment<'_, S, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FacetSegment").field("segment", &self.segment).finish_non_exhaustive()
    }
}

impl<'m, S: PageSource + Clone, L: Liveness> FacetSegment<'m, S, L> {
    pub const fn new(segment: Segment<S, &'m SegmentMeta>, live: L) -> Self {
        Self { segment, live, views: Vec::new() }
    }

    /// How many of the matches have the term. Superblocks without matches are not decoded.
    fn count(&mut self, matches: &Matches, meta: DecodedTermMeta) -> Result<u64, SiftError> {
        let Self { segment, live, views } = self;
        views.resize_with(matches.superblocks.len(), || View::NotRead);
        let mut postings = segment.postings_here(TermInfo { meta, inline_positions: Vec::new() })?;
        let (mut at, mut count) = (0, 0);
        while let Some(wanted) = matches.superblocks.get(at) {
            let Some(group) = postings.seek(wanted.sb)? else { break };
            let group = group.documents();
            at += matches.superblocks[at..].partition_point(|found| found.sb < group.sb);
            if let Some(found) = matches.superblocks.get(at).filter(|found| found.sb == group.sb) {
                if matches!(views[at], View::NotRead) {
                    views[at] = View::read(live, matches, found)?;
                }
                let live_rows = match &views[at] {
                    View::Live(rows) => rows,
                    _ => &matches.rows[found.rows.clone()],
                };
                count += shared(&group, found, live_rows);
                at += 1;
            }
        }
        Ok(count)
    }
}

impl View {
    fn read(live: &mut impl Liveness, matches: &Matches, found: &MatchedPages) -> Result<Self, SiftError> {
        if live.is_clean(found.sb)? {
            return Ok(Self::All);
        }
        let wide = |&row: &u32| -> OffsetMask { [row.into(), 0, 0, 0, 0, 0, 0, 0] };
        let mut rows = matches.rows[found.rows.clone()].iter().map(wide).collect::<Vec<_>>();
        live.retain(found.sb, &found.pages, &mut rows)?;
        Ok(Self::Live(rows.iter().map(|row| row[0] as u32).collect()))
    }
}

/// Documents of the group that are also in `rows`, the masks of the pages in `found`.
fn shared(group: &GroupRows<'_>, found: &MatchedPages, rows: &[u32]) -> u64 {
    let mut count = 0;
    for (page, row) in group.pages() {
        if !has_page(&found.pages, page) {
            continue;
        }
        let earlier = found.pages[page / 64] & ((1 << (page % 64)) - 1);
        let wanted = rows[usize::from(found.before[page / 64]) + earlier.count_ones() as usize];
        let stored = match *row {
            [a, b, c, d, ..] => u32::from_le_bytes([a, b, c, d]),
            [a, b] => u16::from_le_bytes([a, b]).into(),
            [a] => a.into(),
            _ => 0,
        };
        count += u64::from((stored & wanted).count_ones());
    }
    count
}

/// A term of one segment. A facet does not ask for positions, so those in the dictionary are left there.
struct Entry {
    name: Range<usize>,
    segment: usize,
    meta: DecodedTermMeta,
}

/// The entries of a value, by their number, and the most matches it can have.
struct Value<'e> {
    entries: &'e [u32],
    bound: u64,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Facets {
    /// The values with their number of matches: most first, then the smaller value.
    pub values: Vec<(Vec<u8>, u64)>,
    /// Matches that have a value. Only the values that could be in the answer count when `every` was not asked for.
    pub counted: u64,
}

pub(crate) fn check_budget(bytes: usize, budget: usize) -> Result<(), SiftError> {
    if bytes <= budget {
        return Ok(());
    }
    let (needed, limit) = (bytes.div_ceil(1024), budget / 1024);
    Err(SiftError::limit(
        format!("sift_facets needs {needed} kB, more than sift_work_mem() ({limit} kB)"),
        "Raise sift_work_mem(), or a narrower query.".to_owned(),
    ))
}

/// Counts the matches of each value and keeps the best `limit` of them. `every` counts all values, whether they can
/// be in the answer or not. Fails when the matches and the values take more than `budget` bytes.
pub fn facets<S: PageSource + Clone, L: Liveness>(
    matches: &Matches,
    segments: &mut [FacetSegment<'_, S, L>],
    limit: Option<usize>,
    every: bool,
    budget: usize,
) -> Result<Facets, SiftError> {
    let terms = segments.iter().map(|segment| segment.segment.meta().header.nterms as usize).sum::<usize>();
    let held = matches.memory().saturating_add(terms.saturating_mul(size_of::<Entry>()));
    check_budget(held, budget)?;
    let (mut names, mut entries) = (Vec::new(), Vec::with_capacity(terms));
    for (at, segment) in segments.iter_mut().enumerate() {
        let mut terms = segment.segment.terms()?;
        while let Some((name, info)) = terms.next()? {
            let start = names.len();
            names.extend_from_slice(name);
            entries.push(Entry { name: start..names.len(), segment: at, meta: info.meta });
            check_budget(held + names.capacity(), budget)?;
        }
    }
    let held = held + names.capacity();
    let name_of = |entry: u32| &names[entries[entry as usize].name.clone()];
    let mut order = (0..entries.len() as u32).collect::<Vec<_>>();
    order.sort_by(|&a, &b| name_of(a).cmp(name_of(b)));
    let values = order.chunk_by(|&a, &b| name_of(a) == name_of(b)).map(|value| {
        let stored = value.iter().map(|&entry| u64::from(entries[entry as usize].meta.df)).sum::<u64>();
        Value { entries: value, bound: stored.min(matches.total) }
    });
    let mut values = values.collect::<Vec<_>>();
    let held = held + order.capacity() * size_of::<u32>() + values.capacity() * size_of::<Value<'_>>();
    check_budget(held, budget)?;
    let wanted = limit.filter(|_| !every).unwrap_or(usize::MAX);
    if wanted < usize::MAX {
        values.sort_by_key(|value| Reverse(value.bound));
    }
    let (mut best, mut counted) = (BinaryHeap::new(), 0);
    for value in values {
        let name = Reverse(name_of(value.entries[0]));
        if best.len() == wanted {
            let Some(&Reverse((least, last))) = best.peek() else {
                break;
            };
            if value.bound < least {
                break;
            }
            if (value.bound, name) < (least, last) {
                continue;
            }
        }
        let mut count = 0;
        for &entry in value.entries {
            let Entry { segment, meta, .. } = &entries[entry as usize];
            count += segments[*segment].count(matches, *meta)?;
        }
        counted += count;
        if count > 0 {
            best.push(Reverse((count, name)));
            if best.len() > wanted {
                best.pop();
            }
            check_budget(held + best.capacity() * size_of::<(u64, &[u8])>(), budget)?;
        }
    }
    let values = best.into_sorted_vec().into_iter().take(limit.unwrap_or(usize::MAX));
    Ok(Facets { values: values.map(|Reverse((count, Reverse(name)))| (name.to_vec(), count)).collect(), counted })
}
