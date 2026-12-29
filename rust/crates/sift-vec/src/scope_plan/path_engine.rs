//! Safe-Rust costing, pricing, path selection, fallback, detach/reattach, and
//! path-building orchestration for `src/agg/scope/path.c`.

use crate::scope_plan::ScopeHost;

use crate::scope_plan::ST_CUSTOMPATH;
use crate::scope_plan::ST_GATHERPATH;
use crate::scope_plan::ScopeHostExt;

/// Cost model constants matching `sift-cost` and `src/agg/scope/path.c`.
pub(crate) const SCOPE_OPEN_OPS: f64 = 40_000.0;
pub(crate) const SCOPE_CACHED_OPEN_OPS: f64 = 7_000.0;
pub(crate) const SCOPE_OPEN_PART_OPS: f64 = 7_000.0;
pub(crate) const SCOPE_OPEN_F2_PART_OPS: f64 = 1_000.0;
pub(crate) const SCOPE_PAGE_OPS: f64 = 200.0;
pub(crate) const SCOPE_PART_META_PAGES: f64 = 1.0;
pub(crate) const SCOPE_DIST_DAY_MAX_CANDS: f64 = 512.0;
pub(crate) const SCOPE_DIST_DAY_PAGES_PER_ENT: f64 = 3.5;
pub(crate) const SCOPE_DIST_DAY_CPU_OPS_PER_ENT: f64 = 1_000.0;

pub(crate) const PA_PATH_INFO: u32 = 105;
pub(crate) const PA_COPY_PATH: u32 = 106;
pub(crate) const PA_UNPACK_IS_SCAN: u32 = 107;
pub(crate) const PA_DETACH_STATE: u32 = 108;
pub(crate) const PA_REATTACH_ONE: u32 = 109;

/// Inputs to [`scan_price_compute`] matching `sift_agg_scope_scan_price`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanPriceIn {
    pub has_index: bool,
    pub has_leaf: bool,
    pub cached: bool,
    pub by_key: bool,
    pub key_array_exec_param: bool,
    pub first: bool,
    pub kept: f64,
    pub parts: f64,
    pub parts_open_cost: f64,
    pub cold_share: f64,
    pub rel_rows: f64,
    pub base_open: f64,
    pub base_scan: f64,
    pub groups: f64,
    pub fold_cost: f64,
    pub key_array_len: u32,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub random_page_cost: f64,
}

/// Outputs of [`scan_price_compute`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanPriceOut {
    pub startup_cost: f64,
    pub total_cost: f64,
    pub unit_open: f64,
    pub scan: f64,
    pub out_cost: f64,
    pub unit_part_cost: f64,
}

/// Pure safe-Rust scan costing matching `sift_agg_scope_scan_price` bit-for-bit.
pub fn scan_price_compute(i: ScanPriceIn) -> ScanPriceOut {
    let opened = if !i.has_index {
        0.0
    } else if i.by_key {
        i.parts.max(1.0)
    } else {
        (i.parts * i.kept).max(1.0)
    };
    let part_cpu = SCOPE_OPEN_PART_OPS * i.cpu_operator_cost;
    let mut part_cost = if !i.has_index {
        0.0
    } else {
        i.parts_open_cost / opened + SCOPE_PART_META_PAGES * i.random_page_cost * i.cold_share
    };
    let base_open = if i.has_index {
        i.base_open
    } else {
        SCOPE_OPEN_OPS * i.cpu_operator_cost
    };
    let mut scan = i.base_scan + i.cpu_operator_cost * i.rel_rows - base_open;
    let mut open = if i.has_leaf {
        part_cpu
    } else if !i.has_index {
        base_open
    } else if i.cached {
        SCOPE_CACHED_OPEN_OPS * i.cpu_operator_cost
    } else {
        (SCOPE_OPEN_OPS - SCOPE_OPEN_PART_OPS) * i.cpu_operator_cost
    };
    if i.key_array_exec_param {
        open += SCOPE_OPEN_PART_OPS * i.cpu_operator_cost;
    }
    let out_cost = if i.first {
        i.cpu_tuple_cost * i.groups + i.fold_cost
    } else {
        0.0
    };
    let unit_open = open;
    let unit_part_cost = part_cost;
    if !i.has_index {
        scan *= i.kept;
    }
    if i.by_key {
        let kmult = (f64::from(i.key_array_len)).max(1.0);
        if i.cached {
            open += (kmult - 1.0) * SCOPE_OPEN_F2_PART_OPS * i.cpu_operator_cost;
        } else {
            open *= kmult;
        }
        part_cost *= kmult;
    }
    let startup_cost = open + opened * part_cost;
    let total_cost = startup_cost + if !i.has_index { scan } else { i.kept * scan } + out_cost;
    ScanPriceOut {
        startup_cost,
        total_cost,
        unit_open,
        scan,
        out_cost,
        unit_part_cost,
    }
}

