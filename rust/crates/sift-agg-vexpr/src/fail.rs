//! Row-major error tracking and PostgreSQL SQLSTATE mapping for `sift-agg-vexpr`.
//!
//! Mirrors `Fail` / `ErrKind` in `src/agg/vexpr/vexpr.h` and `raise_fail` in
//! `src/agg/vexpr/vexpr.c`. Errors are recorded in a row-index lattice so the
//! lowest failing active row always wins, preserving PostgreSQL's row-by-row,
//! left-to-right raising order across vectorized batches.

use core::fmt;

use sift_host::SiftError;
use sift_vec::{BitMask2048, VEC_LEN, vec_word_count};

/// Error captured from a PostgreSQL host fallback expression (`E_HOST`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PgHostErr {
    pub sqlstate: String,
    pub message: String,
    pub detail: String,
    pub hint: String,
}

impl PgHostErr {
    pub fn new(sqlstate: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            sqlstate: sqlstate.into(),
            message: message.into(),
            detail: String::new(),
            hint: String::new(),
        }
    }
}

/// Exact PostgreSQL data-exception / runtime error kind raised by a `vexpr` op.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VexprErrKind {
    Int2OutOfRange,
    Int4OutOfRange,
    Int8OutOfRange,
    DivisionByZero,
    FloatOverflow,
    FloatUnderflow,
    FloatDivisionByZero,
    TimestampOutOfRange,
    DateOutOfRange,
    NegativeSubstrLen,
    InvalidParameterValue(String),
    NumericNanUnsupported,
    Host(PgHostErr),
}

impl VexprErrKind {
    /// Five-character PostgreSQL `SQLSTATE` code for this error.
    pub fn sqlstate(&self) -> &str {
        match self {
            Self::Int2OutOfRange
            | Self::Int4OutOfRange
            | Self::Int8OutOfRange
            | Self::FloatOverflow
            | Self::FloatUnderflow => "22003",
            Self::DivisionByZero | Self::FloatDivisionByZero => "22012",
            Self::TimestampOutOfRange | Self::DateOutOfRange => "22008",
            Self::NegativeSubstrLen => "22011",
            Self::InvalidParameterValue(_) => "22023",
            Self::NumericNanUnsupported => "0A000",
            Self::Host(h) => &h.sqlstate,
        }
    }

    /// Canonical PostgreSQL error message for this error kind.
    pub fn message(&self) -> &str {
        match self {
            Self::Int2OutOfRange => "smallint out of range",
            Self::Int4OutOfRange => "integer out of range",
            Self::Int8OutOfRange => "bigint out of range",
            Self::DivisionByZero | Self::FloatDivisionByZero => "division by zero",
            Self::FloatOverflow => "value out of range: overflow",
            Self::FloatUnderflow => "value out of range: underflow",
            Self::TimestampOutOfRange => "timestamp out of range",
            Self::DateOutOfRange => "date out of range for timestamp",
            Self::NegativeSubstrLen => "negative substring length not allowed",
            Self::InvalidParameterValue(msg) => msg.as_str(),
            Self::NumericNanUnsupported => {
                "a numeric NaN cannot be computed by the vectorized expressions"
            }
            Self::Host(h) => h.message.as_str(),
        }
    }

    /// Converts this `vexpr` error into a workspace [`SiftError`].
    pub fn to_sift_error(&self) -> SiftError {
        match self {
            Self::Int2OutOfRange
            | Self::Int4OutOfRange
            | Self::Int8OutOfRange
            | Self::FloatOverflow
            | Self::FloatUnderflow
            | Self::TimestampOutOfRange
            | Self::DateOutOfRange => SiftError::Range {
                msg: self.message().to_owned(),
            },
            Self::DivisionByZero
            | Self::FloatDivisionByZero
            | Self::NegativeSubstrLen
            | Self::InvalidParameterValue(_) => SiftError::InvalidParam {
                msg: self.message().to_owned(),
            },
            Self::NumericNanUnsupported => SiftError::unsupported(
                self.message(),
                "Run the statement with sift.enable_agg = off.",
            ),
            Self::Host(h) => SiftError::HostPropagate {
                msg: h.message.clone(),
                detail: h.detail.clone(),
                hint: h.hint.clone(),
            },
        }
    }
}

impl fmt::Display for VexprErrKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.sqlstate(), self.message())
    }
}

/// First failing row in a vectorized expression batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VexprBatchError {
    pub row: u32,
    pub kind: VexprErrKind,
}

impl VexprBatchError {
    pub fn sqlstate(&self) -> &str {
        self.kind.sqlstate()
    }

    pub fn to_sift_error(&self) -> SiftError {
        self.kind.to_sift_error()
    }
}

impl fmt::Display for VexprBatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "row {}: {}", self.row, self.kind)
    }
}

impl std::error::Error for VexprBatchError {}

/// Row-major error precedence lattice (`Fail` in `src/agg/vexpr/vexpr.h`).
///
/// Tracks the minimum failing row index across all operations in a program.
/// Subsequent operations only replace the tracked failure if they fail on a
/// strictly smaller row index (`row < first_row`), matching PostgreSQL's
/// row-by-row evaluation order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailTracker {
    pub first_row: u32,
    pub error: Option<VexprErrKind>,
}

impl Default for FailTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FailTracker {
    pub const NO_ERROR: u32 = u32::MAX;

    #[inline]
    pub const fn new() -> Self {
        Self {
            first_row: Self::NO_ERROR,
            error: None,
        }
    }

    #[inline]
    pub const fn has_error(&self) -> bool {
        self.first_row != Self::NO_ERROR
    }

    /// Records a failure at `row`; keeps the earliest row (and earliest op on ties).
    #[inline]
    pub fn record(&mut self, row: u32, kind: VexprErrKind) {
        if row < self.first_row {
            self.first_row = row;
            self.error = Some(kind);
        }
    }

    /// Bitmask of rows in 64-bit word `word_idx` strictly preceding `first_row`
    /// (`fail_live` in `src/agg/vexpr/vexpr.h`).
    #[inline]
    pub const fn live_word(&self, word_idx: usize) -> u64 {
        let base = (word_idx as u64) * 64;
        let fr = self.first_row as u64;
        if fr >= base + 64 {
            u64::MAX
        } else if fr <= base {
            0
        } else {
            (1u64 << (fr - base)) - 1
        }
    }

    /// Intersects `mask` with all rows strictly preceding `first_row`.
    pub fn filter_live(&self, mask: &BitMask2048, n_raw: u16) -> BitMask2048 {
        let n = n_raw.min(VEC_LEN as u16);
        let nw = vec_word_count(n);
        let mut out = BitMask2048::ZERO;
        for w in 0..nw {
            out.words[w] = mask.words[w] & self.live_word(w);
        }
        out.mask_tail(n);
        out
    }

    /// Converts the tracked state into `Result<(), VexprBatchError>`.
    pub fn into_result(self) -> Result<(), VexprBatchError> {
        match self.error {
            Some(kind) if self.first_row != Self::NO_ERROR => Err(VexprBatchError {
                row: self.first_row,
                kind,
            }),
            _ => Ok(()),
        }
    }
}
