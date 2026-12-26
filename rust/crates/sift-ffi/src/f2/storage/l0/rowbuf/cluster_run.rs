//! Clustering orchestration and key range computation for `rowbuf_ffi`.

use super::cluster::*;
use super::*;
use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::f2d_storage_ffi::granule_core_ffi::{sift_rs_granule_ints, sift_rs_granule_tids_head};
use crate::r3_f2_gp_ffi::err_from_buf;
use crate::r3_f2_gp_ffi::granule_abi::tier_is_cold;
use core::ffi::c_int;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

fn try_morton_cluster(
    rb: &mut CRowBuf,
    spec: &CPartSpec,
    orig_kinds: *const c_int,
    g0: usize,
    e_avg: f64,
    best_lo: usize,
    best_hi: usize,
    cross_out: *mut bool,
) -> Result<c_int, SiftError> {
    let mut mcols = [0usize; SIFT_CLUSTER_MAX_COLS];
    let mncols = morton_cols(rb, spec, orig_kinds, &mut mcols);
    if mncols < 2 {
        return Ok(-1);
    }
    let mut scols = [0usize; SIFT_CLUSTER_MAX_COLS];
    let ndv_cap = if spec.nsort > 0 {
        (SIFT_CLUSTER_MAX_NDV as f64).min(e_avg / 2.0) as c_int
    } else {
        SIFT_CLUSTER_MAX_NDV
    };
    let sncols = low_cardinality_cols(rb, spec, ndv_cap, &mut scols);
    let mut eval_cols = Vec::with_capacity(mncols + sncols);
    for &c in &mcols[..mncols] {
        eval_cols.push(c);
    }
    for &c in &scols[..sncols] {
        if !eval_cols.contains(&c) {
            eval_cols.push(c);
        }
    }
    let max_rank = if mncols == 3 {
        SIFT_CLUSTER_MORTON3_MAX
    } else {
        u32::MAX
    };
    let (morton, ranks) = morton_positions(rb, &mcols[..mncols], max_rank);
    let n = rb.n as usize;
    for k in 0..mncols {
        if measure_pruning(
            rb,
            &mcols[k..k + 1],
            &ranks[k * n..(k + 1) * n],
            max_rank,
            None,
            g0,
        ) <= 0.15
        {
            return Ok(0);
        }
    }
    let mut mperm: Vec<c_int> = (0..rb.n).collect();
    {
        let mp = ClusterPlan {
            rb,
            spec,
            kind: ClusterKind::Morton,
            ncols: mncols,
            g0,
            cols: mcols,
            hilbert: &[],
            morton: &morton,
        };
        order_rows(&mp, &mut mperm, n);
    }
    let sample_n = (best_hi - best_lo).min(g0);
    let span_orig = measure_pruning(rb, &mcols[..mncols], &ranks, max_rank, None, g0);
    let span_morton = measure_pruning(rb, &mcols[..mncols], &ranks, max_rank, Some(&mperm), g0);
    let bytes_orig = measure_cols(rb, spec, &eval_cols, None, best_lo, sample_n)?;
    let bytes_morton = measure_cols(rb, spec, &eval_cols, Some(&mperm), best_lo, sample_n)?;
    let m_score = (span_orig - span_morton) * SIFT_CLUSTER_PRUNE_WEIGHT
        + ((bytes_orig as i64 - bytes_morton as i64) as f64) / (sample_n.max(1) as f64);
    let mut best_score = m_score;
    let mut win_morton = best_score >= SIFT_CLUSTER_MIN_SCORE;
    let mut sperm = Vec::new();
    let mut win_snake = false;
    if sncols > 0 {
        sperm = (0..rb.n).collect();
        {
            let sp = ClusterPlan {
                rb,
                spec,
                kind: ClusterKind::Snake,
                ncols: sncols,
                g0: 0,
                cols: scols,
                hilbert: &[],
                morton: &[],
            };
            order_rows(&sp, &mut sperm, n);
        }
        let span_snake = measure_pruning(rb, &mcols[..mncols], &ranks, max_rank, Some(&sperm), g0);
        let bytes_snake = measure_cols(rb, spec, &eval_cols, Some(&sperm), best_lo, sample_n)?;
        let s_score = (span_orig - span_snake) * SIFT_CLUSTER_PRUNE_WEIGHT
            + ((bytes_orig as i64 - bytes_snake as i64) as f64) / (sample_n.max(1) as f64);
        if s_score >= SIFT_CLUSTER_MIN_SCORE && s_score > best_score {
            best_score = s_score;
            let _ = best_score;
            win_snake = true;
            win_morton = false;
        }
    }
    let moved = if win_snake {
        perm_apply(rb, &sperm, g0, cross_out)
    } else if win_morton {
        perm_apply(rb, &mperm, g0, cross_out)
    } else {
        false
    };
    Ok(c_int::from(moved))
}

fn gate_note(gate: *mut CClusterGate, trial: bool, moved: bool) -> bool {
    if !gate.is_null() && trial {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*gate).probes += 1;
            (*gate).since = 0;
            (*gate).moved = moved;
        }
    }
    moved
}

