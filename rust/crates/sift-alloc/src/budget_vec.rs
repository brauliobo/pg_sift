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

    pub fn capacity(&self) -> usize {
        self.values.capacity()
    }

    /// Makes room for `more` values. Pushing that many cannot fail afterwards.
    #[inline]
    pub fn reserve(&mut self, more: usize) -> Result<(), Full> {
        if more <= self.values.capacity() - self.values.len() { Ok(()) } else { self.enlarge(more) }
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
