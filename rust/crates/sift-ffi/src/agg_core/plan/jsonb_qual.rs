//! Internal Rust JSONB qual / vars / clash helpers backed by `sift_ht::{jsonb_qual,jsonb_rules,jsonb_vars}`.

pub(crate) use sift_ht::jsonb_qual::{JqEvalOut, JqHost, JqNodeId, JqNodeView, jq_eval};
pub(crate) use sift_ht::jsonb_rules::{
    JqLeafMeta, JsonbColIr, jsonb_doc_att, jsonb_text_unambiguous, jsonb_type_clash,
};
pub(crate) use sift_ht::jsonb_vars::{JqMutNodeInfo, JqVarsFlags, JqVarsHost, jq_vars_step};

use crate::agg_core::exec::expr_str::CSiftAggCol;
use crate::agg_core::plan::join_abi::visit_spec_base_cols;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

#[inline]
fn col_ir(c: &CSiftAggCol) -> JsonbColIr {
    JsonbColIr {
        jleaf: c.jleaf,
        jmember: c.jmember,
        typid: c.typid,
        jtype: c.jtype,
        jint: c.jint,
    }
}

/// Detects JSON type vs raising value clash directly over `CSiftAggSpec` + `vatts`.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
pub(crate) unsafe fn jsonb_spec_type_clash(spec: &CSiftAggSpec, vatts: &[i32]) -> bool {
    let mut cols = Vec::new();
    // SAFETY: `spec` is valid with key/agg slices matching counts.
    unsafe { visit_spec_base_cols(spec, |c| cols.push(col_ir(c))) };
    for d in 0..spec.nderive.clamp(0, 64) as usize {
        cols.push(col_ir(&spec.derive[d].src));
    }
    jsonb_type_clash(&cols, vatts)
}
