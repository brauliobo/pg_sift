//! Safe star-join execution pipeline orchestration, bitmask selection, slot
//! layout, and dimension probing state machine moved out of `src/agg/pipe.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use sift_vec::{VEC_LEN, VEC_WORDS};

pub const PIPE_MAX_DIMS: usize = 16;
pub const PIPE_JOINED_DIM: usize = PIPE_MAX_DIMS;
pub const PIPE_SERIES_DIM: usize = PIPE_MAX_DIMS + 1;
pub const PIPE_RESID_JOIN: i32 = -1;

pub const JMODE_INNER_EQUI: i32 = 1;
pub const JMODE_LEFT_EQUI: i32 = 2;
pub const JMODE_SEMI_EQUI: i32 = 3;
pub const JMODE_ANTI_EQUI: i32 = 4;
pub const JMODE_RANGE_SMALL: i32 = 5;
pub const JMODE_RIGHT_EQUI: i32 = 6;
pub const JMODE_FULL_EQUI: i32 = 7;
pub const JMODE_RANGE_SEMI: i32 = 8;
pub const JMODE_RANGE_ANTI: i32 = 9;
pub const JMODE_RANGE_RIGHT: i32 = 10;
pub const JMODE_RIGHT_ANTI: i32 = 11;
pub const JMODE_RANGE_LEFT: i32 = 12;

pub const EMPTY_READS_NONE: i32 = 0;
pub const EMPTY_READS_FIRST: i32 = 1;
pub const EMPTY_READS_ALL: i32 = 2;
pub const EMPTY_READS_NULLS: i32 = 3;

pub const AGG_CLASS_F64: i32 = 3;
pub const AGG_CLASS_TEXT: i32 = 5;
pub const VEC_TYPE_I64: u32 = 2;
pub const VEC_TYPE_F64: u32 = 3;
pub const VEC_TYPE_STRVIEW: u32 = 7;
pub const VEC_TYPE_DATUM: u32 = 10;

#[inline]
pub fn mode_filters(mode: i32) -> bool {
    matches!(
        mode,
        JMODE_SEMI_EQUI | JMODE_ANTI_EQUI | JMODE_RANGE_SEMI | JMODE_RANGE_ANTI
    )
}

#[inline]
pub fn mode_anti(mode: i32) -> bool {
    matches!(mode, JMODE_ANTI_EQUI | JMODE_RANGE_ANTI)
}

#[inline]
pub fn mode_preserves_dim(mode: i32) -> bool {
    matches!(
        mode,
        JMODE_RIGHT_EQUI | JMODE_FULL_EQUI | JMODE_RANGE_RIGHT | JMODE_RIGHT_ANTI
    )
}

#[inline]
pub fn mode_only_marks(mode: i32) -> bool {
    mode == JMODE_RIGHT_ANTI
}

#[inline]
pub fn mode_keeps_fact(mode: i32) -> bool {
    matches!(mode, JMODE_LEFT_EQUI | JMODE_FULL_EQUI | JMODE_RANGE_LEFT)
}

#[inline]
pub fn probe_reads_empty(empty_reads: i32, nnull: u32) -> bool {
    empty_reads == EMPTY_READS_ALL || (empty_reads == EMPTY_READS_NULLS && nnull > 0)
}

#[inline]
pub fn pay_vec_type(is_native: bool, agg_class: i32) -> u32 {
    if !is_native {
        VEC_TYPE_DATUM
    } else if agg_class == AGG_CLASS_F64 {
        VEC_TYPE_F64
    } else if agg_class == AGG_CLASS_TEXT {
        VEC_TYPE_STRVIEW
    } else {
        VEC_TYPE_I64
    }
}

/// Computes `(n_active, all_active)` over the active bitmask for `n_raw` rows.
#[inline]
pub fn count_active(mask: &[u64], n_raw: u16) -> (u16, bool) {
    let words = (n_raw as usize).div_ceil(64);
    let mut n = 0u32;
    for &w in &mask[..words.min(mask.len())] {
        n += w.count_ones();
    }
    let active = n as u16;
    (active, active == n_raw)
}

