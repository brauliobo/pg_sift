use core::ops::Deref;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use sift_host::SiftError;
use sift_page::PageSource;

use super::{Analyzer, Hit, Liveness, RankControl, RankVerify, Ranked, SegmentMeta, TopK, hit_better, sum_ub_slack};

/// All workers bind the same snapshot and claim indices into the same ordered list of units.
pub trait RankShare {
    fn claim(&self) -> usize;
    fn floor(&self) -> f32;
    fn raise(&self, score: f32);
}

/// Shared by the workers of one search round.
#[derive(Debug, Default)]
pub struct RankWork {
    next: AtomicUsize,
    floor: AtomicU32,
}

impl RankShare for RankWork {
    fn claim(&self) -> usize {
        self.next.fetch_add(1, Relaxed)
    }
    fn floor(&self) -> f32 {
        f32::from_bits(self.floor.load(Relaxed)).next_down()
    }
    fn raise(&self, score: f32) {
        if score > 0.0 {
            self.floor.fetch_max(score.to_bits(), Relaxed);
        }
    }
}

impl<S, M, L, A, C: RankControl> Ranked<'_, S, M, L, A, C>
where
    S: PageSource + Clone,
    M: Deref<Target = SegmentMeta>,
    L: Liveness,
    A: Deref<Target = Analyzer>,
{
    pub fn can_share(&self) -> bool {
        !self.searched
            && !self.leaves.is_empty()
            && self.pending.is_empty()
            && self.is_decided()
            && (1..usize::MAX).contains(&self.big_k)
    }

    /// The worker returns only its first round. The leader merges the results before widening.
    pub fn first_round(&mut self, verify: &mut dyn RankVerify, share: &impl RankShare) -> Result<Vec<Hit>, SiftError> {
        let result = (|| {
            if !self.can_share() {
                return Err(SiftError::invalid("ranking needs a serial search"));
            }
            let mut topk = TopK::new(self.big_k, self.with_ties, self.control.spill())?;
            self.collect_units(verify, &mut topk, sum_ub_slack(self.leaves.len()), Some(share))?;
            let (hits, _, spill) = topk.finish()?;
            if spill.is_some() {
                return Err(SiftError::invalid("worker hits exceed the in-memory merge budget"));
            }
            Ok(hits)
        })();
        self.release();
        result
    }

    pub fn resume(&mut self, hits: Vec<Hit>) -> Result<(), SiftError> {
        if self.searched || !hits.is_sorted_by(|a, b| !hit_better(b, a)) {
            return Err(SiftError::invalid("expected a sorted first ranking round"));
        }
        self.searched = true;
        self.complete = self.with_ties || hits.len() < self.big_k;
        self.hits = hits;
        Ok(())
    }

    pub(super) fn collect_units(
        &mut self,
        verify: &mut dyn RankVerify,
        topk: &mut TopK<C::Spill>,
        slack: f64,
        share: Option<&impl RankShare>,
    ) -> Result<(), SiftError> {
        for i in 0..self.units.len() {
            let at = share.map_or(i, RankShare::claim);
            let Some(&unit) = self.units.get(at) else { break };
            self.control.check()?;
            let mut floor = topk.theta_bound();
            if let Some(shared) = share {
                floor = floor.max(shared.floor());
            }
            if f64::from(unit.max_ub) * slack <= f64::from(floor) {
                break;
            }
            if self.segs[unit.seg].seek_matching(unit.sb, self.filter)? {
                self.score_unit(&unit, slack, verify, topk)?;
                if let Some(shared) = share {
                    shared.raise(topk.theta_bound());
                }
            }
        }
        Ok(())
    }
}
