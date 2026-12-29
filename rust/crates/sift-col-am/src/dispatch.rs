#![forbid(unsafe_code)]

//! Format-agnostic `sift_col` Index AM router, quarantine guard, `format1_only()`
//! auto-routing, and PG18+ CompareType / Strategy translation tables
//! (`src/col/am/{am.c,format_ops.h}`).

use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_host::SiftError;

/// Format major 1 constant (`SIFT_FORMAT_MAJOR`).
pub const SIFT_FORMAT1_MAJOR: u16 = 1;
/// Re-export of Format major 2 constant (`SIFT_FORMAT2_MAJOR`).
pub const SIFT_FORMAT2_MAJOR_ID: u16 = SIFT_FORMAT2_MAJOR;

/// Supported on-disk format majors for `sift_col` indexes.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum FormatMajor {
    F1 = 1,
    #[default]
    F2 = 2,
}

impl FormatMajor {
    /// All supported on-disk format majors in ascending version order.
    pub const ALL: &'static [Self] = &[Self::F1, Self::F2];

    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Resolves a numeric format major, falling back to `F1` for legacy/unknown values.
    #[inline]
    pub const fn from_u16_or_f1(major: u16) -> Self {
        match major {
            2 => Self::F2,
            _ => Self::F1,
        }
    }

    /// Format 2+ tracks row addresses directly via one trigger for UPDATE/DELETE;
    /// Format 1 tracks by row key column or `ctid` (`SiftColFormatOps.tracks_addresses`).
    #[inline]
    pub const fn tracks_addresses(self) -> bool {
        self.as_u16() >= Self::F2.as_u16()
    }

    /// Resolves a numeric format major or raises `ERRCODE_FEATURE_NOT_SUPPORTED`
    /// (`sift_col_ops_of_major` in `src/col/am/am.c`).
    pub fn from_u16(major: u16) -> Result<Self, SiftError> {
        match major {
            1 => Ok(Self::F1),
            2 => Ok(Self::F2),
            _ => Err(SiftError::unsupported(
                format!("sift_col has no engine for format major {major}"),
                "Install the pg_sift release that wrote the index, or REINDEX it.",
            )),
        }
    }
}

/// PostgreSQL 18+ `CompareType` values mapped to btree strategy numbers 1..=5.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CompareType {
    Invalid = 0,
    Lt = 1,
    Le = 2,
    Eq = 3,
    Ge = 4,
    Gt = 5,
}

/// Translates a `sift_col` btree strategy number (`1..=5`) to PG18+ `CompareType`
/// (`col_translatestrategy` in `src/col/am/am.c`).
#[inline]
pub const fn translate_strategy(strategy: u16) -> CompareType {
    match strategy {
        1 => CompareType::Lt,
        2 => CompareType::Le,
        3 => CompareType::Eq,
        4 => CompareType::Ge,
        5 => CompareType::Gt,
        _ => CompareType::Invalid,
    }
}

/// Translates a PG18+ `CompareType` back to a `sift_col` btree strategy number
/// (`col_translatecmptype` in `src/col/am/am.c`).
#[inline]
pub const fn translate_cmptype(cmptype: CompareType) -> Option<u16> {
    match cmptype {
        CompareType::Lt => Some(1),
        CompareType::Le => Some(2),
        CompareType::Eq => Some(3),
        CompareType::Ge => Some(4),
        CompareType::Gt => Some(5),
        CompareType::Invalid => None,
    }
}

/// ACL level required by a `SIFT_SQL_*` index function (`require_acl` in `sql_dispatch.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SqlAcl {
    Inspect,
    Maintain,
}

/// Inspection and maintenance SQL functions routed by index format (`SiftColSqlFn`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftColSqlFn {
    Space = 0,
    Extents = 1,
    ShrinkHistory = 2,
    IndexInfo = 3,
    Segments = 4,
    Leaves = 5,
    Sections = 6,
    Verify = 7,
    Maintain = 8,
    MaintenanceDue = 9,
    MaintenanceStatus = 10,
    Tracking = 11,
    WorkerState = 12,
    WorkerHistory = 13,
    Refresh = 14,
    Clustering = 15,
    Choices = 16,
}

impl SiftColSqlFn {
    #[inline]
    pub const fn required_acl(self) -> SqlAcl {
        match self {
            Self::Verify | Self::Maintain | Self::Refresh => SqlAcl::Maintain,
            _ => SqlAcl::Inspect,
        }
    }
}
