#![forbid(unsafe_code)]

//! Pure Format 1 columnar build/spool/preagg/rollup algorithms moved out of
//! `src/col/f1/{build_par.c,colspool.c,pagg.c,rollup.c}`.

use crate::spool_driver::DICT_MEM_FACTOR;
use core::cmp::Ordering;

const PAR_NS_VALUE: f64 = 115.0;
const PAR_MS_PART: f64 = 25.0;
const PAR_B_FLOOR: f64 = 2.2;
const PAR_B_BYTES: f64 = 1.5;
const PAR_B_LOOKUP: f64 = 1.3;

const MERGE_ROW_BYTES: u64 = 16;
const DICT_CAP_MIN: usize = 4 << 10;
const DICT_CAP_MAX: usize = 256 << 10;

/// Weighted participant count choice for parallel Format 1 builds (`build_par.c:par_participants`).
#[must_use]
pub fn par_participants(rows: f64, cols: i32, point_dir: bool, maxp: i32) -> i32 {
    let serial = rows * f64::from(cols) * PAR_NS_VALUE / 1e6;
    let penalty = PAR_B_FLOOR + PAR_B_BYTES + if point_dir { PAR_B_LOOKUP } else { 0.0 };
    let log105 = 1.05_f64.log2();
    let mut best = 0.0_f64;
    let mut chosen = 1i32;
    for p in 2..=maxp {
        let pf = f64::from(p);
        let score = (serial / (serial / pf + PAR_MS_PART * pf)).log2() / log105
            - f64::from(p - 1) * penalty;
        if score > best {
            best = score;
            chosen = p;
        }
    }
    chosen
}

/// Computes maximum segments one parallel merge slice may write (`build_par.c:merge_slice_room`).
#[must_use]
pub fn merge_slice_room(seg_bytes: &[u64], writer_budget: u64, nslices: i32, max_segs: u64) -> i32 {
    let bytes: u64 = seg_bytes.iter().copied().sum();
    let writer = writer_budget.max(1);
    let slices = nslices.max(1) as u64;
    let est = 2u64.saturating_add((bytes / slices).saturating_mul(MERGE_ROW_BYTES) / writer);
    est.min(max_segs) as i32
}

/// Computes per-leaf dictionary byte cap for one chunk spool (`colspool.c:dict_cap_of`).
#[must_use]
pub fn spool_dict_cap(nstr: i32, spool_share: usize) -> usize {
    let denom = 4 * DICT_MEM_FACTOR * (nstr.max(1) as usize);
    (spool_share / denom).clamp(DICT_CAP_MIN, DICT_CAP_MAX)
}

/// Picks power-of-two chunk row count fitting in `spool_share - fixed - dict_mem`
/// (`colspool.c:sift_chunkplan_make`).
#[must_use]
pub fn spool_plan_chunk_rows(
    spool_share: usize,
    fixed: usize,
    dict_mem: usize,
    per_row: f64,
    min_rows: u32,
    max_rows: u32,
) -> (u32, bool) {
    let room = spool_share.saturating_sub(fixed.saturating_add(dict_mem));
    let mut chunk = max_rows;
    while chunk > min_rows && f64::from(chunk) * per_row > (room as f64) {
        chunk /= 2;
    }
    let fits = room > 0 && f64::from(chunk) * per_row <= (room as f64);
    (chunk, fits)
}

/// Returns true iff `heavy_bytes` beats `plain_bytes` by at least `gain_pct` percent.
#[inline]
#[must_use]
pub const fn spool_layer_gain_ok(plain_bytes: u64, heavy_bytes: u64, gain_pct: u64) -> bool {
    heavy_bytes.saturating_mul(100) <= plain_bytes.saturating_mul(100 - gain_pct)
}

/// Computes `total - exc` for a float sum only if cancellation loses at most 6 bits
/// (`pagg.c:float_net`).
#[must_use]
pub fn float_net(total: f64, exc: f64, left: u32) -> Option<f64> {
    if left == 0 {
        return Some(0.0);
    }
    if !total.is_finite() || !exc.is_finite() {
        return None;
    }
    let d = total - exc;
    if d == 0.0 || d.abs() * 64.0 < total.abs() {
        None
    } else {
        Some(d)
    }
}

