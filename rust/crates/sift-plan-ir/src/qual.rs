//! Normalized predicate IR, JSONB qual extraction, optional-parameter OR
//! matching, and time-window bounds (`prednorm.c`, `agg/qual/*`).

use std::sync::Arc;

use crate::expr::{BuiltinFunc, ConstVal, ExprIr, ExprKind, strip_relabel};
use crate::ir::{QualIr, QueryIr};
use crate::types::{BoolOpKind, CmpOp, ExprId, QualId};

/// Normalized single-column predicate term.
#[derive(Clone, PartialEq, Debug)]
pub enum PredTerm {
    CmpConst {
        rti: u32,
        attno: i16,
        cmp: CmpOp,
        val: ConstVal,
    },
    InList {
        rti: u32,
        attno: i16,
        negated: bool,
        vals: Vec<ConstVal>,
        unknown_param: bool,
    },
    NullTest {
        rti: u32,
        attno: i16,
        is_null: bool,
    },
    Jsonb(JsonbQual),
    OptionalParam {
        rti: u32,
        attno: i16,
        param_id: i32,
        cmp: CmpOp,
    },
    Opaque {
        qual_id: QualId,
        expr_id: ExprId,
    },
}

/// Normalized qual list produced by [`normalize_quals`].
#[derive(Clone, Default, PartialEq, Debug)]
pub struct NormalizedPreds {
    pub terms: Vec<PredTerm>,
    pub jsonb_quals: Vec<JsonbQual>,
    pub time_windows: Vec<TimeWindow>,
    pub contradiction: bool,
}

/// JSONB predicate kind (`agg/qual/jsonb*`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum JsonbQualKind {
    KeyExists,
    KeyAbsent,
    TypeEq,
    ArrayLengthCmp(CmpOp),
    TextCmp(CmpOp),
    NumCastCmp(CmpOp),
    BoolCastCmp(CmpOp),
}

/// Normalized JSONB predicate on `(rti, attno)` at `key`.
#[derive(Clone, PartialEq, Debug)]
pub struct JsonbQual {
    pub rti: u32,
    pub attno: i16,
    pub key: Arc<str>,
    pub kind: JsonbQualKind,
    pub rhs: Option<ConstVal>,
    pub qual_id: QualId,
}

/// Time-window grain (`agg/qual/grain.c`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum TimeGrain {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl TimeGrain {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "second" | "seconds" => Some(Self::Second),
            "minute" | "minutes" => Some(Self::Minute),
            "hour" | "hours" => Some(Self::Hour),
            "day" | "days" => Some(Self::Day),
            "week" | "weeks" => Some(Self::Week),
            "month" | "months" => Some(Self::Month),
            "quarter" | "quarters" => Some(Self::Quarter),
            "year" | "years" => Some(Self::Year),
            _ => None,
        }
    }
}

/// Inclusive integer-encoded time window `[lo, hi]` on one column (`agg/qual/time_bounds.c`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct TimeWindow {
    pub rti: u32,
    pub attno: i16,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
}

impl TimeWindow {
    pub(crate) const fn unbounded(rti: u32, attno: i16) -> Self {
        Self {
            rti,
            attno,
            has_lo: false,
            has_hi: false,
            lo: i64::MIN,
            hi: i64::MAX,
        }
    }

    pub const fn closed(rti: u32, attno: i16, lo: i64, hi: i64) -> Self {
        Self {
            rti,
            attno,
            has_lo: true,
            has_hi: true,
            lo,
            hi,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.has_lo && self.has_hi && self.lo > self.hi
    }

    pub(crate) const fn is_bounded(&self) -> bool {
        self.has_lo && self.has_hi
    }

    pub(crate) fn tighten_lo(&mut self, lo: i64) {
        if !self.has_lo || lo > self.lo {
            self.lo = lo;
            self.has_lo = true;
        }
    }

    pub(crate) fn tighten_hi(&mut self, hi: i64) {
        if !self.has_hi || hi < self.hi {
            self.hi = hi;
            self.has_hi = true;
        }
    }

    /// Intersects two windows on the same `(rti, attno)`.
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        if self.rti != other.rti || self.attno != other.attno {
            return None;
        }
        let mut out = *self;
        if other.has_lo {
            out.tighten_lo(other.lo);
        }
        if other.has_hi {
            out.tighten_hi(other.hi);
        }
        Some(out)
    }

