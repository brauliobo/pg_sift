use core::cmp::Ordering;
use core::convert::Infallible;

use sift_alloc::{Budget, BudgetVec, Full};

use crate::rowbuf::cmp_f8;
use crate::rows::arena::{Arena, Span};
use crate::rows::cell::{Cell, Value};
use crate::rows::layout::Kind;

#[derive(Debug)]
pub enum Values {
    Int(BudgetVec<i64>),
    Float(BudgetVec<f64>),
    Text(BudgetVec<Span>),
}

/// The values of one column: one per row, or one per element for the member of a group.
#[derive(Debug)]
pub struct Column {
    nulls: BudgetVec<bool>,
    pub(super) tags: BudgetVec<u8>,
    values: Values,
    pub(super) payloads: BudgetVec<Span>,
    pub(super) cap: usize,
}

/// A change made alike to every array which holds a value per row, or per element.
pub(super) trait ArrayOp {
    /// `Infallible` for a change which needs no memory.
    type Fail;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Self::Fail>;
}

pub(super) struct Reserve(pub usize);
impl ArrayOp for Reserve {
    type Fail = Full;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Full> {
        array.reserve_exact(self.0 - array.len())
    }
}

pub(super) struct Truncate(pub usize);
impl ArrayOp for Truncate {
    type Fail = Infallible;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Infallible> {
        array.truncate(self.0);
        Ok(())
    }
}

pub(super) struct DropFirst(pub usize);
impl ArrayOp for DropFirst {
    type Fail = Infallible;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Infallible> {
        array.copy_within(self.0.., 0);
        array.truncate(array.len() - self.0);
        Ok(())
    }
}

pub(super) struct SwapRemove(pub usize);
impl ArrayOp for SwapRemove {
    type Fail = Infallible;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Infallible> {
        array.swap_remove(self.0);
        Ok(())
    }
}

pub(super) struct Keep<'a>(pub &'a [bool]);
impl ArrayOp for Keep<'_> {
    type Fail = Infallible;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Infallible> {
        array.retain_mask(self.0);
        Ok(())
    }
}

/// Puts value `at` of the new array where `perm[at]` was, and reserves `cap` values.
pub(super) struct Permute<'a> {
    pub perm: &'a [i32],
    pub cap: usize,
}
impl ArrayOp for Permute<'_> {
    type Fail = Full;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Full> {
        *array = array.beside(self.cap, self.perm.iter().map(|&from| array[from as usize]))?;
        Ok(())
    }
}

/// Lays the runs of values one after the other.
pub(super) struct Gather<'a>(pub &'a [(u32, u32)]);
impl ArrayOp for Gather<'_> {
    type Fail = Full;
    fn apply<T: Copy>(&mut self, array: &mut BudgetVec<T>) -> Result<(), Full> {
        let mut moved = array.beside(array.len(), [])?;
        for &(start, end) in self.0 {
            moved.extend_from_slice(&array[start as usize..end as usize])?;
        }
        *array = moved;
        Ok(())
    }
}

