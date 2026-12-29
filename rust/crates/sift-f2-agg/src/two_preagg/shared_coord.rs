//! Shared-scan cache tables and multi-arm cohort coverage coordination for
//! `src/col/f2/agg/two_preagg_shared.c` and `src/col/f2/agg/two_preagg_shared_run.c`
//! (`#![forbid(unsafe_code)]`).

use sift_f2_preagg::month_first_day;

/// Common granule-payload cache key across `TwoSharedScan` caches.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedGranKey {
    pub relid: u32,
    pub part_gen: u64,
    pub sec_tag: u16,
    pub cube: i32,
    pub slot: u32,
    pub spec_key: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedSelKey {
    pub gran: SharedGranKey,
    pub nn_meas: i32,
    pub is_list: bool,
    pub use_vq_cells: bool,
    pub partial: bool,
    pub nmonths: i32,
    pub mapped_notnull: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedCompKey {
    pub relid: u32,
    pub part_gen: u64,
    pub comp_cube: i32,
    pub slot: u32,
    pub filter_dim: i32,
    pub ndims: usize,
    pub dim_map: [i32; 16],
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedDimKey {
    pub gran: SharedGranKey,
    pub dim: i32,
    pub vec_type: u8,
    pub is_month: bool,
    pub month_unit: u8,
    pub month_shifted: bool,
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub shift_month: i32,
    pub shift_day: i32,
    pub shift_time: i64,
    pub ssel_ptr: usize,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedDistKey {
    pub relid: u32,
    pub part_gen: u64,
    pub cube: i32,
    pub slot: u32,
    pub spec_key: u64,
    pub dim: u8,
    pub bin: u8,
    pub cap: u32,
    pub ssel_ptr: usize,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SharedPartKey {
    pub relid: u32,
    pub derived_gen: u64,
    pub sec_tag: u16,
}

#[derive(Copy, Clone, Debug)]
pub struct SharedPartVal {
    pub part_ptr: usize,
    pub derived_ptr: usize,
    pub pp_ptr: usize,
}

/// Holds the caches of `TwoSharedScan`; the part cache is bounded by its caller's memory budget.
#[derive(Debug, Default)]
pub struct TwoSharedCacheState {
    pub payload: Vec<(SharedGranKey, usize)>,
    pub sel: Vec<(SharedSelKey, usize)>,
    pub comp: Vec<(SharedCompKey, usize)>,
    pub dim: Vec<(SharedDimKey, usize)>,
    pub dist: Vec<(SharedDistKey, usize)>,
    pub part: Vec<(SharedPartKey, SharedPartVal)>,
}

const MAX_PAYLOAD: usize = 16;
const MAX_SEL: usize = 16;
const MAX_COMP: usize = 16;
const MAX_DIM: usize = 32;
const MAX_DIST: usize = 32;

impl TwoSharedCacheState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn part_get(&self, key: SharedPartKey) -> Option<SharedPartVal> {
        self.part.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn part_put(&mut self, key: SharedPartKey, val: SharedPartVal) {
        self.part.push((key, val));
    }

    pub fn payload_get(&self, key: SharedGranKey) -> Option<usize> {
        self.payload
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
    }

    pub fn payload_has_room(&self) -> bool {
        self.payload.len() < MAX_PAYLOAD
    }

    pub fn payload_put(&mut self, key: SharedGranKey, idx_or_ptr: usize) {
        if self.payload.len() < MAX_PAYLOAD {
            self.payload.push((key, idx_or_ptr));
        }
    }

    pub fn sel_get(&self, key: SharedSelKey) -> Option<usize> {
        self.sel.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn sel_put(&mut self, key: SharedSelKey, ptr: usize) {
        if self.sel.len() < MAX_SEL {
            self.sel.push((key, ptr));
        }
    }

    pub fn comp_get(&self, key: &SharedCompKey) -> Option<usize> {
        self.comp
            .iter()
            .find(|(k, _)| {
                k.relid == key.relid
                    && k.part_gen == key.part_gen
                    && k.comp_cube == key.comp_cube
                    && k.slot == key.slot
                    && k.filter_dim == key.filter_dim
                    && k.ndims == key.ndims
                    && k.dim_map[..k.ndims] == key.dim_map[..key.ndims]
            })
            .map(|(_, v)| *v)
    }

    pub fn comp_put(&mut self, key: SharedCompKey, ptr: usize) {
        if self.comp.len() < MAX_COMP {
            self.comp.push((key, ptr));
        }
    }

    pub fn dim_get(&self, key: &SharedDimKey) -> Option<usize> {
        self.dim
            .iter()
            .find(|(k, _)| {
                k.gran == key.gran
                    && k.dim == key.dim
                    && k.vec_type == key.vec_type
                    && k.is_month == key.is_month
                    && k.ssel_ptr == key.ssel_ptr
                    && (!key.is_month
                        || (k.month_unit == key.month_unit
                            && k.month_shifted == key.month_shifted
                            && k.cal_stride == key.cal_stride
                            && k.cal_typid == key.cal_typid
                            && k.cal_date_source == key.cal_date_source
                            && k.shift_month == key.shift_month
                            && k.shift_day == key.shift_day
                            && k.shift_time == key.shift_time))
            })
            .map(|(_, v)| *v)
    }

    pub fn dim_put(&mut self, key: SharedDimKey, ptr: usize) {
        if self.dim.len() < MAX_DIM {
            self.dim.push((key, ptr));
        }
    }

    pub fn dist_get(&self, key: SharedDistKey) -> Option<usize> {
        self.dist.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn dist_put(&mut self, key: SharedDistKey, ptr: usize) {
        if self.dist.len() < MAX_DIST {
            self.dist.push((key, ptr));
        }
    }

    /// Drains the 5 per-granule caches in LIFO order, invoking `on_*` callbacks for unref.
    pub fn reset_granule_caches(
        &mut self,
        mut on_payload: impl FnMut(usize),
        mut on_sel: impl FnMut(usize),
        mut on_comp: impl FnMut(usize),
        mut on_dim: impl FnMut(usize),
        mut on_dist: impl FnMut(usize),
    ) {
        while let Some((_, v)) = self.payload.pop() {
            on_payload(v);
        }
        while let Some((_, v)) = self.sel.pop() {
            on_sel(v);
        }
        while let Some((_, v)) = self.comp.pop() {
            on_comp(v);
        }
        while let Some((_, v)) = self.dim.pop() {
            on_dim(v);
        }
        while let Some((_, v)) = self.dist.pop() {
            on_dist(v);
        }
    }

    /// Drains cached derived list handles in LIFO order on shared-scan teardown.
    pub fn drain_part_derived(&mut self, mut on_derived: impl FnMut(usize)) {
        while let Some((_, v)) = self.part.pop() {
            if v.derived_ptr != 0 {
                on_derived(v.derived_ptr);
            }
        }
    }
}

/// Matches `sift_two_cov_hash` in `src/agg/two/ffi.h`.
#[inline]
pub(crate) fn cov_hash(part_gen: u64, granule: u32) -> u32 {
    let mut x = part_gen ^ u64::from(granule).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    x as u32
}

/// Computes new hash-table capacity when growing `SiftTwoCoverage.ht`.
pub fn cov_ht_next_cap(nentries: usize) -> usize {
    (nentries.saturating_add(1).saturating_mul(4))
        .max(16)
        .next_power_of_two()
}

/// Rehashes `entries` (`(part_gen, granule)`) into a fresh zeroed `ht` slice (`1`-based indices).
pub fn cov_rehash(entries: &[(u64, u32)], ht: &mut [u32]) {
    ht.fill(0);
    if ht.is_empty() || !ht.len().is_power_of_two() {
        return;
    }
    let mask = ht.len() - 1;
    for (k, &(pg, g)) in entries.iter().enumerate() {
        let mut pos = (cov_hash(pg, g) as usize) & mask;
        while ht[pos] != 0 {
            pos = (pos + 1) & mask;
        }
        ht[pos] = (k + 1) as u32;
    }
}

/// Inserts one `1`-based entry index into `ht` for `(part_gen, granule)`.
pub fn cov_insert_one(ht: &mut [u32], part_gen: u64, granule: u32, entry_idx1: u32) {
    if ht.is_empty() || !ht.len().is_power_of_two() {
        return;
    }
    let mask = ht.len() - 1;
    let mut pos = (cov_hash(part_gen, granule) as usize) & mask;
    while ht[pos] != 0 {
        pos = (pos + 1) & mask;
    }
    ht[pos] = entry_idx1;
}

/// Converts a slice of `month_id`s into inclusive `[day_lo, day_hi]` PostgreSQL `DateADT` bounds.
pub fn months_to_day_bounds(months: &[i32], day_lo: &mut [i32], day_hi: &mut [i32]) {
    let n = months.len().min(day_lo.len()).min(day_hi.len());
    for i in 0..n {
        let m = months[i];
        day_lo[i] = month_first_day(m);
        day_hi[i] = month_first_day(m.wrapping_add(1)).wrapping_sub(1);
    }
}

/// Checks if two arms' partial month plans cover identical months (`month_plans_equal`).
pub fn month_plans_equal(
    a_partial: bool,
    a_date_leaf: i32,
    a_months: &[i32],
    b_partial: bool,
    b_date_leaf: i32,
    b_months: &[i32],
) -> bool {
    if a_partial != b_partial {
        return false;
    }
    if !a_partial {
        return true;
    }
    a_date_leaf == b_date_leaf && a_months == b_months
}

/// Propagates bailing across paired arms (`shared_bail_paired`).
pub fn bail_paired_arms(
    bailed: &mut [bool],
    active: &mut [bool],
    pair_ok: &[usize],
    pair_check: &[usize],
) {
    let n = bailed
        .len()
        .min(active.len())
        .min(pair_ok.len())
        .min(pair_check.len());
    for i in 0..n {
        if !bailed[i] || (pair_ok[i] == 0 && pair_check[i] == 0) {
            continue;
        }
        for j in 0..n {
            if j == i {
                continue;
            }
            if (pair_ok[i] != 0 && pair_check[j] == pair_ok[i])
                || (pair_check[i] != 0 && pair_ok[j] == pair_check[i])
            {
                bailed[j] = true;
                active[j] = false;
            }
        }
    }
}

/// Recomputes active arm count, mask, and first active index (`shared_recompute_active`).
pub fn recompute_active_arms(active: &[bool]) -> (i32, usize, u64) {
    let mut n_active = 0usize;
    let mut first_ok = -1i32;
    let mut ok_mask = 0u64;
    for (i, &act) in active.iter().enumerate() {
        if !act {
            continue;
        }
        n_active += 1;
        if i < 64 {
            ok_mask |= 1u64 << i;
        }
        if first_ok < 0 {
            first_ok = i as i32;
        }
    }
    (first_ok, n_active, ok_mask)
}

/// Action returned by `decide_whole_part_step` and `decide_granule_step`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SharedStepAction {
    /// Return `lead_ok`/`all_ok` without modifying coverage.
    ReturnNormal = 0,
    /// Record whole/partial coverage entry with `(ok_mask, first_ok)` and return `true`.
    RecordCovAndReturnTrue = 1,
    /// Record uncovered granule across all active arms and return `true`.
    MarkAllUncoveredReturnTrue = 2,
    /// Record partial-arm coverage (`whole_granule=true, mp=None`) and return `true`.
    RecordPartialArmCovReturnTrue = 3,
    /// Disable deferred streaming (or bail all if already partial/uncovered).
    DisableDeferred = 4,
    /// Bail entire cohort (`bailed_all = true`) and return `false`.
    BailAllReturnFalse = 5,
}

/// Inputs for `decide_granule_step` (`shared_try_granule` post-loop coordination).
#[derive(Copy, Clone, Debug)]
pub struct GranuleStepInput {
    pub deferred_stream: bool,
    pub has_cov: bool,
    pub cov_any_covered: bool,
    pub allow_bail_all: bool,
    pub any_partial: bool,
    pub any_data_rej: bool,
    pub same_cov: bool,
    pub n_active: usize,
    pub n_ok: usize,
    pub first_ok: i32,
    pub ok_mask: u64,
    pub lead_idx: i32,
    pub lead_ok: bool,
}

/// Outputs of `decide_granule_step`.
#[derive(Copy, Clone, Debug)]
pub struct GranuleStepOutput {
    pub action: SharedStepAction,
    pub new_lead_idx: i32,
    pub new_lead_ok: bool,
    pub first_ok: i32,
    pub ok_mask: u64,
}

/// Evaluates post-loop bail/coverage transitions for `shared_try_granule`.
pub fn decide_granule_step(
    inp: GranuleStepInput,
    active: &mut [bool],
    arm_bailed: &mut [bool],
    missed: &mut [bool],
    data_rejected: &[bool],
    pair_ok: &[usize],
    pair_check: &[usize],
) -> GranuleStepOutput {
    let narms = active.len();
    let mut n_active = inp.n_active;
    let mut n_ok = inp.n_ok;
    let mut first_ok = inp.first_ok;
    let mut ok_mask = inp.ok_mask;
    let mut lead_idx = inp.lead_idx;
    let mut lead_ok = inp.lead_ok;

    let can_partial_cov =
        inp.deferred_stream && inp.has_cov && !inp.any_partial && narms <= 32 && inp.any_data_rej;

    if !can_partial_cov
        && (inp.any_data_rej || (n_ok > 0 && n_ok < n_active))
        && inp.has_cov
        && inp.allow_bail_all
        && !inp.cov_any_covered
    {
        if n_ok == 0 {
            return GranuleStepOutput {
                action: SharedStepAction::BailAllReturnFalse,
                new_lead_idx: lead_idx,
                new_lead_ok: false,
                first_ok,
                ok_mask,
            };
        }
        for i in 0..narms {
            if !active[i] {
                continue;
            }
            let arm_ok = if i < 64 {
                ((ok_mask >> i) & 1) != 0
            } else if i as i32 == lead_idx {
                lead_ok
            } else {
                !missed[i]
            };
            if data_rejected.get(i).copied().unwrap_or(false) || !arm_ok {
                arm_bailed[i] = true;
                active[i] = false;
                missed[i] = false;
            }
        }
        bail_paired_arms(arm_bailed, active, pair_ok, pair_check);
        let (nf, na, nm) = recompute_active_arms(active);
        first_ok = nf;
        n_active = na;
        n_ok = na;
        ok_mask = nm;
        if first_ok < 0 {
            return GranuleStepOutput {
                action: SharedStepAction::BailAllReturnFalse,
                new_lead_idx: lead_idx,
                new_lead_ok: false,
                first_ok,
                ok_mask,
            };
        }
        if lead_idx >= 0 && (lead_idx as usize) < narms && arm_bailed[lead_idx as usize] {
            lead_idx = first_ok;
            lead_ok = true;
        }
    }

    let action = if inp.deferred_stream {
        if n_ok == 0 {
            SharedStepAction::MarkAllUncoveredReturnTrue
        } else if n_ok == n_active && inp.same_cov {
            SharedStepAction::RecordCovAndReturnTrue
        } else if !inp.any_partial && narms <= 32 {
            SharedStepAction::RecordPartialArmCovReturnTrue
        } else {
            SharedStepAction::DisableDeferred
        }
    } else {
        SharedStepAction::ReturnNormal
    };

    GranuleStepOutput {
        action,
        new_lead_idx: lead_idx,
        new_lead_ok: lead_ok,
        first_ok,
        ok_mask,
    }
}

#[derive(Debug)]
pub struct DecideWholePartStepArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub deferred_stream: bool,
    pub has_cov: bool,
    pub cov_any_covered: bool,
    pub allow_bail_all: bool,
    pub all_ok_in: bool,
    pub same_cov: bool,
    pub _any_partial: bool,
    pub any_data_rej: bool,
    pub first_ok_in: i32,
    pub ok_mask_in: u64,
    pub lead_idx_in: i32,
    pub active: &'a0 mut [bool],
    pub arm_bailed: &'a1 mut [bool],
    pub data_rejected: &'a2 [bool],
    pub arm_whole_done: &'a3 [bool],
    pub pair_ok: &'a4 [usize],
    pub pair_check: &'a5 [usize],
}
/// Evaluates post-loop bail/coverage transitions for `shared_try_whole_part`.
pub fn decide_whole_part_step(
    DecideWholePartStepArgs {
        deferred_stream,
        has_cov,
        cov_any_covered,
        allow_bail_all,
        all_ok_in,
        same_cov,
        _any_partial,
        any_data_rej,
        first_ok_in,
        ok_mask_in,
        lead_idx_in,
        active,
        arm_bailed,
        data_rejected,
        arm_whole_done,
        pair_ok,
        pair_check,
    }: DecideWholePartStepArgs<'_, '_, '_, '_, '_, '_>,
) -> GranuleStepOutput {
    let mut all_ok = all_ok_in;
    let mut first_ok = first_ok_in;
    let mut ok_mask = ok_mask_in;
    let mut lead_idx = lead_idx_in;

    let can_partial_cov =
        deferred_stream && has_cov && !_any_partial && active.len() <= 32 && any_data_rej;

    if !can_partial_cov
        && (any_data_rej || (first_ok >= 0 && !all_ok))
        && has_cov
        && allow_bail_all
        && !cov_any_covered
    {
        if first_ok < 0 {
            return GranuleStepOutput {
                action: SharedStepAction::BailAllReturnFalse,
                new_lead_idx: lead_idx,
                new_lead_ok: false,
                first_ok,
                ok_mask,
            };
        }
        all_ok = true;
        for i in 0..active.len() {
            if !active[i] {
                continue;
            }
            if data_rejected.get(i).copied().unwrap_or(false)
                || !arm_whole_done.get(i).copied().unwrap_or(false)
            {
                arm_bailed[i] = true;
                active[i] = false;
            }
        }
        bail_paired_arms(arm_bailed, active, pair_ok, pair_check);
        let (nf, _, nm) = recompute_active_arms(active);
        first_ok = nf;
        ok_mask = nm;
        if first_ok < 0 {
            return GranuleStepOutput {
                action: SharedStepAction::BailAllReturnFalse,
                new_lead_idx: lead_idx,
                new_lead_ok: false,
                first_ok,
                ok_mask,
            };
        }
        lead_idx = first_ok;
    }

    let action = if deferred_stream && first_ok >= 0 {
        if all_ok && same_cov {
            SharedStepAction::RecordCovAndReturnTrue
        } else {
            SharedStepAction::DisableDeferred
        }
    } else {
        SharedStepAction::ReturnNormal
    };

    GranuleStepOutput {
        action,
        new_lead_idx: lead_idx,
        new_lead_ok: all_ok,
        first_ok,
        ok_mask,
    }
}
