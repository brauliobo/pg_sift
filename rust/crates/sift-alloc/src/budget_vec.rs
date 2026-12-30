use core::mem::size_of;
use core::ops::{Deref, DerefMut};

use crate::budget::{Budget, Charge, Full};

/// A vector that charges its capacity to a budget before it grows, the old and the new block together while it moves.
///
/// Values are `Copy`, so they own no memory that the budget would not see.
#[derive(Debug)]
pub struct BudgetVec<T: Copy> {
    values: Vec<T>,
    charge: Charge,
}

impl<T: Copy> BudgetVec<T> {
    pub fn new(budget: &Budget) -> Result<Self, Full> {
        Ok(Self { values: Vec::new(), charge: budget.charge(0)? })
    }

    /// Gathers `values`, of which there are about `room`.
    pub fn collect(budget: &Budget, room: usize, values: impl IntoIterator<Item = T>) -> Result<Self, Full> {
        Self::new(budget)?.gather(room, values)
    }

    /// Gathers `values` on the budget of this vector.
    pub fn beside<U: Copy>(&self, room: usize, values: impl IntoIterator<Item = U>) -> Result<BudgetVec<U>, Full> {
        BudgetVec { values: Vec::new(), charge: self.charge.beside() }.gather(room, values)
    }

    fn gather(mut self, room: usize, values: impl IntoIterator<Item = T>) -> Result<Self, Full> {
        self.reserve_exact(room)?;
        values.into_iter().try_for_each(|value| self.push(value))?;
        Ok(self)
    }

    pub fn capacity(&self) -> usize {
        self.values.capacity()
    }

    /// Makes room for `more` values. Pushing that many cannot fail afterwards.
    #[inline]
    pub fn reserve(&mut self, more: usize) -> Result<(), Full> {
        if more <= self.values.capacity() - self.values.len() { Ok(()) } else { self.enlarge(more) }
    }

    /// Makes room for `more` values and no others, for a caller that plans its growth.
    pub fn reserve_exact(&mut self, more: usize) -> Result<(), Full> {
        if more <= self.values.capacity() - self.values.len() {
            return Ok(());
        }
        self.move_to(self.values.len().saturating_add(more))
    }

    #[cold]
    #[inline(never)]
    fn enlarge(&mut self, more: usize) -> Result<(), Full> {
        let least = self.values.len().saturating_add(more);
        self.move_to(least.max(self.values.capacity().saturating_mul(2))).or_else(|_| self.move_to(least))
    }

    fn move_to(&mut self, capacity: usize) -> Result<(), Full> {
        let held = self.charge.bytes();
        let bytes = capacity.saturating_mul(size_of::<T>());
        self.charge.grow(bytes)?;
        let moved = self.values.try_reserve_exact(capacity - self.values.len());
        self.charge.shrink_to(if moved.is_ok() { bytes } else { held });
        moved.map_err(|_| Full { needed: bytes, free: 0 })
    }

    #[inline]
    pub fn push(&mut self, value: T) -> Result<(), Full> {
        self.reserve(1)?;
        self.values.push(value);
        Ok(())
    }

    #[inline]
    pub fn extend_from_slice(&mut self, values: &[T]) -> Result<(), Full> {
        self.reserve(values.len())?;
        self.values.extend_from_slice(values);
        Ok(())
    }

    /// Sets the length to `len`; new values are copies of `value`.
    pub fn resize(&mut self, len: usize, value: T) -> Result<(), Full> {
        self.reserve(len.saturating_sub(self.values.len()))?;
        self.values.resize(len, value);
        Ok(())
    }

    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.values.truncate(len);
    }

    /// Removes the value at `at` and puts the last one in its place.
    #[inline]
    pub fn swap_remove(&mut self, at: usize) -> T {
        self.values.swap_remove(at)
    }

    /// Keeps the values at whose place `keep` holds, in their order.
    pub fn retain_mask(&mut self, keep: &[bool]) {
        debug_assert_eq!(keep.len(), self.values.len());
        let mut kept = keep.iter();
        self.values.retain(|_| kept.next().is_some_and(|&kept| kept));
    }

    /// Removes the values and keeps the memory.
    #[inline]
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Removes the values and gives the memory back.
    pub fn release(&mut self) {
        self.values = Vec::new();
        self.charge.shrink_to(0);
    }
}

impl<T: Copy> Deref for BudgetVec<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        &self.values
    }
}

impl<T: Copy> DerefMut for BudgetVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.values
    }
}
