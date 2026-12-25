#![forbid(unsafe_code)]

//! Multi-segment global-order Top-N cursor and tie-group walk (`GOrderCursor`,
//! `GOrderWalk`) mirroring `src/col/f1_engine/gorder_{cursor,walk}.{c,h}`.

use sift_f1_store::wire::SiftKey;

use crate::amscan::{OrdBound, OrdEntry, OrdMerge, OrdState, OrdStream};

/// Specification for a Top-N global-order walk (`SiftF1GWalkShape`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GOrderWalkSpec {
    pub desc: bool,
    pub nulls_first: bool,
    pub with_ties: bool,
    pub limit: usize,
    pub offset: usize,
    pub budget: u64,
    pub max_fetches: u64,
    pub bound: OrdBound,
}

impl Default for GOrderWalkSpec {
    fn default() -> Self {
        Self {
            desc: false,
            nulls_first: false,
            with_ties: false,
            limit: 100,
            offset: 0,
            budget: 100_000,
            max_fetches: 10_000,
            bound: OrdBound::default(),
        }
    }
}

/// One winning row returned by [`GOrderWalk`] (`SiftF1GRow`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GOrderWinner {
    pub tid: SiftKey,
    pub key: i64,
    pub is_null: bool,
    pub exact: bool,
    pub src_idx: usize,
}

/// Complete output of [`GOrderWalk::run`] (`SiftF1GWinners`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GOrderWinners {
    pub rows: Vec<GOrderWinner>,
    pub skipped: usize,
    pub examined: u64,
    pub fetched: u64,
    pub over_budget: bool,
    pub short: bool,
}

/// Multi-segment global-order cursor over [`OrdMerge`] (`SiftF1GOrd`).
#[derive(Debug)]
pub struct GOrderCursor {
    merge: OrdMerge,
    budget: u64,
    max_fetches: u64,
    examined: u64,
    fetched: u64,
    over_budget: bool,
}

impl GOrderCursor {
    pub fn open(sources: Vec<OrdStream>, spec: &GOrderWalkSpec) -> Self {
        let merge = OrdMerge::open(sources, spec.desc, spec.nulls_first, spec.bound.clone());
        Self {
            merge,
            budget: spec.budget,
            max_fetches: spec.max_fetches,
            examined: 0,
            fetched: 0,
            over_budget: false,
        }
    }

    /// Cuts up to `n` leading entries from the front of the order, confirming non-exact ones
    /// through `confirm(entry)` (`sift_f1_gord_skip`).
    pub fn skip<F>(&mut self, n: usize, mut confirm: F) -> usize
    where
        F: FnMut(&OrdEntry) -> bool,
    {
        let (exact_skipped, pending) = self.merge.skip(n);
        self.examined += (exact_skipped + pending.len()) as u64;
        let mut confirmed = exact_skipped;
        for p in &pending {
            if self.fetched >= self.max_fetches {
                self.over_budget = true;
                break;
            }
            self.fetched += 1;
            if confirm(p) {
                confirmed += 1;
            }
        }
        confirmed
    }

    /// Advances to the next visible winning entry, confirming non-exact entries via `confirm`.
    pub fn next_confirmed<F>(&mut self, mut confirm: F) -> Option<GOrderWinner>
    where
        F: FnMut(&OrdEntry) -> bool,
    {
        while let Some(ent) = self.merge.next_entry() {
            if self.examined >= self.budget {
                self.over_budget = true;
                return None;
            }
            self.examined += 1;
            let exact = ent.state == OrdState::Exact;
            if !exact {
                if self.fetched >= self.max_fetches {
                    self.over_budget = true;
                    return None;
                }
                self.fetched += 1;
                if !confirm(&ent) {
                    continue;
                }
            }
            return Some(GOrderWinner {
                tid: ent.tid,
                key: ent.key,
                is_null: ent.is_null,
                exact,
                src_idx: ent.src_idx,
            });
        }
        None
    }

    #[inline]
    pub const fn examined(&self) -> u64 {
        self.examined
    }

    #[inline]
    pub const fn fetched(&self) -> u64 {
        self.fetched
    }

    #[inline]
    pub const fn is_over_budget(&self) -> bool {
        self.over_budget
    }

    #[inline]
    pub const fn is_short(&self) -> bool {
        self.merge.is_short()
    }
}

/// Executes an `ORDER BY key LIMIT n OFFSET m [WITH TIES]` walk across multiple segments
/// (`sift_f1_gwalk` in `col/f1_engine/gorder_walk.c`).
#[derive(Debug)]
pub struct GOrderWalk;

impl GOrderWalk {
    pub fn run<F>(sources: Vec<OrdStream>, spec: &GOrderWalkSpec, mut confirm: F) -> GOrderWinners
    where
        F: FnMut(&OrdEntry) -> bool,
    {
        let mut cursor = GOrderCursor::open(sources, spec);
        let mut skipped = 0usize;
        if spec.offset > 0 {
            skipped = cursor.skip(spec.offset, &mut confirm);
            while skipped < spec.offset && !cursor.is_over_budget() {
                if cursor.next_confirmed(&mut confirm).is_none() {
                    break;
                }
                skipped += 1;
            }
        }
        let mut rows = Vec::with_capacity(spec.limit.min(1024));
        let mut last_key: Option<(bool, i64)> = None;
        while !cursor.is_over_budget() {
            if rows.len() >= spec.limit && !spec.with_ties {
                break;
            }
            let Some(w) = cursor.next_confirmed(&mut confirm) else {
                break;
            };
            if rows.len() >= spec.limit {
                if last_key == Some((w.is_null, w.key)) {
                    rows.push(w);
                    continue;
                }
                break;
            }
            last_key = Some((w.is_null, w.key));
            rows.push(w);
        }
        GOrderWinners {
            rows,
            skipped,
            examined: cursor.examined(),
            fetched: cursor.fetched(),
            over_budget: cursor.is_over_budget(),
            short: cursor.is_short(),
        }
    }
}