/// Returns whether any bit in `bits & mask` is set for `n_raw` rows.
#[inline]
pub fn mask_any_active(bits: &[u64], mask: &[u64], n_raw: u16) -> bool {
    let words = (n_raw as usize).div_ceil(64);
    let limit = words.min(bits.len()).min(mask.len());
    for w in 0..limit {
        if (bits[w] & mask[w]) != 0 {
            return true;
        }
    }
    false
}

/// Keeps only the first passing pair per fact row (`semi_once`).
pub fn semi_once_filter(
    mask: &mut [u64],
    n_raw: u16,
    row_ids: &[i64],
    semi_seen: &mut [u64],
) -> (u16, bool) {
    let words = (n_raw as usize).div_ceil(64);
    let limit = words.min(mask.len());
    for (w, word) in mask.iter_mut().enumerate().take(limit) {
        let mut bits = *word;
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            let r = w * 64 + tz;
            if r < row_ids.len() {
                let row = row_ids[r] as u64;
                let sw = (row >> 6) as usize;
                let sbit = 1u64 << (row & 63);
                if sw < semi_seen.len() {
                    if (semi_seen[sw] & sbit) != 0 {
                        *word &= !(1u64 << tz);
                    }
                    semi_seen[sw] |= sbit;
                }
            }
            bits &= bits - 1;
        }
    }
    count_active(mask, n_raw)
}

/// Extracts matched dimension rows for pairs kept by `mask`.
pub fn mark_kept_extract(mask: &[u64], dim_row: &[u32], out_match: &mut [u32]) {
    let m = dim_row.len().min(out_match.len());
    for i in 0..m {
        let kept = ((mask[i >> 6] >> (i & 63)) & 1) != 0;
        out_match[i] = if kept { dim_row[i] } else { 0 };
    }
}

/// Collects active fact row indices whose `hit[r]` is 0 (`keep_unmatched`).
pub fn collect_unmatched_rows(active: &[u64], n: u32, hit: &[u8], out_idx: &mut Vec<u32>) {
    out_idx.clear();
    let lim = (n as usize).min(hit.len());
    for r in 0..lim {
        let on = ((active[r >> 6] >> (r & 63)) & 1) != 0;
        if on && hit[r] == 0 {
            out_idx.push(r as u32);
        }
    }
}

/// Updates `bs.mask` according to whether `hit[r] != 0` matches `want` (SEMI vs ANTI ON filter).
pub fn filter_by_hit(mask: &mut [u64], n_raw: u16, hit: &[u8], want: bool) -> (u16, bool) {
    let lim = (n_raw as usize).min(hit.len());
    for (r, &h) in hit.iter().enumerate().take(lim) {
        let w = r >> 6;
        let bit = 1u64 << (r & 63);
        if (mask[w] & bit) != 0 && (h != 0) != want {
            mask[w] &= !bit;
        }
    }
    count_active(mask, n_raw)
}

/// Gathers pre-probed dimension matches from level 0 using `root_idx`.
pub fn gather_pre_match_rows(
    mask: &[u64],
    n_raw: u16,
    root_idx: &[u16],
    pre_match: &[u32],
    out_match: &mut [u32],
) {
    let lim = (n_raw as usize).min(root_idx.len()).min(out_match.len());
    for i in 0..lim {
        let on = ((mask[i >> 6] >> (i & 63)) & 1) != 0;
        out_match[i] = if on {
            pre_match.get(root_idx[i] as usize).copied().unwrap_or(0)
        } else {
            0
        };
    }
}

/// Sets the low `m` bits of `mask` and clears the rest.
pub fn fill_active_mask(mask: &mut [u64], m: u32) {
    for w in mask.iter_mut() {
        *w = 0;
    }
    let lim = (m as usize).min(mask.len() * 64);
    for i in 0..lim {
        mask[i >> 6] |= 1u64 << (i & 63);
    }
}

