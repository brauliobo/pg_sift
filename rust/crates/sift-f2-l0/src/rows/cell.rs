use core::ops::Deref;

use sift_host::SiftError;

use crate::batch_wire::cell_state_of;

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Value<'a> {
    Int(i64),
    Float(f64),
    Text(&'a [u8]),
}

/// One value of a row; `tag` and `payload` carry what a JSON leaf holds beside its type.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Cell<'a> {
    pub value: Option<Value<'a>>,
    pub tag: u8,
    pub payload: &'a [u8],
}

impl<'a> Cell<'a> {
    pub const NULL: Self = Self { value: None, tag: 0, payload: &[] };

    #[inline]
    pub const fn new(value: Value<'a>) -> Self {
        Self { value: Some(value), tag: 0, payload: &[] }
    }

    #[inline]
    pub const fn int(&self) -> Option<i64> {
        match self.value {
            Some(Value::Int(value)) => Some(value),
            _ => None,
        }
    }

    /// The elements a row has in the group whose count this cell holds.
    #[inline]
    pub fn elem_count(&self) -> usize {
        self.int().unwrap_or(0) as u32 as usize
    }

    #[inline]
    pub const fn state(&self) -> u8 {
        cell_state_of(self.value.is_none(), self.tag)
    }
}

/// A row to append: a cell per top column and, per member of a group, a cell per element.
/// `group` is the place of the group in the layout.
pub trait RowSource {
    fn cell(&self, col: usize) -> Cell<'_>;
    fn elem(&self, group: usize, col: usize, at: usize) -> Cell<'_>;
}

/// Rows to append, by column: `count` values of column `col`, which are one per row or, for the
/// member of a group, those of the elements of all rows. The column of a group comes before its
/// members.
pub trait ColumnSource {
    fn values(
        &mut self,
        col: usize,
        count: usize,
        put: &mut impl FnMut(&Cell<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError>;
}

/// A decoded row; `elems[col]` holds the elements of member `col` of a group.
#[derive(Copy, Clone, Debug)]
pub struct CellRow<'a, E> {
    pub cells: &'a [Cell<'a>],
    pub elems: &'a [E],
}

impl<'a, E: Deref<Target = [Cell<'a>]>> RowSource for CellRow<'a, E> {
    #[inline]
    fn cell(&self, col: usize) -> Cell<'_> {
        self.cells[col]
    }
    #[inline]
    fn elem(&self, _group: usize, col: usize, at: usize) -> Cell<'_> {
        self.elems[col][at]
    }
}
