//! Counts what happens to the requests of one job of one relation, for the tests.

use super::request::CMaintReq;
use super::state::Slot;
use sift_host::pg_consts::SIFT_MK_N;

const PARTS: usize = 16;

#[derive(Copy, Clone, Debug, Default)]
pub struct TestWatch {
    pub db: u32,
    pub rel: u32,
    /// `SIFT_MK_N` for every kind.
    pub kind: u32,
    pub enqueued: u64,
    pub attempts: u64,
    /// The partitions that were claimed, each with the number of its claims.
    pub parts: [(u64, u64); PARTS],
    pub self_wakes: u64,
    pub peer_wakes: u64,
    pub idle_rounds: u64,
}

impl TestWatch {
    fn sees(&self, db: u32, rel: u32, kind: u32) -> bool {
        db == self.db && rel == self.rel && (self.kind == SIFT_MK_N || self.kind == kind)
    }

    pub(super) fn enqueued(&mut self, r: &CMaintReq) {
        self.enqueued += u64::from(self.sees(r.db, r.rel, r.kind));
    }

    pub(super) fn claimed(&mut self, s: &Slot) {
        if !self.sees(s.db, s.rel, s.kind()) {
            return;
        }
        self.attempts += 1;
        if let Some(part) = self.parts.iter_mut().find(|p| p.1 == 0 || p.0 == s.part_id) {
            *part = (s.part_id, part.1 + 1);
        }
    }
}