/// Slot layout of a `SiftAggPipe` (`sift_agg_pipe_new`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipeSlotLayout {
    pub pay_slot: [i32; PIPE_SERIES_DIM + 1],
    pub nslots: i32,
    pub stop_dim: i32,
}

pub fn compute_slot_layout(
    nfact: i32,
    has_series: bool,
    dim_npay: &[i32],
    njoined: i32,
    has_ext: bool,
    elem_semi: bool,
    nmain: i32,
) -> PipeSlotLayout {
    let mut pay_slot = [0i32; PIPE_SERIES_DIM + 1];
    let mut at = nfact;
    pay_slot[PIPE_SERIES_DIM] = at;
    if has_series {
        at += 1;
    }
    let ndims = dim_npay.len().min(PIPE_MAX_DIMS);
    for (d, &npay) in dim_npay[..ndims].iter().enumerate() {
        pay_slot[d] = at;
        at += npay;
    }
    pay_slot[PIPE_JOINED_DIM] = at;
    let stop_dim = if has_ext && !elem_semi {
        nmain
    } else {
        ndims as i32
    };
    PipeSlotLayout {
        pay_slot,
        nslots: at + njoined,
        stop_dim,
    }
}

/// Computes `resid_below[0..stop_dim]` for join residual conditions (`resid_levels`).
pub fn compute_resid_below(
    stop_dim: usize,
    dim_modes: &[i32],
    cond_dim_levels: &[i32],
) -> [i32; PIPE_MAX_DIMS] {
    let mut below = [0i32; PIPE_MAX_DIMS];
    let nd = stop_dim.min(PIPE_MAX_DIMS).min(dim_modes.len());
    for &m in &dim_modes[..nd] {
        if mode_preserves_dim(m) {
            return below;
        }
    }
    for (d, slot) in below[..nd].iter_mut().enumerate() {
        let mut count = 0i32;
        for &cd in cond_dim_levels {
            if cd > d as i32 {
                break;
            }
            count += 1;
        }
        *slot = count;
    }
    below
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VecColRef {
    None,
    Arg(usize),
    Arg2(usize),
    Filter(usize),
    XCol(usize, usize),
}

pub fn lookup_vec_col(
    naggs: i32,
    fvec: i32,
    xvec_starts: &[i32],
    nxcols: &[i32],
    v: i32,
) -> VecColRef {
    if v < 0 {
        return VecColRef::None;
    }
    if v < naggs {
        return VecColRef::Arg(v as usize);
    }
    if v < 2 * naggs {
        return VecColRef::Arg2((v - naggs) as usize);
    }
    if v >= fvec {
        return VecColRef::Filter((v - fvec) as usize);
    }
    let n = (naggs as usize).min(xvec_starts.len()).min(nxcols.len());
    for j in 0..n {
        let start = xvec_starts[j];
        if v >= start && v < start + nxcols[j] {
            return VecColRef::XCol(j, (v - start) as usize);
        }
    }
    VecColRef::None
}

pub fn lookup_vec_fclause(
    naggs: i32,
    fvec: i32,
    xvec_starts: &[i32],
    nxcols: &[i32],
    fclauses: &[i32],
    v: i32,
) -> i32 {
    if v < 0 || v >= fvec {
        return 0;
    }
    if v < 2 * naggs && naggs > 0 {
        let idx = (v % naggs) as usize;
        return fclauses.get(idx).copied().unwrap_or(0);
    }
    let n = (naggs as usize)
        .min(xvec_starts.len())
        .min(nxcols.len())
        .min(fclauses.len());
    for j in 0..n {
        let start = xvec_starts[j];
        if v >= start && v < start + nxcols[j] {
            return fclauses[j];
        }
    }
    0
}

#[inline]
pub fn semi_pass_dim(nmain: i32, last_dim_mode: Option<i32>, cur_pass_dim: i32) -> i32 {
    if nmain > 0 && last_dim_mode.is_some_and(mode_preserves_dim) {
        nmain - 1
    } else {
        cur_pass_dim
    }
}

/// Snapshot of pipe-level control flags needed by `stage` / `run_pipe`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PipeMeta {
    pub stop_dim: usize,
    pub pass_dim: usize,
    pub nmain: usize,
    pub njoined: usize,
    pub row_jexpr: bool,
    pub pre_mask: u32,
    pub has_series: bool,
    pub has_semi_seen: bool,
    pub elem_semi: bool,
    pub has_gate_raise: bool,
    pub has_gate_reach: bool,
    pub has_gate_raise_jexpr: bool,
    pub gate_raise_groups: bool,
    pub gate_groups_col: i32,
    pub gate_has_filter_col: bool,
    pub gate_has_late_row: bool,
    pub gate_has_exists_err: bool,
    pub gate_exists_stage: i32,
    pub gate_first_join: u32,
    pub gate_first_col_join: i32,
    pub probe_empty: i32,
    pub held_mask: u32,
}

