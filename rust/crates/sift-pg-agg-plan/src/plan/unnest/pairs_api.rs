use crate::pg::NodeOpt;
use crate::plan::consts::SIFT_GATHER_NONE;

use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn sift_rs_un_bs_set_all(b: &mut CSiftBatchSel, m: u32) {
    b.mask = [0u64; SIFT_VEC_WORDS];
    for i in 0..m as usize {
        b.mask[i >> 6] |= 1u64 << (i & 63);
    }
    b.n_raw = m as u16;
    b.n_active = m as u16;
    b.all_active = true;
    b.has_sel = false;
}
pub unsafe fn sift_rs_un_gather_dict_strview(
    out: &mut CSiftVec,
    out_valid: &mut [u64],
    out_data: NodeOpt<'_>,
    src: &CSiftVec,
    idx: &[u32],
) {
    unsafe {
        let s = src;
        let gd = &*s.dict_ptr().cast::<CSiftGranuleDict>();
        let codes = s.u32s().unwrap_or(&[]);
        let dst = crate::guard::opt_slice_mut::<CSiftStrView>(out_data.as_ptr().cast(), idx.len());

        out_valid.fill(0);
        for (i, &r) in idx.iter().enumerate() {
            let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
            if ok {
                let bytes = gd.value(codes[r as usize]);
                dst[i] = crate::hooks::make_strview(bytes);
                out_valid[i >> 6] |= 1u64 << (i & 63);
            } else {
                dst[i] = CSiftStrView::empty();
            }
        }
        *out = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.as_ptr().cast(),
            valid: out_valid.as_mut_ptr(),
            len: idx.len() as u16,
            r#type: SVEC_STRVIEW,
            dense: true,
            ..Default::default()
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_STRVIEW));
    }
}
pub unsafe fn sift_rs_un_emit_row_numbers(
    pidx: &[u32],
    out_data: NodeOpt<'_>,
    out_valid: &mut [u64],
    outv: &mut CSiftVec,
) {
    unsafe {
        let rows = crate::guard::opt_slice_mut::<i64>(out_data.as_ptr().cast(), pidx.len());
        for (row, &idx) in rows.iter_mut().zip(pidx) {
            *row = i64::from(idx);
        }
        out_valid.fill(u64::MAX);
        *outv = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.as_ptr().cast(),
            valid: out_valid.as_mut_ptr(),
            len: pidx.len() as u16,
            all_valid: true,
            r#type: SVEC_I64,
            dense: true,
            ..Default::default()
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_I64));
    }
}
