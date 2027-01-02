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

#[cfg(test)]
mod tests {
    use super::*;

    struct SplitMix(u64);
    impl SplitMix {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
    }

    fn run_pass(scores: &[f32], floor: f32, k: usize) -> (Vec<Hit>, f32) {
        let mut tk = TopK::<Infallible>::new(k, false, None).unwrap();
        for (i, &score) in scores.iter().enumerate() {
            let cand = Hit { score, key: i as u64, visible: i as u64 };
            let bound = tk.theta_bound().max(floor);
            if score > 0.0 && score > bound && tk.admits_or_tie(&cand) {
                tk.push(cand).unwrap();
            }
        }
        let theta = tk.theta_bound();
        let (hits, _, _) = tk.finish().unwrap();
        (hits, theta)
    }

    #[test]
    fn theta_bound_steps_down_for_ties() {
        let mut tk = TopK::<Infallible>::new(4, false, None).unwrap();
        assert_eq!(tk.theta_bound(), f32::NEG_INFINITY);
        for i in 0..4u64 {
            tk.push(Hit { score: 1.0 + i as f32, key: i, visible: i + 1 }).unwrap();
        }
        assert_eq!(tk.theta_bound(), 1.0);
        assert!(!tk.admits_or_tie(&Hit { score: 0.5, key: 10, visible: 10 }));
        assert!(tk.admits_or_tie(&Hit { score: 1.0, key: 0, visible: 0 }));

        let mut tk_ties = TopK::<Infallible>::new(4, true, None).unwrap();
        for i in 0..4u64 {
            tk_ties.push(Hit { score: 1.0 + i as f32, key: i, visible: i + 1 }).unwrap();
        }
        assert_eq!(tk_ties.theta_bound(), 1.0f32.next_down());
    }

    #[test]
    fn floor_from_partial_pass_preserves_full_topk_with_ties() {
        let mut rng = SplitMix(88_172_645_463_325_252);
        const N: usize = 1000;
        let mut s1 = [0.0f32; N];
        let mut s2 = [0.0f32; N];
        for _ in 0..100 {
            let k = 1 + (rng.next() as usize % 40);
            let mut read = 0;
            for i in 0..N {
                s1[i] = if rng.next() % 5 == 0 { (1 + (rng.next() % 24)) as f32 / 8.0 } else { 0.0 };
                s2[i] = s1[i] + if rng.next() % 3 == 0 { (1 + (rng.next() % 24)) as f32 / 8.0 } else { 0.0 };
                if s1[i] > 0.0 {
                    read += 1;
                }
            }
            let (p1, floor) = run_pass(&s1, f32::NEG_INFINITY, k);
            let use_floor = if p1.len() == k { floor } else { f32::NEG_INFINITY };
            assert!(read < k || use_floor > f32::NEG_INFINITY);
            let (full, _) = run_pass(&s2, f32::NEG_INFINITY, k);
            let (floored, _) = run_pass(&s2, use_floor, k);
            assert_eq!(full, floored);
            if use_floor > f32::NEG_INFINITY && full.len() == k {
                assert!(use_floor < full[k - 1].score);
            }
        }
    }
}