/// Inputs to [`read_price_compute`] matching `sift_agg_scope_read_price`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadPriceIn {
    pub cold: f64,
    pub parts: f64,
    pub sum_pages: f64,
    pub fact_pages: f64,
    pub nkeys: f64,
    pub nperiods: i32,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub random_page_cost: f64,
    pub has_key_state: bool,
    pub published: bool,
    pub dirty_members: i32,
    pub dirty_lookup_pages: f64,
    pub member_ndv: f64,
    pub topk: bool,
    pub want_dist_days: bool,
    pub dist_day_members: f64,
    pub dist_day_periods: i32,
}

/// Pure safe-Rust summary read costing matching `sift_agg_scope_read_price`.
pub fn read_price_compute(i: ReadPriceIn) -> (f64, f64) {
    let page = i.random_page_cost * i.cold + SCOPE_PAGE_OPS * i.cpu_operator_cost * (1.0 - i.cold);
    let read_pages = i
        .sum_pages
        .min((i.nkeys / 32.0).ceil().max(2.0) * f64::from(i.nperiods.max(1)));
    let startup = i.parts * (i.cpu_tuple_cost + page);
    let mut total = startup + read_pages * page;
    if i.want_dist_days {
        // Partial-month COUNT(DISTINCT member) runs `range_fill_dsets`, probing
        // `entity_month` day-presence per candidate member (capped at 512).
        let cands = i.dist_day_members.clamp(1.0, SCOPE_DIST_DAY_MAX_CANDS);
        let periods = f64::from(if i.dist_day_periods > 0 {
            i.dist_day_periods
        } else {
            i.nperiods.max(1)
        });
        let probe_pages = (cands * SCOPE_DIST_DAY_PAGES_PER_ENT).min(i.sum_pages.max(1.0)) * periods;
        let probe_page_cost = page.max(i.random_page_cost * 0.25);
        let probe_cpu = cands * SCOPE_DIST_DAY_CPU_OPS_PER_ENT * i.cpu_operator_cost * periods;
        total += probe_pages * probe_page_cost + probe_cpu;
    }
    if i.has_key_state {
        if (!i.published && i.dirty_members == 0) || i.dirty_members < 0 {
            total += i.fact_pages.max(i.sum_pages).max(256.0) * i.random_page_cost;
        } else if i.dirty_members > 0 {
            let share = (f64::from(i.dirty_members) / i.member_ndv.max(1.0)).min(1.0);
            let repair_pages = (f64::from(i.dirty_members) * page)
                .max(share * i.fact_pages.max(i.sum_pages) * i.random_page_cost)
                + i.dirty_lookup_pages * i.random_page_cost;
            total += repair_pages * if i.topk { 2.0 } else { 1.0 };
        }
    }
    (startup, total)
}

/// Pure `limit_cost` matching `src/agg/scope/path.c`.
pub fn limit_cost(startup: f64, total: f64, rows: f64, limit: f64) -> f64 {
    if limit < 0.0 {
        total
    } else {
        startup + (total - startup) * (limit / rows.max(1.0)).min(1.0)
    }
}

