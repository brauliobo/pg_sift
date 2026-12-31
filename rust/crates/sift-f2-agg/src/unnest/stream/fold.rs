//! The leader of the scan: folds the rows itself or has a crew fold them, and hands the groups on.

use super::batch::{BatchRows, Folded, Piece, StreamBatch};
use super::cells::{Budget, ByWords, Groups, Stop};
use super::crew::{Crew, Limits, Sender};
use super::outer::{OuterBatch, OuterShape};
use super::slice::{InputRow, StreamSlice};
use super::{StreamRow, StreamShape, Words};
use core::ops::Range;
use sift_host::SiftError;
use std::sync::Arc;

/// Where the groups go, and what the fold needs from the host.
pub trait StreamTarget {
    /// Takes a finished group of an arm.
    fn row(&mut self, row: &StreamRow<Words>) -> Result<(), SiftError>;
    /// Takes groups of the outer query.
    fn merge(&mut self, batch: &OuterBatch) -> Result<(), SiftError>;
    /// Says that groups of the outer query will come.
    fn expect_merges(&mut self, shape: &OuterShape);
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    /// Starts the threads, each of which calls [`Crew::work`].
    fn start(&mut self, crew: &Arc<Crew>) -> Result<(), SiftError>;
}

/// Why the fold ends early.
#[derive(Debug)]
pub enum Halt {
    /// The rows do not fit this fold: another plan has to answer.
    Rejected,
    Failed(SiftError),
}

impl From<SiftError> for Halt {
    fn from(error: SiftError) -> Self {
        Self::Failed(error)
    }
}

impl From<Stop> for Halt {
    fn from(_: Stop) -> Self {
        Self::Rejected
    }
}

/// The leader's own fold.
#[derive(Debug)]
pub(crate) struct Leader<T> {
    shape: Arc<StreamShape>,
    groups: Groups<Words>,
    budget: Budget,
    /// The id of the fact whose groups are kept.
    fact: Option<Option<i64>>,
    outer: Option<OuterBatch>,
    outer_facts: u16,
    /// The arms whose groups are wanted.
    active: u32,
    pub(crate) target: T,
}

impl<T: StreamTarget> Leader<T> {
    fn row(&mut self, row: &InputRow) -> Result<(), Halt> {
        let id = (row.valid >> self.shape.id & 1 != 0).then(|| row.key[self.shape.id]);
        if self.fact != Some(id) {
            self.finish_fact()?;
            self.fact = Some(id);
        }
        Ok(self.groups.add(&self.shape, &ByWords, row, Some(&mut self.budget))?)
    }

    pub(crate) fn fold_rows(&mut self, rows: &BatchRows, range: Range<usize>) -> Result<(), Halt> {
        range.into_iter().try_for_each(|row| self.row(&rows.row(row)))
    }

    fn finish_fact(&mut self) -> Result<(), Halt> {
        if self.fact.take().is_none() {
            return Ok(());
        }
        self.groups.roll_up(&self.shape, &ByWords, Some(&mut self.budget))?;
        if !self.add_to_outer()? {
            for row in self.groups.finished(&self.shape.folding).filter(|row| self.active >> row.arm & 1 != 0) {
                self.target.row(&row)?;
            }
        }
        self.groups.reset();
        Ok(())
    }

    /// Adds the groups of the fact to those of the outer query, unless they do not fit there at all.
    fn add_to_outer(&mut self) -> Result<bool, Halt> {
        let Some(outer) = &mut self.outer else {
            return Ok(false);
        };
        let wanted = |row: &StreamRow<Words>| self.active >> row.arm & 1 != 0;
        let cells = self.groups.count(self.active);
        if self.outer_facts == u16::MAX || !outer.fits(cells) {
            self.target.merge(outer)?;
            outer.reset();
            self.outer_facts = 0;
        }
        self.outer_facts += 1;
        for row in self.groups.finished(&self.shape.folding).filter(wanted) {
            outer.add(&row, |key| row.key[key], self.outer_facts);
        }
        if outer.full() {
            outer.reset();
            self.outer_facts = 0;
            return Ok(false);
        }
        Ok(true)
    }

    /// Hands on what a thread made of a batch, and folds the facts that were too much for it.
    pub(crate) fn emit(&mut self, batch: &StreamBatch) -> Result<(), Halt> {
        if batch.rejected {
            return Err(Halt::Rejected);
        }
        if matches!(batch.piece, Some((Piece::First | Piece::Middle, _))) {
            return Ok(());
        }
        let outer = batch.outer.as_ref().filter(|outer| !outer.full());
        if let Some(outer) = outer {
            self.target.merge(outer)?;
        } else {
            for row in &batch.long_groups {
                self.target.row(row)?;
            }
        }
        let mut start = 0;
        for (fact, folded) in batch.folded.iter().enumerate() {
            match *folded {
                Folded::TooMany => {
                    self.fold_rows(&batch.rows, batch.rows.fact(fact))?;
                    self.finish_fact()?;
                }
                Folded::Until(end) => {
                    if outer.is_none() {
                        for row in &batch.groups[start..end] {
                            self.target.row(&row.with_words(&batch.rows))?;
                        }
                    }
                    start = end;
                }
            }
        }
        Ok(())
    }
}

/// The fold of one scan.
#[derive(Debug)]
pub struct StreamFold<T> {
    sender: Option<Sender>,
    leader: Leader<T>,
}

impl<T: StreamTarget> StreamFold<T> {
    /// A fold within `hash_bytes`, with a crew when there are limits for one. `None` when that is not enough memory.
    pub fn new(
        shape: Arc<StreamShape>,
        outer: Option<Arc<OuterShape>>,
        hash_bytes: u64,
        crew: Option<Limits>,
        mut target: T,
    ) -> Option<Self> {
        let (groups, mut budget) = Groups::growing(shape.arms.len(), hash_bytes)?;
        let sender = crew.and_then(|limits| Sender::new(&shape, outer.as_ref(), limits));
        let own = outer.as_ref().filter(|outer| sender.is_none() && budget.take(outer.bytes()));
        let own = own.map(|outer| OuterBatch::new(Arc::clone(outer), 0));
        if let Some(outer) = outer.filter(|_| own.is_some() || sender.as_ref().is_some_and(Sender::merges_outer)) {
            target.expect_merges(&outer);
        }
        let leader = Leader { shape, groups, budget, fact: None, outer: own, outer_facts: 0, active: u32::MAX, target };
        Some(Self { sender, leader })
    }

    pub fn push(&mut self, slice: &StreamSlice<'_>) -> Result<(), Halt> {
        match &mut self.sender {
            Some(sender) => sender.push(slice, &mut self.leader),
            None => slice.rows.iter().try_for_each(|&row| self.leader.row(&slice.row(usize::from(row)))),
        }
    }

    /// Says which arms still want the rows that follow.
    pub fn set_active_arms(&mut self, active: u32) -> Result<(), Halt> {
        if active != self.leader.active {
            self.leader.finish_fact()?;
            self.leader.active = active;
        }
        Ok(())
    }

    /// Hands on the last groups and tells how many batches the crew folded.
    pub fn finish(mut self) -> Result<u64, Halt> {
        if let Some(sender) = &mut self.sender {
            sender.finish(&mut self.leader)?;
        }
        self.leader.finish_fact()?;
        if let Some(outer) = &self.leader.outer {
            self.leader.target.merge(outer)?;
        }
        Ok(self.sender.map_or(0, |sender| sender.batches))
    }
}