    /// Unions two bounded windows if the merged width stays within `1 + max_gap_frac`
    /// of the sum of their individual widths (e.g. `max_gap_frac = 0.25` for `fuse`).
    pub fn union_within_gap(&self, other: &Self, max_gap_frac: f64) -> Option<Self> {
        if self.rti != other.rti
            || self.attno != other.attno
            || !self.is_bounded()
            || !other.is_bounded()
            || self.is_empty()
            || other.is_empty()
        {
            return None;
        }
        let lo = self.lo.min(other.lo);
        let hi = self.hi.max(other.hi);
        let wa = (self.hi as f64) - (self.lo as f64) + 1.0;
        let wb = (other.hi as f64) - (other.lo as f64) + 1.0;
        let wu = (hi as f64) - (lo as f64) + 1.0;
        if wu > (1.0 + max_gap_frac) * (wa + wb) {
            return None;
        }
        Some(Self::closed(self.rti, self.attno, lo, hi))
    }
}

/// Extracts `(rti, attno)` from a plain `Var` (stripping `Relabel`).
fn as_var(exprs: &[ExprIr], id: ExprId) -> Option<(u32, i16)> {
    let inner = strip_relabel(exprs, id);
    match exprs.get(inner.0 as usize)?.kind {
        ExprKind::Var {
            rti,
            attno,
            levelsup: 0,
            ..
        } if attno > 0 => Some((rti, attno)),
        _ => None,
    }
}

/// Extracts a `ConstVal` from a `Const` expression.
fn as_const(exprs: &[ExprIr], id: ExprId) -> Option<&ConstVal> {
    let inner = strip_relabel(exprs, id);
    match &exprs.get(inner.0 as usize)?.kind {
        ExprKind::Const(c) => Some(c),
        _ => None,
    }
}

/// Recognizes `doc -> 'k'` or `doc ->> 'k'`, returning `(rti, attno, key, is_text)`.
pub fn match_jsonb_extract(exprs: &[ExprIr], id: ExprId) -> Option<(u32, i16, Arc<str>, bool)> {
    let inner = strip_relabel(exprs, id);
    let e = exprs.get(inner.0 as usize)?;
    match &e.kind {
        ExprKind::Func { builtin, args, .. }
            if matches!(
                builtin,
                BuiltinFunc::JsonbExtract | BuiltinFunc::JsonbExtractText
            ) && args.len() == 2 =>
        {
            let (rti, attno) = as_var(exprs, args[0])?;
            let key = match as_const(exprs, args[1])? {
                ConstVal::Text(s) => Arc::clone(s),
                _ => return None,
            };
            Some((
                rti,
                attno,
                key,
                matches!(builtin, BuiltinFunc::JsonbExtractText),
            ))
        }
        _ => None,
    }
}

/// Attempts to recognize a JSONB predicate from `expr_id`.
pub(crate) fn match_jsonb_qual(
    exprs: &[ExprIr],
    qual_id: QualId,
    expr_id: ExprId,
) -> Option<JsonbQual> {
    let inner = strip_relabel(exprs, expr_id);
    let e = exprs.get(inner.0 as usize)?;
    match &e.kind {
        ExprKind::Func {
            builtin: BuiltinFunc::JsonbExists,
            args,
            ..
        } if args.len() == 2 => {
            let (rti, attno) = as_var(exprs, args[0])?;
            let ConstVal::Text(key) = as_const(exprs, args[1])? else {
                return None;
            };
            Some(JsonbQual {
                rti,
                attno,
                key: Arc::clone(key),
                kind: JsonbQualKind::KeyExists,
                rhs: None,
                qual_id,
            })
        }
        ExprKind::BoolOp {
            op: BoolOpKind::Not,
            args,
        } if args.len() == 1 => {
            let mut inner_q = match_jsonb_qual(exprs, qual_id, args[0])?;
            if inner_q.kind == JsonbQualKind::KeyExists {
                inner_q.kind = JsonbQualKind::KeyAbsent;
                return Some(inner_q);
            }
            None
        }
        ExprKind::Op {
            cmp: Some(cmp),
            args,
            ..
        } if args.len() == 2 => match_jsonb_cmp(exprs, qual_id, *cmp, args[0], args[1]),
        _ => None,
    }
}