#[derive(Debug)]
pub struct OutPriceDeltaArgs {
    pub rows: f64,
    pub cpu_tuple_cost: f64,
    pub dim_cost_sum: f64,
    pub lookup_cost: f64,
    pub key_path_cost: f64,
    pub member_cover_cost: f64,
    pub has_cover_probe: bool,
    pub has_cover_scope_ix: bool,
    pub probe_members: f64,
    pub seq_page_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
}
/// Computes `sift_agg_scope_out_price` cost delta `(d_startup, d_total)`.
pub fn out_price_delta(
    OutPriceDeltaArgs {
        rows,
        cpu_tuple_cost,
        dim_cost_sum,
        lookup_cost,
        key_path_cost,
        member_cover_cost,
        has_cover_probe,
        has_cover_scope_ix,
        probe_members,
        seq_page_cost,
        cpu_index_tuple_cost,
        cpu_operator_cost,
    }: OutPriceDeltaArgs,
) -> (f64, f64) {
    let mut extra = dim_cost_sum + lookup_cost + key_path_cost + member_cover_cost;
    if has_cover_probe {
        if has_cover_scope_ix {
            // Registered covering scope uses an O(1) via-key btree probe or cached sorted-subset
            // merge over pair_ckpt_v2 rather than per-member page reads.
            extra += 4.0 * seq_page_cost + probe_members * cpu_operator_cost;
        } else {
            extra += probe_members
                * (0.5 * seq_page_cost + 3.0 * (cpu_index_tuple_cost + cpu_operator_cost));
        }
    }
    (extra, cpu_tuple_cost * rows + extra)
}

/// Computes `sift_agg_scope_candidate_cost` total.
pub fn candidate_cost_total(read_total: f64, pages: f64, has_key_rows: bool, key_rows: u64) -> f64 {
    let mut tie = pages * 1e-6;
    if has_key_rows {
        tie += (key_rows as f64).ln_1p();
    }
    read_total + tie
}

/// Computes `sift_agg_scope_take_child` via [`ScopeHost`].
pub fn run_take_child<H: ScopeHost>(h: &H, out_rel: u64, limit: f64) -> Result<u64, H::Error> {
    let plist = h.ext0(PA_PATH_INFO, out_rel, 0, 0)?[0];
    let n = h.slist_len(plist)?;
    let mut best = 0u64;
    let mut best_c = 0.0f64;
    for i in 0..n {
        let p = h.slist_nth(plist, i)?;
        let info = h.ext0(PA_PATH_INFO, p, 0, 1)?;
        let is_scope_cp = (info[0] & 1) != 0;
        if is_scope_cp {
            continue;
        }
        let startup = f64::from_bits(info[1]);
        let total = f64::from_bits(info[2]);
        let rows = f64::from_bits(info[3]);
        let c = limit_cost(startup, total, rows, limit);
        if best == 0 || c < best_c {
            best = p;
            best_c = c;
        }
    }
    if best != 0 {
        let _ = h.ext0(PA_PATH_INFO, out_rel, best, 2)?;
    }
    Ok(best)
}

/// Matches `scope_sift_fallback` in `src/agg/scope/path.c`.
pub(crate) fn run_scope_sift_fallback<H: ScopeHost>(
    h: &H,
    out_rel: u64,
    scope_cp: u64,
    max_cost: f64,
) -> Result<u64, H::Error> {
    let plist = h.ext0(PA_PATH_INFO, out_rel, 0, 0)?[0];
    let n = h.slist_len(plist)?;
    let mut best = 0u64;
    let mut best_cost = 0.0f64;
    for i in 0..n {
        let cand = h.slist_nth(plist, i)?;
        let tag = h.stag(cand)?;
        if tag != ST_CUSTOMPATH && tag != ST_GATHERPATH {
            continue;
        }
        let info = h.ext0(PA_PATH_INFO, cand, out_rel, 3)?;
        let flags = info[0];
        let total = f64::from_bits(info[1]);
        // bit 0: param_info == NULL, bit 1: target matches, bit 2: not scope_path_methods, bit 3: has_custom_path
        if (flags & 0xF) != 0xF || total >= max_cost {
            continue;
        }
        let pk_ok = h.ext0(PA_PATH_INFO, scope_cp, cand, 4)?[0] != 0;
        if !pk_ok {
            continue;
        }
        if best == 0 || total < best_cost {
            best = cand;
            best_cost = total;
        }
    }
    if best == 0 {
        return Ok(0);
    }
    Ok(h.ext0(PA_COPY_PATH, best, 0, 0)?[0])
}