impl Column {
    pub(super) fn new(kind: Kind, budget: &Budget) -> Result<Self, Full> {
        Ok(Self {
            nulls: BudgetVec::new(budget)?,
            tags: BudgetVec::new(budget)?,
            values: match kind {
                Kind::Int => Values::Int(BudgetVec::new(budget)?),
                Kind::Float => Values::Float(BudgetVec::new(budget)?),
                Kind::Text => Values::Text(BudgetVec::new(budget)?),
            },
            payloads: BudgetVec::new(budget)?,
            cap: 0,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.nulls.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nulls.is_empty()
    }
    #[inline]
    pub fn nulls(&self) -> &[bool] {
        &self.nulls
    }
    #[inline]
    pub fn tags(&self) -> &[u8] {
        &self.tags
    }
    #[inline]
    pub const fn values(&self) -> &Values {
        &self.values
    }
    /// A payload per value, or none at all when no value has one.
    #[inline]
    pub fn payloads(&self) -> &[Span] {
        &self.payloads
    }

    #[inline]
    pub fn int(&self, at: usize) -> Option<i64> {
        match &self.values {
            Values::Int(values) if !self.nulls[at] => Some(values[at]),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn cell<'a>(&'a self, arena: &'a Arena, at: usize) -> Cell<'a> {
        let value = match &self.values {
            Values::Int(values) => Value::Int(values[at]),
            Values::Float(values) => Value::Float(values[at]),
            Values::Text(values) => Value::Text(arena.get(values[at])),
        };
        Cell {
            value: (!self.nulls[at]).then_some(value),
            tag: self.tags[at],
            payload: self.payloads.get(at).map_or(&[], |&span| arena.get(span)),
        }
    }

    /// Appends `cell` and returns the bytes its text and payload take. A value of another kind
    /// than the column's counts as the zero of the column.
    #[inline]
    pub(super) fn push(&mut self, arena: &mut Arena, cell: &Cell<'_>) -> Result<usize, Full> {
        let at = self.nulls.len();
        self.nulls.push(cell.value.is_none())?;
        self.tags.push(cell.tag)?;
        let mut bytes = cell.payload.len();
        match (&mut self.values, cell.value) {
            (Values::Int(values), Some(Value::Int(value))) => values.push(value)?,
            (Values::Int(values), _) => values.push(0)?,
            (Values::Float(values), Some(Value::Float(value))) => values.push(value)?,
            (Values::Float(values), _) => values.push(0.0)?,
            (Values::Text(values), Some(Value::Text(text))) => {
                values.push(arena.copy(text)?)?;
                bytes += text.len() + 1;
            }
            (Values::Text(values), _) => values.push(Span::default())?,
        }
        if !cell.payload.is_empty() && self.payloads.is_empty() {
            self.payloads.reserve_exact(self.cap)?;
            self.payloads.resize(at, Span::default())?;
        }
        if !cell.payload.is_empty() || !self.payloads.is_empty() {
            self.payloads.push(arena.copy(cell.payload)?)?;
        }
        Ok(bytes)
    }

    /// Puts `cell` in place of value `at`; a value of another kind counts as for `push`.
    pub(super) fn set(&mut self, arena: &mut Arena, at: usize, cell: &Cell<'_>) -> Result<(), Full> {
        match (&mut self.values, cell.value) {
            (Values::Int(values), Some(Value::Int(value))) => values[at] = value,
            (Values::Int(values), _) => values[at] = 0,
            (Values::Float(values), Some(Value::Float(value))) => values[at] = value,
            (Values::Float(values), _) => values[at] = 0.0,
            (Values::Text(values), Some(Value::Text(text))) => values[at] = arena.copy(text)?,
            (Values::Text(values), _) => values[at] = Span::default(),
        }
        self.nulls[at] = cell.value.is_none();
        self.tags[at] = cell.tag;
        self.set_payload(arena, at, cell.payload)
    }

    pub(super) fn set_payload(&mut self, arena: &mut Arena, at: usize, payload: &[u8]) -> Result<(), Full> {
        if !payload.is_empty() && self.payloads.is_empty() {
            self.payloads.resize(self.nulls.len(), Span::default())?;
        }
        if let Some(stored) = self.payloads.get_mut(at) {
            *stored = arena.copy(payload)?;
        }
        Ok(())
    }

    #[inline]
    pub(super) fn cmp_values(&self, arena: &Arena, a: usize, b: usize) -> Ordering {
        match &self.values {
            Values::Int(values) => values[a].cmp(&values[b]),
            Values::Float(values) => cmp_f8(values[a], values[b]),
            Values::Text(values) => arena.get(values[a]).cmp(arena.get(values[b])),
        }
    }

    pub(super) fn each_array<O: ArrayOp>(&mut self, op: &mut O) -> Result<(), O::Fail> {
        op.apply(&mut self.nulls)?;
        op.apply(&mut self.tags)?;
        match &mut self.values {
            Values::Int(values) => op.apply(values)?,
            Values::Float(values) => op.apply(values)?,
            Values::Text(values) => op.apply(values)?,
        }
        if !self.payloads.is_empty() {
            op.apply(&mut self.payloads)?;
        }
        Ok(())
    }
}
