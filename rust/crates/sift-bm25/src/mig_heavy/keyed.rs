//! One round of a search ordered by leading sort keys, then score (`bm25/cscan/keyed.c`).
//!
//! A pass over the matches keeps the `kheld` rows of the best keys and the entries tied with the worst of them,
//! the ranker scores just those, and they come back ordered by keys, score and entry.

use core::cmp::Ordering;

use sift_host::SiftError;

use crate::SIFT_OFFMASK_WORDS;

/// A kept match: its heap document key, the score the ranker gave it and the host's copy of its sort keys.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct KeyedRow<R> {
    pub tid: u64,
    pub score: f32,
    pub row: R,
}

/// The rows of a round in result order; `ties` further entries wait in the host's spill.
#[derive(Debug)]
pub struct KeyedRound<R> {
    pub rows: Vec<KeyedRow<R>>,
    pub ties: u64,
    pub complete: bool,
}

/// The host of a keyed round. The candidate is the match `next_candidate` loaded last.
pub trait KeyedHost {
    type Row: Copy;

    fn next_candidate(&mut self) -> Result<Option<u64>, SiftError>;
    fn compare_candidate(&mut self, row: Self::Row) -> Result<Ordering, SiftError>;
    fn compare(&mut self, a: Self::Row, b: Self::Row) -> Result<Ordering, SiftError>;
    fn keep_candidate(&mut self, held: usize) -> Result<Self::Row, SiftError>;
    fn release(&mut self, row: Self::Row) -> Result<(), SiftError>;
    fn add_tie(&mut self, tid: u64) -> Result<(), SiftError>;
    fn drop_ties(&mut self) -> Result<(), SiftError>;
    fn end_collect(&mut self) -> Result<(), SiftError>;
    fn finish_ties(&mut self) -> Result<(), SiftError>;
    fn next_tie(&mut self) -> Result<Option<u64>, SiftError>;
    fn filter_page(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError>;
    fn rank_begin(&mut self) -> Result<(), SiftError>;
    fn rank_next(&mut self) -> Result<Option<(u64, f32)>, SiftError>;
    fn keep_scored_tie(&mut self, tid: u64, score: f32) -> Result<(), SiftError>;
    fn rank_end(&mut self) -> Result<(), SiftError>;
}

fn sift_down<T: Copy>(
    heap: &mut [T],
    mut at: usize,
    cmp: &mut impl FnMut(T, T) -> Result<Ordering, SiftError>,
) -> Result<(), SiftError> {
    while 2 * at + 1 < heap.len() {
        let mut child = 2 * at + 1;
        if child + 1 < heap.len() && cmp(heap[child + 1], heap[child])?.is_gt() {
            child += 1;
        }
        if !cmp(heap[child], heap[at])?.is_gt() {
            break;
        }
        heap.swap(at, child);
        at = child;
    }
    Ok(())
}

fn sift_up<T: Copy>(
    heap: &mut [T],
    mut at: usize,
    cmp: &mut impl FnMut(T, T) -> Result<Ordering, SiftError>,
) -> Result<(), SiftError> {
    while at > 0 {
        let parent = (at - 1) / 2;
        if !cmp(heap[at], heap[parent])?.is_gt() {
            break;
        }
        heap.swap(at, parent);
        at = parent;
    }
    Ok(())
}

/// Ascending heap sort under a comparison that can fail.
fn try_sort<T: Copy>(
    items: &mut [T],
    cmp: &mut impl FnMut(T, T) -> Result<Ordering, SiftError>,
) -> Result<(), SiftError> {
    for at in (0..items.len() / 2).rev() {
        sift_down(items, at, cmp)?;
    }
    for end in (1..items.len()).rev() {
        items.swap(0, end);
        sift_down(&mut items[..end], 0, cmp)?;
    }
    Ok(())
}

/// The best rows so far as a heap with the worst keys at the top, and how many entries are tied with those.
struct KeyTop<R> {
    heap: Vec<KeyedRow<R>>,
    ties: u64,
    seen: u64,
}

impl<R: Copy> KeyTop<R> {
    fn keep<H: KeyedHost<Row = R>>(
        h: &mut H,
        held: usize,
        tid: u64,
    ) -> Result<KeyedRow<R>, SiftError> {
        Ok(KeyedRow {
            tid,
            score: 0.0,
            row: h.keep_candidate(held)?,
        })
    }

    fn add<H: KeyedHost<Row = R>>(
        &mut self,
        h: &mut H,
        kheld: usize,
        tid: u64,
    ) -> Result<(), SiftError> {
        self.seen += 1;
        if self.heap.len() < kheld {
            let row = Self::keep(h, self.heap.len() + 1, tid)?;
            self.heap.push(row);
            let last = self.heap.len() - 1;
            return sift_up(&mut self.heap, last, &mut |a, b| h.compare(a.row, b.row));
        }
        let worst = self.heap[0];
        match h.compare_candidate(worst.row)? {
            Ordering::Greater => Ok(()),
            Ordering::Equal => self.add_tie(h, tid),
            Ordering::Less => self.replace_worst(h, tid),
        }
    }

