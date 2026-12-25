//! Typestate `TwoPreaggBuilder -> TwoPreaggCtx` and strongly-typed
//! `SpineProbeCache` (`src/col/f2/agg/{two_preagg_ctx.c,two_preagg_spine.c}`).
//!
//! Eliminates two historical C bug classes by construction (`87eab21beb`):
//! 1. Exhaustive `SpineKeyKind::from_oid(typid)` (`DateI32` vs `TimestampI64` /
//!    `TimestamptzI64`) makes `SVEC_I32`/`SVEC_I64` width mismatches impossible.
//! 2. Typestate `TwoPreaggBuilder` requires `RangeDimState` (`Option`) and
//!    `elem_schema` (`Box<[VecTag]>`) BEFORE constructing `TwoPreaggCtx` and
//!    initializing the spine, while `star_dim(idx)` returns `Option<&StarDim>`
//!    so dead left-join dims and uninitialized `ev[]` / `range_dim == 0` are
//!    syntactically unrepresentable.

use std::collections::HashMap;
use std::sync::Arc;

use sift_f2_derived::DerivedCubeBinding;
use sift_host::SiftError;
use sift_vec::{ColData, ColVec, SpineKeyKind, VecTag};

/// Dimension table binding inside a star-join pipe (absent = dead LEFT JOIN dim).
#[derive(Clone, Debug)]
pub struct StarDim {
    pub dim_idx: usize,
    pub is_left_join: bool,
    pub key_lookup: HashMap<i64, usize>,
    pub payload_i64: Vec<i64>,
    pub payload_str: Vec<Arc<[u8]>>,
}

impl StarDim {
    pub fn new(dim_idx: usize, is_left_join: bool) -> Self {
        Self {
            dim_idx,
            is_left_join,
            key_lookup: HashMap::new(),
            payload_i64: Vec::new(),
            payload_str: Vec::new(),
        }
    }

    pub fn insert_row(&mut self, key: i64, val_i64: i64, val_str: impl Into<Arc<[u8]>>) -> usize {
        let row = self.payload_i64.len();
        self.payload_i64.push(val_i64);
        self.payload_str.push(val_str.into());
        self.key_lookup.insert(key, row);
        row
    }

    #[inline]
    pub fn probe(&self, key: i64) -> Option<usize> {
        self.key_lookup.get(&key).copied()
    }
}

/// Range-dimension binding (e.g. calendar period join). Never represented by a
/// signed `int` defaulting to `0` (`range_dim == 0` bug in `87eab21beb`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeDimState {
    pub dim_idx: usize,
    pub periods: Vec<(i64, i64, u32)>, // (lo, hi, period_row)
}

impl RangeDimState {
    /// Finds the period row containing `ts_or_day`, if any.
    #[inline]
    pub fn find_period(&self, value: i64) -> Option<u32> {
        self.periods
            .iter()
            .find(|&&(lo, hi, _)| value >= lo && value <= hi)
            .map(|&(_, _, row)| row)
    }
}

/// Typed spine probe cache parameterized by [`SpineKeyKind`].
///
/// Impossible to probe a `TimestampI64` spine with an `i32` vector or vice versa.
#[derive(Clone, Debug)]
pub enum SpineProbeCache {
    DateI32(HashMap<i32, usize>),
    TimestampI64(HashMap<i64, usize>),
    TimestamptzI64(HashMap<i64, usize>),
}

impl SpineProbeCache {
    /// Constructs a spine probe cache directly from PostgreSQL type OID via
    /// exhaustive [`SpineKeyKind::from_oid`].
    pub fn from_oid(typid: u32) -> Result<Self, SiftError> {
        let kind = SpineKeyKind::from_oid(typid).ok_or_else(|| SiftError::InvalidParam {
            msg: format!("unsupported spine key type OID {typid}"),
        })?;
        Ok(Self::from_kind(kind))
    }

