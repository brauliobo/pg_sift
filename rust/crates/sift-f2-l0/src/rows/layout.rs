use sift_abi::range::SiftBound;
use sift_host::SiftError;

use crate::wire::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS};

/// The packed bound of a row: its leading integer sort columns, then its address.
pub type RowKey = [u8; SIFT_BOUND_BYTES];

const HEAD_BYTES: usize = 8 + 3 * 4 + SIFT_BOUND_BYTES;
const START_BYTES: usize = 4;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Kind {
    Int,
    Float,
    Text,
}

impl Kind {
    /// Bytes charged for a value of this kind, with its null flag and tag.
    #[inline]
    pub(crate) const fn slot_bytes(self) -> usize {
        match self {
            Self::Int | Self::Float => 10,
            Self::Text => 14,
        }
    }
}

/// A sort column with its `SIFT_KEY_*` flags.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SortKey {
    pub col: usize,
    pub flags: u8,
}

/// Columns whose values belong to the elements that column `col` counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Group {
    pub col: usize,
    pub members: Vec<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Layout {
    kinds: Vec<Kind>,
    parents: Vec<Option<usize>>,
    top: Vec<usize>,
    groups: Vec<Group>,
    sort: Vec<SortKey>,
    key_cols: usize,
    row_bytes: usize,
}

impl Layout {
    /// `parents[col]` names the group column of a member; a layout without groups may pass none.
    pub fn new(kinds: Vec<Kind>, mut parents: Vec<Option<usize>>, sort: Vec<SortKey>) -> Self {
        parents.resize(kinds.len(), None);
        let members = |group| {
            let of_group = |&col: &usize| parents[col] == Some(group);
            (0..parents.len()).filter(of_group).collect::<Vec<_>>()
        };
        let groups: Vec<Group> = (0..kinds.len())
            .map(|col| Group { col, members: members(col) })
            .filter(|group| !group.members.is_empty())
            .collect();
        let top: Vec<usize> = (0..kinds.len()).filter(|&col| parents[col].is_none()).collect();
        let slots: usize = top.iter().map(|&col| kinds[col].slot_bytes()).sum();
        let int_keys = sort.iter().take_while(|key| kinds[key.col] == Kind::Int);
        Self {
            key_cols: int_keys.count().min(SIFT_BOUND_COMPS),
            row_bytes: HEAD_BYTES + slots + groups.len() * START_BYTES,
            kinds,
            parents,
            top,
            groups,
            sort,
        }
    }

    #[inline]
    pub fn kinds(&self) -> &[Kind] {
        &self.kinds
    }

    #[inline]
    pub fn ncols(&self) -> usize {
        self.kinds.len()
    }

    /// The columns with one value per row.
    #[inline]
    pub fn top(&self) -> &[usize] {
        &self.top
    }

    #[inline]
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    #[inline]
    pub fn parent(&self, col: usize) -> Option<usize> {
        self.parents[col]
    }

    #[inline]
    pub fn sort(&self) -> &[SortKey] {
        &self.sort
    }

    /// Bytes charged for a row before its texts and elements.
    #[inline]
    pub const fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    /// The key of a row whose column `col` holds the number `int_at(col)`. The address belongs to
    /// it only when every sort column does.
    pub fn key_of(&self, int_at: impl Fn(usize) -> Option<i64>, tid: Option<u64>) -> Result<RowKey, SiftError> {
        let ints = self.sort[..self.key_cols].iter().map(|key| (int_at(key.col), key.flags));
        pack_key(ints, self.sort.len(), tid)
    }
}

/// The key of a row with these leading integer sort columns, each with its flags, of `nsort` sort columns.
pub fn pack_key(
    ints: impl Iterator<Item = (Option<i64>, u8)>,
    nsort: usize,
    tid: Option<u64>,
) -> Result<RowKey, SiftError> {
    if nsort == 0 {
        return Ok([0; SIFT_BOUND_BYTES]);
    }
    let (mut bound, mut pushed) = (SiftBound::empty(), 0);
    let fits = ints.take(SIFT_BOUND_COMPS).all(|(value, flags)| {
        pushed += 1;
        match value {
            Some(value) => bound.push_key_i64(value, flags.into()),
            None => bound.push_key_null(flags.into()),
        }
    });
    if fits && tid.is_none_or(|tid| pushed < nsort || bound.push_tid(tid)) {
        return Ok(bound.pack_bytes());
    }
    Err(SiftError::invalid(
        "the bound of a row holds its leading integer key columns, at most SIFT_BOUND_COMPS, and, with no more, its address",
    ))
}
