//! Map member & JSONB exception decoding (`src/col/f2/agg/member.c`) and
//! deferred 3VL row-major raise reconciliation (`b9164114ea`).
//!
//! Uses `sift-agg-vexpr::JsonbSlice` for zero-copy binary JSONB path walks,
//! `jsonb_typeof`, `jsonb_array_length`, and scalar casts without throwing
//! during column decode — instead setting bits in [`BatchRaises`] so dead or
//! short-circuited rows never raise spurious PostgreSQL errors.

use sift_agg_vexpr::{
    JsonbPathStep, JsonbSlice, JsonbType, PgJsonNullCastMode, cast_value_to_f64, cast_value_to_i64,
    extract_value_text,
};
use sift_host::SiftError;
use sift_shred::JsonbValueRef;
use sift_vec::{
    BatchSel, BitMask2048, ColVec, FilterClause, OwnedColData, OwnedColVec, VEC_LEN,
    check_clause_raises,
};

/// Kind of deferred row-level error captured during JSONB/member decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MemberRaiseKind {
    /// `jsonb_array_length` invoked on a non-array JSONB value (`SQLSTATE 22023`).
    JsonbNotArray,
    /// Invalid cast from JSONB scalar to integer (`SQLSTATE 22P02` / `22003`).
    InvalidIntCast,
    /// Invalid cast from JSONB scalar to float8 (`SQLSTATE 22P02` / `22003`).
    InvalidFloatCast,
}

/// Per-column deferred raise bitmaps for a `<= 2048`-row batch.
#[derive(Clone, Debug, Default)]
pub struct BatchRaises {
    pub col_masks: Vec<BitMask2048>,
    pub col_kinds: Vec<Option<MemberRaiseKind>>,
}

impl BatchRaises {
    pub fn with_cols(ncols: usize) -> Self {
        Self {
            col_masks: vec![BitMask2048::ZERO; ncols],
            col_kinds: vec![None; ncols],
        }
    }

    pub fn record(&mut self, col: usize, row: usize, kind: MemberRaiseKind) {
        if col < self.col_masks.len() && row < VEC_LEN {
            self.col_masks[col].set(row);
            if self.col_kinds[col].is_none() {
                self.col_kinds[col] = Some(kind);
            }
        }
    }

    #[inline]
    pub fn any(&self) -> bool {
        self.col_masks
            .iter()
            .any(|m| m.words.iter().any(|&w| w != 0))
    }

    /// Reconciles deferred decode raises against surviving `active` rows and
    /// optional `FILTER` clause left-to-right 3VL reachability (`clause_pred_reach`).
    ///
    /// Returns the lowest surviving row `(row, col, kind)` that actually reaches
    /// a raising expression, or `None` if all raising rows were filtered or short-circuited.
    pub fn reconcile(
        &self,
        cols: &[ColVec<'_>],
        active: &BatchSel,
        filter_clauses: &[FilterClause],
    ) -> Result<Option<(u16, usize, MemberRaiseKind)>, SiftError> {
        if !self.any() || active.is_empty() {
            return Ok(None);
        }
        let mut first: Option<(u16, usize, MemberRaiseKind)> = None;

        if !filter_clauses.is_empty() {
            let mask_refs: Vec<Option<&BitMask2048>> = self.col_masks.iter().map(Some).collect();
            for clause in filter_clauses {
                if let Some(hit) =
                    check_clause_raises(clause, cols, &mask_refs, active.n_raw, Some(&active.mask))
                {
                    let kind = self
                        .col_kinds
                        .get(hit.col)
                        .and_then(|k| *k)
                        .unwrap_or(MemberRaiseKind::JsonbNotArray);
                    let cand = (hit.row, hit.col, kind);
                    if first.is_none_or(|prev| cand.0 < prev.0) {
                        first = Some(cand);
                    }
                }
            }
            return Ok(first);
        }

        // No FILTER clauses: any active row with a raise bit set triggers in row order.
        for (col_idx, mask) in self.col_masks.iter().enumerate() {
            let mut inter = *mask;
            let cnt = inter.bitand_assign(&active.mask, active.n_raw);
            if cnt == 0 {
                continue;
            }
            if let Some(row) = inter.iter_ones(active.n_raw).next() {
                let kind = self.col_kinds[col_idx].unwrap_or(MemberRaiseKind::JsonbNotArray);
                let cand = (row, col_idx, kind);
                if first.is_none_or(|prev| cand.0 < prev.0) {
                    first = Some(cand);
                }
            }
        }
        Ok(first)
    }
}

/// Target extraction operation on a JSONB document column.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JsonbMemberOp {
    /// `doc -> path... ->> last` as text.
    ExtractText,
    /// `jsonb_typeof(doc -> path...)` as text.
    TypeOf,
    /// `jsonb_array_length(doc -> path...)` as `i32` (defers raise on non-array).
    ArrayLen,
    /// `(doc -> path... ->> last)::bigint` (defers raise on bad syntax/overflow).
    CastI64(PgJsonNullCastMode),
    /// `(doc -> path... ->> last)::float8` (defers raise on bad syntax).
    CastF64(PgJsonNullCastMode),
}