    pub fn from_kind(kind: SpineKeyKind) -> Self {
        match kind {
            SpineKeyKind::DateI32 => Self::DateI32(HashMap::new()),
            SpineKeyKind::TimestampI64 => Self::TimestampI64(HashMap::new()),
            SpineKeyKind::TimestamptzI64 => Self::TimestamptzI64(HashMap::new()),
        }
    }

    #[inline]
    pub const fn kind(&self) -> SpineKeyKind {
        match self {
            Self::DateI32(_) => SpineKeyKind::DateI32,
            Self::TimestampI64(_) => SpineKeyKind::TimestampI64,
            Self::TimestamptzI64(_) => SpineKeyKind::TimestamptzI64,
        }
    }

    #[inline]
    pub const fn expected_tag(&self) -> VecTag {
        self.kind().vec_tag()
    }

    pub fn insert_i32(&mut self, key: i32, spine_gid: usize) -> Result<(), SiftError> {
        match self {
            Self::DateI32(m) => {
                m.insert(key, spine_gid);
                Ok(())
            }
            other => Err(SiftError::Invariant {
                msg: format!(
                    "attempted i32 spine insert on {:?} (expected {:?})",
                    other.kind(),
                    other.expected_tag()
                ),
            }),
        }
    }

    pub fn insert_i64(&mut self, key: i64, spine_gid: usize) -> Result<(), SiftError> {
        match self {
            Self::TimestampI64(m) | Self::TimestamptzI64(m) => {
                m.insert(key, spine_gid);
                Ok(())
            }
            Self::DateI32(_) => Err(SiftError::Invariant {
                msg: "attempted i64 spine insert on DateI32 spine".to_owned(),
            }),
        }
    }

    /// Probes a typed [`ColVec`] against this spine cache.
    ///
    /// Statically/explicitly enforces that `DateI32` only accepts `ColData::I32`
    /// and `TimestampI64`/`TimestamptzI64` only accepts `ColData::I64`.
    pub fn probe_col(&self, col: &ColVec<'_>) -> Result<Vec<Option<usize>>, SiftError> {
        let n = usize::from(col.len);
        let mut out = Vec::with_capacity(n);
        match (self, col.data) {
            (Self::DateI32(m), ColData::I32(vals)) => {
                for (r, v) in vals.iter().enumerate().take(n) {
                    if col.valid_at(r) {
                        out.push(m.get(v).copied());
                    } else {
                        out.push(None);
                    }
                }
                Ok(out)
            }
            (Self::TimestampI64(m) | Self::TimestamptzI64(m), ColData::I64(vals)) => {
                for (r, v) in vals.iter().enumerate().take(n) {
                    if col.valid_at(r) {
                        out.push(m.get(v).copied());
                    } else {
                        out.push(None);
                    }
                }
                Ok(out)
            }
            (spine, data) => Err(SiftError::Invariant {
                msg: format!(
                    "spine key width mismatch: spine is {:?} ({:?}), got {:?}",
                    spine.kind(),
                    spine.expected_tag(),
                    data.tag()
                ),
            }),
        }
    }
}

/// Phase-1 typestate builder for [`TwoPreaggCtx`].
///
/// Forces callers to supply `elem_schema`, `star_dims` (`Vec<Option<StarDim>>`),
/// `range_dim` (`Option<RangeDimState>`), and `spine_oid` before the spine can
/// ever be initialized.
#[derive(Clone, Debug)]
pub struct TwoPreaggBuilder {
    arm_id: usize,
    range_dim: Option<RangeDimState>,
    star_dims: Vec<Option<StarDim>>,
    elem_schema: Option<Box<[VecTag]>>,
    spine_oid: Option<u32>,
    derived_binding: Option<DerivedCubeBinding>,
}

impl TwoPreaggBuilder {
    pub fn new(arm_id: usize) -> Self {
        Self {
            arm_id,
            range_dim: None,
            star_dims: Vec::new(),
            elem_schema: None,
            spine_oid: None,
            derived_binding: None,
        }
    }

