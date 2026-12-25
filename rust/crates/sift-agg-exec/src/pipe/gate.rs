//! Lazy `raise_jexpr` 3VL gate for star-join pipelines (`src/agg/pipe_gate.c`).
//!
//! Preserves exact PostgreSQL left-to-right short-circuit and row-major `SQLSTATE`
//! precedence when a fact column or joined expression (`jexpr`) may raise a data
//! exception (e.g., `division_by_zero`, `jsonb_array_length` on a scalar):
//! - Fact rows filtered out by an inner join never raise.
//! - Surviving joined pairs whose raising column is referenced by a short-circuiting
//!   `jexpr` emit [`crate::step::StepAction::EvalPgExprBatch`] strictly for the
//!   surviving raising bitmask; rows where `jexpr` short-circuits stay valid.
//! - Direct reads of a raising column on a surviving joined pair raise on the lowest
//!   surviving row index.

use sift_vec::{BitMask2048, FilterClause, clause_pred_reach};

use crate::step::{ExprId, PgRaisedError, TupleBatch};

/// Describes one lazy-raisable column or expression attached to an [`super::AggPipe`].
#[derive(Clone, Debug)]
pub struct PipeRaiseSpec {
    /// Fact column index whose decode/cast recorded raising rows.
    pub col_idx: usize,
    /// Optional PG expression ID to evaluate lazily on surviving raising rows (`raise_jexpr`).
    /// When `None`, any surviving row reaching this column directly raises `(sqlstate, msg)`.
    pub jexpr_id: Option<ExprId>,
    /// Optional `FILTER` clause gating whether a surviving row actually reads this column.
    pub filter_gate: Option<FilterClause>,
    /// Index of the predicate inside `filter_gate` that reads `col_idx` (for `clause_pred_reach`).
    pub filter_pred_idx: usize,
    pub sqlstate: &'static str,
    pub msg: String,
}

impl PipeRaiseSpec {
    pub fn direct(col_idx: usize, sqlstate: &'static str, msg: impl Into<String>) -> Self {
        Self {
            col_idx,
            jexpr_id: None,
            filter_gate: None,
            filter_pred_idx: 0,
            sqlstate,
            msg: msg.into(),
        }
    }

    pub fn lazy_jexpr(col_idx: usize, expr_id: ExprId) -> Self {
        Self {
            col_idx,
            jexpr_id: Some(expr_id),
            filter_gate: None,
            filter_pred_idx: 0,
            sqlstate: "22023",
            msg: "lazy joined expression raised".to_owned(),
        }
    }
}

/// Per-batch raising masks recorded during fact decode (bit `r` set => fact row `r` raised on `col`).
#[derive(Clone, Debug, Default)]
pub struct BatchRaiseMasks {
    pub col_masks: Vec<(usize, BitMask2048)>,
}

impl BatchRaiseMasks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_col_mask(&mut self, col_idx: usize, mask: BitMask2048) {
        if let Some((_, m)) = self.col_masks.iter_mut().find(|(c, _)| *c == col_idx) {
            *m = mask;
        } else {
            self.col_masks.push((col_idx, mask));
        }
    }

    pub fn mask_for(&self, col_idx: usize) -> Option<&BitMask2048> {
        self.col_masks
            .iter()
            .find(|(c, _)| *c == col_idx)
            .map(|(_, m)| m)
    }

    pub fn is_empty(&self) -> bool {
        self.col_masks.iter().all(|(_, m)| m.is_empty())
    }
}

/// Decision produced by [`PipeGate::evaluate`] after joining a batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PipeGateOutcome {
    /// No surviving row reached any raising column/expression.
    Clean,
    /// Surviving rows reached a lazy `raise_jexpr` that must be evaluated by the C driver.
    NeedEvalJexpr {
        expr_id: ExprId,
        active_mask: Box<BitMask2048>,
    },
    /// A surviving row directly reached a raising column; raise on the lowest row index.
    Raise(PgRaisedError),
}

/// 3VL raising-order gate for star-join pipelines.
#[derive(Clone, Debug, Default)]
pub struct PipeGate {
    pub specs: Vec<PipeRaiseSpec>,
}

impl PipeGate {
    pub const fn new(specs: Vec<PipeRaiseSpec>) -> Self {
        Self { specs }
    }

    /// Evaluates whether any surviving joined row in `joined` (mapping joined row `jr` ->
    /// original fact row `fact_rows[jr]`) reaches a raising column or `raise_jexpr`.
    pub fn evaluate(
        &self,
        joined: &TupleBatch,
        fact_rows: &[Option<u16>],
        raises: &BatchRaiseMasks,
    ) -> PipeGateOutcome {
        if self.specs.is_empty() || raises.is_empty() || joined.is_empty() {
            return PipeGateOutcome::Clean;
        }

        let n_joined = usize::from(joined.n_raw());
        let mut earliest_direct: Option<PgRaisedError> = None;

        for spec in &self.specs {
            let Some(fact_mask) = raises.mask_for(spec.col_idx) else {
                continue;
            };
            if fact_mask.is_empty() {
                continue;
            }

            // Project fact-row raising bits onto surviving joined rows.
            let mut surviving = BitMask2048::ZERO;
            for jr in joined.sel.iter() {
                let j = usize::from(jr);
                if let Some(Some(fr)) = fact_rows.get(j)
                    && fact_mask.get(usize::from(*fr))
                {
                    surviving.set(j);
                }
            }
            if surviving.is_empty() {
                continue;
            }

            // If gated by a FILTER clause, narrow `surviving` using exact PG left-to-right
            // 3VL predicate reachability (`clause_pred_reach`).
            if let Some(clause) = &spec.filter_gate {
                let reached = joined.with_col_vecs(|cols| {
                    clause_pred_reach(
                        clause,
                        spec.filter_pred_idx,
                        cols,
                        joined.n_raw(),
                        Some(&surviving),
                    )
                });
                surviving = reached;
                if surviving.is_empty() {
                    continue;
                }
            }

            if let Some(expr_id) = spec.jexpr_id {
                return PipeGateOutcome::NeedEvalJexpr {
                    expr_id,
                    active_mask: Box::new(surviving),
                };
            }

            // Direct raise: find lowest surviving row index.
            if let Some(first_row) = surviving.iter_ones(n_joined as u16).next() {
                let r32 = u32::from(first_row);
                let better = earliest_direct.as_ref().is_none_or(|prev| r32 < prev.row);
                if better {
                    earliest_direct = Some(PgRaisedError {
                        row: r32,
                        sqlstate: spec.sqlstate.to_owned(),
                        msg: spec.msg.clone(),
                    });
                }
            }
        }

        match earliest_direct {
            Some(err) => PipeGateOutcome::Raise(err),
            None => PipeGateOutcome::Clean,
        }
    }
}
