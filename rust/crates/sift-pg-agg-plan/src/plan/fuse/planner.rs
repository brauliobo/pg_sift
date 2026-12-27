//! Shared-pass cohort `fuse` eligibility & planning FFI (`sift-planner::fuse`).

use core::slice;

use sift_plan_ir::TimeWindow;
use sift_planner::{FuseArm, KeySpan, SIFT_FUSE_MAX_TIME_GAP_FRAC, arms_may_fuse, union_key_spans};

/// C-ABI descriptor for one candidate aggregate fuse arm.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsFuseArmDesc {
    pub arm_id: u32,
    pub index_oid: u32,
    pub is_table: bool,
    pub parallel: bool,
    pub ordered: bool,
    pub unnest: bool,
    pub param_exec: bool,
    pub cube_served: bool,
    pub dependency: bool,
    pub session_dep: bool,
    pub nparts: u32,
    pub parts_sig: u64,
    pub snap_id: u64,
    pub raise_mask: u64,
    pub route_sig: u64,
    pub jsonqual_sig: u64,
}

impl From<&SiftRsFuseArmDesc> for FuseArm {
    fn from(d: &SiftRsFuseArmDesc) -> Self {
        Self {
            arm_id: d.arm_id,
            index_oid: d.index_oid,
            is_table: d.is_table,
            nparts: d.nparts,
            parts_sig: d.parts_sig,
            snap_id: d.snap_id,
            parallel: d.parallel,
            ordered: d.ordered,
            unnest: d.unnest,
            param_exec: d.param_exec,
            cube_served: d.cube_served,
            dependency: d.dependency,
            session_dep: d.session_dep,
            raise_mask: d.raise_mask,
            route_sig: d.route_sig,
            jsonqual_sig: d.jsonqual_sig,
            key_spans: Vec::new(),
            time_windows: Vec::new(),
        }
    }
}

/// Unions two sorted lead-key span lists via `sift_planner::union_key_spans`,
/// enforcing the caller's `max_spans` capacity (`SIFT_FUSE_MAX_SPANS`).
///
/// # Safety
/// `a_lo`/`a_hi` must be valid for `na` items (or null when `na == 0`),
/// `b_lo`/`b_hi` for `nb` items (or null when `nb == 0`),
/// `out_lo`/`out_hi` for `max_spans` items, and `out_n` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fuse_union_keys(
    a_lo: *const i64,
    a_hi: *const i64,
    na: u32,
    b_lo: *const i64,
    b_hi: *const i64,
    nb: u32,
    max_spans: u32,
    out_lo: *mut i64,
    out_hi: *mut i64,
    out_n: *mut u32,
) -> bool {
    // SAFETY: caller provides valid writable `out_n`.
    let Some(out_n_ref) = (unsafe { out_n.as_mut() }) else {
        return false;
    };
    *out_n_ref = 0;
    if na == 0 || nb == 0 {
        return true;
    }
    if a_lo.is_null() || a_hi.is_null() || b_lo.is_null() || b_hi.is_null() {
        return false;
    }
    // SAFETY: caller guarantees input slices have `na` and `nb` readable entries.
    // SAFETY: caller guarantees `a_hi` has `na` readable entries.
    // SAFETY: caller guarantees `b_lo` has `nb` readable entries.
    // SAFETY: caller guarantees `b_hi` has `nb` readable entries.
    let (alo, ahi, blo, bhi) = unsafe {
        (
            slice::from_raw_parts(a_lo, na as usize),
            slice::from_raw_parts(a_hi, na as usize),
            slice::from_raw_parts(b_lo, nb as usize),
            slice::from_raw_parts(b_hi, nb as usize),
        )
    };

    let a_spans: Vec<KeySpan> = alo
        .iter()
        .zip(ahi.iter())
        .map(|(&lo, &hi)| KeySpan { lo, hi })
        .collect();
    let b_spans: Vec<KeySpan> = blo
        .iter()
        .zip(bhi.iter())
        .map(|(&lo, &hi)| KeySpan { lo, hi })
        .collect();

    let Some(merged) = union_key_spans(&a_spans, &b_spans) else {
        return false;
    };
    if merged.len() > max_spans as usize {
        return false;
    }
    if !merged.is_empty() {
        if out_lo.is_null() || out_hi.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `out_lo` and `out_hi` have capacity `max_spans >= merged.len()`.
        // SAFETY: caller guarantees `out_hi` has capacity `max_spans`.
        let (olo, ohi) = unsafe {
            (
                slice::from_raw_parts_mut(out_lo, max_spans as usize),
                slice::from_raw_parts_mut(out_hi, max_spans as usize),
            )
        };
        for (i, s) in merged.iter().enumerate() {
            olo[i] = s.lo;
            ohi[i] = s.hi;
        }
    }
    *out_n_ref = merged.len() as u32;
    true
}

