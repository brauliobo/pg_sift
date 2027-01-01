use sift_host::SiftError;

use crate::abi_consts::SIFT_ATTR_MAXCOLS;

/// What a segment knows of a stored column of a document. The values stand in an array of their own.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum AttributeState {
    #[default]
    Value = 0,
    Null = 1,
    /// The segment does not have it: the row must be read.
    Unknown = 2,
}

/// The columns stored beside the documents. Only integers have values; any other column is counted but not stored.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AttributeLayout {
    columns: u8,
    integers: u8,
}

impl AttributeLayout {
    /// `integers` has a bit for each column.
    pub fn new(columns: usize, integers: u8) -> Result<Self, SiftError> {
        if columns > SIFT_ATTR_MAXCOLS || u32::from(integers) >> columns != 0 {
            return Err(SiftError::invariant(format!("sift: a segment with {columns} stored columns, {integers:#x}")));
        }
        Ok(Self { columns: columns as u8, integers })
    }

    pub const fn columns(self) -> usize {
        self.columns as usize
    }

    pub const fn is_integer(self, column: usize) -> bool {
        self.integers >> column & 1 != 0
    }

    pub const fn is_empty(self) -> bool {
        self.columns == 0
    }

    /// The columns whose bit is set in `nulls` have no value in a row.
    pub fn with_value(self, nulls: u8) -> impl Iterator<Item = usize> {
        (0..self.columns()).filter(move |&column| self.is_integer(column) && nulls >> column & 1 == 0)
    }
}