/// Mutable view of one measure's per-group/per-tuple columns for exception subtraction.
#[derive(Debug)]
pub struct MeasColsMut<'a> {
    pub nn: &'a mut [u32],
    pub sum: Option<&'a mut [i128]>,
    pub sumf: Option<&'a mut [f64]>,
}

/// Read-only view of one exception measure's per-group/per-tuple columns.
#[derive(Debug)]
pub struct MeasColsRef<'a> {
    pub nn: &'a [u32],
    pub sum: Option<&'a [i128]>,
    pub sumf: Option<&'a [f64]>,
}

fn subtract_meas_row(
    hm: &mut MeasColsMut<'_>,
    hi: usize,
    xm: &MeasColsRef<'_>,
    xi: usize,
    bad: &mut bool,
) -> bool {
    if xm.nn[xi] > hm.nn[hi] {
        return false;
    }
    hm.nn[hi] -= xm.nn[xi];
    match (&mut hm.sum, &xm.sum) {
        (Some(hs), Some(xs)) => {
            hs[hi] = hs[hi].wrapping_sub(xs[xi]);
        }
        _ => match (&mut hm.sumf, &xm.sumf) {
            (Some(hf), Some(xf)) => {
                if let Some(net) = float_net(hf[hi], xf[xi], hm.nn[hi]) {
                    hf[hi] = net;
                } else {
                    *bad = true;
                }
            }
            _ => *bad = true,
        },
    }
    true
}

/// Mutable view of a preagg histogram for in-place subtraction.
#[derive(Debug)]
pub struct HistViewMut<'a, 'b> {
    pub keys: &'a [i64],
    pub has_null: bool,
    pub count: &'a mut [u32],
    pub meas_ids: &'a [i16],
    pub meas: &'a mut [MeasColsMut<'b>],
}

/// Borrowed view of an exception histogram for subtraction.
#[derive(Debug)]
pub struct HistView<'a, 'b> {
    pub keys: &'a [i64],
    pub has_null: bool,
    pub count: &'a [u32],
    pub meas_ids: &'a [i16],
    pub meas: &'a [MeasColsRef<'b>],
}

/// Subtracts exception histogram `x` from `h` in place (`pagg.c:hist_subtract`).
/// Returns `Some(bad_flags)` on success, or `None` if `x` has a group or measure absent from `h`.
pub fn hist_subtract_groups(
    h: &mut HistViewMut<'_, '_>,
    x: &HistView<'_, '_>,
) -> Option<Vec<bool>> {
    let mut bad = vec![true; h.meas_ids.len()];
    let mut slot = Vec::with_capacity(x.meas_ids.len());
    for &xm in x.meas_ids {
        let pos = h.meas_ids.iter().position(|&hm| hm == xm)?;
        slot.push(pos);
        bad[pos] = false;
    }
    let nk = h.count.len() - usize::from(h.has_null);
    let xk = x.count.len() - usize::from(x.has_null);
    let mut g = 0usize;
    for i in 0..x.count.len() {
        let at = if i < xk {
            while g < nk && h.keys[g] < x.keys[i] {
                g += 1;
            }
            if g >= nk || h.keys[g] != x.keys[i] {
                return None;
            }
            g
        } else if h.has_null {
            h.count.len() - 1
        } else {
            return None;
        };
        if x.count[i] > h.count[at] {
            return None;
        }
        h.count[at] -= x.count[i];
        for (m, &hm_idx) in slot.iter().enumerate() {
            if !bad[hm_idx]
                && !subtract_meas_row(&mut h.meas[hm_idx], at, &x.meas[m], i, &mut bad[hm_idx])
            {
                return None;
            }
        }
    }
    Some(bad)
}

/// Dimension columns of a rollup for tuple comparison (`pagg.c:tuple_cmp`).
#[derive(Debug)]
pub struct RollupDimRef<'a> {
    pub keys: &'a [i64],
    pub isnull: Option<&'a [u8]>,
}