fn match_jsonb_cmp(
    exprs: &[ExprIr],
    qual_id: QualId,
    cmp: CmpOp,
    lhs: ExprId,
    rhs: ExprId,
) -> Option<JsonbQual> {
    let (expr_side, val, eff_cmp) = if let Some(c) = as_const(exprs, rhs) {
        (lhs, c.clone(), cmp)
    } else {
        let c = as_const(exprs, lhs)?;
        (rhs, c.clone(), cmp.commute()?)
    };
    let e = exprs.get(strip_relabel(exprs, expr_side).0 as usize)?;
    match &e.kind {
        ExprKind::Func {
            builtin: BuiltinFunc::JsonbTypeof,
            args,
            ..
        } if args.len() == 1 && eff_cmp == CmpOp::Eq => {
            let (rti, attno, key, _) = match_jsonb_extract(exprs, args[0])?;
            Some(JsonbQual {
                rti,
                attno,
                key,
                kind: JsonbQualKind::TypeEq,
                rhs: Some(val),
                qual_id,
            })
        }
        ExprKind::Func {
            builtin: BuiltinFunc::JsonbArrayLength,
            args,
            ..
        } if args.len() == 1 => {
            let (rti, attno, key, _) = match_jsonb_extract(exprs, args[0])?;
            Some(JsonbQual {
                rti,
                attno,
                key,
                kind: JsonbQualKind::ArrayLengthCmp(eff_cmp),
                rhs: Some(val),
                qual_id,
            })
        }
        ExprKind::Cast {
            arg, target_typid, ..
        } => {
            let (rti, attno, key, _) = match_jsonb_extract(exprs, *arg)?;
            let kind = if *target_typid == crate::types::pg_oid::BOOL {
                JsonbQualKind::BoolCastCmp(eff_cmp)
            } else {
                JsonbQualKind::NumCastCmp(eff_cmp)
            };
            Some(JsonbQual {
                rti,
                attno,
                key,
                kind,
                rhs: Some(val),
                qual_id,
            })
        }
        _ => {
            let (rti, attno, key, is_text) = match_jsonb_extract(exprs, expr_side)?;
            if is_text {
                Some(JsonbQual {
                    rti,
                    attno,
                    key,
                    kind: JsonbQualKind::TextCmp(eff_cmp),
                    rhs: Some(val),
                    qual_id,
                })
            } else {
                None
            }
        }
    }
}

/// Recognizes the optional-parameter pattern `($p IS NULL OR col <cmp> $p)`.
fn match_optional_param_or(exprs: &[ExprIr], expr_id: ExprId) -> Option<PredTerm> {
    let e = exprs.get(strip_relabel(exprs, expr_id).0 as usize)?;
    let ExprKind::BoolOp {
        op: BoolOpKind::Or,
        args,
    } = &e.kind
    else {
        return None;
    };
    if args.len() != 2 {
        return None;
    }
    let try_pair = |null_arm: ExprId, cmp_arm: ExprId| -> Option<PredTerm> {
        let ne = exprs.get(strip_relabel(exprs, null_arm).0 as usize)?;
        let ExprKind::NullTest {
            is_null: true, arg, ..
        } = ne.kind
        else {
            return None;
        };
        let ExprKind::Param { id: pid, .. } = exprs.get(strip_relabel(exprs, arg).0 as usize)?.kind
        else {
            return None;
        };
        let ce = exprs.get(strip_relabel(exprs, cmp_arm).0 as usize)?;
        let ExprKind::Op {
            cmp: Some(cmp),
            args: cargs,
            ..
        } = &ce.kind
        else {
            return None;
        };
        if cargs.len() != 2 {
            return None;
        }
        if let Some((rti, attno)) = as_var(exprs, cargs[0])
            && matches!(
                exprs.get(strip_relabel(exprs, cargs[1]).0 as usize).map(|x| &x.kind),
                Some(ExprKind::Param { id, .. }) if *id == pid
            )
        {
            return Some(PredTerm::OptionalParam {
                rti,
                attno,
                param_id: pid,
                cmp: *cmp,
            });
        }
        if let Some((rti, attno)) = as_var(exprs, cargs[1])
            && matches!(
                exprs.get(strip_relabel(exprs, cargs[0]).0 as usize).map(|x| &x.kind),
                Some(ExprKind::Param { id, .. }) if *id == pid
            )
        {
            return Some(PredTerm::OptionalParam {
                rti,
                attno,
                param_id: pid,
                cmp: cmp.commute()?,
            });
        }
        None
    };
    try_pair(args[0], args[1]).or_else(|| try_pair(args[1], args[0]))
}

