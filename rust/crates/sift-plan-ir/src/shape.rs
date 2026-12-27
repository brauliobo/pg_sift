//! Pure shape validators (`FilterReg`, `JoinShape`, `AsofShape`, `DateBinShape`, `WinShape`),
//! mirroring `src/agg/plan/shape.{h,c}`.

use crate::expr::Interval16;
use crate::types::JoinType;
use sift_abi::pg::USECS_PER_DAY;

/// Maximum distinct `FILTER (WHERE ...)` clauses tracked in a pivot mask.
pub(crate) const SIFT_PIVOT_MAX_FILTERS: usize = 64;

/// Per-row hash table + tuple header overhead in bytes (`SHAPE_BUILD_ROW_OVERHEAD`).
pub(crate) const SHAPE_BUILD_ROW_OVERHEAD: f64 = 40.0;

/// Verdict returned by pure operator shape checks (`SiftShapeVerdict`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum ShapeVerdict {
    Ok,
    FilterTooMany,
    JoinType,
    JoinNoEqui,
    JoinResidual,
    JoinUnhashable,
    JoinFits,
    AsofJoinType,
    AsofSubquery,
    AsofLimit,
    AsofOffset,
    AsofOrder,
    AsofNoKey,
    AsofKeys,
    AsofTsQual,
    AsofOtherQual,
    AsofOn,
    AsofType,
    DateBinArgs,
    DateBinStride,
    DateBinMonths,
    DateBinOrigin,
    DateBinType,
    WinFunc,
    WinType,
    WinFrame,
    WinNoNeed,
}

/// Deduplicating registry for up to 64 distinct `FILTER` clauses (`SiftFilterReg`).
#[derive(Clone, Default, Debug)]
pub struct FilterReg {
    clauses: Vec<Vec<u8>>,
    max_filters: usize,
}

impl FilterReg {
    pub fn new() -> Self {
        Self::with_limit(SIFT_PIVOT_MAX_FILTERS)
    }

    pub fn with_limit(max_filters: usize) -> Self {
        Self {
            clauses: Vec::new(),
            max_filters: max_filters.min(SIFT_PIVOT_MAX_FILTERS),
        }
    }

    /// Registers a canonical clause byte slice, returning its bit index or `Err(FilterTooMany)`.
    pub fn add(&mut self, canon: &[u8]) -> Result<usize, ShapeVerdict> {
        if let Some(pos) = self.clauses.iter().position(|c| c.as_slice() == canon) {
            return Ok(pos);
        }
        if self.clauses.len() >= self.max_filters {
            return Err(ShapeVerdict::FilterTooMany);
        }
        let idx = self.clauses.len();
        self.clauses.push(canon.to_vec());
        Ok(idx)
    }

    pub fn count(&self) -> usize {
        self.clauses.len()
    }

    pub fn truncate(&mut self, n: usize) {
        if n < self.clauses.len() {
            self.clauses.truncate(n);
        }
    }
}

/// Grace hash join type accepted by `check_join_shape`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum GraceJoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
}

/// Input description for Grace hash join shape checking (`SiftJoinShape`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct JoinShape {
    pub join_type: JoinType,
    pub nequi: u32,
    pub nother: u32,
    pub nunhashable: u32,
    pub build_rows: f64,
    pub build_width: f64,
    pub hash_mem_bytes: u64,
}

/// Estimated build-side hash table bytes (`sift_shape_build_bytes`).
pub fn shape_build_bytes(rows: f64, width: f64) -> u64 {
    let bytes = rows.max(0.0) * (width.max(0.0) + SHAPE_BUILD_ROW_OVERHEAD);
    if bytes >= 9.0e18 {
        u64::MAX / 2
    } else {
        bytes as u64
    }
}

/// Validates a Grace hash join shape (`sift_shape_join`).
pub fn check_join_shape(s: &JoinShape) -> Result<GraceJoinType, ShapeVerdict> {
    let jt = match s.join_type {
        JoinType::Inner => GraceJoinType::Inner,
        JoinType::Left => GraceJoinType::Left,
        JoinType::Right => GraceJoinType::Right,
        JoinType::Full => GraceJoinType::Full,
        JoinType::Semi => GraceJoinType::Semi,
        JoinType::Anti => GraceJoinType::Anti,
        JoinType::RightAnti | JoinType::Other => return Err(ShapeVerdict::JoinType),
    };
    if s.nequi == 0 {
        return Err(ShapeVerdict::JoinNoEqui);
    }
    if s.nunhashable > 0 {
        return Err(ShapeVerdict::JoinUnhashable);
    }
    if s.hash_mem_bytes > 0
        && shape_build_bytes(s.build_rows, s.build_width) <= s.hash_mem_bytes / 2
    {
        return Err(ShapeVerdict::JoinFits);
    }
    Ok(jt)
}

/// Timestamp comparison operator in an ASOF lateral join (`SiftAsofCmp`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum AsofCmp {
    Le,
    Lt,
    Ge,
    Gt,
}

/// ASOF search direction (`SiftAsofDir`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum AsofDir {
    Backward,
    Forward,
}

/// Compiled ASOF specification (`SiftAsofSpec`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct AsofSpec {
    pub dir: AsofDir,
    pub strict: bool,
}

/// Input description for lateral ASOF join shape checking (`SiftAsofShape`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AsofShape {
    pub join_type: JoinType,
    pub on_true: bool,
    pub single_table: bool,
    pub limit_one: bool,
    pub has_offset: bool,
    pub nsort: u32,
    pub sort_on_ts: bool,
    pub sort_desc: bool,
    pub nkey_eq: u32,
    pub nts_cmp: u32,
    pub ts_cmp: AsofCmp,
    pub nother: u32,
    pub types_ok: bool,
}