/// Per-dimension control flags for `stage(d)` and `probe_dim(d)`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DimMeta {
    pub has_dim: bool,
    pub has_found: bool,
    pub has_lazy: bool,
    pub has_matched: bool,
    pub unique_keys: bool,
    pub has_kexpr: bool,
    pub nrows: u32,
    pub nnull: u32,
    pub nparts: u32,
    pub mode: i32,
    pub nkeys: i32,
    pub resid_below: i32,
    pub gate_key_col: i32,
    pub gate_first_on: u32,
    pub gate_first_col_on: i32,
    pub dim_ptr: usize,
}

/// Abstract host for running the star-join execution pipeline in safe Rust.
/// Implemented both for PG main-thread execution (`SIFT_HOST_TRY`) and for
/// thread-safe cloned compute-thread execution (no `PG_TRY`, no `palloc`).
pub trait PipeHost {
    type Err;

    fn pipe_meta(&self) -> PipeMeta;
    fn dim_meta(&self, d: usize) -> DimMeta;
    fn batch_n_active(&self, b: usize) -> u16;
    fn batch_n_raw(&self, b: usize) -> u16;
    fn batch_is_lvl0(&self, b: usize) -> bool;

    fn init_lvl0_fact(&mut self, fact: usize, bs: usize) -> Result<usize, Self::Err>;
    fn series_begin(&mut self, b: usize) -> Result<usize, Self::Err>;
    fn series_next(&mut self, b: usize, cur: usize) -> Result<usize, Self::Err>;
    fn series_end(&mut self, cur: usize);

    fn resid_has(&self, slot: i32) -> bool;
    fn resid_filter_head(
        &mut self,
        slot: i32,
        limit: i32,
        b: usize,
        reach_copy_only: bool,
    ) -> Result<u16, Self::Err>;
    fn resid_filter(&mut self, slot: i32, b: usize) -> Result<u16, Self::Err>;

    fn gate_raise(&mut self, col: i32) -> Result<(), Self::Err>;
    fn gate_raise_jexpr(&mut self, b: usize) -> Result<(), Self::Err>;
    fn throw_late_row(&mut self) -> Result<(), Self::Err>;
    fn throw_exists_err(&mut self) -> Result<(), Self::Err>;

    fn semi_once(&mut self, b: usize) -> u16;
    fn check_filter_raises(&mut self, b: usize) -> Result<(), Self::Err>;
    fn reach_groups_eval_and_update(&mut self, b: usize, rowwise: bool) -> Result<(), Self::Err>;

    fn found_apply(&mut self, d: usize, b: usize) -> u16;
    fn null_payload(&mut self, d: usize, b: usize);

    /// Evaluates key expressions (if any), fills `SiftStarProbe`, and runs `restrict_part` if `nparts > 1`.
    /// Returns `(probe_token, active_count)`.
    fn probe_prepare(&mut self, d: usize, b: usize) -> Result<(usize, u16), Self::Err>;
    fn probe_release(&mut self, probe_tok: usize);

