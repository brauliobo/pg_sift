//! Safe Rust state machines for `src/col/f2/par.c` (parallel scan span splitting & window
//! budgeting) and `src/col/f2/pin_win.c` (pin window zone tracking, head countdown, slab sizing).

pub const SIFT_PAR_PART_ALL_VISIBLE: u32 = 1 << 2;
pub const SIFT_PAR_PART_HAS_PEND_DEL: u32 = 1 << 3;

/// Computes the minimum parallel scan metadata window in bytes (`par.c:sift_f2_plan_window`).
#[inline]
pub const fn plan_window_bytes(
    partdir_max_level: usize,
    blcksz: usize,
    stream_fixed: usize,
) -> usize {
    (partdir_max_level + 4) * blcksz + stream_fixed
}

/// Computes `SIFT_PAR_PART_ALL_VISIBLE | SIFT_PAR_PART_HAS_PEND_DEL` flags for a part unit.
///
/// Clean granules in a settled, delete-free partition remain all-visible even when `has_col_delta`
/// is true; dirty granules (`!gm.is_null()`) carry `SIFT_BATCH_HAS_COL_DELTA` and stay heap-free
/// when the partition is settled (`sift_agg_vis_part_settled`), falling back to `SIFT_VET_COL_DELTA`
/// otherwise.
#[inline]
pub const fn par_part_flags(
    inserts_settled: bool,
    has_dv: bool,
    has_pend_del: bool,
    has_col_delta: bool,
) -> u32 {
    let mut flags = 0u32;
    if inserts_settled && !has_dv && !has_pend_del {
        flags |= SIFT_PAR_PART_ALL_VISIBLE;
    }
    if has_pend_del {
        flags |= SIFT_PAR_PART_HAS_PEND_DEL;
    }
    let _ = has_col_delta;
    flags
}

/// Zone range accumulator for `SiftPinWin` (`pin_win.c:note_zone`, `sift_pin_win_zone_range`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PinWinZoneState {
    pub zones_ok: bool,
    pub zmin: i64,
    pub zmax: i64,
}

impl Default for PinWinZoneState {
    fn default() -> Self {
        Self::new()
    }
}

impl PinWinZoneState {
    #[inline]
    pub const fn new() -> Self {
        Self {
            zones_ok: true,
            zmin: i64::MAX,
            zmax: i64::MIN,
        }
    }

    /// Incorporates one granule zone `(has_zone, min, max)`, returning `job_zone_ok`.
    #[inline]
    pub fn note_zone(&mut self, has_zone: bool, min: i64, max: i64) -> bool {
        if !has_zone {
            self.zones_ok = false;
            return false;
        }
        if min < self.zmin {
            self.zmin = min;
        }
        if max > self.zmax {
            self.zmax = max;
        }
        true
    }

    /// Returns `Some((zmin, zmax))` when all `njobs > 0` jobs had valid zones.
    #[inline]
    pub const fn range(&self, njobs: u32) -> Option<(i64, i64)> {
        if self.zones_ok && njobs > 0 {
            Some((self.zmin, self.zmax))
        } else {
            None
        }
    }
}

/// Computes next slab capacity doubling `cur_cap` until it covers `need` (`pin_win.c:slab_for`).
#[inline]
pub const fn pin_win_next_slab_cap(cur_cap: usize, need: usize) -> usize {
    if cur_cap >= need {
        cur_cap
    } else {
        let doubled = cur_cap.saturating_mul(2);
        if need > doubled { need } else { doubled }
    }
}
