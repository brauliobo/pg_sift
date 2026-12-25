//! Rust batch-qual, source-qual, and private/optional scan-key helpers (`r3_apc_ffi::qual_core`).

use core::ffi::{c_int, c_void};
use core::slice;

pub(crate) use sift_plan_ir::r3_qual::{
    bq_apply_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, bq_propagate_step_mask,
    qual_eval_null_test, qual_like_exact_check, qual_narrow_i64_to_i32, qual_private_strategy,
    qual_promote_op_ok, qual_promote_saop_ok, source_take_rows_mask,
};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec, SVEC_DICT32};

pub(crate) fn sift_rs_qual_promote_op_ok(
    strat: c_int,
    coltype: u32,
    agg_class: u32,
    text_bytes_eq: bool,
) -> bool {
    qual_promote_op_ok(strat, coltype, agg_class, text_bytes_eq)
}

pub(crate) fn sift_rs_qual_promote_saop_ok(
    use_or: bool,
    amsearcharray: bool,
    coltype: u32,
    elemtype: u32,
    agg_class: u32,
    strat: c_int,
    text_bytes_eq: bool,
) -> bool {
    qual_promote_saop_ok(
        use_or,
        amsearcharray,
        coltype,
        elemtype,
        agg_class,
        strat,
        text_bytes_eq,
    )
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
    pub part: bool,
    pub gcx_gen: u64,
}

unsafe extern "C" {
    fn sift_text_qual_holds(q: *const c_void, s: *const u8, len: u32) -> bool;
}

#[inline]
pub(crate) fn finish_batch_sel(sel: &mut CSiftBatchSel, left: u16) {
    sel.n_active = left;
    sel.all_active = left == sel.n_raw;
    sel.has_sel = false;
}

pub(crate) fn qual_like_exact_bytes(pat: &[u8]) -> bool {
    let mut lit = vec![0u8; pat.len() + 1];
    let mut litlen = 0u32;
    // SAFETY: `sift_like_parse` is pure Rust and never throws.
    let shape = unsafe {
        crate::shred::sift_like_parse(pat.as_ptr(), pat.len() as u32, lit.as_mut_ptr(), &mut litlen)
    } as u32;
    qual_like_exact_check(shape, litlen)
}

/// # Safety
/// `sel` must be valid; `isnull` and `vals` must cover `sel.n_raw`.
pub(crate) unsafe fn apply_pgqual_bool_mask(
    sel: &mut CSiftBatchSel,
    isnull: *const bool,
    vals: *const usize,
) {
    let n = usize::from(sel.n_raw);
    let left = if n == 0 {
        0
    } else {
        // SAFETY: caller ensures `isnull` and `vals` cover `n`.
        let nul_s = unsafe { slice::from_raw_parts(isnull, n) };
        // SAFETY: caller ensures `vals` covers `n`.
        let val_s = unsafe { slice::from_raw_parts(vals, n) };
        bq_apply_bool_mask(&mut sel.mask, sel.n_raw, nul_s, val_s)
    };
    finish_batch_sel(sel, left);
}

/// # Safety
/// `q` must point to a valid `SiftTextQual`; `vec_r` and `sel` must be valid for this batch.
pub(crate) unsafe fn apply_bq_text_qual(
    q: *const c_void,
    vec_r: &CSiftVec,
    sel: &mut CSiftBatchSel,
) {
    let words = usize::from(sel.n_raw).div_ceil(64);
    let is_dict = vec_r.r#type == SVEC_DICT32;
    let mut left = 0u16;
    for w in 0..words {
        let mut bits = sel.mask[w];
        let mut keep = 0u64;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let row = w * 64 + bit;
            // SAFETY: checks validity bitmap for `row`.
            if !unsafe { vec_r.valid_at(row) } {
                continue;
            }
            let holds = if is_dict {
                // SAFETY: `vec_r.dict` and `vec_r.data` (u32 codes) are valid.
                unsafe {
                    let d = &*vec_r.dict.cast::<CSiftGranuleDict>();
                    let c = *vec_r.data.cast::<u32>().add(row) as usize;
                    let off0 = *d.off.add(c);
                    let off1 = *d.off.add(c + 1);
                    sift_text_qual_holds(q, d.bytes.add(off0 as usize), off1 - off0)
                }
            } else {
                // SAFETY: `vec_r.data` holds `CSiftStrView` elements.
                unsafe {
                    let sv = &*vec_r.data.cast::<CSiftStrView>().add(row);
                    let bytes = sv.as_bytes();
                    sift_text_qual_holds(q, bytes.as_ptr(), bytes.len() as u32)
                }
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
