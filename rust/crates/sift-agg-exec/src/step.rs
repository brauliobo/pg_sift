//! Control-flow-inverted execution protocol (`StepAction`, `TupleBatch`, `EmitBatch`, `PollEngine`).
//!
//! Every execution operator in `sift-agg-exec` and `sift-agg-two` is a non-reentrant
//! pollable state machine: Rust never calls PostgreSQL `ExecProcNode` or `ExecEvalExpr`
//! reentrantly. Instead, the engine returns [`StepAction`], and the C `CustomScan` shell
//! (or test driver) pulls child tuples, deforms them immediately into flat typed
//! [`OwnedColVec`] arrays (`TupleBatch`), and pushes them back via [`PollEngine::push_child_batch`].

use sift_agg_group::{GroupRow, GroupVal};
use sift_host::{Host, SiftError};
use sift_vec::{
    BatchCol, BatchSel, BitMask2048, ByteArena, ColVec, Interval16, Num256, OffsetStrView,
    OwnedColData, OwnedColVec, PgDatum, ScanBatch, StrView, Uuid16, VEC_LEN, VecTag,
};

/// Child plan identifier in control-flow-inverted [`StepAction::NeedChildBatch`].
pub type ChildId = u16;

/// Deferred PostgreSQL expression identifier in [`StepAction::EvalPgExprBatch`].
pub type ExprId = u16;

/// Guaranteed-deformed columnar batch pushed from a child plan into a Rust engine.
///
/// Because every column is an [`OwnedColVec`], child buffer pins and `TTSOpsVirtual`
/// slots are never held across batch boundaries or hash-table builds.
#[derive(Clone, Debug)]
pub struct TupleBatch {
    pub cols: Vec<OwnedColVec>,
    pub sel: BatchSel,
    pub eof: bool,
    /// Optional row-level TIDs (e.g. `(blkno << 16) | offnum`) for heap visibility vetting.
    pub tids: Option<Vec<u64>>,
    /// Optional granule/unit metadata tag for zone pruning & telemetry.
    pub unit_id: u32,
}

impl TupleBatch {
    /// Constructs a non-EOF batch with all `nrows` active.
    pub fn new(cols: Vec<OwnedColVec>, nrows: u16) -> Self {
        Self {
            cols,
            sel: BatchSel::all(nrows),
            eof: false,
            tids: None,
            unit_id: 0,
        }
    }

    /// Constructs a batch with an explicit selection mask.
    pub fn with_sel(cols: Vec<OwnedColVec>, sel: BatchSel) -> Self {
        Self {
            cols,
            sel,
            eof: false,
            tids: None,
            unit_id: 0,
        }
    }

    /// Constructs an EOF sentinel batch carrying zero rows.
    pub fn eof() -> Self {
        Self {
            cols: Vec::new(),
            sel: BatchSel::empty(0),
            eof: true,
            tids: None,
            unit_id: 0,
        }
    }

    #[inline]
    pub const fn n_raw(&self) -> u16 {
        self.sel.n_raw
    }

    #[inline]
    pub const fn n_active(&self) -> u16 {
        self.sel.n_active
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.sel.n_active == 0
    }

    /// Reads one typed cell `(col_idx, row)` as a [`GroupVal`].
    pub fn value_at(&self, col_idx: usize, row: usize) -> GroupVal {
        let Some(col) = self.cols.get(col_idx) else {
            return GroupVal::Null;
        };
        owned_col_val_at(col, row)
    }

    /// Materializes a slice of column rows (`Vec<Vec<GroupVal>>`) into a [`TupleBatch`].
    pub fn from_rows(tags: &[VecTag], rows: &[Vec<GroupVal>]) -> Result<Self, SiftError> {
        let n = rows.len();
        if n > VEC_LEN {
            return Err(SiftError::InvalidParam {
                msg: format!("TupleBatch::from_rows length {n} exceeds VEC_LEN ({VEC_LEN})"),
            });
        }
        let mut cols = Vec::with_capacity(tags.len());
        for (c, &tag) in tags.iter().enumerate() {
            cols.push(build_owned_col(tag, rows, c)?);
        }
        Ok(Self::new(cols, n as u16))
    }