/// Normalizes base quals of a query: splits `AND`, converts `OR` of equalities on
/// one column into `InList`, recognizes optional-parameter `OR`s, extracts JSONB
/// quals, and folds integer/time range bounds into [`TimeWindow`]s.
pub fn normalize_quals(ir: &QueryIr) -> NormalizedPreds {
    let mut out = NormalizedPreds::default();
    let mut windows: Vec<TimeWindow> = Vec::new();
    for (idx, q) in ir.quals.iter().enumerate() {
        let qid = QualId(idx as u32);
        normalize_one(ir, q, qid, q.expr, &mut out, &mut windows);
    }
    for w in &windows {
        if w.is_empty() {
            out.contradiction = true;
        }
    }
    out.time_windows = windows;
    out
}

fn update_window(windows: &mut Vec<TimeWindow>, rti: u32, attno: i16, cmp: CmpOp, v: i64) {
    let pos = windows
        .iter()
        .position(|w| w.rti == rti && w.attno == attno)
        .unwrap_or_else(|| {
            windows.push(TimeWindow::unbounded(rti, attno));
            windows.len() - 1
        });
    let w = &mut windows[pos];
    match cmp {
        CmpOp::Eq => {
            w.tighten_lo(v);
            w.tighten_hi(v);
        }
        CmpOp::Ge => w.tighten_lo(v),
        CmpOp::Gt => w.tighten_lo(v.saturating_add(1)),
        CmpOp::Le => w.tighten_hi(v),
        CmpOp::Lt => w.tighten_hi(v.saturating_sub(1)),
        _ => {}
    }
}