fn compare_rollup_tuple(
    r_dims: &[RollupDimRef<'_>],
    t: usize,
    x_dims: &[RollupDimRef<'_>],
    i: usize,
) -> Ordering {
    for (rd, xd) in r_dims.iter().zip(x_dims) {
        let rn = rd.isnull.is_some_and(|n| n[t] != 0);
        let xn = xd.isnull.is_some_and(|n| n[i] != 0);
        if rn != xn {
            return if rn {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if !rn {
            let ord = rd.keys[t].cmp(&xd.keys[i]);
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
    Ordering::Equal
}

/// Mutable view of a preagg rollup for in-place tuple subtraction.
#[derive(Debug)]
pub struct RollupViewMut<'a, 'b> {
    pub dim_ids: &'a [i16],
    pub dims: &'a [RollupDimRef<'b>],
    pub count: &'a mut [u32],
    pub meas_ids: &'a [i16],
    pub meas: &'a mut [MeasColsMut<'b>],
}

/// Borrowed view of an exception rollup for tuple subtraction.
#[derive(Debug)]
pub struct RollupView<'a, 'b> {
    pub dim_ids: &'a [i16],
    pub dims: &'a [RollupDimRef<'b>],
    pub count: &'a [u32],
    pub meas_ids: &'a [i16],
    pub meas: &'a [MeasColsRef<'b>],
}

/// Subtracts exception rollup `x` from `r` in place (`pagg.c:rollup_subtract`).
/// Returns `Some(bad_flags)` on success, or `None` on dimension/tuple mismatch.
pub fn rollup_subtract_tuples(
    r: &mut RollupViewMut<'_, '_>,
    x: &RollupView<'_, '_>,
) -> Option<Vec<bool>> {
    if r.dim_ids != x.dim_ids {
        return None;
    }
    let mut bad = vec![false; r.meas_ids.len()];
    let mut slot: Vec<Option<usize>> = Vec::with_capacity(r.meas_ids.len());
    for (m, &rm) in r.meas_ids.iter().enumerate() {
        let pos = x.meas_ids.iter().position(|&xm| xm == rm);
        bad[m] = pos.is_none();
        slot.push(pos);
    }
    let ntuples = r.count.len();
    for (i, &xc) in x.count.iter().enumerate() {
        let mut lo = 0usize;
        let mut hi = ntuples;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if compare_rollup_tuple(r.dims, mid, x.dims, i) == Ordering::Less {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= ntuples
            || compare_rollup_tuple(r.dims, lo, x.dims, i) != Ordering::Equal
            || xc > r.count[lo]
        {
            return None;
        }
        r.count[lo] -= xc;
        for (m, &xm_opt) in slot.iter().enumerate() {
            if !bad[m]
                && let Some(xm_idx) = xm_opt
                && !subtract_meas_row(&mut r.meas[m], lo, &x.meas[xm_idx], i, &mut bad[m])
            {
                return None;
            }
        }
    }
    Some(bad)
}

/// Checks if `(index, seg_gen, hash)` is present in the remembered-done ring (`rollup.c:is_done`).
#[must_use]
pub fn rollup_is_done(done: &[(u32, u64, u32)], index: u32, seg_gen: u64, hash: u32) -> bool {
    done.iter()
        .any(|&(idx, g, h)| idx == index && g == seg_gen && h == hash)
}

/// Finds the first non-busy rollup request index matching `(db, index)` where `index == 0` is wildcard.
#[must_use]
pub fn rollup_find_pop(reqs: &[(u32, u32, bool)], db: u32, index: u32) -> Option<usize> {
    reqs.iter()
        .position(|&(r_db, r_idx, busy)| r_db == db && (index == 0 || r_idx == index) && !busy)
}

/// Finds the rollup request index matching `(db, index, seg_gen)` for `finish()`.
#[must_use]
pub fn rollup_find_finish(
    reqs: &[(u32, u32, u64)],
    db: u32,
    index: u32,
    seg_gen: u64,
) -> Option<usize> {
    reqs.iter()
        .position(|&(r_db, r_idx, r_gen)| r_db == db && r_idx == index && r_gen == seg_gen)
}
