//! Extended live C-ABI FFI exports for `src/col/f2/agg/scope/{merge,run_member,run_time,run_ext,run_map_each,dim_ext,topn_fetch}.c`.

use core::ptr;
use core::slice;

use sift_f2_agg::scope::exec_ext::{
    DistWindowPartsC, ScopeSpanC, check_int_fk_range, dist_window_split, month_is_whole,
    select_dim_level, sort_dedup_i32, whole_month_range, window_has_month, window_to_span,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP};

use crate::f2_storage::cube::{
    SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupMC, SiftScopeShapeC,
};

/// Direct live C-ABI export of `sift_f2_scope_window_span` (`scope/run_member.c`).
///
/// # Safety
/// `w` must be a valid `SiftScopeMonthWindow` pointer.
pub unsafe extern "C" fn sift_f2_scope_window_span(w: *const ScopeMonthWindowC) -> ScopeSpanC {
    if w.is_null() {
        return ScopeSpanC::ALL;
    }
    // SAFETY: caller guarantees `w` is valid.
    window_to_span(unsafe { &*w })
}

/// Direct live C-ABI export of `sift_f2_scope_ext_bin_ok` (`scope/run_ext.c`).
///
/// # Safety
/// `cube` must be a valid `SiftScopeCubeAcc` pointer.
pub unsafe extern "C" fn sift_f2_scope_ext_bin_ok(
    cube: *const SiftScopeCubeAccC,
    attno: i32,
) -> bool {
    if cube.is_null() || attno < 0 {
        return false;
    }
    // SAFETY: caller guarantees `cube` is valid.
    let c = unsafe { &*cube };
    if !c.shape.dim_bins || (attno as u32) >= u32::from(c.shape.nmeas) || c.leaf.is_null() {
        return false;
    }
    let w_idx = (attno as u32 / 64) as usize;
    let bit = (attno as u32) & 63;
    if w_idx >= c.shape.bin_meas.w.len() || ((c.shape.bin_meas.w[w_idx] >> bit) & 1) == 0 {
        return false;
    }
    use sift_f2_cube::shape::SIFT_SLA_BINS;
    // SAFETY: `attno < shape.nmeas` and `c.leaf` holds `shape.nmeas` leaves.
    (unsafe { (*c.leaf.add(attno as usize)).zflags } & SIFT_SLA_BINS) != 0
}

/// Direct live C-ABI export of `sift_f2_scope_ext_bin_cnt` (`scope/run_ext.c`).
///
/// # Safety
/// `gm` must hold at least `attno + 1` entries; `bins` must be null or hold all bin entries.
pub unsafe extern "C" fn sift_f2_scope_ext_bin_cnt(
    shape: SiftScopeShapeC,
    bins: *const SiftScopeGroupBinsC,
    gm: *const SiftScopeGroupMC,
    attno: i32,
    cnt: u64,
    fclause: i32,
    allow_null: bool,
) -> u64 {
    if gm.is_null() || attno < 0 || fclause <= 0 {
        return 0;
    }
    let mask = (fclause - 1) as u32;
    // SAFETY: caller guarantees `gm[attno]` is valid.
    let nn = unsafe { (*gm.add(attno as usize)).nn };
    let mut bcnt = if allow_null && (mask & 32) != 0 {
        cnt.saturating_sub(nn)
    } else {
        0
    };
    if nn > 0 && !bins.is_null() {
        let slot = attno as u32;
        let w_idx = (slot / 64) as usize;
        let bit = slot & 63;
        let mut ord = 0usize;
        for w in shape.bin_meas.w.iter().take(w_idx) {
            ord += w.count_ones() as usize;
        }
        if w_idx < shape.bin_meas.w.len() && bit > 0 {
            ord += (shape.bin_meas.w[w_idx] & ((1u64 << bit) - 1)).count_ones() as usize;
        }
        // SAFETY: `bins` holds `shape.nbins()` entries and `ord < nbins`.
        let gb = unsafe { &*bins.add(ord) };
        for bi in 0..5 {
            if ((mask >> bi) & 1) != 0 {
                bcnt = bcnt.wrapping_add(gb.bin_n[bi]);
            }
        }
    }
    bcnt
}