    /// Runs direct probe + apply + mark + count_active + payload gather for unique/filtering dim.
    /// `use_pre` uses `gather_pre_match` instead of `sift_star_probe`.
    /// Returns `true` if `stage(d + 1, b)` should proceed.
    fn probe_direct(&mut self, d: usize, b: usize, probe_tok: usize, use_pre: bool) -> bool;

    /// Multi-match / ON-condition expansion cursor lifecycle.
    fn expand_begin(&mut self, d: usize, probe_tok: usize) -> usize;
    fn expand_next(
        &mut self,
        d: usize,
        b: usize,
        probe_tok: usize,
        cur_tok: usize,
        mark_and_skip: bool,
        out_idx: &mut [u32; VEC_LEN],
    ) -> (u32, usize);
    fn expand_end(&mut self, cur_tok: usize);

    /// Accumulates `hit[idx[i]] |= (nb->own.mask bit i)` and marks matched dim rows if requested.
    fn expand_on_record_hits(
        &mut self,
        d: usize,
        nb: usize,
        m: u32,
        idx: &[u32],
        hit: &mut [u8],
        mark_matched: bool,
    );
    /// Applies SEMI/ANTI filter from `hit` to `b->bs` and returns new `n_active`.
    fn expand_on_filter_rows(&mut self, b: usize, n: u32, hit: &[u8], want: bool) -> u16;
    /// Builds pairs batch for unmatched fact rows of LEFT/FULL ON-condition join.
    fn expand_on_unmatched_batch(
        &mut self,
        d: usize,
        b: usize,
        probe_tok: usize,
        hit: &[u8],
    ) -> usize;

    fn unmatched_next(&mut self, d: usize, dim_ptr: usize, next_pos: &mut u32) -> usize;
    fn finish_free_resid(&mut self) -> Result<(), Self::Err>;
}

fn reach_raising<H: PipeHost>(
    h: &mut H,
    pm: &PipeMeta,
    slot: i32,
    first: u32,
    first_col: i32,
    b: usize,
) -> Result<(), H::Err> {
    if !pm.has_gate_raise || h.batch_n_active(b) == 0 || first == 0 {
        return Ok(());
    }
    let active = h.resid_filter_head(slot, (first as i32) - 1, b, true)?;
    if active > 0 {
        h.gate_raise(first_col)?;
    }
    Ok(())
}

fn pairs_pass<H: PipeHost>(h: &mut H, pm: &PipeMeta, b: usize) -> Result<bool, H::Err> {
    if h.resid_has(PIPE_RESID_JOIN) {
        reach_raising(
            h,
            pm,
            PIPE_RESID_JOIN,
            pm.gate_first_join,
            pm.gate_first_col_join,
            b,
        )?;
        let _ = h.resid_filter(PIPE_RESID_JOIN, b)?;
    }
    if pm.gate_has_late_row && h.batch_n_active(b) > 0 {
        h.throw_late_row()?;
    }
    if pm.has_semi_seen && h.batch_n_active(b) > 0 && (!pm.has_gate_raise || pm.has_gate_reach) {
        let _ = h.semi_once(b);
    }
    Ok(h.batch_n_active(b) > 0)
}

fn pairs_reach<H: PipeHost>(
    h: &mut H,
    pm: &PipeMeta,
    dm: &DimMeta,
    b: usize,
) -> Result<bool, H::Err> {
    if dm.resid_below == 0 {
        return Ok(true);
    }
    if (pm.gate_first_join as i32) <= dm.resid_below {
        reach_raising(
            h,
            pm,
            PIPE_RESID_JOIN,
            pm.gate_first_join,
            pm.gate_first_col_join,
            b,
        )?;
    }
    let active = h.resid_filter_head(PIPE_RESID_JOIN, dm.resid_below, b, false)?;
    Ok(active > 0)
}

