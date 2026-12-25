#![forbid(unsafe_code)]

//! Format-neutral relation metadata, sampling, tracking entries, and strategy codes
//! (`src/col/api/rel.h`).

use crate::format::{SIFT_COL_MAX_COLS, SIFT_SCOPE_MAX};
use crate::schema::ColSchema;

/// Opaque catalog relation OID (`Oid`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct HostRelId(pub u32);

impl HostRelId {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// 1-based attribute number (`AttrNumber`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct HostAttrNum(pub i16);

impl HostAttrNum {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 > 0
    }
}

/// Cached relation-level column index descriptor (`SiftColRel`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColRelMeta {
    pub index_oid: HostRelId,
    pub heap_oid: HostRelId,
    pub format_major: u16,
    pub schema: ColSchema,
    pub quarantined: bool,
    pub natts: usize,
    pub nkeyatts: usize,
    pub derived_first: usize,
    pub scope_first: usize,
    pub nscope: usize,
    pub scope_leaf: [usize; SIFT_SCOPE_MAX],
    pub scope_cols: [[bool; SIFT_COL_MAX_COLS]; SIFT_SCOPE_MAX],
    pub paths_pending: bool,
    pub stale: bool,
    pub rowkey: bool,
    pub track: bool,
    pub rowkey_attno: HostAttrNum,
    pub journal_known: bool,
    pub journal_lineage: u64,
    pub journal_key_att: HostAttrNum,
}

impl ColRelMeta {
    pub fn new(
        index_oid: HostRelId,
        heap_oid: HostRelId,
        format_major: u16,
        schema: ColSchema,
    ) -> Self {
        let ncols = schema.ncols();
        let derived_first = schema
            .cols
            .iter()
            .position(|d| (d.flags & crate::schema::SIFT_COLD_DERIVED) != 0)
            .unwrap_or(ncols);
        let scope_first = schema
            .cols
            .iter()
            .position(|d| (d.flags & crate::schema::SIFT_COLD_SCOPE) != 0)
            .unwrap_or(ncols);
        let mut scope_leaf = [0usize; SIFT_SCOPE_MAX];
        let mut nscope = 0usize;
        for d in &schema.cols {
            if (d.flags & crate::schema::SIFT_COLD_SCOPE) != 0 && nscope < SIFT_SCOPE_MAX {
                scope_leaf[nscope] = d.id as usize;
                nscope += 1;
            }
        }
        Self {
            index_oid,
            heap_oid,
            format_major,
            schema,
            quarantined: false,
            natts: ncols,
            nkeyatts: ncols,
            derived_first,
            scope_first,
            nscope,
            scope_leaf,
            scope_cols: [[false; SIFT_COL_MAX_COLS]; SIFT_SCOPE_MAX],
            paths_pending: false,
            stale: false,
            rowkey: false,
            track: false,
            rowkey_attno: HostAttrNum::INVALID,
            journal_known: false,
            journal_lineage: 0,
            journal_key_att: HostAttrNum::INVALID,
        }
    }
}

/// Auto-choice diagnostic bit flags (`SIFT_CHOICE_*`).
pub const SIFT_CHOICE_AUTO: u32 = 1;
pub const SIFT_CHOICE_ADVICE: u32 = 2;
pub const SIFT_CHOICE_CAP: u32 = 4;
pub const SIFT_CHOICE_ACTION: u32 = 8;
pub const SIFT_CHOICE_ALL: u32 = 15;

/// Extended index scan strategy numbers (`COL_STRAT_*` in `src/col/api/rel.h`).
pub const COL_STRAT_JSONB_EXISTS: u16 = 30;
pub const COL_STRAT_ARRAY_OVERLAP: u16 = 31;
pub const COL_STRAT_JSONB_TYPE: u16 = 32;
pub const COL_STRAT_JSONB_LENGTH: u16 = 33;

pub const COL_ORDERED_MARK: &str = "sift_ordered_scan";
pub const COL_ORDERED_PAIR_MARK: &str = "sift_ordered_pair_scan";

#[inline]
pub const fn col_json_type_arg(leaf: i32, mask: u32) -> i64 {
    ((leaf as i64) << 16) | ((mask as i64) & 0xFFFF)
}

#[inline]
pub const fn col_json_type_leaf(arg: i64) -> i32 {
    (arg >> 16) as i32
}

#[inline]
pub const fn col_json_type_mask(arg: i64) -> u32 {
    (arg & 0xFFFF) as u32
}

#[inline]
pub const fn col_json_length_arg(leaf: i32, strat: u8, n: i32) -> i64 {
    ((leaf as i64) << 36) | (((strat as i64) & 0xF) << 32) | ((n as u32) as i64)
}

#[inline]
pub const fn col_json_length_leaf(arg: i64) -> i32 {
    (arg >> 36) as i32
}

#[inline]
pub const fn col_json_length_strat(arg: i64) -> u8 {
    ((arg >> 32) & 0xF) as u8
}

#[inline]
pub const fn col_json_length_n(arg: i64) -> i32 {
    (arg as u32) as i32
}
