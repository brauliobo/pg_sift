//! Pure-Rust driver state machine, plan-metadata decoder, and active-row cursor for
//! standalone parallel vectorized Sift Hash Join (`src/agg/join/join.c`).

/// `SiftJoinType` discriminants (`src/agg/join/grace.h`).
pub const JOIN_TYPE_INNER: u32 = 0;
pub const JOIN_TYPE_LEFT: u32 = 1;
pub const JOIN_TYPE_SEMI: u32 = 2;
pub const JOIN_TYPE_ANTI: u32 = 3;
pub const JOIN_TYPE_RIGHT: u32 = 4;
pub const JOIN_TYPE_FULL: u32 = 5;

/// Step actions returned by [`JoinExecDriver::step`].
pub const JDRV_DONE: i32 = 0;
pub const JDRV_START: i32 = 1;
pub const JDRV_TRY_PROBE_NEXT: i32 = 2;
pub const JDRV_PULL_OBATCH: i32 = 3;
pub const JDRV_PROBE_ROW: i32 = 4;
pub const JDRV_TRY_DRAIN_NEXT: i32 = 5;
pub const JDRV_FINISH_PROBE: i32 = 6;

/// Step events supplied to [`JoinExecDriver::step`].
pub const JEV_NONE: i32 = 0;
pub const JEV_STARTED: i32 = 1;
pub const JEV_PROBE_NEXT_MISS: i32 = 2;
pub const JEV_OBATCH_OK: i32 = 3;
pub const JEV_OBATCH_EOF: i32 = 4;
pub const JEV_PROBED_ROW: i32 = 5;
pub const JEV_DRAIN_EOF: i32 = 6;

/// Decoded header from `join_begin`'s serialized `ints` list (`src/agg/join/join.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JoinPlanHeader {
    pub join_type: u32,
    pub est_build_bytes: u64,
    pub nkeys: i32,
    pub nout: i32,
}

/// Decodes the serialized `ints` plan list from `join_begin` into header + key/output arrays.
/// Returns `Some(JoinPlanHeader)` on valid input, or `None` if malformed.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn decode_join_plan_ints(
    ints: &[i32],
    key_outer: &mut [i16],
    key_inner: &mut [i16],
    ktyp_outer: &mut [u32],
    ktyp_inner: &mut [u32],
    out_inner: &mut [bool],
    out_resno: &mut [i16],
) -> Option<JoinPlanHeader> {
    if ints.len() < 4 {
        return None;
    }
    let join_type = ints[0] as u32;
    let est_build_bytes = ((ints[2] as u32 as u64) << 32) | (ints[1] as u32 as u64);
    let nkeys = ints[3];
    if nkeys < 0 {
        return None;
    }
    let nk = nkeys as usize;
    let nout_at = 4usize.checked_add(nk.checked_mul(4)?)?;
    if nout_at >= ints.len()
        || key_outer.len() < nk
        || key_inner.len() < nk
        || ktyp_outer.len() < nk
        || ktyp_inner.len() < nk
    {
        return None;
    }
    for k in 0..nk {
        let base = 4 + k * 4;
        key_outer[k] = ints[base] as i16;
        key_inner[k] = ints[base + 1] as i16;
        ktyp_outer[k] = ints[base + 2] as u32;
        ktyp_inner[k] = ints[base + 3] as u32;
    }
    let nout = ints[nout_at];
    if nout < 0 {
        return None;
    }
    let no = nout as usize;
    let end = nout_at.checked_add(1)?.checked_add(no.checked_mul(2)?)?;
    if end > ints.len() || out_inner.len() < no || out_resno.len() < no {
        return None;
    }
    for i in 0..no {
        let base = nout_at + 1 + i * 2;
        out_inner[i] = ints[base] != 0;
        out_resno[i] = ints[base + 1] as i16;
    }
    Some(JoinPlanHeader {
        join_type,
        est_build_bytes,
        nkeys,
        nout,
    })
}

/// Computes the next buffer capacity for `load_side` (`src/agg/join/join.c`).
#[inline]
#[must_use]
pub const fn grow_side_buf_cap(cur_cap: usize, need_len: usize, max_alloc: usize) -> usize {
    if need_len <= cur_cap {
        return cur_cap;
    }
    let doubled = cur_cap.saturating_mul(2);
    let capped = if doubled < max_alloc {
        doubled
    } else {
        max_alloc
    };
    if need_len > capped { need_len } else { capped }
}

