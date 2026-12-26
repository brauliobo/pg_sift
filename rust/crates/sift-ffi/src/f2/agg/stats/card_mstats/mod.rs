//! C-ABI FFI cutover for `src/col/f2/agg/card_mstats.c` (`col/f2/agg/card_mstats.h`):
//! - `sift_f2_card_fill_col_stats`
//! - `sift_f2_card_fold_mstats_joints`
//! - `sift_agg_preagg_granule_cells`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_f2e_pg_granule_cell_inputs;
pub(crate) mod card;
mod card_abi;
mod card_leaf;
pub use card::*;
pub use card_leaf::*;

use core::ffi::{c_int, c_void};
use core::slice;

use crate::agg_plan_ffi::cost::sift_card_ndv;
use crate::agg_plan_ffi::cost::sift_card_ndv_multi;
use crate::f2_storage::mstats::{
    SIFT_MCOL_IS_HASH, SIFT_MCOL_NDV_EXACT, SIFT_MSTATS_HIST_BINS, SIFT_MSTATS_MCV_MAX,
    SiftMStatsC, SiftMStatsHistSrc, SiftMStatsMcv, SiftMStatsNdv, sift_mstats_col_get,
    sift_mstats_col_hist, sift_mstats_col_mcvs, sift_mstats_col_ndv, sift_mstats_hist_src,
    sift_mstats_joint_get, sift_mstats_joint_ndv, sift_mstats_merge_hists,
    sift_mstats_ndv_estimate, sift_mstats_ndv_merge,
};
use crate::f2_storage::stats::{SiftColStatsC, sift_col_stats_get, sift_col_stats_nulls};
use sift_abi::SiftErrBuf;

pub const SIFT_CARD_MCV_MAX: usize = 16;
pub use crate::f2::agg::consts::SIFT_CARD_HIST_BUCKETS;
pub const SIFT_CARD_JOINT_MAX: usize = 8;
pub use crate::f2::agg::consts::SIFT_CARD_MAX_PREDS;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CSTAT_HAS_MSTATS;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_HIST;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_MCV;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_NDV;
use crate::f2::agg::consts::SIFT_CSTAT_HIST_REST;
const SIFT_MCV_IS_HASH: u32 = 1;

/// C-ABI mirror of `SiftCardMcv` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCardMcv {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftColCardStats` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColCardStats {
    pub col: u16,
    pub flags: u16,
    pub n_hist: u8,
    pub n_mcv: u8,
    pub pad: [u8; 2],
    pub total_rows: u64,
    pub null_rows: u64,
    pub key_present_rows: u64,
    pub unheld_rows: u64,
    pub ndv_est: f64,
    pub avg_comp_bytes_row: f64,
    pub avg_dec_bytes_row: f64,
    pub zone_overlap_ratio: f64,
    pub zone_monotonicity: f64,
    pub min_i64: i64,
    pub max_i64: i64,
    pub skip_cover: f64,
    pub skip_keys: f64,
    pub mean: f64,
    pub hist_bounds: [i64; SIFT_CARD_HIST_BUCKETS + 1],
    pub mcvs: [CSiftCardMcv; SIFT_CARD_MCV_MAX],
}

/// C-ABI mirror of `SiftCardJoint` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub pad: u32,
    pub ndv_est: f64,
}

/// C-ABI mirror of `F2CardMStatsSrc` (`src/col/f2/agg/card_mstats.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2CardMStatsSrc {
    pub cs: SiftColStatsC,
    pub has_cs: bool,
    pub ms: SiftMStatsC,
    pub has_ms: bool,
    pub weight: f64,
    pub part_rows: u64,
    pub phys: *const i16,
}

#[derive(Copy, Clone, Default)]
struct MvAcc {
    val: u64,
    count: f64,
}

#[inline]
unsafe fn src_col(s: &CF2CardMStatsSrc, leaf: i32) -> i32 {
    if s.phys.is_null() {
        leaf
    } else {
        // SAFETY: `leaf` is a valid column index into `s.phys`.
        i32::from(unsafe { *s.phys.add(leaf as usize) })
    }
}