    pub fn with_range_dim(mut self, range_dim: Option<RangeDimState>) -> Self {
        self.range_dim = range_dim;
        self
    }

    pub fn with_star_dims(mut self, star_dims: Vec<Option<StarDim>>) -> Self {
        self.star_dims = star_dims;
        self
    }

    pub fn with_elem_schema(mut self, elem_schema: Box<[VecTag]>) -> Self {
        self.elem_schema = Some(elem_schema);
        self
    }

    pub fn with_spine_oid(mut self, typid: u32) -> Self {
        self.spine_oid = Some(typid);
        self
    }

    pub fn with_derived_binding(mut self, binding: Option<DerivedCubeBinding>) -> Self {
        self.derived_binding = binding;
        self
    }

    /// Consumes `self`, validating all phase-1 invariants (including that any
    /// `range_dim.dim_idx` refers to a live `Some(StarDim)` when present) and
    /// initializing the typed [`SpineProbeCache`].
    pub fn build(self) -> Result<TwoPreaggCtx, SiftError> {
        let elem_schema = self.elem_schema.ok_or_else(|| SiftError::Invariant {
            msg: "TwoPreaggBuilder requires elem_schema before spine init".to_owned(),
        })?;
        let spine_oid = self.spine_oid.ok_or_else(|| SiftError::Invariant {
            msg: "TwoPreaggBuilder requires spine_oid before spine init".to_owned(),
        })?;
        if let Some(rd) = &self.range_dim {
            let live_dim = self
                .star_dims
                .get(rd.dim_idx)
                .and_then(|d| d.as_ref())
                .is_some();
            if !live_dim {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "range_dim index {} points to a missing or dead left-join dim",
                        rd.dim_idx
                    ),
                });
            }
        }
        let spine = SpineProbeCache::from_oid(spine_oid)?;
        Ok(TwoPreaggCtx {
            arm_id: self.arm_id,
            range_dim: self.range_dim,
            star_dims: self.star_dims,
            elem_schema,
            spine,
            derived_binding: self.derived_binding,
        })
    }
}

/// Phase-2 initialized two-level pre-aggregate execution context (`TwoPreaggCtx`).
///
/// Guaranteed by typestate construction to have a validated `elem_schema`, a
/// type-safe `SpineProbeCache`, `Option<RangeDimState>`, `Option<&StarDim>` for
/// every star dim, and `Arc`-backed `DerivedCubeBinding`.
#[derive(Clone, Debug)]
pub struct TwoPreaggCtx {
    arm_id: usize,
    range_dim: Option<RangeDimState>,
    star_dims: Vec<Option<StarDim>>,
    elem_schema: Box<[VecTag]>,
    spine: SpineProbeCache,
    derived_binding: Option<DerivedCubeBinding>,
}

impl TwoPreaggCtx {
    #[inline]
    pub const fn arm_id(&self) -> usize {
        self.arm_id
    }

    #[inline]
    pub fn range_dim(&self) -> Option<&RangeDimState> {
        self.range_dim.as_ref()
    }

    /// Safe lookup of a star dimension; returns `None` for dead left-join dims.
    #[inline]
    pub fn star_dim(&self, idx: usize) -> Option<&StarDim> {
        self.star_dims.get(idx).and_then(Option::as_ref)
    }

    #[inline]
    pub fn elem_schema(&self) -> &[VecTag] {
        &self.elem_schema
    }

    #[inline]
    pub fn spine(&self) -> &SpineProbeCache {
        &self.spine
    }

    #[inline]
    pub fn spine_mut(&mut self) -> &mut SpineProbeCache {
        &mut self.spine
    }

    #[inline]
    pub fn derived_binding(&self) -> Option<&DerivedCubeBinding> {
        self.derived_binding.as_ref()
    }

    /// Safe detach of the `Arc<DerivedListPart>` binding (zero double-free/UAF).
    pub fn detach_derived(&mut self) {
        self.derived_binding = None;
    }
}