/// Unions two per-slot time windows using `TimeWindow::union_within_gap` (`<= 25%` gap).
///
/// # Safety
/// All 9 pointer arrays must be valid for `ncols` entries.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fuse_union_time(
    a_use: *const bool,
    a_lo: *const i64,
    a_hi: *const i64,
    b_use: *const bool,
    b_lo: *const i64,
    b_hi: *const i64,
    ncols: u32,
    out_use: *mut bool,
    out_lo: *mut i64,
    out_hi: *mut i64,
) -> bool {
    if ncols == 0 {
        return true;
    }
    if a_use.is_null()
        || a_lo.is_null()
        || a_hi.is_null()
        || b_use.is_null()
        || b_lo.is_null()
        || b_hi.is_null()
        || out_use.is_null()
        || out_lo.is_null()
        || out_hi.is_null()
    {
        return false;
    }
    let n = ncols as usize;
    // SAFETY: caller guarantees all input/output slices have length `n`.
    // SAFETY: caller guarantees `a_lo` has length `n`.
    // SAFETY: caller guarantees `a_hi` has length `n`.
    // SAFETY: caller guarantees `b_use` has length `n`.
    let (au, alo, ahi, bu) = unsafe {
        (
            slice::from_raw_parts(a_use, n),
            slice::from_raw_parts(a_lo, n),
            slice::from_raw_parts(a_hi, n),
            slice::from_raw_parts(b_use, n),
        )
    };
    // SAFETY: caller guarantees `b_lo` has length `n`.
    // SAFETY: caller guarantees `b_hi` has length `n`.
    // SAFETY: caller guarantees `out_use` has length `n`.
    // SAFETY: caller guarantees `out_lo` has length `n`.
    let (blo, bhi, ou, olo) = unsafe {
        (
            slice::from_raw_parts(b_lo, n),
            slice::from_raw_parts(b_hi, n),
            slice::from_raw_parts_mut(out_use, n),
            slice::from_raw_parts_mut(out_lo, n),
        )
    };
    // SAFETY: caller guarantees `out_hi` has length `n`.
    let ohi = unsafe { slice::from_raw_parts_mut(out_hi, n) };

    for s in 0..n {
        ou[s] = false;
        olo[s] = 0;
        ohi[s] = 0;
        if !au[s] || !bu[s] {
            continue;
        }
        let wa = TimeWindow::closed(1, (s + 1) as i16, alo[s], ahi[s]);
        let wb = TimeWindow::closed(1, (s + 1) as i16, blo[s], bhi[s]);
        let Some(merged) = wa.union_within_gap(&wb, SIFT_FUSE_MAX_TIME_GAP_FRAC) else {
            return false;
        };
        ou[s] = true;
        olo[s] = merged.lo;
        ohi[s] = merged.hi;
    }
    true
}

/// Checks whether a fuse arm is excluded from cohort sharing (`FuseArm::is_excluded`).
pub fn sift_rs_fuse_arm_excluded(
    param_exec: bool,
    cube_served: bool,
    dependency: bool,
    session_dep: bool,
    cursor_exec: bool,
    raise_mask: u64,
) -> bool {
    let arm = FuseArm {
        arm_id: 0,
        index_oid: 0,
        is_table: false,
        nparts: 0,
        parts_sig: 0,
        snap_id: 0,
        parallel: false,
        ordered: false,
        unnest: false,
        param_exec,
        cube_served,
        dependency,
        session_dep,
        raise_mask,
        route_sig: 0,
        jsonqual_sig: 0,
        key_spans: Vec::new(),
        time_windows: Vec::new(),
    };
    arm.is_excluded(cursor_exec)
}

/// Checks whether `cand` is structurally & safety-wise eligible to join `lead`'s cohort.
///
/// # Safety
/// `lead` and `cand` must be valid pointers.
pub unsafe fn sift_rs_fuse_arms_may_fuse(
    lead: *const SiftRsFuseArmDesc,
    cand: *const SiftRsFuseArmDesc,
    cursor_exec: bool,
) -> bool {
    // SAFETY: caller provides valid pointers for `lead` and `cand`.
    let (Some(l), Some(c)) = (unsafe { lead.as_ref() }, unsafe { cand.as_ref() }) else {
        return false;
    };
    let lead_arm = FuseArm::from(l);
    let cand_arm = FuseArm::from(c);
    arms_may_fuse(&lead_arm, &cand_arm, cursor_exec)
}