#[inline]
unsafe fn col_to_leaf(s: &CF2CardMStatsSrc, ncols: i32, col: i32) -> i32 {
    if s.phys.is_null() {
        return if col >= 0 && col < ncols { col } else { -1 };
    }
    for leaf in 0..ncols.max(0) as usize {
        // SAFETY: `leaf < ncols` within `s.phys`.
        if i32::from(unsafe { *s.phys.add(leaf) }) == col {
            return leaf as i32;
        }
    }
    -1
}

fn sort_mv_desc(a: &mut [MvAcc]) {
    for i in 1..a.len() {
        let v = a[i];
        let mut j = i;
        while j > 0 && a[j - 1].count < v.count {
            a[j] = a[j - 1];
            j -= 1;
        }
        a[j] = v;
    }
}

#[inline]
fn f2_ndv_union(max_part: f64, sum_parts: f64, read_rows: f64, total_rows: f64) -> f64 {
    let scale = if read_rows > 0.0 {
        (total_rows / read_rows).max(1.0)
    } else {
        1.0
    };
    let mut est = max_part + 0.5 * (sum_parts - max_part) * scale;
    est = est.min(sum_parts * scale).min(total_rows);
    est.max(max_part.min(total_rows))
}

unsafe fn fold_mstats_col(
    cs: &mut CSiftColCardStats,
    srcs: &[CF2CardMStatsSrc],
    leaf: i32,
    read_rows: u64,
    total_rows: u64,
) -> bool {
    let mut merged_ndv = SiftMStatsNdv::zeroed();
    let mut has_ndv = false;
    let mut is_hash = false;
    let mut single_exact = false;
    let mut single_est_ndv = 0u32;
    let mut n_ms = 0usize;
    let mut rep_total = 0.0f64;
    let mut mvs = [MvAcc::default(); SIFT_CARD_MCV_MAX * 4];
    let mut n_mv = 0usize;

    let mut hs = [SiftMStatsHistSrc {
        fences: core::ptr::null(),
        nb: 0,
        rest: false,
        rows: 0.0,
        weight: 0.0,
        mcvs: core::ptr::null(),
        n_mcv: 0,
    }; 16];
    let mut hf_buf = [[0i64; SIFT_MSTATS_HIST_BINS + 1]; 16];
    let mut pm_buf = [[SiftMStatsMcv::default(); SIFT_MSTATS_MCV_MAX]; 17];
    let mut nh = 0usize;

    for s in srcs {
        // SAFETY: `leaf` is valid for `s.phys`.
        let col = unsafe { src_col(s, leaf) };
        if !s.has_ms || col < 0 || col >= i32::from(s.ms.hdr.ncols) {
            continue;
        }
        n_ms += 1;
        // SAFETY: `s.ms` is valid and `col < ncols`.
        let mc = unsafe { sift_mstats_col_get(&s.ms, col) };
        if n_ms == 1 && (mc.flags & SIFT_MCOL_NDV_EXACT) != 0 && mc.est_ndv > 0 {
            single_exact = true;
            single_est_ndv = mc.est_ndv;
        }
        rep_total += (s.part_rows as f64) * s.weight;
        if (mc.flags & SIFT_MCOL_IS_HASH) != 0 {
            is_hash = true;
        }
        let mut ndv = SiftMStatsNdv::zeroed();
        // SAFETY: `s.ms` and `ndv` are valid.
        if unsafe { sift_mstats_col_ndv(&s.ms, col, &mut ndv) } {
            // SAFETY: merges `ndv` into `merged_ndv`.
            unsafe { sift_mstats_ndv_merge(&mut merged_ndv, &ndv) };
            has_ndv = true;
        }
        let pm_ptr = pm_buf[nh].as_mut_ptr();
        // SAFETY: `pm_ptr` holds `SIFT_MSTATS_MCV_MAX` writable entries.
        let nm = unsafe { sift_mstats_col_mcvs(&s.ms, col, pm_ptr, SIFT_MSTATS_MCV_MAX as c_int) };
        let nm_usize = nm.clamp(0, SIFT_MSTATS_MCV_MAX as c_int) as usize;
        for item in &pm_buf[nh][..nm_usize] {
            let wcnt = (item.count as f64) * s.weight;
            let mut found = false;
            for acc in &mut mvs[..n_mv] {
                if acc.val == item.val_or_hash {
                    acc.count += wcnt;
                    found = true;
                    break;
                }
            }
            if !found && n_mv < mvs.len() {
                mvs[n_mv] = MvAcc {
                    val: item.val_or_hash,
                    count: wcnt,
                };
                n_mv += 1;
            }
        }
        if nh < hs.len() {
            // SAFETY: `hf_buf[nh]` holds `SIFT_MSTATS_HIST_BINS + 1` entries.
            let nb = unsafe { sift_mstats_col_hist(&s.ms, col, hf_buf[nh].as_mut_ptr()) };
            if nb > 0 && mc.nonnull_rows > 0 {
                // SAFETY: `hf_buf[nh]` and `pm_buf[nh]` live until `sift_mstats_merge_hists` finishes.
                hs[nh] = unsafe {
                    sift_mstats_hist_src(
                        &mc,
                        hf_buf[nh].as_ptr(),
                        nb,
                        pm_buf[nh].as_ptr(),
                        nm,
                        s.weight,
                    )
                };
                nh += 1;
            }
        }
    }

    if n_ms == 0 {
        return false;
    }

    cs.flags |= SIFT_CSTAT_HAS_MSTATS;
    if has_ndv {
        let mut est = if n_ms == 1 && single_exact {
            f64::from(single_est_ndv)
        } else {
            // SAFETY: `merged_ndv` is initialized.
            (unsafe { sift_mstats_ndv_estimate(&merged_ndv) }) as f64
        };
        if read_rows > 0 && total_rows > read_rows && est > 0.0 {
            let ratio = (total_rows as f64) / (read_rows as f64);
            est = (total_rows as f64).min(est * ratio.powf(0.25));
        }
        cs.flags |= SIFT_CSTAT_HAS_NDV;
        cs.ndv_est = est.max(1.0);
    }

    if n_mv > 0 && rep_total > 0.0 {
        let keep = n_mv.min(SIFT_CARD_MCV_MAX);
        sort_mv_desc(&mut mvs[..n_mv]);
        cs.n_mcv = 0;
        for item in &mvs[..keep] {
            let freq = (item.count / rep_total).min(1.0);
            if freq <= 0.0 {
                continue;
            }
            let idx = usize::from(cs.n_mcv);
            cs.mcvs[idx] = CSiftCardMcv {
                val_or_hash: item.val,
                freq: freq as f32,
                flags: if is_hash { SIFT_MCV_IS_HASH } else { 0 },
            };
            cs.n_mcv += 1;
        }
        if cs.n_mcv > 0 {
            cs.flags |= SIFT_CSTAT_HAS_MCV;
        }
    }

    let mut kept = [0u64; SIFT_CARD_MCV_MAX];
    for (slot, mcv) in kept
        .iter_mut()
        .zip(cs.mcvs.iter())
        .take(usize::from(cs.n_mcv))
    {
        *slot = mcv.val_or_hash;
    }
    let mut rest = false;
    if nh > 0 {
        // SAFETY: `hs[..nh]`, `kept`, `cs.hist_bounds`, and `rest` are valid.
        let ok = unsafe {
            sift_mstats_merge_hists(
                hs.as_ptr(),
                nh as c_int,
                kept.as_ptr(),
                c_int::from(cs.n_mcv),
                cs.hist_bounds.as_mut_ptr(),
                &mut rest,
            )
        };
        if ok {
            cs.n_hist = SIFT_CARD_HIST_BUCKETS as u8;
            cs.flags |= SIFT_CSTAT_HAS_HIST | if rest { SIFT_CSTAT_HIST_REST } else { 0 };
        }
    }
    true
}

