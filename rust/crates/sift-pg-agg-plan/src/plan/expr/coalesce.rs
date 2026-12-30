use crate::plan::consts::{F_FLOAT8_JSONB, F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, SVD_ARITH, SVD_NUM_EXPR};
use sift_abi::agg::{SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_SUM, SAGG_SUM_DISTINCT};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
use sift_pg_agg_exec::consts::{
    CALL_OFF_ARG, CALL_OFF_KIND, COL_OFF_TYPID, SIFT_AGG_CALL_SIZE, SPEC_OFF_AGG, SPEC_OFF_NAGGS,
};
pub fn sift_agg_jsonb_number_cast(funcid: u32) -> bool {
    matches!(funcid, F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB | F_FLOAT8_JSONB)
}
pub unsafe extern "C" fn sift_agg_derive_vec_typed(d: *const CSiftAggDerive) -> bool {
    let kind = unsafe { (*d).kind };
    kind != SVD_NUM_EXPR && kind != SVD_ARITH
}
pub unsafe fn sift_rs_has_float_sum_avg_native(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    unsafe {
        let base = spec.cast::<u8>();
        let (naggs, agg_ptr) = (
            core::ptr::read_unaligned(base.add(SPEC_OFF_NAGGS).cast::<i32>()),
            core::ptr::read_unaligned(base.add(SPEC_OFF_AGG).cast::<*const u8>()),
        );
        if agg_ptr.is_null() || naggs <= 0 {
            return false;
        }
        for j in 0..naggs as usize {
            let (kind, typid) = {
                let call = agg_ptr.add(j * SIFT_AGG_CALL_SIZE);
                (
                    core::ptr::read_unaligned(call.add(CALL_OFF_KIND).cast::<u32>()),
                    core::ptr::read_unaligned(call.add(CALL_OFF_ARG + COL_OFF_TYPID).cast::<u32>()),
                )
            };
            let base_kind = match kind {
                SAGG_SUM_DISTINCT => SAGG_SUM,
                SAGG_AVG_DISTINCT => SAGG_AVG,
                k => k,
            };
            if (base_kind == SAGG_SUM || base_kind == SAGG_AVG) && (typid == FLOAT4OID || typid == FLOAT8OID) {
                return true;
            }
        }
        false
    }
}
