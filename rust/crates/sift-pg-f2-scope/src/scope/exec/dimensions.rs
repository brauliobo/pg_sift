use crate::shared::{
    SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupMC, SiftScopeShapeC,
};
use core::{ptr, slice};
use sift_f2_agg::scope::exec_ext::{
    DistWindowPartsC, ScopeSpanC, SelectDimLevelArgs, check_int_fk_range, dist_window_split,
    select_dim_level, window_to_span,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP};
pub fn sift_f2_scope_window_span(w: &ScopeMonthWindowC) -> ScopeSpanC {
    window_to_span(w)
}
pub unsafe fn sift_f2_scope_ext_bin_ok(cube: *const SiftScopeCubeAccC, attno: i32) -> bool {
    unsafe {
        if cube.is_null() || attno < 0 {
            return false;
        }
        let c = &*cube;
        if !c.shape.dim_bins || (attno as u32) >= u32::from(c.shape.nmeas) || c.leaf.is_null() {
            return false;
        }
        let w_idx = (attno as u32 / 64) as usize;
        let bit = (attno as u32) & 63;
        if w_idx >= c.shape.bin_meas.w.len() || ((c.shape.bin_meas.w[w_idx] >> bit) & 1) == 0 {
            return false;
        }
        use sift_f2_cube::shape::SIFT_SLA_BINS;
        ((*c.leaf.add(attno as usize)).zflags & SIFT_SLA_BINS) != 0
    }
}
pub unsafe fn sift_f2_scope_ext_bin_cnt(
    shape: SiftScopeShapeC,
    bins: *const SiftScopeGroupBinsC,
    gm: *const SiftScopeGroupMC,
    attno: i32,
    cnt: u64,
    fclause: i32,
    allow_null: bool,
) -> u64 {
    unsafe {
        if gm.is_null() || attno < 0 || fclause <= 0 {
            return 0;
        }
        let mask = (fclause - 1) as u32;
        let nn = (*gm.add(attno as usize)).nn;
        let mut bcnt = if allow_null && (mask & 32) != 0 {
            cnt.saturating_sub(nn)
        } else {
            0
        };
        if nn > 0 && !bins.is_null() {
            let slot = attno as u32;
            let w_idx = (slot / 64) as usize;
            let (bit, mut ord) = (slot & 63, 0usize);
            for w in shape.bin_meas.w.iter().take(w_idx) {
                ord += w.count_ones() as usize;
            }
            if w_idx < shape.bin_meas.w.len() && bit > 0 {
                ord += (shape.bin_meas.w[w_idx] & ((1u64 << bit) - 1)).count_ones() as usize;
            }
            let gb = &*bins.add(ord);
            for bi in 0..5 {
                if ((mask >> bi) & 1) != 0 {
                    bcnt = bcnt.wrapping_add(gb.bin_n[bi]);
                }
            }
        }
        bcnt
    }
}
pub unsafe fn sift_f2_scope_select_dim(
    cube: *const SiftScopeCubeAccC,
    use_rollup: i32,
    dim_mask: u32,
    sd_out: *mut *const SiftScopeDimC,
    nk_out: &mut u32,
    rdims_out: *mut u8,
    dim_slot: *mut i32,
) -> bool {
    unsafe {
        if cube.is_null() || sd_out.is_null() || dim_slot.is_null() {
            return false;
        }
        slice::from_raw_parts_mut(dim_slot, SIFT_SCOPE_DIMS_CAP).fill(-1);
        let c = &*cube;
        let mut r_nds = [0u8; SIFT_SCOPE_ROLLUPS_CAP];
        let mut r_dims = [[0u8; SIFT_SCOPE_RDIMS_CAP]; SIFT_SCOPE_ROLLUPS_CAP];
        let mut r_ovf = [false; SIFT_SCOPE_ROLLUPS_CAP];
        for r in 0..usize::from(c.shape.nrollups).min(SIFT_SCOPE_ROLLUPS_CAP) {
            r_nds[r] = c.shape.rollup[r].nd;
            r_dims[r] = c.shape.rollup[r].dim;
            r_ovf[r] = c.rollup[r].overflow;
        }
        let mut d_ovf = [false; SIFT_SCOPE_DIMS_CAP];
        for (d, slot) in d_ovf
            .iter_mut()
            .enumerate()
            .take(usize::from(c.shape.ndims).min(SIFT_SCOPE_DIMS_CAP))
        {
            *slot = c.dim[d].overflow;
        }
        let Some(sel) = select_dim_level(SelectDimLevelArgs {
            use_rollup,
            dim_mask,
            ndims: c.shape.ndims,
            nrollups: c.shape.nrollups,
            rollup_nds: &r_nds,
            rollup_dims: &r_dims,
            rollup_overflow: &r_ovf,
            dim_overflow: &d_ovf,
        }) else {
            return false;
        };
        let sd_ptr: *const SiftScopeDimC = if sel.is_rollup {
            ptr::addr_of!(c.rollup[sel.idx])
        } else {
            ptr::addr_of!(c.dim[sel.idx])
        };
        *sd_out = sd_ptr;
        *nk_out = sel.nk;
        sift_pg_base::guard::opt_slice_mut(dim_slot, SIFT_SCOPE_DIMS_CAP)
            .copy_from_slice(&sel.dim_slot);
        if !rdims_out.is_null() {
            ptr::copy_nonoverlapping(sel.rdims.as_ptr(), rdims_out, sel.nk as usize);
        }
        true
    }
}
pub unsafe fn sift_rs_scope_dist_window_split(
    by_month: bool,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    out: *mut DistWindowPartsC,
) -> bool {
    unsafe {
        if out.is_null() {
            return false;
        }
        let wr = w.as_ref();
        let Some(res) = dist_window_split(by_month, wr, grain, month) else {
            return false;
        };
        *out = res;
        true
    }
}
pub fn sift_rs_scope_check_int_fk_range(v: i64, to_bytes: u8) -> bool {
    check_int_fk_range(v, to_bytes)
}