/// Direct C-ABI export of `sift_f2_card_fill_col_stats` (`src/col/f2/agg/card_mstats.h`).
///
/// # Safety
/// `cs` must be valid; `srcs` must hold `nparts` valid entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_card_fill_col_stats(
    cs: *mut CSiftColCardStats,
    srcs: *const CF2CardMStatsSrc,
    nparts: c_int,
    leaf: c_int,
    read_rows: u64,
    represented_rows: u64,
    total_rows: u64,
) {
    // SAFETY: forwards caller-validated pointers to `card_fill_col_stats_impl`.
    unsafe {
        card_fill_col_stats_impl(
            cs,
            srcs,
            nparts,
            leaf,
            read_rows,
            represented_rows,
            total_rows,
        );
    }
}

/// Folds per-column NDV sketch, MCVs, equi-depth histogram, bytes, and nulls into `cs`
/// (`sift_f2_card_fill_col_stats`).
///
/// # Safety
/// `cs` must be valid; `srcs` must hold `nparts` valid entries.
pub(crate) unsafe fn card_fill_col_stats_impl(
    cs: *mut CSiftColCardStats,
    srcs: *const CF2CardMStatsSrc,
    nparts: c_int,
    leaf: c_int,
    read_rows: u64,
    represented_rows: u64,
    total_rows: u64,
) {
    if cs.is_null() {
        return;
    }
    // SAFETY: `cs` is valid.
    let csr = unsafe { &mut *cs };
    let src_slice = if nparts <= 0 || srcs.is_null() {
        &[][..]
    } else {
        // SAFETY: `srcs` holds `nparts` entries.
        unsafe { slice::from_raw_parts(srcs, nparts as usize) }
    };

    // SAFETY: `csr` and `src_slice` are valid.
    let used_ms = unsafe { fold_mstats_col(csr, src_slice, leaf, read_rows, total_rows) };

    let mut max_ndv = 0.0f64;
    let mut sum_ndv = 0.0f64;
    let mut bytes = 0.0f64;
    let mut nulls = 0.0f64;
    let mut all_cs = true;
    for s in src_slice {
        // SAFETY: `leaf` is valid for `s.phys`.
        let col = unsafe { src_col(s, leaf) };
        if !s.has_cs || col < 0 {
            all_cs = false;
            break;
        }
        // SAFETY: `s.cs` is valid.
        let st = unsafe { sift_col_stats_get(&s.cs, col) };
        let est = f64::from(st.est_ndv);
        if est > max_ndv {
            max_ndv = est;
        }
        sum_ndv += est;
        bytes += (st.total_bytes as f64) * s.weight;
        // SAFETY: `s.cs` is valid.
        let cn = unsafe { sift_col_stats_nulls(&s.cs, col) };
        nulls += (cn as f64) * s.weight;
    }
    if !all_cs {
        return;
    }
    if !used_ms || (csr.flags & SIFT_CSTAT_HAS_NDV) == 0 {
        csr.flags |= SIFT_CSTAT_HAS_NDV;
        csr.ndv_est = f2_ndv_union(max_ndv, sum_ndv, read_rows as f64, total_rows as f64);
    }
    csr.avg_comp_bytes_row = if represented_rows > 0 {
        bytes / (represented_rows as f64)
    } else {
        0.0
    };
    let scaled_nulls = nulls * (total_rows as f64) / (represented_rows.max(1) as f64);
    csr.null_rows = scaled_nulls.min(total_rows as f64) as u64;
}