fn reach_groups<H: PipeHost>(h: &mut H, pm: &PipeMeta, b: usize) -> Result<(), H::Err> {
    if pm.has_gate_raise_jexpr {
        h.gate_raise_jexpr(b)?;
    }
    if pm.gate_raise_groups {
        h.gate_raise(pm.gate_groups_col)?;
    }
    if pm.gate_has_filter_col {
        h.check_filter_raises(b)?;
    }
    if pm.has_gate_raise && !pm.has_gate_reach {
        return Ok(());
    }
    let rowwise = pm.row_jexpr && h.batch_n_active(b) > 1;
    h.reach_groups_eval_and_update(b, rowwise)
}

fn expand_plain<H: PipeHost>(
    h: &mut H,
    pm: &PipeMeta,
    d: usize,
    dm: &DimMeta,
    b: usize,
    probe_tok: usize,
) -> Result<(), H::Err> {
    let cur = h.expand_begin(d, probe_tok);
    let mut idx = [0u32; VEC_LEN];
    let mut res = Ok(());
    loop {
        let (m, nb) = h.expand_next(d, b, probe_tok, cur, true, &mut idx);
        if m == 0 {
            break;
        }
        if nb != 0
            && let Err(e) = stage(h, pm, d + 1, nb)
        {
            res = Err(e);
            break;
        }
    }
    h.expand_end(cur);
    let _ = dm;
    res
}

fn expand_on<H: PipeHost>(
    h: &mut H,
    pm: &PipeMeta,
    d: usize,
    dm: &DimMeta,
    b: usize,
    probe_tok: usize,
) -> Result<(), H::Err> {
    let filters = mode_filters(dm.mode);
    let only_marks = mode_only_marks(dm.mode);
    let n_raw = h.batch_n_raw(b) as usize;
    let mut hit = vec![0u8; n_raw];
    let mut idx = [0u32; VEC_LEN];
    let cur = h.expand_begin(d, probe_tok);
    let mut loop_res = Ok(());

    loop {
        let (m, nb) = h.expand_next(d, b, probe_tok, cur, false, &mut idx);
        if m == 0 {
            break;
        }
        if let Err(e) = reach_raising(h, pm, d as i32, dm.gate_first_on, dm.gate_first_col_on, nb) {
            loop_res = Err(e);
            break;
        }
        if let Err(e) = h.resid_filter(d as i32, nb) {
            loop_res = Err(e);
            break;
        }
        h.expand_on_record_hits(d, nb, m, &idx[..m as usize], &mut hit, dm.has_matched);
        if !filters
            && !only_marks
            && let Err(e) = stage(h, pm, d + 1, nb)
        {
            loop_res = Err(e);
            break;
        }
    }
    h.expand_end(cur);
    loop_res?;

    if filters {
        let want = dm.mode == JMODE_SEMI_EQUI;
        let active = h.expand_on_filter_rows(b, n_raw as u32, &hit, want);
        if active > 0 {
            h.null_payload(d, b);
            stage(h, pm, d + 1, b)?;
        }
        return Ok(());
    }
    if mode_keeps_fact(dm.mode) {
        let nb = h.expand_on_unmatched_batch(d, b, probe_tok, &hit);
        if nb != 0 {
            stage(h, pm, d + 1, nb)?;
        }
    }
    Ok(())
}