/// Decodes a JSONB member/path extraction over a batch of raw binary PG `JsonbContainer`
/// slices (`None` = SQL NULL document), recording any per-row conversion/array-length
/// failures in `raises` at `col_idx` instead of aborting decode.
pub fn decode_jsonb_member_batch(
    docs: &[Option<&[u8]>],
    path: &[JsonbPathStep<'_>],
    op: &JsonbMemberOp,
    col_idx: usize,
    raises: &mut BatchRaises,
) -> Result<OwnedColVec, SiftError> {
    let n = docs.len().min(VEC_LEN);
    let mut valid = BitMask2048::ZERO;
    let mut all_valid = true;

    match op {
        JsonbMemberOp::ArrayLen => {
            let mut out = vec![0i32; n];
            for (r, doc) in docs.iter().enumerate().take(n) {
                let Some(bytes) = doc else {
                    all_valid = false;
                    continue;
                };
                let Some(val) = walk_path_val(bytes, path)? else {
                    all_valid = false;
                    continue;
                };
                match val.as_container() {
                    Some(c) => match JsonbSlice::from_container(c).array_len() {
                        Ok(len) => {
                            out[r] = len as i32;
                            valid.set(r);
                        }
                        Err(_) => {
                            all_valid = false;
                            raises.record(col_idx, r, MemberRaiseKind::JsonbNotArray);
                        }
                    },
                    None => {
                        all_valid = false;
                        raises.record(col_idx, r, MemberRaiseKind::JsonbNotArray);
                    }
                }
            }
            Ok(OwnedColVec {
                data: OwnedColData::I32(out.into_boxed_slice()),
                valid: (!all_valid).then(|| Box::new(valid)),
                len: n as u16,
            })
        }
        JsonbMemberOp::CastI64(mode) => eval_cast_member_col(
            docs,
            path,
            n,
            0i64,
            col_idx,
            MemberRaiseKind::InvalidIntCast,
            raises,
            |v| cast_value_to_i64(v, *mode),
            OwnedColData::I64,
        ),
        JsonbMemberOp::CastF64(mode) => eval_cast_member_col(
            docs,
            path,
            n,
            0.0f64,
            col_idx,
            MemberRaiseKind::InvalidFloatCast,
            raises,
            |v| cast_value_to_f64(v, *mode),
            OwnedColData::F64,
        ),
        JsonbMemberOp::TypeOf => {
            let mut strs: Vec<Option<Vec<u8>>> = Vec::with_capacity(n);
            for doc in docs.iter().take(n) {
                let Some(bytes) = doc else {
                    strs.push(None);
                    continue;
                };
                let ty = if path.is_empty() {
                    Some(JsonbSlice::parse(bytes)?.typeof_val()?)
                } else {
                    match walk_path_val(bytes, path)? {
                        Some(v) => Some(jsonb_ref_type(v)?),
                        None => None,
                    }
                };
                strs.push(ty.map(|t| t.as_str().as_bytes().to_vec()));
            }
            let refs: Vec<Option<&[u8]>> = strs.iter().map(|s| s.as_deref()).collect();
            OwnedColVec::from_str_options(&refs)
        }
        JsonbMemberOp::ExtractText => {
            let mut strs: Vec<Option<Vec<u8>>> = Vec::with_capacity(n);
            for doc in docs.iter().take(n) {
                let Some(bytes) = doc else {
                    strs.push(None);
                    continue;
                };
                let text = match walk_path_val(bytes, path)? {
                    Some(v) => extract_value_text(v)?.map(|c| c.into_owned()),
                    None => None,
                };
                strs.push(text);
            }
            let refs: Vec<Option<&[u8]>> = strs.iter().map(|s| s.as_deref()).collect();
            OwnedColVec::from_str_options(&refs)
        }
    }
}

fn jsonb_ref_type(v: JsonbValueRef<'_>) -> Result<JsonbType, SiftError> {
    match v {
        JsonbValueRef::Null => Ok(JsonbType::Null),
        JsonbValueRef::Bool(_) => Ok(JsonbType::Boolean),
        JsonbValueRef::String(_) => Ok(JsonbType::String),
        JsonbValueRef::Numeric(_) => Ok(JsonbType::Number),
        JsonbValueRef::Container(c) => JsonbSlice::from_container(c).typeof_val(),
    }
}

fn walk_path_val<'a>(
    bytes: &'a [u8],
    path: &[JsonbPathStep<'_>],
) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
    let root = JsonbSlice::parse(bytes)?;
    if path.is_empty() {
        return Ok(Some(JsonbValueRef::Container(root.container())));
    }
    root.walk_path(path)
}

#[allow(clippy::too_many_arguments)]
fn eval_cast_member_col<T: Copy, E>(
    docs: &[Option<&[u8]>],
    path: &[JsonbPathStep<'_>],
    n: usize,
    zero: T,
    col_idx: usize,
    raise_kind: MemberRaiseKind,
    raises: &mut BatchRaises,
    mut cast: impl FnMut(JsonbValueRef<'_>) -> Result<Option<T>, E>,
    wrap: fn(Box<[T]>) -> OwnedColData,
) -> Result<OwnedColVec, SiftError> {
    let mut out = vec![zero; n];
    let mut valid = BitMask2048::ZERO;
    let mut all_valid = true;
    for (r, doc) in docs.iter().enumerate().take(n) {
        let Some(bytes) = doc else {
            all_valid = false;
            continue;
        };
        let Some(val) = walk_path_val(bytes, path)? else {
            all_valid = false;
            continue;
        };
        match cast(val) {
            Ok(Some(v)) => {
                out[r] = v;
                valid.set(r);
            }
            Ok(None) => {
                all_valid = false;
            }
            Err(_) => {
                all_valid = false;
                raises.record(col_idx, r, raise_kind);
            }
        }
    }
    Ok(OwnedColVec {
        data: wrap(out.into_boxed_slice()),
        valid: (!all_valid).then(|| Box::new(valid)),
        len: n as u16,
    })
}