/// Folds column-pair joint NDV sketches across `srcs[0..nparts]` (`sift_f2_card_fold_mstats_joints`).
///
/// # Safety
/// `srcs` must hold `nparts` entries; `out` must hold `SIFT_CARD_JOINT_MAX` writable entries.
pub(crate) unsafe fn card_fold_mstats_joints_impl(
    srcs: *const CF2CardMStatsSrc,
    nparts: c_int,
    ncols: c_int,
    read_rows: u64,
    total_rows: u64,
    out: *mut CSiftCardJoint,
) -> u32 {
    if out.is_null() {
        return 0;
    }
    let src_slice = if nparts <= 0 || srcs.is_null() {
        &[][..]
    } else {
        // SAFETY: `srcs` holds `nparts` entries.
        unsafe { slice::from_raw_parts(srcs, nparts as usize) }
    };
    // SAFETY: `out` holds `SIFT_CARD_JOINT_MAX` writable entries.
    let out_slice = unsafe { slice::from_raw_parts_mut(out, SIFT_CARD_JOINT_MAX) };

    let mut jndvs = [SiftMStatsNdv::zeroed(); SIFT_CARD_JOINT_MAX];
    let mut nj = 0usize;

    for s in src_slice {
        if !s.has_ms {
            continue;
        }
        for j in 0..s.ms.hdr.njoints {
            // SAFETY: `s.ms` is valid and `j < njoints`.
            let mj = unsafe { sift_mstats_joint_get(&s.ms, c_int::from(j)) };
            let mut sketch = SiftMStatsNdv::zeroed();
            // SAFETY: `s.phys` covers `ncols`.
            let mut la = unsafe { col_to_leaf(s, ncols, i32::from(mj.col_a)) };
            // SAFETY: `s.phys` covers `ncols`.
            let mut lb = unsafe { col_to_leaf(s, ncols, i32::from(mj.col_b)) };
            if la < 0 || lb < 0 || la == lb {
                continue;
            }
            // SAFETY: `s.ms` and `sketch` are valid.
            if !unsafe { sift_mstats_joint_ndv(&s.ms, c_int::from(j), &mut sketch) } {
                continue;
            }
            if la > lb {
                core::mem::swap(&mut la, &mut lb);
            }
            let mut slot: Option<usize> = None;
            for (i, item) in out_slice[..nj].iter().enumerate() {
                if item.col_a == la as u16 && item.col_b == lb as u16 {
                    slot = Some(i);
                    break;
                }
            }
            let idx = match slot {
                Some(i) => i,
                None => {
                    if nj >= SIFT_CARD_JOINT_MAX {
                        continue;
                    }
                    let i = nj;
                    nj += 1;
                    out_slice[i] = CSiftCardJoint {
                        col_a: la as u16,
                        col_b: lb as u16,
                        pad: 0,
                        ndv_est: 0.0,
                    };
                    i
                }
            };
            // SAFETY: merges `sketch` into `jndvs[idx]`.
            unsafe { sift_mstats_ndv_merge(&mut jndvs[idx], &sketch) };
        }
    }

    for i in 0..nj {
        // SAFETY: `jndvs[i]` is initialized.
        let mut est = (unsafe { sift_mstats_ndv_estimate(&jndvs[i]) }) as f64;
        if read_rows > 0 && total_rows > read_rows && est > 0.0 {
            est = (total_rows as f64)
                .min(est * ((total_rows as f64) / (read_rows as f64)).powf(0.25));
        }
        out_slice[i].ndv_est = est.max(1.0);
    }
    nj as u32
}