fn cluster_internal(
    rb: &mut CRowBuf,
    spec: &CPartSpec,
    tier: c_int,
    gate: *mut CClusterGate,
    orig_kinds: *const c_int,
    allow_morton: bool,
    cross_out: *mut bool,
) -> Result<bool, SiftError> {
    if !cross_out.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *cross_out = false };
    }
    let trial = gate.is_null() || {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &*gate };
        g.probes < SIFT_CLUSTER_PROBES || g.since >= SIFT_CLUSTER_REPROBE
    };
    if !trial {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &mut *gate };
        g.since += 1;
        if !g.moved {
            return Ok(false);
        }
    }
    if !tier_is_cold(tier) || rb.n < SIFT_CLUSTER_MIN_ROWS || spec.ncols <= spec.nsort {
        return Ok(gate_note(gate, trial, false));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let g0 = (rb.n as usize).min(unsafe { sift_r3_rb_granule_rows() } as usize);
    let (groups, max_run, best_lo, best_hi) = group_stats(rb, spec);
    let e_avg = (rb.n as f64) / (groups as f64);
    if allow_morton && gate.is_null() && (rb.n as usize) > g0 && max_run > g0 {
        let mr = try_morton_cluster(rb, spec, orig_kinds, g0, e_avg, best_lo, best_hi, cross_out)?;
        if mr >= 0 {
            return Ok(mr > 0);
        }
    }
    if e_avg < SIFT_CLUSTER_MIN_RUN {
        return Ok(gate_note(gate, trial, false));
    }
    let mut cols = [0usize; SIFT_CLUSTER_MAX_COLS];
    let ndv_cap = if spec.nsort > 0 {
        (SIFT_CLUSTER_MAX_NDV as f64).min(e_avg / 2.0) as c_int
    } else {
        SIFT_CLUSTER_MAX_NDV
    };
    let mut ncols = low_cardinality_cols(rb, spec, ndv_cap, &mut cols);
    let mut kind = ClusterKind::Snake;
    let mut hilbert = Vec::new();
    if ncols == 0 && spec.nsort == 0 && curve_cols(rb, spec, &mut cols) {
        kind = ClusterKind::Hilbert;
        ncols = 2;
        hilbert = curve_positions(rb, &cols[..2]);
    }
    if ncols == 0 {
        return Ok(gate_note(gate, trial, false));
    }
    let mut perm: Vec<c_int> = (0..rb.n).collect();
    let mut moved = true;
    if trial {
        {
            let p = ClusterPlan {
                rb,
                spec,
                kind,
                ncols,
                g0: 0,
                cols,
                hilbert: &hilbert,
                morton: &[],
            };
            order_rows(&p, &mut perm, g0);
        }
        let b0 = measure_cols(rb, spec, &cols[..ncols], None, 0, g0)?;
        let b1 = measure_cols(rb, spec, &cols[..ncols], Some(&perm), 0, g0)?;
        moved = (b0 as i64) - (b1 as i64) >= (g0 as i64) / 2;
    }
    if moved && (!trial || g0 < rb.n as usize) {
        for (r, slot) in perm.iter_mut().enumerate() {
            *slot = r as c_int;
        }
        let p = ClusterPlan {
            rb,
            spec,
            kind,
            ncols,
            g0: 0,
            cols,
            hilbert: &hilbert,
            morton: &[],
        };
        order_rows(&p, &mut perm, rb.n as usize);
    }
    if moved {
        moved = perm_apply(rb, &perm, g0, cross_out);
    }
    Ok(gate_note(gate, trial, moved))
}

fn granule_key_range_impl(
    spec: &CPartSpec,
    v: &CGranuleView,
    out: &mut CGranuleKeyRange,
) -> Result<(), SiftError> {
    let nint = spec_int_keys(spec) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n = unsafe { (*v.hdr).nrows as usize };
    out.lo.fill(0xFF);
    out.plo.fill(0xFF);
    out.hi.fill(0);
    out.phi.fill(0);
    let mut tids = vec![0u64; n.max(1)];
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_rs_granule_tids_head(v, n as c_int, tids.as_mut_ptr(), &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut ints: [Vec<i64>; SIFT_KEY_ORDER_MAX] = Default::default();
    let mut nulls: [Vec<bool>; SIFT_KEY_ORDER_MAX] = Default::default();
    for k in 0..nint {
        let mut iv = vec![0i64; n.max(1)];
        let mut nv = vec![false; n.max(1)];
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { *spec.sort_cols.add(k) } as c_int;
        let st2 =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_ints(v, col, iv.as_mut_ptr(), nv.as_mut_ptr(), &mut eb) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        ints[k] = iv;
        nulls[k] = nv;
    }
    let mut cells = vec![CCell::default(); (spec.ncols as usize).max(1)];
    let mut key = [0u8; SIFT_BOUND_BYTES];
    let mut prefix = [0u8; SIFT_BOUND_BYTES];
    for r in 0..n {
        for k in 0..nint {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let col = unsafe { *spec.sort_cols.add(k) } as usize;
            cells[col] = CCell {
                isnull: nulls[k][r],
                i: ints[k][r],
                ..CCell::default()
            };
        }
        pack_row_key(spec, cells.as_ptr(), Some(tids[r]), key.as_mut_ptr())?;
        pack_row_key(spec, cells.as_ptr(), None, prefix.as_mut_ptr())?;
        if key < out.lo {
            out.lo = key;
        }
        if key > out.hi {
            out.hi = key;
        }
        if prefix < out.plo {
            out.plo = prefix;
        }
        if prefix > out.phi {
            out.phi = prefix;
        }
    }
    Ok(())
}

// ---- Throwing entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_cluster_ex(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    gate: *mut CClusterGate,
    orig_kinds: *const c_int,
    allow_morton: bool,
    cross_out: *mut bool,
    moved_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let moved = cluster_internal(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *rb },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*spec },
            tier,
            gate,
            orig_kinds,
            allow_morton,
            cross_out,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *moved_out = moved };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_granule_key_range(
    spec: *const CPartSpec,
    v: *const CGranuleView,
    out: *mut CGranuleKeyRange,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        granule_key_range_impl(unsafe { &*spec }, unsafe { &*v }, unsafe { &mut *out })
    })
}
