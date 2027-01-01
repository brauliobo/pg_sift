pub use self::{
    qual_promote_op_ok as sift_rs_qual_promote_op_ok, qual_promote_saop_ok as sift_rs_qual_promote_saop_ok,
};
use crate::pg::NodeOpt;
use crate::plan::bridge::support::initialized_slot;
use crate::plan::pb::misc::sift_text_qual_holds;
use sift_abi::agg::SVEC_DICT32;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec};
pub use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::pg::borrow::PgRefOpt;
pub use sift_plan_ir::scan_quals::{
    bq_apply_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, bq_propagate_step_mask, qual_eval_null_test,
    qual_like_exact_check, qual_narrow_i64_to_i32, qual_private_strategy, qual_promote_op_ok, qual_promote_saop_ok,
    source_take_rows_mask,
};
use sift_shred::like_needle::{LikeShape, parse_like_shape};
#[inline]
pub fn finish_batch_sel(sel: &mut CSiftBatchSel, left: u16) {
    sel.n_active = left;
    sel.all_active = left == sel.n_raw;
    sel.has_sel = false;
}
pub fn qual_like_exact_bytes(pat: &[u8]) -> bool {
    let (shape, best) = parse_like_shape(pat, Some(b'\\'));
    let code = match shape {
        LikeShape::Other => 0,
        LikeShape::Contains => 1,
        LikeShape::Prefix => 2,
        LikeShape::Suffix => 3,
        LikeShape::Equal => 4,
    };
    qual_like_exact_check(code, best.len() as u32)
}
pub fn apply_pgqual_bool_mask(sel: &mut CSiftBatchSel, isnull: &[bool], vals: &[usize]) {
    let n = usize::from(sel.n_raw);
    let left = if n == 0 { 0 } else { bq_apply_bool_mask(&mut sel.mask, sel.n_raw, &isnull[..n], &vals[..n]) };
    finish_batch_sel(sel, left);
}
pub unsafe fn apply_bq_text_qual(q: NodeOpt<'_>, vec_r: &CSiftVec, sel: &mut CSiftBatchSel) {
    // SAFETY: `q` is a live `SiftTextQual`, and `vec_r` covers all active rows in `sel`.
    unsafe {
        let words = usize::from(sel.n_raw).div_ceil(64);
        let is_dict = vec_r.ty() == SVEC_DICT32;
        let mut left = 0u16;
        for w in 0..words {
            let mut bits = sel.mask[w];
            let mut keep = 0u64;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let row = w * 64 + bit;
                if !vec_r.valid_at(row) {
                    continue;
                }
                let holds = if is_dict {
                    let d = &*vec_r.dict_ptr().cast::<CSiftGranuleDict>();
                    let c = core::ptr::read_unaligned(vec_r.data_mut_ptr().cast::<u32>().add(row)) as usize;
                    let bytes = sift_pg_agg_exec::views::DictView::new(d).entry(c);
                    sift_text_qual_holds(q.as_ptr().cast(), bytes.as_ptr(), bytes.len() as u32)
                } else {
                    let sv = initialized_slot(vec_r.data_mut_ptr().cast::<CSiftStrView>(), row);
                    let bytes = sv.as_bytes();
                    sift_text_qual_holds(q.as_ptr().cast(), bytes.as_ptr(), bytes.len() as u32)
                };
                if holds {
                    keep |= 1u64 << bit;
                }
            }
            sel.mask[w] = keep;
            left += keep.count_ones() as u16;
        }
        finish_batch_sel(sel, left);
    }
}
