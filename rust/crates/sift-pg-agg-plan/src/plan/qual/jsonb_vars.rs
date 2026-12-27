use crate::plan::abi::join::visit_spec_base_cols;
pub use sift_ht::jsonb_qual::{JqEvalOut, JqHost, JqNodeId, JqNodeView, jq_eval};
pub use sift_ht::jsonb_rules::{
    JqLeafMeta, JsonbColIr, jsonb_doc_att, jsonb_text_unambiguous, jsonb_type_clash,
};
pub use sift_ht::jsonb_vars::{JqMutNodeInfo, JqVarsFlags, JqVarsHost, jq_vars_step};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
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
pub unsafe fn jsonb_spec_type_clash(spec: &CSiftAggSpec, vatts: &[i32]) -> bool {
    let mut cols = Vec::new();
    unsafe { visit_spec_base_cols(spec, |c| cols.push(col_ir(c))) };
    for d in 0..spec.nderive.clamp(0, 64) as usize {
        cols.push(col_ir(&spec.derive[d].src));
    }
    jsonb_type_clash(&cols, vatts)
}
