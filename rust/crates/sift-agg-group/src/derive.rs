//! Derived column batch evaluation (`derive.rs`), pre-aggregated cell merging
//! (`cells.rs`), and GID scatter folding (`gid_fold.rs`) helpers.
//!
//! Mirrors `src/agg/group/derive.c`.

use sift_agg_vexpr::{
    CoalesceArg, NumExprSpec, VexprCtx, VexprIn, VexprOut, VexprProg, derive_case_str,
    derive_strlen, derive_url_host, eval_coalesce, eval_num_expr,
};
use sift_host::SiftError;
use sift_vec::{BatchSel, ColVec, ConstVal, OwnedColVec, VecTag};

use crate::filter::GroupFilterState;

/// One derived column computation over batch input columns.
#[derive(Clone, Debug)]
pub enum DerivedColPlan {
    /// Compiled `sift-agg-vexpr` bytecode program.
    Vexpr {
        prog: VexprProg,
        /// Bitmask of FILTER clauses whose union gates evaluation (`0` = all active rows).
        clause_mask: u64,
    },
    /// Exact 1–3 affine-factor numeric product (`SVD_NUM_EXPR`) with optional prefix reuse.
    NumExpr {
        spec: NumExprSpec,
        /// Index of an earlier derived column providing the first `prefix_factors` factors.
        prefix_derived: Option<(usize, usize)>,
        clause_mask: u64,
    },
    /// `length(text)` (`SVD_STRLEN`).
    StrLen {
        src_col: usize,
        utf8: bool,
        clause_mask: u64,
    },
    /// `SVD_URL_HOST`.
    UrlHost { src_col: usize, clause_mask: u64 },
    /// `SVD_CASE_STR`.
    CaseStr {
        src_col: usize,
        cond_cols: Vec<usize>,
        cvals: Vec<i64>,
        else_bytes: Vec<u8>,
        clause_mask: u64,
    },
    /// Vectorized `COALESCE(col_0, col_1, ..., fallback_const)`.
    Coalesce {
        col_indices: Vec<usize>,
        fallback_i64: Option<i64>,
        ty: VecTag,
        scale: i16,
        clause_mask: u64,
    },
}

impl DerivedColPlan {
    #[inline]
    pub const fn clause_mask(&self) -> u64 {
        match self {
            Self::Vexpr { clause_mask, .. }
            | Self::NumExpr { clause_mask, .. }
            | Self::StrLen { clause_mask, .. }
            | Self::UrlHost { clause_mask, .. }
            | Self::CaseStr { clause_mask, .. }
            | Self::Coalesce { clause_mask, .. } => *clause_mask,
        }
    }
}

/// Evaluates a sequence of [`DerivedColPlan`]s over `base_cols` and `bs`,
/// gating each derived column by its `clause_mask` union in `filters`.
pub fn eval_derived_batch(
    plans: &[DerivedColPlan],
    base_cols: &[ColVec<'_>],
    bs: &BatchSel,
    filters: &GroupFilterState,
    vm_ctx: &mut VexprCtx,
) -> Result<Vec<OwnedColVec>, SiftError> {
    let mut results: Vec<OwnedColVec> = Vec::with_capacity(plans.len());

    for plan in plans {
        let sub_bs = filters.union_rows(plan.clause_mask(), bs);
        let col = match plan {
            DerivedColPlan::Vexpr { prog, .. } => {
                let input = VexprIn::cols_only(base_cols);
                match vm_ctx.eval(prog, &input, &sub_bs.mask, sub_bs.n_raw, None) {
                    Ok(VexprOut::Value(v)) => v,
                    Ok(VexprOut::Bool(bm)) => {
                        let n = usize::from(sub_bs.n_raw);
                        let mut vals = vec![0u8; n];
                        for (r, slot) in vals.iter_mut().enumerate().take(n) {
                            *slot = u8::from(bm.true_bits.get(r));
                        }
                        OwnedColVec {
                            data: sift_vec::OwnedColData::Bool(vals.into_boxed_slice()),
                            valid: Some(Box::new(bm.known_bits)),
                            len: sub_bs.n_raw,
                        }
                    }
                    Err(e) => return Err(e.to_sift_error()),
                }
            }
            DerivedColPlan::NumExpr {
                spec,
                prefix_derived,
                ..
            } => {
                let mut scratch = Vec::new();
                let prefix_vec = prefix_derived.and_then(|(idx, nf)| {
                    results.get(idx).map(|ov| (ov.as_col_vec(&mut scratch), nf))
                });
                let prefix_ref = prefix_vec.as_ref().map(|(cv, nf)| (cv, *nf));
                eval_num_expr(spec, base_cols, prefix_ref, &sub_bs)?
            }
            DerivedColPlan::StrLen { src_col, utf8, .. } => {
                derive_strlen(&base_cols[*src_col], &sub_bs, *utf8)
            }
            DerivedColPlan::UrlHost { src_col, .. } => {
                derive_url_host(&base_cols[*src_col], &sub_bs)?
            }
            DerivedColPlan::CaseStr {
                src_col,
                cond_cols,
                cvals,
                else_bytes,
                ..
            } => {
                let cvecs: Vec<ColVec<'_>> = cond_cols.iter().map(|&c| base_cols[c]).collect();
                derive_case_str(&base_cols[*src_col], &cvecs, cvals, else_bytes, &sub_bs)?
            }
            DerivedColPlan::Coalesce {
                col_indices,
                fallback_i64,
                ty,
                scale,
                ..
            } => {
                let mut args: Vec<CoalesceArg<'_>> = col_indices
                    .iter()
                    .map(|&c| CoalesceArg::Col(base_cols[c]))
                    .collect();
                if let Some(fb) = fallback_i64 {
                    args.push(CoalesceArg::Const(ConstVal::I64(*fb)));
                }
                eval_coalesce(&args, *ty, *scale, &sub_bs)?
            }
        };
        results.push(col);
    }

    Ok(results)
}
