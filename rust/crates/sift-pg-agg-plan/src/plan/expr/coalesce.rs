use crate::plan::consts::{F_FLOAT8_JSONB, F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, SVD_ARITH, SVD_NUM_EXPR};
use sift_abi::agg::{SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_SUM, SAGG_SUM_DISTINCT};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
pub fn sift_agg_jsonb_number_cast(funcid: u32) -> bool {
    matches!(funcid, F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB | F_FLOAT8_JSONB)
}
pub(crate) const fn derive_vec_typed(d: &CSiftAggDerive) -> bool {
    d.kind != SVD_NUM_EXPR && d.kind != SVD_ARITH
}
pub(crate) fn has_native_float_sum_avg(spec: &CSiftAggSpec) -> bool {
    spec.calls.iter().any(|call| {
        matches!(call.kind, SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
            && matches!(call.arg.typid, FLOAT4OID | FLOAT8OID)
    })
}
