pub use crate::f2::consts::{
    SIFT_AUX_KLL_FULL_ROWS, SIFT_AUX_KLL_MIN_ROWS, SIFT_AUX_KLL_SMALL_K, SIFT_AUX_SKIP_MIN_ROWS,
};
pub use crate::f2::storage::abi::consts::SIFT_AUX_SKIP_COMP_PERMILLE;
pub use crate::f2::storage::abi::consts::SIFT_PACKED_SLOT_MAX_BYTES;
pub use sift_f2_part::meta_aux_budget_wire_types::{
    SIFT_AUX_BLOOM_MIN_NDV, SIFT_AUX_CAP_PERMILLE, SIFT_AUX_COMP_CAP_PERMILLE, SIFT_AUX_STATS_MIN_ROWS,
    SIFT_AUX_STATS_PERMYRIAD, SIFT_AUX_TRIGRAM_MIN_AVG, SiftAuxBudget,
};
pub fn sift_aux_begin(
    d_total: u64,
    mut d_comp: u64,
    fixed_inline: u64,
    nrows: u32,
    ng: u32,
    level: u32,
) -> SiftAuxBudget {
    d_comp = d_comp.min(d_total);
    let mut cap = (d_total.wrapping_mul(SIFT_AUX_CAP_PERMILLE) / 1000)
        .min(d_comp.wrapping_mul(SIFT_AUX_COMP_CAP_PERMILLE) / 1000);
    if d_total.wrapping_add(fixed_inline) <= SIFT_PACKED_SLOT_MAX_BYTES {
        cap = 0;
    }
    SiftAuxBudget { cap, rem: cap, d_total, d_comp, nrows, ng, level }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_aux_charge(b: Option<&mut SiftAuxBudget>, bytes: u64) -> bool {
    let Some(br) = b else { return false };
    let fits = bytes <= br.rem;
    br.rem = if fits { br.rem - bytes } else { 0 };
    fits
}
pub fn sift_aux_marks(br: &mut SiftAuxBudget, nbytes: u64) -> bool {
    if br.ng < 2 {
        return false;
    }
    br.rem -= br.rem.min(nbytes);
    true
}
pub fn sift_aux_col_stats(br: &mut SiftAuxBudget, nbytes: u64) -> bool {
    let stats_cap = br.rem.min(br.d_total.wrapping_mul(SIFT_AUX_STATS_PERMYRIAD) / 10000);
    if br.ng <= 1 || br.nrows < SIFT_AUX_STATS_MIN_ROWS || nbytes > stats_cap {
        return false;
    }
    sift_aux_charge(Some(br), nbytes)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_aux_skip_budget(b: Option<&SiftAuxBudget>) -> u64 {
    let Some(br) = b else { return 0 };
    if br.nrows < SIFT_AUX_SKIP_MIN_ROWS {
        0
    } else {
        br.rem.min(br.d_comp.wrapping_mul(SIFT_AUX_SKIP_COMP_PERMILLE) / 1000)
    }
}
pub fn sift_aux_kll_k(br: &SiftAuxBudget, spec_k: u32) -> u32 {
    if br.level == 0 || br.nrows < SIFT_AUX_KLL_MIN_ROWS {
        0
    } else if br.nrows < SIFT_AUX_KLL_FULL_ROWS {
        spec_k.min(SIFT_AUX_KLL_SMALL_K)
    } else {
        spec_k
    }
}
pub fn sift_aux_bloom_ok(br: &SiftAuxBudget, ndv: u64) -> bool {
    br.nrows >= SIFT_AUX_SKIP_MIN_ROWS && ndv >= SIFT_AUX_BLOOM_MIN_NDV
}
pub fn sift_aux_trigram_ok(br: &SiftAuxBudget, is_text: bool, avg_len: u64, promoted_or_dict: bool) -> bool {
    br.nrows >= SIFT_AUX_SKIP_MIN_ROWS && is_text && avg_len >= SIFT_AUX_TRIGRAM_MIN_AVG && !promoted_or_dict
}