/// Validates a lateral ASOF join shape (`sift_shape_asof`).
pub fn check_asof_shape(s: &AsofShape) -> Result<AsofSpec, ShapeVerdict> {
    let backward = matches!(s.ts_cmp, AsofCmp::Le | AsofCmp::Lt);
    if !matches!(s.join_type, JoinType::Left | JoinType::Inner) {
        return Err(ShapeVerdict::AsofJoinType);
    }
    if !s.on_true {
        return Err(ShapeVerdict::AsofOn);
    }
    if !s.single_table {
        return Err(ShapeVerdict::AsofSubquery);
    }
    if !s.limit_one {
        return Err(ShapeVerdict::AsofLimit);
    }
    if s.has_offset {
        return Err(ShapeVerdict::AsofOffset);
    }
    if s.nsort != 1 || !s.sort_on_ts {
        return Err(ShapeVerdict::AsofOrder);
    }
    if s.nkey_eq == 0 {
        return Err(ShapeVerdict::AsofNoKey);
    }
    if s.nkey_eq > 1 {
        return Err(ShapeVerdict::AsofKeys);
    }
    if s.nts_cmp != 1 {
        return Err(ShapeVerdict::AsofTsQual);
    }
    if s.nother > 0 {
        return Err(ShapeVerdict::AsofOtherQual);
    }
    if !s.types_ok {
        return Err(ShapeVerdict::AsofType);
    }
    if backward != s.sort_desc {
        return Err(ShapeVerdict::AsofOrder);
    }
    Ok(AsofSpec {
        dir: if backward {
            AsofDir::Backward
        } else {
            AsofDir::Forward
        },
        strict: matches!(s.ts_cmp, AsofCmp::Lt | AsofCmp::Gt),
    })
}

/// Input description for `date_bin(stride, ts, origin)` shape checking.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct DateBinShape {
    pub stride_const: bool,
    pub stride_null: bool,
    pub origin_const: bool,
    pub origin_null: bool,
    pub source_ok: bool,
    pub stride: Interval16,
    pub origin: i64,
}

/// Validated `date_bin` parameters.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct DateBinSpec {
    pub stride_us: i64,
    pub origin_us: i64,
}

/// Validates `date_bin(stride, ts, origin)` (`sift_shape_datebin`).
pub fn check_datebin_shape(s: &DateBinShape) -> Result<DateBinSpec, ShapeVerdict> {
    if !s.stride_const || !s.origin_const || s.stride_null || s.origin_null {
        return Err(ShapeVerdict::DateBinArgs);
    }
    if !s.source_ok {
        return Err(ShapeVerdict::DateBinType);
    }
    if s.origin == i64::MIN || s.origin == i64::MAX {
        return Err(ShapeVerdict::DateBinOrigin);
    }
    if s.stride.months != 0 {
        return Err(ShapeVerdict::DateBinMonths);
    }
    let days_us = (s.stride.days as i64)
        .checked_mul(USECS_PER_DAY)
        .ok_or(ShapeVerdict::DateBinStride)?;
    let stride_us = days_us
        .checked_add(s.stride.time_us)
        .ok_or(ShapeVerdict::DateBinStride)?;
    if stride_us <= 0 {
        return Err(ShapeVerdict::DateBinStride);
    }
    Ok(DateBinSpec {
        stride_us,
        origin_us: s.origin,
    })
}

/// Extended window function kinds (`SiftWinxKind`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum WinxKind {
    RowNumber,
    Rank,
    DenseRank,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    VarSamp,
    VarPop,
    StddevSamp,
    StddevPop,
}

impl WinxKind {
    pub(crate) const fn takes_arg(self) -> bool {
        !matches!(self, Self::RowNumber | Self::Rank | Self::DenseRank)
    }

    pub(crate) const fn is_var(self) -> bool {
        matches!(
            self,
            Self::VarSamp | Self::VarPop | Self::StddevSamp | Self::StddevPop
        )
    }
}

/// Vector element types supported by `SiftWinx`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum WinArgType {
    I32,
    I64,
    F64,
    Num64,
    Num128,
    Other,
}

/// Single window function entry inside [`WinShape`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct WinShapeFunc {
    pub kind: WinxKind,
    pub arg_type: WinArgType,
    pub has_filter: bool,
    pub known: bool,
}

/// Input description for `SiftWinx` eligibility (`SiftWinShape`).
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct WinShape {
    pub funcs: Vec<WinShapeFunc>,
    pub frame_from_start: bool,
    pub window_mode: bool,
    pub topk: bool,
}

/// Checks whether `SiftWinx` is needed and supported (`sift_shape_winx`).
pub fn check_winx_shape(s: &WinShape) -> ShapeVerdict {
    if !s.window_mode || s.topk || !s.frame_from_start {
        return ShapeVerdict::WinFrame;
    }
    let mut needed = false;
    for f in &s.funcs {
        if !f.known {
            return ShapeVerdict::WinFunc;
        }
        if f.kind.takes_arg() && matches!(f.arg_type, WinArgType::Other) {
            return ShapeVerdict::WinType;
        }
        if f.has_filter
            || f.kind.is_var()
            || (f.kind.takes_arg() && matches!(f.arg_type, WinArgType::Num64 | WinArgType::Num128))
        {
            needed = true;
        }
    }
    if needed {
        ShapeVerdict::Ok
    } else {
        ShapeVerdict::WinNoNeed
    }
}
