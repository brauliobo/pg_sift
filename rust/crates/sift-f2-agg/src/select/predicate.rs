use core::cmp::Ordering;

use super::Verdict;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
};
use sift_vec::rows::retain_rows;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Compare {
    #[inline]
    pub const fn from_op(op: u32) -> Option<Self> {
        Some(match op {
            SIFT_COL_CMP_EQ => Self::Eq,
            SIFT_COL_CMP_NE => Self::Ne,
            SIFT_COL_CMP_LT => Self::Lt,
            SIFT_COL_CMP_LE => Self::Le,
            SIFT_COL_CMP_GT => Self::Gt,
            SIFT_COL_CMP_GE => Self::Ge,
            _ => return None,
        })
    }

    #[inline]
    pub const fn holds(self, ord: Ordering) -> bool {
        match self {
            Self::Eq => ord.is_eq(),
            Self::Ne => ord.is_ne(),
            Self::Lt => ord.is_lt(),
            Self::Le => ord.is_le(),
            Self::Gt => ord.is_gt(),
            Self::Ge => ord.is_ge(),
        }
    }
}

/// Clears each marked row whose value is NULL or fails the comparison with `bound`.
/// `value` returns `None` for a NULL.
pub fn retain_ints(rows: &mut [u64], cmp: Compare, bound: i64, value: impl Fn(usize) -> Option<i64>) {
    match cmp {
        Compare::Eq => retain_rows(rows, |r| value(r).is_some_and(|v| v == bound)),
        Compare::Ne => retain_rows(rows, |r| value(r).is_some_and(|v| v != bound)),
        Compare::Lt => retain_rows(rows, |r| value(r).is_some_and(|v| v < bound)),
        Compare::Le => retain_rows(rows, |r| value(r).is_some_and(|v| v <= bound)),
        Compare::Gt => retain_rows(rows, |r| value(r).is_some_and(|v| v > bound)),
        Compare::Ge => retain_rows(rows, |r| value(r).is_some_and(|v| v >= bound)),
    }
}

/// The type a leaf stores.
#[derive(Clone, Copy, Debug)]
pub struct LeafKind {
    pub json_tag: u8,
    pub numeric: bool,
}

/// What a leaf says of a row besides its value. A NULL with a tag is a value the leaf could not hold.
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub isnull: bool,
    pub tag: u8,
}

impl Cell {
    /// Tests the JSON type of the row against a mask of type tags.
    pub fn json_type_in(self, leaf: LeafKind, mask: i64) -> Verdict {
        let tag = match self.tag {
            SIFT_COLTAG_UNKNOWN if !self.isnull => leaf.json_tag,
            tag if !self.isnull => tag,
            tag @ (SIFT_COLTAG_STRING..=SIFT_COLTAG_ARRAY | SIFT_COLTAG_JNULL | SIFT_COLTAG_UNSURE) => tag,
            _ => SIFT_COLTAG_UNKNOWN,
        };
        if tag == SIFT_COLTAG_UNSURE { Verdict::Maybe } else { ((mask >> tag) & 1 != 0).into() }
    }
}

/// The part of a predicate that needs no value.
#[derive(Clone, Copy, Debug)]
pub struct NullTest {
    pub op: u32,
    /// The predicate holds for every value the leaf could not hold.
    pub unheld_passes: bool,
}

impl NullTest {
    /// The verdict when the cell alone decides; `None` when the value must be tested.
    #[inline]
    pub const fn verdict(self, leaf: LeafKind, cell: Cell) -> Option<Verdict> {
        if !cell.isnull {
            return match self.op {
                SIFT_COL_CMP_ISNULL => Some(Verdict::No),
                SIFT_COL_CMP_NOTNULL => Some(Verdict::Yes),
                _ => None,
            };
        }
        Some(if cell.tag == SIFT_COLTAG_UNSURE && leaf.numeric {
            self.numeric_nan()
        } else if cell.tag != SIFT_COLTAG_UNKNOWN {
            if self.unheld_passes { Verdict::Yes } else { Verdict::Maybe }
        } else if self.op == SIFT_COL_CMP_ISNULL {
            Verdict::Yes
        } else {
            Verdict::No
        })
    }

    /// NaN sorts above every number.
    const fn numeric_nan(self) -> Verdict {
        match self.op {
            SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_NOTNULL => Verdict::Yes,
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_IN | SIFT_COL_CMP_ISNULL => Verdict::No,
            _ => Verdict::Maybe,
        }
    }
}