    fn add_tie<H: KeyedHost<Row = R>>(&mut self, h: &mut H, tid: u64) -> Result<(), SiftError> {
        self.ties += 1;
        h.add_tie(tid)
    }

    /// The ties were of the keys that left the top: they stay only when the new worst keys are the same.
    fn replace_worst<H: KeyedHost<Row = R>>(
        &mut self,
        h: &mut H,
        tid: u64,
    ) -> Result<(), SiftError> {
        let worst = self.heap[0];
        self.heap[0] = Self::keep(h, self.heap.len() + 1, tid)?;
        sift_down(&mut self.heap, 0, &mut |a, b| h.compare(a.row, b.row))?;
        if h.compare(worst.row, self.heap[0].row)?.is_eq() {
            self.add_tie(h, worst.tid)?;
        } else if self.ties > 0 {
            h.drop_ties()?;
            self.ties = 0;
        }
        h.release(worst.row)
    }
}

/// Marks the pages and offsets of the kept rows (sorted by entry) and of the ties (in entry order).
fn build_filter<H: KeyedHost>(
    h: &mut H,
    rows: &[KeyedRow<H::Row>],
    ties: u64,
) -> Result<(), SiftError> {
    let mut tie = None;
    if ties > 0 {
        h.finish_ties()?;
        tie = h.next_tie()?;
    }
    let mut mask = [0u64; SIFT_OFFMASK_WORDS];
    let mut page = None;
    let mut rows = rows.iter().map(|r| r.tid).peekable();
    loop {
        let key = match (rows.peek().copied(), tie) {
            (row, Some(t)) if row.is_none_or(|r| t < r) => {
                tie = h.next_tie()?;
                t
            }
            (Some(r), _) => {
                rows.next();
                r
            }
            _ => break,
        };
        let blk = (key >> 16) as u32;
        let off = (key & 0xffff) as usize - 1;
        if page != Some(blk) {
            if let Some(done) = page {
                h.filter_page(done, &mask)?;
            }
            mask = [0; SIFT_OFFMASK_WORDS];
            page = Some(blk);
        }
        mask[off / 64] |= 1 << (off % 64);
    }
    page.map_or(Ok(()), |done| h.filter_page(done, &mask))
}

fn score_rows<H: KeyedHost>(
    h: &mut H,
    rows: &mut [KeyedRow<H::Row>],
    ties: u64,
) -> Result<(), SiftError> {
    build_filter(h, rows, ties)?;
    h.rank_begin()?;
    let mut scored = 0u64;
    while let Some((tid, score)) = h.rank_next()? {
        match rows.binary_search_by_key(&tid, |r| r.tid) {
            Ok(i) => rows[i].score = score,
            Err(_) if ties > 0 => h.keep_scored_tie(tid, score)?,
            Err(_) => {}
        }
        scored += 1;
    }
    h.rank_end()?;
    let kept = rows.len() as u64 + ties;
    if scored != kept {
        return Err(SiftError::invariant(format!(
            "sift: the ranker scored {scored} of {kept} kept matches"
        )));
    }
    Ok(())
}

/// Whether a tie with score `tie_score` precedes the row, `keys` being the order of their sort keys.
#[must_use]
pub fn precedes(keys: Ordering, score_a: f32, tid_a: u64, score_b: f32, tid_b: u64) -> bool {
    keys.then_with(|| {
        if score_a == score_b {
            tid_a.cmp(&tid_b)
        } else {
            score_b.total_cmp(&score_a)
        }
    })
    .is_lt()
}

/// Runs one round that keeps the rows of the `kheld` best keys.
pub fn keyed_round<H: KeyedHost>(h: &mut H, kheld: usize) -> Result<KeyedRound<H::Row>, SiftError> {
    let mut top = KeyTop {
        heap: Vec::new(),
        ties: 0,
        seen: 0,
    };
    while let Some(tid) = h.next_candidate()? {
        top.add(h, kheld, tid)?;
    }
    h.end_collect()?;
    let KeyTop {
        heap: mut rows,
        ties,
        seen,
    } = top;
    sift_host::sort::sort_unstable_by_key(&mut rows[..], |r| r.tid);
    if !rows.is_empty() {
        score_rows(h, &mut rows, ties)?;
    }
    try_sort(&mut rows, &mut |a, b| {
        let keys = h.compare(a.row, b.row)?;
        Ok(if precedes(keys, a.score, a.tid, b.score, b.tid) {
            Ordering::Less
        } else {
            Ordering::Greater
        })
    })?;
    let complete = seen == rows.len() as u64 + ties;
    Ok(KeyedRound {
        rows,
        ties,
        complete,
    })
}