/// Direct live C-ABI export of `sift_f2_scope_select_dim` (`scope/run_ext.c`).
///
/// # Safety
/// All non-null output pointers must satisfy their documented sizes.
pub unsafe extern "C" fn sift_f2_scope_select_dim(
    cube: *const SiftScopeCubeAccC,
    use_rollup: i32,
    dim_mask: u32,
    sd_out: *mut *const SiftScopeDimC,
    nk_out: *mut u32,
    rdims_out: *mut u8,
    dim_slot: *mut i32,
) -> bool {
    if cube.is_null() || sd_out.is_null() || nk_out.is_null() || dim_slot.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `dim_slot` has `SIFT_SCOPE_DIMS_CAP` entries.
    unsafe {
        slice::from_raw_parts_mut(dim_slot, SIFT_SCOPE_DIMS_CAP).fill(-1);
    }
    // SAFETY: caller guarantees `cube` is valid.
    let c = unsafe { &*cube };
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
    let Some(sel) = select_dim_level(
        use_rollup,
        dim_mask,
        c.shape.ndims,
        c.shape.nrollups,
        &r_nds,
        &r_dims,
        &r_ovf,
        &d_ovf,
    ) else {
        return false;
    };
    let sd_ptr: *const SiftScopeDimC = if sel.is_rollup {
        ptr::addr_of!(c.rollup[sel.idx])
    } else {
        ptr::addr_of!(c.dim[sel.idx])
    };
    // SAFETY: `sd_out`, `nk_out`, `dim_slot` are valid writable pointers.
    unsafe {
        *sd_out = sd_ptr;
        *nk_out = sel.nk;
        slice::from_raw_parts_mut(dim_slot, SIFT_SCOPE_DIMS_CAP).copy_from_slice(&sel.dim_slot);
    }
    if !rdims_out.is_null() {
        // SAFETY: `rdims_out` holds at least `sel.nk` bytes.
        unsafe {
            ptr::copy_nonoverlapping(sel.rdims.as_ptr(), rdims_out, sel.nk as usize);
        }
    }
    true
}

/// # Safety
/// `w` (optional) and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_dist_window_split(
    by_month: bool,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    out: *mut DistWindowPartsC,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: `w` is null or valid.
    let wr = unsafe { w.as_ref() };
    let Some(res) = dist_window_split(by_month, wr, grain, month) else {
        return false;
    };
    // SAFETY: `out` is writable.
    unsafe {
        *out = res;
    }
    true
}

/// # Safety
/// `w` must be a valid pointer.
pub unsafe extern "C" fn sift_rs_scope_whole_month_range(w: *const ScopeMonthWindowC) -> bool {
    if w.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `w` is valid.
    whole_month_range(unsafe { &*w })
}

/// # Safety
/// `w` must be a valid pointer.
pub unsafe extern "C" fn sift_rs_scope_month_is_whole(
    w: *const ScopeMonthWindowC,
    month: i32,
) -> bool {
    if w.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `w` is valid.
    month_is_whole(unsafe { &*w }, month)
}

/// # Safety
/// `w` must be a valid pointer.
pub unsafe extern "C" fn sift_rs_scope_window_has_month(
    w: *const ScopeMonthWindowC,
    mo: i32,
) -> bool {
    if w.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `w` is valid.
    window_has_month(unsafe { &*w }, mo)
}

/// # Safety
/// `vals` must point to `n` writable `i32`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_scope_sort_dedup_i32(vals: *mut i32, n: u32) -> u32 {
    if vals.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `vals` holds `n` writable `i32`s.
    sort_dedup_i32(unsafe { slice::from_raw_parts_mut(vals, n as usize) }) as u32
}

pub extern "C" fn sift_rs_scope_check_int_fk_range(v: i64, to_bytes: u8) -> bool {
    check_int_fk_range(v, to_bytes)
}
