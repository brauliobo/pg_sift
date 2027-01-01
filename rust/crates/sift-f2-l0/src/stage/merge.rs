use core::cmp::Ordering;
use std::rc::Rc;

use sift_alloc::{Budget, BudgetVec};
use sift_host::{Host, SiftError};

use super::decode::{Cursor, SliceStore};
use crate::rows::order::cmp_values;
use crate::rows::{Layout, RowSource};

/// What puts two rows in order beside their sort columns.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Order {
    /// Whether rows of equal sort columns go by address, which their key then holds.
    pub has_tid: bool,
    /// Whether the keys alone tell any two rows apart that differ in order.
    pub is_in_keys: bool,
}

/// An input at its current row: what comes first of its order, so that most rows compare without a look at them.
#[derive(Copy, Clone, Debug)]
struct Entry {
    input: usize,
    epoch: i64,
    key: (u64, u64),
}

/// Reads several slices as one, in order; among rows that compare equal, those of the slice it reads come first. Rows
/// of a lower epoch come before all others.
#[derive(Debug)]
pub struct Merge<S: SliceStore, H, E> {
    store: S,
    host: H,
    epoch_of: E,
    order: Order,
    inputs: Vec<Option<Cursor<S::At>>>,
    /// The first entry, then the one that lost at each inner node.
    tree: Vec<Option<Entry>>,
    packed: BudgetVec<u8>,
}

impl<S: SliceStore, H: Host, E: Fn(&Cursor<S::At>) -> i64> Merge<S, H, E> {
    /// Merges the slices at `inputs`, each with how many bytes to read ahead.
    pub fn new(
        (mut store, host, epoch_of): (S, H, E),
        (layout, order): (&Rc<Layout>, Order),
        inputs: impl IntoIterator<Item = (S::At, usize)>,
        budget: &Budget,
    ) -> Result<Self, SiftError> {
        let mut packed = BudgetVec::new(budget)?;
        let mut open = |from| {
            let mut input = Cursor::open(&mut store, (layout, order), from, budget)?;
            Ok(input.advance(&mut store, &host, &mut packed)?.then_some(input))
        };
        let inputs = inputs.into_iter().map(&mut open).collect::<Result<Vec<_>, SiftError>>()?;
        let mut merge = Self { store, host, epoch_of, order, inputs, tree: Vec::new(), packed };
        merge.play();
        Ok(merge)
    }

    fn play(&mut self) {
        let leaves = self.inputs.len().max(1).next_power_of_two();
        self.tree = vec![None; leaves];
        let mut winners = vec![None; leaves];
        winners.extend((0..leaves).map(|input| self.entry(input)));
        for node in (1..leaves).rev() {
            let (left, right) = (winners[2 * node], winners[2 * node + 1]);
            let is_left = self.compare(left, right) != Ordering::Greater;
            (winners[node], self.tree[node]) = if is_left { (left, right) } else { (right, left) };
        }
        self.tree[0] = winners[1];
    }

    fn entry(&self, input: usize) -> Option<Entry> {
        let cursor = self.inputs.get(input)?.as_ref()?;
        let words = cursor.key().as_chunks().0;
        let key = (u64::from_be_bytes(words[0]), u64::from_be_bytes(words[1]));
        Some(Entry { input, epoch: (self.epoch_of)(cursor), key })
    }

    fn compare(&self, a: Option<Entry>, b: Option<Entry>) -> Ordering {
        let (Some(a), Some(b)) = (a, b) else {
            return a.is_none().cmp(&b.is_none());
        };
        (a.epoch, a.key).cmp(&(b.epoch, b.key)).then_with(|| self.compare_rest(a.input, b.input))
    }

    fn compare_rest(&self, a: usize, b: usize) -> Ordering {
        let (Some(a), Some(b)) = (&self.inputs[a], &self.inputs[b]) else {
            return Ordering::Equal;
        };
        let by_key = a.key()[16..].cmp(&b.key()[16..]);
        if by_key != Ordering::Equal || self.order.is_in_keys {
            return by_key;
        }
        let of_col = |key: &crate::rows::SortKey| cmp_values(a.cell(key.col).value, b.cell(key.col).value, key.flags);
        let by_cols = a.layout().sort().iter().map(of_col).find(|&order| order != Ordering::Equal);
        by_cols.unwrap_or_else(|| if self.order.has_tid { a.tid().cmp(&b.tid()) } else { Ordering::Equal })
    }

    /// The first row left and its epoch.
    #[inline]
    pub fn top(&self) -> Option<(&Cursor<S::At>, i64)> {
        let first = self.tree[0]?;
        self.inputs[first.input].as_ref().map(|cursor| (cursor, first.epoch))
    }

    /// Passes over the first row, and returns the place of its slice when that has no more.
    pub fn advance(&mut self) -> Result<Option<usize>, SiftError> {
        let Some(Entry { input, .. }) = self.tree[0] else {
            return Ok(None);
        };
        let Some(cursor) = &mut self.inputs[input] else {
            return Ok(None);
        };
        let has_row = cursor.advance(&mut self.store, &self.host, &mut self.packed)?;
        if !has_row {
            self.inputs[input] = None;
        }
        let mut best = self.entry(input);
        let mut node = (self.tree.len() + input) / 2;
        while node >= 1 {
            if self.compare(best, self.tree[node]) == Ordering::Greater {
                core::mem::swap(&mut self.tree[node], &mut best);
            }
            node /= 2;
        }
        self.tree[0] = best;
        Ok((!has_row).then_some(input))
    }

    pub const fn store(&mut self) -> &mut S {
        &mut self.store
    }
}