/// Matches `sift_agg_scope_out_has_summary_path`.
pub fn run_out_has_summary_path<H: ScopeHost>(h: &H, out_rel: u64) -> Result<bool, H::Error> {
    if out_rel == 0 {
        return Ok(false);
    }
    let st = h.ext0(PA_DETACH_STATE, out_rel, 0, 0)?;
    if st[0] != 0 {
        return Ok(true);
    }
    let normal = f64::from_bits(st[1]);
    let plist = h.ext0(PA_PATH_INFO, out_rel, 0, 0)?[0];
    let n = h.slist_len(plist)?;
    for i in 0..n {
        let path = h.slist_nth(plist, i)?;
        let info = h.ext0(PA_PATH_INFO, path, 0, 1)?;
        let is_scope_cp = (info[0] & 1) != 0;
        let total = f64::from_bits(info[2]);
        if !is_scope_cp || (normal >= 0.0 && total >= normal) {
            continue;
        }
        let is_scan = h.ext0(PA_UNPACK_IS_SCAN, path, 0, 0)?[0];
        if is_scan == 1 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Matches `sift_agg_scope_detach_summary_paths`.
pub fn run_detach_summary_paths<H: ScopeHost>(h: &H, out_rel: u64) -> Result<(u64, u64), H::Error> {
    let st = h.ext0(PA_DETACH_STATE, out_rel, 0, 1)?;
    let prev_skip = st[0];
    let normal = f64::from_bits(st[1]);
    let plist = h.ext0(PA_PATH_INFO, out_rel, 0, 0)?[0];
    let n = h.slist_len(plist)?;
    let mut to_detach = Vec::new();
    let mut skip_preagg = false;
    for i in 0..n {
        let path = h.slist_nth(plist, i)?;
        let info = h.ext0(PA_PATH_INFO, path, 0, 1)?;
        if (info[0] & 1) == 0 {
            continue;
        }
        let total = f64::from_bits(info[2]);
        let r = h.ext0(PA_UNPACK_IS_SCAN, path, 0, 1)?;
        // r[0] == 1 means valid non-scan summary path; r[1] == 1 means eligible for skip_preagg
        if r[0] == 1 {
            if r[1] != 0 && (normal < 0.0 || total < normal) {
                skip_preagg = true;
            }
            to_detach.push(path);
        }
    }
    let mut detached = 0u64;
    for path in to_detach {
        let _ = h.ext0(PA_PATH_INFO, out_rel, path, 2)?;
        detached = h.slist_append(detached, path)?;
    }
    let _ = h.ext0(PA_DETACH_STATE, if skip_preagg { out_rel } else { 0 }, 0, 2)?;
    Ok((detached, prev_skip))
}

/// Matches `sift_agg_scope_reattach_summary_paths`.
pub fn run_reattach_summary_paths<H: ScopeHost>(
    h: &H,
    root: u64,
    out_rel: u64,
    detached: u64,
    prev_skip: u64,
) -> Result<(), H::Error> {
    let nan_float_sum = detached != 0 && h.ext0(PA_DETACH_STATE, root, out_rel, 3)?[0] != 0;
    let _ = h.ext0(PA_DETACH_STATE, prev_skip, 0, 2)?;
    let n = h.slist_len(detached)?;
    for i in 0..n {
        let cp = h.slist_nth(detached, i)?;
        let fb_info = h.ext0(PA_PATH_INFO, cp, 0, 5)?;
        let old_fb = fb_info[0];
        let old_cost = f64::from_bits(fb_info[1]);
        let alt = if old_fb != 0 && !nan_float_sum {
            run_scope_sift_fallback(h, out_rel, cp, old_cost)?
        } else {
            0
        };
        let _ = h.ext(PA_REATTACH_ONE, root, out_rel, 0, &[cp, alt], &[], &mut [])?;
    }
    Ok(())
}

/// Matches `pathkey_is_month_asc` over a `PathKey`'s equivalence members.
pub fn run_pathkey_is_month_asc<H: ScopeHost>(
    h: &H,
    month_expr: u64,
    ec_members: u64,
) -> Result<bool, H::Error> {
    let (_, target) = h.strip_relabel(month_expr)?;
    let n = h.slist_len(ec_members)?;
    for i in 0..n {
        let em = h.slist_nth(ec_members, i)?;
        let (_, em_expr) = h.strip_relabel(h.sec(em, 2)?[0])?;
        if h.sexpr_eq(em_expr, target)? {
            return Ok(true);
        }
    }
    Ok(false)
}