/// Estimates distinct cells per granule for preagg costing (`sift_agg_preagg_granule_cells`).
///
/// # Safety
/// `view`, `ix`, and `spec` may be null or valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_granule_cells(
    view: *const c_void,
    ix: *const c_void,
    spec: *const c_void,
    g_rows: f64,
) -> f64 {
    let mut total_live = 0u64;
    let mut spec_nkeys = 0i32;
    let mut leaves = [0u16; SIFT_CARD_MAX_PREDS];
    let mut ndvs = [0.0f64; SIFT_CARD_MAX_PREDS];
    let mut nk = 0i32;
    let mut joints: *const CSiftCardJoint = core::ptr::null();
    let mut njoints = 0u32;

    // SAFETY: PG_TRY-guarded C helper extracts spec key leaves and column NDVs.
    unsafe {
        sift_f2e_pg_granule_cell_inputs(
            view,
            ix,
            spec,
            &mut total_live,
            &mut spec_nkeys,
            leaves.as_mut_ptr(),
            ndvs.as_mut_ptr(),
            &mut nk,
            &mut joints,
            &mut njoints,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
    }

    if spec.is_null() || spec_nkeys == 0 {
        return 1.0;
    }
    if view.is_null() || ix.is_null() || total_live == 0 || nk == 0 {
        return 50.0f64.min(g_rows.max(1.0));
    }

    let mut d = [0.0f64; SIFT_CARD_MAX_PREDS];
    let nk_usize = (nk as usize).min(SIFT_CARD_MAX_PREDS);
    for i in 0..nk_usize {
        d[i] = sift_card_ndv(ndvs[i], total_live as f64, g_rows);
    }

    if nk_usize == 2 && !joints.is_null() && njoints > 0 {
        let lo = leaves[0].min(leaves[1]);
        let hi = leaves[0].max(leaves[1]);
        // SAFETY: `joints` holds `njoints` valid `CSiftCardJoint` entries.
        let jslice = unsafe { slice::from_raw_parts(joints, njoints as usize) };
        for jt in jslice {
            if jt.col_a == lo && jt.col_b == hi && jt.ndv_est > 0.0 {
                let est = sift_card_ndv(jt.ndv_est, total_live as f64, g_rows);
                return est.min(g_rows).max(1.0);
            }
        }
    }

    // SAFETY: `d` holds `nk_usize` valid `f64` values.
    let multi = unsafe { sift_card_ndv_multi(d.as_ptr(), nk_usize as c_int, g_rows, 0.0) };
    multi.min(g_rows).max(1.0)
}