pub fn stage<H: PipeHost>(h: &mut H, pm: &PipeMeta, d: usize, b: usize) -> Result<(), H::Err> {
    if h.batch_n_active(b) == 0 {
        return Ok(());
    }
    if d == pm.pass_dim && !pairs_pass(h, pm, b)? {
        return Ok(());
    }
    if d == pm.stop_dim {
        return reach_groups(h, pm, b);
    }
    let dm = h.dim_meta(d);
    if (pm.has_gate_raise || dm.has_kexpr) && !pairs_reach(h, pm, &dm, b)? {
        return Ok(());
    }
    if pm.gate_has_late_row
        && d + 1 == pm.stop_dim
        && mode_preserves_dim(dm.mode)
        && (!dm.has_dim || dm.nrows > 0 || dm.nnull > 0 || dm.nparts > 1)
    {
        h.throw_late_row()?;
    }
    let exists_at = if pm.elem_semi {
        pm.nmain as i32
    } else {
        pm.gate_exists_stage
    };
    if pm.gate_has_exists_err && d as i32 == exists_at {
        h.throw_exists_err()?;
    }
    if !dm.has_found
        && dm.has_dim
        && !dm.has_lazy
        && dm.nrows == 0
        && dm.nparts == 1
        && !probe_reads_empty(pm.probe_empty, dm.nnull)
    {
        if mode_keeps_fact(dm.mode) || mode_anti(dm.mode) || dm.mode == JMODE_FULL_EQUI {
            h.null_payload(d, b);
            stage(h, pm, d + 1, b)?;
        }
        return Ok(());
    }
    if dm.gate_key_col > 0 {
        h.gate_raise(dm.gate_key_col - 1)?;
    }
    if dm.has_found {
        let _ = h.found_apply(d, b);
        return stage(h, pm, d + 1, b);
    }
    if dm.has_dim && dm.nkeys == 0 && !h.resid_has(d as i32) && mode_filters(dm.mode) {
        if (dm.nrows > 0) != mode_anti(dm.mode) {
            h.null_payload(d, b);
            stage(h, pm, d + 1, b)?;
        }
        return Ok(());
    }

    if ((pm.pre_mask >> d) & 1) != 0 {
        if h.probe_direct(d, b, 0, true) {
            stage(h, pm, d + 1, b)?;
        }
        return Ok(());
    }

    let (probe_tok, active) = h.probe_prepare(d, b)?;
    if active == 0 {
        h.probe_release(probe_tok);
        return Ok(());
    }
    let res = if h.resid_has(d as i32) {
        expand_on(h, pm, d, &dm, b, probe_tok)
    } else if !dm.unique_keys && !mode_filters(dm.mode) {
        expand_plain(h, pm, d, &dm, b, probe_tok)
    } else if h.probe_direct(d, b, probe_tok, false) {
        stage(h, pm, d + 1, b)
    } else {
        Ok(())
    };
    h.probe_release(probe_tok);
    res
}

/// Entrypoint for `sift_agg_pipe_run`.
pub fn run_pipe<H: PipeHost>(h: &mut H, fact: usize, bs: usize) -> Result<(), H::Err> {
    let pm = h.pipe_meta();
    let b = h.init_lvl0_fact(fact, bs)?;
    if pm.has_series {
        if h.batch_n_active(b) == 0 {
            return Ok(());
        }
        let cur = h.series_begin(b)?;
        let mut res = Ok(());
        loop {
            match h.series_next(b, cur) {
                Ok(nb) if nb != 0 => {
                    if let Err(e) = stage(h, &pm, 0, nb) {
                        res = Err(e);
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        h.series_end(cur);
        res
    } else {
        stage(h, &pm, 0, b)
    }
}

/// Entrypoint for `sift_agg_pipe_unmatched`.
pub fn run_unmatched<H: PipeHost>(h: &mut H, d: usize, dim_ptr: usize) -> Result<(), H::Err> {
    let pm = h.pipe_meta();
    let mut next_pos = 0u32;
    loop {
        let nb = h.unmatched_next(d, dim_ptr, &mut next_pos);
        if nb == 0 {
            break;
        }
        stage(h, &pm, d + 1, nb)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_pipe_finish`.
pub fn run_finish<H: PipeHost>(h: &mut H) -> Result<(), H::Err> {
    let pm = h.pipe_meta();
    for d in 0..pm.stop_dim {
        let dm = h.dim_meta(d);
        if dm.has_matched && ((pm.held_mask >> d) & 1) == 0 {
            run_unmatched(h, d, dm.dim_ptr)?;
        }
    }
    h.finish_free_resid()
}

pub const PIPE_VEC_WORDS: usize = VEC_WORDS;