    /// Extracts active rows of this batch into `Vec<Vec<GroupVal>>`.
    pub fn to_rows(&self) -> Vec<Vec<GroupVal>> {
        let ncols = self.cols.len();
        let mut out = Vec::with_capacity(usize::from(self.sel.n_active));
        for r in self.sel.iter() {
            let row = usize::from(r);
            let mut vals = Vec::with_capacity(ncols);
            for c in 0..ncols {
                vals.push(self.value_at(c, row));
            }
            out.push(vals);
        }
        out
    }

    /// Borrows this batch's owned columns into a temporary [`ScanBatch`] using caller-owned
    /// `StrView` scratch buffers.
    pub fn with_scan_batch<R, F>(&self, f: F) -> R
    where
        F: FnOnce(&mut ScanBatch<'_>) -> R,
    {
        let mut scratches: Vec<Vec<StrView<'_>>> =
            (0..self.cols.len()).map(|_| Vec::new()).collect();
        let bcols: Vec<BatchCol<'_>> = self
            .cols
            .iter()
            .zip(scratches.iter_mut())
            .map(|(oc, sc)| BatchCol::ready(oc.as_col_vec(sc)))
            .collect();
        let mut sb = ScanBatch::new(self.sel.clone(), bcols);
        f(&mut sb)
    }

    /// Borrows this batch's owned columns as a slice of [`ColVec`].
    pub fn with_col_vecs<R, F>(&self, f: F) -> R
    where
        F: FnOnce(&[ColVec<'_>]) -> R,
    {
        let mut scratches: Vec<Vec<StrView<'_>>> =
            (0..self.cols.len()).map(|_| Vec::new()).collect();
        let cvecs: Vec<ColVec<'_>> = self
            .cols
            .iter()
            .zip(scratches.iter_mut())
            .map(|(oc, sc)| oc.as_col_vec(sc))
            .collect();
        f(&cvecs)
    }
}

/// Emitted output batch returned by [`StepAction::EmitRows`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EmitBatch {
    /// Emitted grouped/projected rows (used by aggregate, window, top-n, distinct-on, two-level).
    pub rows: Vec<GroupRow>,
}

impl EmitBatch {
    pub const fn new(rows: Vec<GroupRow>) -> Self {
        Self { rows }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Result pushed back by the C shell after evaluating a deferred [`StepAction::EvalPgExprBatch`].
#[derive(Clone, Debug)]
pub struct PgExprResult {
    pub col: Option<OwnedColVec>,
    /// If any active row raised a PG data exception, the lowest failing row index and error info.
    pub first_error: Option<PgRaisedError>,
}

impl PgExprResult {
    pub const fn ok(col: OwnedColVec) -> Self {
        Self {
            col: Some(col),
            first_error: None,
        }
    }

    pub fn raised(row: u32, sqlstate: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            col: None,
            first_error: Some(PgRaisedError {
                row,
                sqlstate: sqlstate.into(),
                msg: msg.into(),
            }),
        }
    }
}

/// Structured PostgreSQL data exception raised by an expression or operator on a surviving row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PgRaisedError {
    pub row: u32,
    pub sqlstate: String,
    pub msg: String,
}

/// Updates `sel` from a new active bitmap, recounting active rows and clearing stale sparse `sel`.
#[inline]
pub fn apply_sel_mask(sel: &mut BatchSel, mut mask: BitMask2048) -> u16 {
    mask.mask_tail(sel.n_raw);
    let n_active = mask.popcount_prefix(sel.n_raw);
    sel.mask = mask;
    sel.n_active = n_active;
    sel.all_active = n_active == sel.n_raw;
    sel.has_sel = false;
    n_active
}

/// Non-reentrant state-machine step output (Blueprint Section 2.2).
///
/// The driving C `CustomScan` shell loops on `step()`, servicing child pulls and
/// expression evaluations outside any Rust stack frame.
#[derive(Clone, Debug)]
pub enum StepAction {
    /// Request up to `max_rows` deformed tuples from child `child_id`.
    /// When `reset_child` is true, the driver calls `ExecReScan` on `child_id` first.
    NeedChildBatch {
        child_id: ChildId,
        max_rows: u16,
        reset_child: bool,
    },
    /// Request batched PostgreSQL `ExecEvalExpr` evaluation of `expr_id` strictly on `active_mask`.
    EvalPgExprBatch {
        expr_id: ExprId,
        active_mask: Box<BitMask2048>,
    },
    /// Emit a finalized batch of output tuples to the caller's virtual slot cursor.
    EmitRows(EmitBatch),
    /// Delegate remaining output to a PostgreSQL fallback child plan (copied via `ExecCopySlot`).
    DelegateFallback { fallback_idx: u16 },
    /// Park the engine and ask the C shell to call `ereport(ERROR, ...)` with zero Rust frames.
    RaiseError(PgRaisedError),
    /// Execution completed; return `NULL` from `ExecCustomScan`.
    Done,
}

/// Non-reentrant control-flow-inverted execution engine trait.
pub trait PollEngine {
    /// Advances the state machine until it needs external input, emits rows, raises, or finishes.
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError>;

    /// Delivers a deformed batch of tuples for `child_id` requested by [`StepAction::NeedChildBatch`].
    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError>;

    /// Delivers the result of a [`StepAction::EvalPgExprBatch`] request.
    fn push_expr_result(
        &mut self,
        expr_id: ExprId,
        _result: PgExprResult,
    ) -> Result<(), SiftError> {
        Err(SiftError::InvalidParam {
            msg: format!("engine did not expect EvalPgExprBatch result for expr_id={expr_id}"),
        })
    }
}

/// Extracts a typed [`GroupVal`] from an [`OwnedColVec`] at `row`.
pub fn owned_col_val_at(col: &OwnedColVec, row: usize) -> GroupVal {
    let valid = row < usize::from(col.len) && col.valid.as_ref().is_none_or(|m| m.get(row));
    if !valid {
        return match &col.data {
            OwnedColData::Num64 { nan: Some(nm), .. }
            | OwnedColData::Num128 { nan: Some(nm), .. }
            | OwnedColData::Num256 { nan: Some(nm), .. }
                if nm.get(row) =>
            {
                GroupVal::Nan
            }
            _ => GroupVal::Null,
        };
    }
    match &col.data {
        OwnedColData::Bool(v) => GroupVal::Bool(v[row] != 0),
        OwnedColData::I32(v) => GroupVal::I32(v[row]),
        OwnedColData::I64(v) => GroupVal::I64(v[row]),
        OwnedColData::F64(v) => GroupVal::F64(v[row]),
        OwnedColData::Num64 { vals, scale, .. } => GroupVal::I128 {
            val: i128::from(vals[row]),
            scale: *scale,
        },
        OwnedColData::Num128 { vals, scale, .. } => GroupVal::I128 {
            val: vals[row],
            scale: *scale,
        },
        OwnedColData::Num256 { vals, scale, .. } => GroupVal::Num256 {
            val: vals[row],
            scale: *scale,
        },
        OwnedColData::Uuid(v) => GroupVal::Uuid(v[row]),
        OwnedColData::Interval(v) => GroupVal::Interval(v[row]),
        OwnedColData::Str { views, arena } => {
            let mut tmp = [0u8; sift_vec::STRVIEW_INLINE_MAX];
            let sv = views[row].as_str_view(arena);
            GroupVal::Bytes(sv.as_bytes_with(&mut tmp).to_vec())
        }
        OwnedColData::Dict32 { codes, dict } => {
            let bytes = dict.as_view().get(codes[row]).unwrap_or(&[]);
            GroupVal::Bytes(bytes.to_vec())
        }
        OwnedColData::Datum { vals, .. } => GroupVal::Datum(vals[row]),
        OwnedColData::Const(c) => match c {
            sift_vec::OwnedConstVal::Null => GroupVal::Null,
            sift_vec::OwnedConstVal::Bool(b) => GroupVal::Bool(*b),
            sift_vec::OwnedConstVal::I32(x) => GroupVal::I32(*x),
            sift_vec::OwnedConstVal::I64(x) => GroupVal::I64(*x),
            sift_vec::OwnedConstVal::F64(x) => GroupVal::F64(*x),
            sift_vec::OwnedConstVal::Num64 { val, scale, is_nan } => {
                if *is_nan {
                    GroupVal::Nan
                } else {
                    GroupVal::I128 {
                        val: i128::from(*val),
                        scale: *scale,
                    }
                }
            }
            sift_vec::OwnedConstVal::Num128 { val, scale, is_nan } => {
                if *is_nan {
                    GroupVal::Nan
                } else {
                    GroupVal::I128 {
                        val: *val,
                        scale: *scale,
                    }
                }
            }
            sift_vec::OwnedConstVal::Str(b) => GroupVal::Bytes(b.clone()),
        },
    }
}

/// Builds an [`OwnedColVec`] for column `col_idx` from row-major [`GroupVal`] rows.
pub fn build_owned_col(
    tag: VecTag,
    rows: &[Vec<GroupVal>],
    col_idx: usize,
) -> Result<OwnedColVec, SiftError> {
    let n = rows.len();
    let len = u16::try_from(n).map_err(|_| SiftError::InvalidParam {
        msg: format!("column batch length {n} exceeds u16"),
    })?;
    let mut valid = BitMask2048::all_set(len);
    let mut any_null = false;

    for (r, row) in rows.iter().enumerate() {
        let v = row.get(col_idx).unwrap_or(&GroupVal::Null);
        if v.is_null() {
            valid.clear(r);
            any_null = true;
        }
    }
    let valid_opt = if any_null {
        Some(Box::new(valid))
    } else {
        None
    };

    let data = owned_col_data_from_rows(rows, col_idx, tag)?;

    let mut out = OwnedColVec {
        data,
        valid: valid_opt,
        len,
    };
    // Keep NaN bits cleared in validity bitmap per Blueprint Section 2.3.2.
    if let OwnedColData::Num64 { nan: Some(nm), .. }
    | OwnedColData::Num128 { nan: Some(nm), .. }
    | OwnedColData::Num256 { nan: Some(nm), .. } = &out.data
    {
        let mut vmask = out
            .valid
            .as_deref()
            .copied()
            .unwrap_or_else(|| BitMask2048::all_set(len));
        for w in 0..vmask.words.len() {
            vmask.words[w] &= !nm.words[w];
        }
        out.valid = Some(Box::new(vmask));
    }
    Ok(out)
}

fn collect_col<T>(
    rows: &[Vec<GroupVal>],
    col_idx: usize,
    map: impl Fn(Option<&GroupVal>) -> T,
) -> Box<[T]> {
    rows.iter()
        .map(|row| map(row.get(col_idx)))
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn collect_num_col<T: Copy>(
    rows: &[Vec<GroupVal>],
    col_idx: usize,
    zero: T,
    map: impl Fn(&GroupVal) -> Option<(T, Option<i16>)>,
) -> (Box<[T]>, i16, Option<Box<BitMask2048>>) {
    let mut vals = Vec::with_capacity(rows.len());
    let mut scale = 0i16;
    let mut nan_mask = BitMask2048::ZERO;
    let mut any_nan = false;
    for (r, row) in rows.iter().enumerate() {
        match row.get(col_idx) {
            Some(GroupVal::Nan) => {
                vals.push(zero);
                nan_mask.set(r);
                any_nan = true;
            }
            Some(v) => {
                if let Some((x, s)) = map(v) {
                    if let Some(sc) = s {
                        scale = sc;
                    }
                    vals.push(x);
                } else {
                    vals.push(zero);
                }
            }
            None => vals.push(zero),
        }
    }
    (
        vals.into_boxed_slice(),
        scale,
        any_nan.then(|| Box::new(nan_mask)),
    )
}

pub(crate) fn encode_group_val_bytes(v: &GroupVal, canonical_hash: bool, out: &mut Vec<u8>) {
    match v {
        GroupVal::Null => out.push(0),
        GroupVal::Bool(b) => {
            out.push(1);
            out.push(u8::from(*b));
        }
        GroupVal::I32(x) if canonical_hash => {
            out.push(2);
            out.extend_from_slice(&i64::from(*x).to_le_bytes());
        }
        GroupVal::I32(x) => {
            out.push(2);
            out.extend_from_slice(&x.to_le_bytes());
        }
        GroupVal::I64(x) => {
            out.push(if canonical_hash { 2 } else { 3 });
            out.extend_from_slice(&x.to_le_bytes());
        }
        GroupVal::I128 { val, scale } => {
            out.push(if canonical_hash { 3 } else { 4 });
            out.extend_from_slice(&scale.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        GroupVal::Num256 { val, scale } => {
            out.push(if canonical_hash { 4 } else { 5 });
            out.extend_from_slice(&scale.to_le_bytes());
            for w in val.0 {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        GroupVal::Nan => out.push(if canonical_hash { 5 } else { 6 }),
        GroupVal::F64(f) => {
            out.push(if canonical_hash { 6 } else { 7 });
            let bits = if !canonical_hash {
                f.to_bits()
            } else if f.is_nan() {
                u64::MAX
            } else if *f == 0.0 {
                0.0f64.to_bits()
            } else {
                f.to_bits()
            };
            out.extend_from_slice(&bits.to_le_bytes());
        }
        GroupVal::Bytes(b) => {
            out.push(if canonical_hash { 7 } else { 8 });
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        GroupVal::Uuid(u) => {
            out.push(if canonical_hash { 8 } else { 9 });
            out.extend_from_slice(&u.hi.to_le_bytes());
            out.extend_from_slice(&u.lo.to_le_bytes());
        }
        GroupVal::Interval(iv) => {
            out.push(if canonical_hash { 9 } else { 10 });
            out.extend_from_slice(&iv.month.to_le_bytes());
            out.extend_from_slice(&iv.day.to_le_bytes());
            out.extend_from_slice(&iv.time.to_le_bytes());
        }
        GroupVal::Datum(d) => {
            out.push(if canonical_hash { 10 } else { 11 });
            out.extend_from_slice(&(d.0 as u64).to_le_bytes());
        }
    }
}

/// Slices the next emission chunk starting at `cursor`, returning `(batch, next_cursor)`.
pub fn next_emit_batch(
    rows: &[GroupRow],
    cursor: usize,
    emit_chunk_rows: usize,
) -> Option<(EmitBatch, usize)> {
    if cursor >= rows.len() {
        return None;
    }
    let end = cursor
        .saturating_add(emit_chunk_rows.max(1))
        .min(rows.len());
    Some((EmitBatch::new(rows[cursor..end].to_vec()), end))
}

/// Validates and queues an awaited child batch for `PollEngine::push_child_batch`.
pub fn accept_awaited_batch(
    engine: &str,
    awaiting: &mut Option<ChildId>,
    pending: &mut Option<TupleBatch>,
    child_id: ChildId,
    batch: TupleBatch,
) -> Result<(), SiftError> {
    if let Some(expected) = *awaiting
        && expected != child_id
    {
        return Err(SiftError::InvalidParam {
            msg: format!("{engine} expected batch for child {expected}, got {child_id}"),
        });
    }
    *awaiting = None;
    *pending = Some(batch);
    Ok(())
}

pub(crate) fn take_emit_chunk(
    ready: &mut Vec<GroupRow>,
    out_cursor: &mut usize,
    emit_chunk_rows: usize,
    rows_emitted: &mut u64,
) -> Option<EmitBatch> {
    let Some((batch, end)) = next_emit_batch(ready, *out_cursor, emit_chunk_rows) else {
        ready.clear();
        *out_cursor = 0;
        return None;
    };
    *out_cursor = end;
    if *out_cursor >= ready.len() {
        ready.clear();
        *out_cursor = 0;
    }
    *rows_emitted = rows_emitted.saturating_add(batch.rows.len() as u64);
    Some(batch)
}

#[inline]
pub(crate) fn cmp_nullable_order(
    an: bool,
    bn: bool,
    nulls_first: bool,
    desc: bool,
    cmp_non_null: impl FnOnce() -> core::cmp::Ordering,
) -> core::cmp::Ordering {
    match (an, bn) {
        (true, true) => core::cmp::Ordering::Equal,
        (true, false) => {
            if nulls_first {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        }
        (false, true) => {
            if nulls_first {
                core::cmp::Ordering::Greater
            } else {
                core::cmp::Ordering::Less
            }
        }
        (false, false) => {
            let c = cmp_non_null();
            if desc { c.reverse() } else { c }
        }
    }
}

fn group_val_as_i64(v: Option<&GroupVal>) -> i64 {
    match v {
        Some(GroupVal::I64(x)) => *x,
        Some(GroupVal::I32(x)) => i64::from(*x),
        Some(GroupVal::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

fn owned_col_data_from_rows(
    rows: &[Vec<GroupVal>],
    col_idx: usize,
    tag: VecTag,
) -> Result<OwnedColData, SiftError> {
    Ok(match tag {
        VecTag::Bool => OwnedColData::Bool(collect_col(rows, col_idx, |v| {
            u8::from(group_val_as_i64(v) != 0)
        })),
        VecTag::I32 => {
            OwnedColData::I32(collect_col(rows, col_idx, |v| group_val_as_i64(v) as i32))
        }
        VecTag::I64 => OwnedColData::I64(collect_col(rows, col_idx, group_val_as_i64)),
        VecTag::F64 => OwnedColData::F64(collect_col(rows, col_idx, |v| match v {
            Some(GroupVal::F64(x)) => *x,
            Some(GroupVal::I64(x)) => *x as f64,
            Some(GroupVal::I32(x)) => f64::from(*x),
            Some(GroupVal::Nan) => f64::NAN,
            _ => 0.0,
        })),
        VecTag::Num64 => {
            let (vals, scale, nan) = collect_num_col(rows, col_idx, 0i64, |v| match v {
                GroupVal::I128 { val, scale: s } => Some((*val as i64, Some(*s))),
                GroupVal::I64(x) => Some((*x, None)),
                _ => None,
            });
            OwnedColData::Num64 { vals, scale, nan }
        }
        VecTag::Num128 => {
            let (vals, scale, nan) = collect_num_col(rows, col_idx, 0i128, |v| match v {
                GroupVal::I128 { val, scale: s } => Some((*val, Some(*s))),
                GroupVal::I64(x) => Some((i128::from(*x), None)),
                _ => None,
            });
            OwnedColData::Num128 { vals, scale, nan }
        }
        VecTag::Num256 => {
            let (vals, scale, nan) = collect_num_col(rows, col_idx, Num256::ZERO, |v| match v {
                GroupVal::Num256 { val, scale: s } => Some((*val, Some(*s))),
                _ => None,
            });
            OwnedColData::Num256 { vals, scale, nan }
        }
        VecTag::Uuid => OwnedColData::Uuid(collect_col(rows, col_idx, |v| match v {
            Some(GroupVal::Uuid(u)) => *u,
            _ => Uuid16::default(),
        })),
        VecTag::Interval => OwnedColData::Interval(collect_col(rows, col_idx, |v| match v {
            Some(GroupVal::Interval(iv)) => *iv,
            _ => Interval16::default(),
        })),
        VecTag::Str | VecTag::Dict32 => {
            let mut arena = ByteArena::new();
            let mut views = Vec::with_capacity(rows.len());
            for row in rows {
                let b = match row.get(col_idx) {
                    Some(GroupVal::Bytes(b)) => b.as_slice(),
                    _ => &[],
                };
                views.push(OffsetStrView::intern(b, &mut arena)?);
            }
            OwnedColData::Str {
                views: views.into_boxed_slice(),
                arena: std::sync::Arc::new(arena),
            }
        }
        VecTag::Datum => OwnedColData::Datum {
            vals: collect_col(rows, col_idx, |v| match v {
                Some(GroupVal::Datum(d)) => *d,
                _ => PgDatum(0),
            }),
            meta: sift_vec::PgTypeMeta::default(),
        },
        VecTag::Const => {
            let c = match rows.first().and_then(|r| r.get(col_idx)) {
                Some(GroupVal::Bool(b)) => sift_vec::OwnedConstVal::Bool(*b),
                Some(GroupVal::I32(x)) => sift_vec::OwnedConstVal::I32(*x),
                Some(GroupVal::I64(x)) => sift_vec::OwnedConstVal::I64(*x),
                Some(GroupVal::F64(x)) => sift_vec::OwnedConstVal::F64(*x),
                Some(GroupVal::I128 { val, scale }) => sift_vec::OwnedConstVal::Num128 {
                    val: *val,
                    scale: *scale,
                    is_nan: false,
                },
                Some(GroupVal::Bytes(b)) => sift_vec::OwnedConstVal::Str(b.clone()),
                _ => sift_vec::OwnedConstVal::Null,
            };
            OwnedColData::Const(c)
        }
    })
}

/// Extracts a typed [`GroupVal`] from a borrowed [`ColVec`] at `row`.
#[inline]
pub fn col_vec_val_at(col: &ColVec<'_>, row: usize) -> GroupVal {
    sift_agg_group::col_val_at(col, row)
}