/// Returns the EXPLAIN label for `SiftJoinType`.
#[inline]
#[must_use]
pub const fn join_type_label(join_type: u32) -> &'static str {
    match join_type {
        JOIN_TYPE_LEFT => "Left",
        JOIN_TYPE_SEMI => "Semi",
        JOIN_TYPE_ANTI => "Anti",
        JOIN_TYPE_RIGHT => "Right",
        JOIN_TYPE_FULL => "Full",
        _ => "Inner",
    }
}

/// Finds the next active row index `>= start` in a selection bitmap, or `nrows` if none remain.
#[must_use]
pub fn next_active_row(all_active: bool, mask: &[u64], nrows: u16, start: u16) -> u16 {
    if start >= nrows {
        return nrows;
    }
    if all_active {
        return start;
    }
    let mut r = start as usize;
    let lim = nrows as usize;
    while r < lim {
        let w = r >> 6;
        let bit = r & 63;
        let word = mask.get(w).copied().unwrap_or(0) >> bit;
        if word != 0 {
            let hit = r + (word.trailing_zeros() as usize);
            return if hit < lim { hit as u16 } else { nrows };
        }
        r = (w + 1) << 6;
    }
    nrows
}

/// Non-reentrant state machine driving `join_raw_next_pair` in `src/agg/join/join.c`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JoinExecDriver {
    pub started: bool,
    pub probe_read: bool,
    pub probed: bool,
    pub probe_live: bool,
    pub have_obatch: bool,
    pub obatch_nrows: u16,
    pub obatch_pos: u16,
    pub need_probe_row: bool,
    pub cur_row: u16,
}

impl JoinExecDriver {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            started: false,
            probe_read: false,
            probed: false,
            probe_live: false,
            have_obatch: false,
            obatch_nrows: 0,
            obatch_pos: 0,
            need_probe_row: false,
            cur_row: 0,
        }
    }

    /// Resets the driver for `join_reset` / `ReScanCustomScan`.
    #[inline]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Advances the join driver given the result of the previous host action (`event`).
    ///
    /// Returns one of `JDRV_*`:
    /// - `JDRV_START`: run `join_start`, then call again with `JEV_STARTED`.
    /// - `JDRV_TRY_PROBE_NEXT`: call `sift_gjoin_probe_next`; if it yields a pair, return it
    ///   (`probe_live` is set to `true`), else call again with `JEV_PROBE_NEXT_MISS`.
    /// - `JDRV_PULL_OBATCH`: pull next outer batch; call again with `JEV_OBATCH_OK` (+ nrows) or `JEV_OBATCH_EOF`.
    /// - `JDRV_PROBE_ROW`: probe `self.cur_row` of outer batch, then call again with `JEV_PROBED_ROW`.
    /// - `JDRV_TRY_DRAIN_NEXT`: call `sift_gjoin_next`; if it yields a pair, return it
    ///   (`probe_live` is `false`), else call again with `JEV_DRAIN_EOF`.
    /// - `JDRV_FINISH_PROBE`: run `join_probe_done`, then done.
    /// - `JDRV_DONE`: EOF.
    pub fn step(&mut self, event: i32, obatch_nrows: u16, all_active: bool, mask: &[u64]) -> i32 {
        match event {
            JEV_STARTED => {
                self.started = true;
                self.need_probe_row = false;
            }
            JEV_PROBE_NEXT_MISS => {
                self.need_probe_row = true;
            }
            JEV_OBATCH_OK => {
                self.have_obatch = true;
                self.obatch_nrows = obatch_nrows;
                self.obatch_pos = 0;
                self.need_probe_row = true;
            }
            JEV_OBATCH_EOF => {
                self.have_obatch = false;
                self.probe_read = true;
                self.probe_live = false;
                self.need_probe_row = false;
            }
            JEV_PROBED_ROW => {
                self.probe_live = true;
                self.need_probe_row = false;
            }
            JEV_DRAIN_EOF => {
                self.probed = true;
                return JDRV_FINISH_PROBE;
            }
            _ => {}
        }

        if !self.started {
            return JDRV_START;
        }
        if !self.probe_read {
            if !self.need_probe_row {
                self.probe_live = true;
                return JDRV_TRY_PROBE_NEXT;
            }
            loop {
                if !self.have_obatch {
                    return JDRV_PULL_OBATCH;
                }
                let next_r = next_active_row(all_active, mask, self.obatch_nrows, self.obatch_pos);
                if next_r < self.obatch_nrows {
                    self.cur_row = next_r;
                    self.obatch_pos = next_r + 1;
                    return JDRV_PROBE_ROW;
                }
                self.have_obatch = false;
            }
        }
        if !self.probed {
            self.probe_live = false;
            return JDRV_TRY_DRAIN_NEXT;
        }
        JDRV_DONE
    }
}
