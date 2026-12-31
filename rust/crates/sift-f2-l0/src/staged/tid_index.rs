use core::cmp::Reverse;

use sift_alloc::{Budget, BudgetVec, Full};

use crate::wire::fmix64;

/// A row of a part, both by number.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Place {
    pub part: u32,
    pub row: u32,
}

#[derive(Copy, Clone, Debug)]
struct Slot {
    tid: u64,
    place: Place,
}

const FREE: u32 = u32::MAX;
const GONE: u32 = u32::MAX - 1;

/// The places of rows by heap address; an address may have several.
#[derive(Debug)]
pub(super) struct TidIndex {
    slots: BudgetVec<Slot>,
    used: usize,
}

impl TidIndex {
    pub fn new(budget: &Budget) -> Result<Self, Full> {
        Ok(Self { slots: BudgetVec::new(budget)?, used: 0 })
    }

    /// Forgets all places and makes room for those of `rows` rows.
    pub fn reset(&mut self, rows: usize) -> Result<(), Full> {
        let len = (rows * 2).max(64).next_power_of_two();
        self.used = 0;
        self.slots.release();
        self.slots.reserve_exact(len)?;
        self.slots.resize(len, Slot { tid: 0, place: Place { part: FREE, row: 0 } })
    }

    pub fn bytes(&self) -> usize {
        size_of_val(&*self.slots)
    }

    /// Whether one place more would make the probes long.
    pub fn is_full(&self) -> bool {
        (self.used + 1) * 10 > self.slots.len() * 6
    }

    #[inline]
    fn probe(&self, tid: u64) -> impl Iterator<Item = usize> + use<> {
        let (home, mask) = (fmix64(tid) as u32 as usize, self.slots.len() - 1);
        (home..).map(move |at| at & mask)
    }

    #[inline]
    fn places(&self, tid: u64) -> impl Iterator<Item = (usize, Place)> {
        let slots = self.probe(tid).map(|at| (at, self.slots[at])).take_while(|(_, slot)| slot.place.part != FREE);
        slots.filter(move |(_, slot)| slot.tid == tid && slot.place.part < GONE).map(|(at, slot)| (at, slot.place))
    }

    pub fn insert(&mut self, tid: u64, place: Place) {
        if let Some(at) = self.probe(tid).find(|&at| self.slots[at].place.part >= GONE) {
            self.used += usize::from(self.slots[at].place.part == FREE);
            self.slots[at] = Slot { tid, place };
        }
    }

    pub fn holds(&self, tid: u64) -> bool {
        self.places(tid).next().is_some()
    }

    /// The last row at `tid` in the first part that has one.
    pub fn last(&self, tid: u64) -> Option<Place> {
        self.places(tid).map(|(_, place)| place).min_by_key(|place| (place.part, Reverse(place.row)))
    }

    /// Puts `to` in place of `from`, or nothing.
    pub fn replace(&mut self, tid: u64, from: Place, to: Option<Place>) {
        let found = self.places(tid).find(|&(_, place)| place == from);
        if let Some((at, _)) = found {
            self.slots[at].place = to.unwrap_or(Place { part: GONE, row: 0 });
        }
    }
}