fn normalize_one(
    ir: &QueryIr,
    _qual: &QualIr,
    qid: QualId,
    expr_id: ExprId,
    out: &mut NormalizedPreds,
    windows: &mut Vec<TimeWindow>,
) {
    let exprs = &ir.exprs;
    let inner = strip_relabel(exprs, expr_id);
    let Some(e) = exprs.get(inner.0 as usize) else {
        return;
    };

    if let ExprKind::BoolOp {
        op: BoolOpKind::And,
        args,
    } = &e.kind
    {
        for &a in args {
            normalize_one(ir, _qual, qid, a, out, windows);
        }
        return;
    }

    if let Some(opt) = match_optional_param_or(exprs, inner) {
        out.terms.push(opt);
        return;
    }

    // OR of equalities on the same (rti, attno) -> InList (prednorm.c)
    if let ExprKind::BoolOp {
        op: BoolOpKind::Or,
        args,
    } = &e.kind
        && let Some(in_term) = fold_or_eq_to_in(exprs, args)
    {
        out.terms.push(in_term);
        return;
    }

    if let Some(jq) = match_jsonb_qual(exprs, qid, inner) {
        out.jsonb_quals.push(jq.clone());
        out.terms.push(PredTerm::Jsonb(jq));
        return;
    }

    match &e.kind {
        ExprKind::NullTest { is_null, arg, .. } => {
            if let Some((rti, attno)) = as_var(exprs, *arg) {
                out.terms.push(PredTerm::NullTest {
                    rti,
                    attno,
                    is_null: *is_null,
                });
                return;
            }
        }
        ExprKind::Op {
            cmp: Some(cmp),
            args,
            ..
        } if args.len() == 2 => {
            if let Some((rti, attno)) = as_var(exprs, args[0])
                && let Some(c) = as_const(exprs, args[1])
            {
                if let Some(v) = c.as_i64()
                    && cmp.is_ordering()
                {
                    update_window(windows, rti, attno, *cmp, v);
                }
                out.terms.push(PredTerm::CmpConst {
                    rti,
                    attno,
                    cmp: *cmp,
                    val: c.clone(),
                });
                return;
            }
            if let Some((rti, attno)) = as_var(exprs, args[1])
                && let Some(c) = as_const(exprs, args[0])
                && let Some(comm) = cmp.commute()
            {
                if let Some(v) = c.as_i64()
                    && comm.is_ordering()
                {
                    update_window(windows, rti, attno, comm, v);
                }
                out.terms.push(PredTerm::CmpConst {
                    rti,
                    attno,
                    cmp: comm,
                    val: c.clone(),
                });
                return;
            }
        }
        ExprKind::ScalarArrayOp {
            cmp: Some(cmp),
            use_or,
            lhs,
            rhs,
            ..
        } if matches!(*cmp, CmpOp::Eq | CmpOp::Ne) => {
            if let Some((rti, attno)) = as_var(exprs, *lhs) {
                let negated = !*use_or && *cmp == CmpOp::Ne;
                match as_const(exprs, *rhs) {
                    Some(ConstVal::IntArray(vs)) => {
                        let vals = vs.iter().copied().map(ConstVal::Int64).collect();
                        out.terms.push(PredTerm::InList {
                            rti,
                            attno,
                            negated,
                            vals,
                            unknown_param: false,
                        });
                        return;
                    }
                    Some(ConstVal::TextArray(vs)) => {
                        let vals = vs.iter().cloned().map(ConstVal::Text).collect();
                        out.terms.push(PredTerm::InList {
                            rti,
                            attno,
                            negated,
                            vals,
                            unknown_param: false,
                        });
                        return;
                    }
                    None => {
                        out.terms.push(PredTerm::InList {
                            rti,
                            attno,
                            negated,
                            vals: Vec::new(),
                            unknown_param: true,
                        });
                        return;
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    out.terms.push(PredTerm::Opaque {
        qual_id: qid,
        expr_id: inner,
    });
}

fn fold_or_eq_to_in(exprs: &[ExprIr], args: &[ExprId]) -> Option<PredTerm> {
    if args.len() < 2 {
        return None;
    }
    let mut target: Option<(u32, i16)> = None;
    let mut vals = Vec::with_capacity(args.len());
    for &arm in args {
        let e = exprs.get(strip_relabel(exprs, arm).0 as usize)?;
        let ExprKind::Op {
            cmp: Some(CmpOp::Eq),
            args: cargs,
            ..
        } = &e.kind
        else {
            return None;
        };
        if cargs.len() != 2 {
            return None;
        }
        let (var, val) = if let Some(v) = as_var(exprs, cargs[0])
            && let Some(c) = as_const(exprs, cargs[1])
        {
            (v, c.clone())
        } else if let Some(v) = as_var(exprs, cargs[1])
            && let Some(c) = as_const(exprs, cargs[0])
        {
            (v, c.clone())
        } else {
            return None;
        };
        if let Some(prev) = target {
            if prev != var {
                return None;
            }
        } else {
            target = Some(var);
        }
        if !vals.contains(&val) {
            vals.push(val);
        }
    }
    let (rti, attno) = target?;
    Some(PredTerm::InList {
        rti,
        attno,
        negated: false,
        vals,
        unknown_param: false,
    })
}

/// Extracts all time windows for a specific `(rti, attno)` from normalized preds.
pub fn extract_time_bounds(ir: &QueryIr, rti: u32, attno: i16) -> Option<TimeWindow> {
    let norm = normalize_quals(ir);
    norm.time_windows
        .into_iter()
        .find(|w| w.rti == rti && w.attno == attno)
}
