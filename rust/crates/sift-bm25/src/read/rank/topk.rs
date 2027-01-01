use core::convert::Infallible;
use sift_host::SiftError;

use super::{Hit, hit_better};
use crate::rank::{topk_push_by, topk_sort_by};

/// Host sorter. Batches arrive unsorted. Return hits by descending score and ascending visible key.
pub trait RankSpill {
    fn capacity(&self) -> usize;
    fn put(&mut self, hits: &[Hit]) -> Result<(), SiftError>;
    fn finish(&mut self) -> Result<(), SiftError>;
    fn next(&mut self) -> Result<Option<Hit>, SiftError>;
}

impl RankSpill for Infallible {
    fn capacity(&self) -> usize {
        match *self {}
    }
    fn put(&mut self, _: &[Hit]) -> Result<(), SiftError> {
        match *self {}
    }
    fn finish(&mut self) -> Result<(), SiftError> {
        match *self {}
    }
    fn next(&mut self) -> Result<Option<Hit>, SiftError> {
        match *self {}
    }
}

pub(super) struct TopK<T> {
    hits: Vec<Hit>,
    k: usize,
    with_ties: bool,
    spill: Option<T>,
    capacity: usize,
    spilled: bool,
}

impl<T: RankSpill> TopK<T> {
    pub(super) fn new(k: usize, with_ties: bool, spill: Option<T>) -> Result<Self, SiftError> {
        let capacity = spill.as_ref().map_or(usize::MAX, RankSpill::capacity);
        if capacity == 0 {
            return Err(SiftError::invalid("ranking budget cannot hold one hit"));
        }
        let hits = Vec::with_capacity(k.min(1024).min(capacity));
        Ok(Self { hits, k, with_ties, spill, capacity, spilled: false })
    }

    #[inline]
    pub(super) fn theta_bound(&self) -> f32 {
        if self.hits.len() < self.k || self.hits.is_empty() {
            return f32::NEG_INFINITY;
        }
        let worst = self.hits[0];
        if self.with_ties || worst.visible > 1 { worst.score.next_down() } else { worst.score }
    }

    #[inline]
    pub(super) fn admits_or_tie(&self, cand: &Hit) -> bool {
        if self.hits.len() < self.k {
            return true;
        }
        let worst = &self.hits[0];
        hit_better(cand, worst) || (self.with_ties && cand.score == worst.score)
    }

    fn append(&mut self, hit: Hit) -> Result<(), SiftError> {
        if self.hits.len() == self.capacity
            && let Some(spill) = &mut self.spill
        {
            spill.put(&self.hits)?;
            self.hits.clear();
            self.spilled = true;
            self.k = usize::MAX;
        }
        if self.hits.len() == self.hits.capacity() {
            self.hits.reserve_exact(self.hits.len().max(1).min(self.capacity - self.hits.len()));
        }
        self.hits.push(hit);
        Ok(())
    }

    pub(super) fn push(&mut self, hit: Hit) -> Result<(), SiftError> {
        if self.hits.len() < self.k {
            self.append(hit)?;
            if self.k != usize::MAX {
                let mut n = self.hits.len() - 1;
                topk_push_by(&mut self.hits, &mut n, self.k, hit, hit_better);
            }
            return Ok(());
        }
        let worst = self.hits[0];
        if hit_better(&hit, &worst) {
            let mut n = self.k;
            topk_push_by(&mut self.hits[..self.k], &mut n, self.k, hit, hit_better);
            if self.with_ties {
                if self.hits[0].score > worst.score {
                    self.hits.truncate(self.k);
                } else {
                    self.append(worst)?;
                }
            }
        } else if self.with_ties && hit.score == worst.score {
            self.append(hit)?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<(Vec<Hit>, bool, Option<T>), SiftError> {
        if self.spilled
            && let Some(mut spill) = self.spill
        {
            spill.put(&self.hits)?;
            spill.finish()?;
            return Ok((Vec::new(), true, Some(spill)));
        }
        let complete = self.with_ties || self.k == usize::MAX || self.hits.len() < self.k;
        if self.k == usize::MAX {
            self.hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.visible.cmp(&b.visible)));
        } else {
            let n = self.k.min(self.hits.len());
            topk_sort_by(&mut self.hits[..n], hit_better);
            self.hits[n..].sort_unstable_by_key(|h| h.visible);
        }
        Ok((self.hits, complete, None))
    }
}
