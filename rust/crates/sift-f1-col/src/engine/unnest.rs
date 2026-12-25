#![forbid(unsafe_code)]

//! Shredded array / JSONB unnest executor (`src/col/f1_engine/store_ops_unnest*.c`).
//!
//! Expands `ColKind::Group` child leaves into `(parent_tid, elem_ordinal, values)` pairs,
//! evaluates fused element filter arms, and routes overflowed rows to a JSONB/heap fallback.

use sift_col_api::{
    ColKind, ColOp, ColPred, ColSchema, ColSource, ColStore, ColTest, ColValue, str_matches_op,
};
use sift_f1_store::wire::SiftKey;
use sift_host::{Host, SiftError};

use crate::scan::F1ColSource;

/// Unnest execution specification (`UnRun` in `store_ops_unnest.h`).
#[derive(Clone, Debug)]
pub struct UnnestPlan {
    pub group_leaf: usize,
    pub elem_leaves: Vec<usize>,
    pub parent_preds: Vec<ColPred>,
    pub elem_preds: Vec<ColPred>,
    /// `LEFT JOIN LATERAL` emits a NULL element row when a surviving parent row has 0 matching elements.
    pub left_join: bool,
}

/// One emitted `(parent_tid, elem_idx, elem_values)` pair.
#[derive(Clone, Debug, PartialEq)]
pub struct UnnestPair {
    pub parent_tid: SiftKey,
    pub elem_idx: Option<u32>,
    pub elem_vals: Vec<ColValue>,
}

/// Execution telemetry for [`execute_unnest`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct UnnestStats {
    pub parent_rows_scanned: u64,
    pub elements_examined: u64,
    pub pairs_emitted: u64,
    pub overflow_fallbacks: u64,
}

/// Output of [`execute_unnest`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnnestOutput {
    pub pairs: Vec<UnnestPair>,
    pub stats: UnnestStats,
}

/// Executes a shredded array/JSONB unnest over `src`, invoking `overflow_fallback(tid)`
/// whenever a parent row's group or element leaf overflowed.
pub fn execute_unnest<H: Host, F>(
    src: &mut F1ColSource<'_, H>,
    plan: &UnnestPlan,
    mut overflow_fallback: F,
) -> Result<UnnestOutput, SiftError>
where
    F: FnMut(SiftKey) -> Vec<Vec<ColValue>>,
{
    let schema = src.schema().clone();
    if plan.group_leaf >= schema.ncols() || schema.cols[plan.group_leaf].kind != ColKind::Group {
        return Err(SiftError::InvalidParam {
            msg: format!("unnest group_leaf {} is not a Group leaf", plan.group_leaf),
        });
    }
    for &el in &plan.elem_leaves {
        if el >= schema.ncols() || schema.cols[el].parent != plan.group_leaf as i16 {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "unnest elem_leaf {el} is not a child of group {}",
                    plan.group_leaf
                ),
            });
        }
    }

    src.begin(&plan.parent_preds, 0, u32::MAX)?;
    let mut out = UnnestOutput::default();

    while let Some(unit) = src.next_unit()? {
        let mut sel = src.sel_all(&unit)?;
        if !src.filter(&unit, &plan.parent_preds, &mut sel)? {
            continue;
        }
        let all_tids = src.tids(&unit, &sift_col_api::ColSel::all(unit.nrows))?;
        let gvec = src.read_col(&unit, plan.group_leaf, None)?;
        let mut child_vecs = Vec::with_capacity(plan.elem_leaves.len());
        for &el in &plan.elem_leaves {
            child_vecs.push((el, src.read_col(&unit, el, None)?));
        }

        let mut elem_off = 0usize;
        for (row, &tid) in all_tids.iter().enumerate().take(unit.nrows as usize) {
            let cnt = if gvec.is_null(row) {
                0usize
            } else {
                gvec.ints.get(row).copied().unwrap_or(0).max(0) as usize
            };
            if sel.test(row as u32) {
                out.stats.parent_rows_scanned += 1;
                let row_overflowed = gvec.is_ovf(row)
                    || child_vecs
                        .iter()
                        .any(|(_, cv)| (elem_off..elem_off + cnt).any(|e| cv.is_ovf(e)));

                let mut emitted_for_row = 0usize;
                if row_overflowed {
                    out.stats.overflow_fallbacks += 1;
                    for (idx, evals) in overflow_fallback(tid).into_iter().enumerate() {
                        out.stats.elements_examined += 1;
                        if elem_vals_match(&schema, &plan.elem_leaves, &evals, &plan.elem_preds) {
                            out.pairs.push(UnnestPair {
                                parent_tid: tid,
                                elem_idx: Some(idx as u32),
                                elem_vals: evals,
                            });
                            emitted_for_row += 1;
                            out.stats.pairs_emitted += 1;
                        }
                    }
                } else {
                    for local_i in 0..cnt {
                        let e = elem_off + local_i;
                        out.stats.elements_examined += 1;
                        let mut evals = Vec::with_capacity(child_vecs.len());
                        for (_, cv) in &child_vecs {
                            evals.push(extract_vec_value(cv, e));
                        }
                        if elem_vals_match(&schema, &plan.elem_leaves, &evals, &plan.elem_preds) {
                            out.pairs.push(UnnestPair {
                                parent_tid: tid,
                                elem_idx: Some(local_i as u32),
                                elem_vals: evals,
                            });
                            emitted_for_row += 1;
                            out.stats.pairs_emitted += 1;
                        }
                    }
                }

                if emitted_for_row == 0 && plan.left_join {
                    out.pairs.push(UnnestPair {
                        parent_tid: tid,
                        elem_idx: None,
                        elem_vals: vec![ColValue::null(); plan.elem_leaves.len()],
                    });
                    out.stats.pairs_emitted += 1;
                }
            }
            elem_off += cnt;
        }
    }
    Ok(out)
}

fn extract_vec_value(cv: &sift_col_api::ColVec, idx: usize) -> ColValue {
    if cv.is_ovf(idx) {
        return ColValue::overflow_with(0, None);
    }
    if cv.is_null(idx) {
        return ColValue::null();
    }
    match cv.store {
        ColStore::Int => ColValue::int(cv.ints[idx]),
        ColStore::F4 | ColStore::F8 => ColValue::float(cv.floats[idx]),
        ColStore::Str | ColStore::Var => ColValue::bytes(cv.str_at(idx).unwrap_or(&[]).to_vec()),
    }
}

fn elem_vals_match(
    schema: &ColSchema,
    elem_leaves: &[usize],
    evals: &[ColValue],
    preds: &[ColPred],
) -> bool {
    for p in preds {
        let Some(pos) = elem_leaves.iter().position(|&l| l == p.col) else {
            continue;
        };
        let v = &evals[pos];
        if v.is_null() {
            if p.op != ColOp::IsNull {
                return false;
            }
            continue;
        }
        if p.op == ColOp::IsNull {
            return false;
        }
        if p.op == ColOp::NotNull {
            continue;
        }
        let def = &schema.cols[p.col];
        let ok = match def.store {
            ColStore::Int | ColStore::F4 | ColStore::F8 => v
                .key_i64()
                .is_some_and(|k| ColTest::compile(def, None, p).eval_i64(k)),
            ColStore::Str | ColStore::Var => v
                .as_bytes()
                .is_some_and(|b| str_matches_op(p.op, b, &p.vals)),
        };
        if !ok {
            return false;
        }
    }
    true
}
