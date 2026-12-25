//! Safe-Rust costing, pricing, path selection, fallback, detach/reattach, and
//! path-building orchestration for `src/agg/scope/path.c`.

use crate::cte_plan_ops::pg_host::PgAstHost;

use super::{
    SE_HAS_EXEC_PARAM, ST_CUSTOMPATH, ST_GATHERPATH, ST_NESTPATH, ST_PARAM, ST_VAR, ScopeHostExt,
};

/// Cost model constants matching `src/agg/cost/model.h` and `src/agg/scope/path.c`.
pub const SCOPE_OPEN_OPS: f64 = 40_000.0;
pub const SCOPE_CACHED_OPEN_OPS: f64 = 7_000.0;
pub const SCOPE_OPEN_PART_OPS: f64 = 7_000.0;
pub const SCOPE_OPEN_F2_PART_OPS: f64 = 1_000.0;
pub const SCOPE_PAGE_OPS: f64 = 200.0;
pub const SCOPE_PART_META_PAGES: f64 = 1.0;

/// Path engine extension opcodes (`ext_cb`).
pub const PA_SCAN_PRICE_IO: u32 = 100;
pub const PA_READ_PRICE_IO: u32 = 101;
pub const PA_CAND_COST_IO: u32 = 102;
pub const PA_OUT_PRICE_IO: u32 = 103;
pub const PA_SUMMARY_GROUPS_IO: u32 = 104;
pub const PA_PATH_INFO: u32 = 105;
pub const PA_COPY_PATH: u32 = 106;
pub const PA_UNPACK_IS_SCAN: u32 = 107;
pub const PA_DETACH_STATE: u32 = 108;
pub const PA_REATTACH_ONE: u32 = 109;
pub const PA_ADD_PATH_PREP: u32 = 110;
pub const PA_ADD_PATH_PART: u32 = 111;
pub const PA_ADD_PATH_FINISH: u32 = 112;
pub const PA_PLAN_PATH_IO: u32 = 113;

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
}

/// Pure safe-Rust summary read costing matching `sift_agg_scope_read_price`.
pub fn read_price_compute(i: ReadPriceIn) -> (f64, f64) {
    let page = i.random_page_cost * i.cold + SCOPE_PAGE_OPS * i.cpu_operator_cost * (1.0 - i.cold);
    let read_pages = i
        .sum_pages
        .min((i.nkeys / 32.0).ceil().max(2.0) * f64::from(i.nperiods.max(1)));
    let startup = i.parts * (i.cpu_tuple_cost + page);
    let mut total = startup + read_pages * page;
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

/// Computes `sift_agg_scope_out_price` cost delta `(d_startup, d_total)`.
#[allow(clippy::too_many_arguments)]
pub fn out_price_delta(
    rows: f64,
    cpu_tuple_cost: f64,
    dim_cost_sum: f64,
    lookup_cost: f64,
    key_path_cost: f64,
    member_cover_cost: f64,
    has_cover_probe: bool,
    probe_members: f64,
    seq_page_cost: f64,
    cpu_index_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> (f64, f64) {
    let mut extra = dim_cost_sum + lookup_cost + key_path_cost + member_cover_cost;
    if has_cover_probe {
        extra += probe_members
            * (0.5 * seq_page_cost + 3.0 * (cpu_index_tuple_cost + cpu_operator_cost));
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

/// Computes `sift_agg_scope_take_child` via [`PgAstHost`].
pub fn run_take_child<H: PgAstHost>(h: &H, out_rel: u64, limit: f64) -> Result<u64, H::Error> {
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
pub fn run_scope_sift_fallback<H: PgAstHost>(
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
pub fn run_out_has_summary_path<H: PgAstHost>(h: &H, out_rel: u64) -> Result<bool, H::Error> {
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
pub fn run_detach_summary_paths<H: PgAstHost>(h: &H, out_rel: u64) -> Result<(u64, u64), H::Error> {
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
pub fn run_reattach_summary_paths<H: PgAstHost>(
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

/// Matches `sift_agg_scope_index_col` pure branch for index key lookup.
pub fn find_index_col_attno(keys: &[i16], varattno: i16) -> i32 {
    for (i, &k) in keys.iter().enumerate() {
        if k == varattno {
            return (i + 1) as i32;
        }
    }
    -1
}

/// Pure check for `sift_agg_scope_add_path` month-asc pathkeys eligibility.
#[allow(clippy::too_many_arguments)]
pub const fn can_use_month_asc_pathkeys(
    scan: bool,
    has_dim_usage: bool,
    nperiods: i32,
    by_month: bool,
    by_key: bool,
    nkey_rel_groups: i32,
    nlookups: i32,
    keys_bound: bool,
    keys_listed: bool,
    group_pathkeys_len: i32,
) -> bool {
    !scan
        && !has_dim_usage
        && nperiods == 0
        && by_month
        && !by_key
        && nkey_rel_groups == 0
        && nlookups == 0
        && keys_bound
        && !keys_listed
        && group_pathkeys_len == 1
}

/// Checks whether an expression node is a `Param` with `PARAM_EXEC` (for scan_price).
pub fn is_exec_param<H: PgAstHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 || h.stag(n)? != ST_PARAM {
        return Ok(false);
    }
    Ok(h.snode(n, 20)?[0] == 1)
}

/// Checks `sift_agg_scope_add_path` parallel safety flags across children.
pub fn run_children_parallel_safe<H: PgAstHost>(h: &H, paths: u64) -> Result<bool, H::Error> {
    let n = h.slist_len(paths)?;
    for i in 0..n {
        let child = h.slist_nth(paths, i)?;
        if h.ext0(PA_PATH_INFO, child, 0, 6)?[0] == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Helper verifying NestPath tag for `sift_agg_scope_scan_price`.
pub fn is_nest_path<H: PgAstHost>(h: &H, path: u64) -> Result<bool, H::Error> {
    Ok(path != 0 && h.stag(path)? == ST_NESTPATH)
}

/// Helper verifying `Var` matching for `mask_scan_key_mutator` / `pathkey_is_month_asc`.
pub fn is_var_same<H: PgAstHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    if h.stag(a)? != ST_VAR || h.stag(b)? != ST_VAR {
        return Ok(false);
    }
    let va = h.svar(a)?;
    let vb = h.svar(b)?;
    Ok(va[0] == vb[0] && va[1] == vb[1] && va[2] == vb[2])
}

/// Matches `pathkey_is_month_asc` over a `PathKey`'s equivalence members.
pub fn run_pathkey_is_month_asc<H: PgAstHost>(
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

/// Matches `sift_agg_scope_add_path` parallel-safe expression check.
pub fn check_exec_param_absent<H: PgAstHost>(h: &H, exprs: u64) -> Result<bool, H::Error> {
    Ok(!h.sexpr_bool(SE_HAS_EXEC_PARAM, exprs, 0)?)
}

/// Helper comparing two expression pointers via PG `equal`.
pub fn exprs_equal<H: PgAstHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    h.sexpr_eq(a, b)
}

/// Matches `sift_agg_scope_exprs` in `src/agg/scope/path.c` via `ext_cb`.
pub fn run_scope_exprs<H: PgAstHost>(h: &H, p: u64) -> Result<u64, H::Error> {
    let e0 = h.ext0(PA_ADD_PATH_PREP, p, 0, 0)?;
    let e1 = h.ext0(PA_ADD_PATH_PREP, p, 0, 1)?;
    let e2 = h.ext0(PA_ADD_PATH_PREP, p, 0, 2)?;
    let flags = e2[0];
    let topk = (flags & 1) != 0;
    let scan = (flags & 2) != 0;
    let lim_zero = (flags & 4) != 0;
    let off_neg = (flags & 8) != 0;
    let has_mc = (flags & 16) != 0;
    let mut l = 0u64;
    if e0[0] != 0 {
        l = h.slist_append(l, e0[0])?;
    }
    l = h.slist_concat(l, e0[1])?;
    l = h.slist_concat(l, e0[2])?;
    l = h.slist_concat(l, e0[3])?;
    if !topk && !scan {
        l = h.slist_concat(l, e1[0])?;
        l = h.slist_concat(l, e1[1])?;
        l = h.slist_concat(l, e1[2])?;
    }
    if topk && lim_zero {
        l = h.slist_append(l, e1[3])?;
    }
    if topk && off_neg {
        l = h.slist_append(l, e2[1])?;
    }
    if has_mc && e2[2] != 0 {
        l = h.slist_append(l, e2[2])?;
    }
    if scan {
        l = h.ext0(PA_ADD_PATH_PREP, p, l, 3)?[0];
    }
    Ok(l)
}

/// Matches `sift_agg_scope_summary_groups` in `src/agg/scope/path.c`.
pub fn run_summary_groups<H: PgAstHost>(h: &H, p: u64) -> Result<f64, H::Error> {
    let g0 = h.ext0(PA_SUMMARY_GROUPS_IO, p, 0, 0)?;
    let flags = g0[0];
    let by_key = (flags & 1) != 0;
    let key_array = (flags & 2) != 0;
    let key_given = (flags & 4) != 0;
    let by_month = (flags & 8) != 0;
    let has_lookup = (flags & 16) != 0;
    let ngroup_key_dims = (g0[1] & 0xFFFF) as i32;
    let nkey_rel_key_groups = ((g0[1] >> 16) & 0xFFFF) as i32;
    let nperiods = ((g0[1] >> 32) & 0xFFFF) as i32;
    let ak_len = g0[2] as u32;
    let gclauses = g0[3];

    let mut keys = if by_key && key_array {
        if ak_len > 0 { f64::from(ak_len) } else { 10.0 }
    } else {
        1.0
    };
    let mut dim = 1.0f64;
    let mut others = 0u64;
    let ng = h.slist_len(gclauses)?;
    for i in 0..ng {
        let expr = h.ext0(PA_SUMMARY_GROUPS_IO, p, h.slist_nth(gclauses, i)?, 1)?[0];
        let kv = h.ext0(PA_SUMMARY_GROUPS_IO, p, expr, 2)?;
        if kv[0] != 0 {
            if by_key && !key_given {
                keys = f64::from_bits(kv[1]);
            }
            continue;
        }
        let mut is_dim = false;
        for d in 0..ngroup_key_dims {
            let de = h.ext0(PA_SUMMARY_GROUPS_IO, p, expr, 100 + d)?;
            if de[0] != 0 {
                dim = (dim * f64::from_bits(de[1])).min(4096.0);
                is_dim = true;
                break;
            }
        }
        if !is_dim && has_lookup {
            let lr = h.ext0(PA_SUMMARY_GROUPS_IO, p, expr, 3)?;
            if lr[0] != 0 {
                dim = f64::from_bits(lr[1]);
                is_dim = true;
            }
        }
        if !is_dim {
            others = h.slist_append(others, expr)?;
        }
    }
    if others != 0 && (by_month || ngroup_key_dims > 0 || nkey_rel_key_groups > 0) {
        let mult = f64::from_bits(
            h.ext0(
                PA_SUMMARY_GROUPS_IO,
                p,
                others,
                if nkey_rel_key_groups > 0 && !by_month {
                    4
                } else {
                    5
                },
            )?[0],
        );
        keys *= mult;
    }
    let raw = keys * dim * f64::from(nperiods.max(1));
    Ok(f64::from_bits(
        h.ext0(PA_SUMMARY_GROUPS_IO, raw.to_bits(), 0, 6)?[0],
    ))
}

/// Matches `scope_plan_path` OID collection + CustomScan wiring.
pub fn run_plan_path<H: PgAstHost>(
    h: &H,
    root: u64,
    best: u64,
    tlist: u64,
    custom_plans: u64,
) -> Result<u64, H::Error> {
    let r = h.ext(
        PA_PLAN_PATH_IO,
        root,
        best,
        0,
        &[tlist, custom_plans],
        &[],
        &mut [],
    )?;
    let (cs, scopes, spec) = (r[0], r[1], r[2]);
    let ns = h.slist_len(scopes)?;
    for i in 0..ns {
        let sc = h.slist_nth(scopes, i)?;
        let ints = h.slist_nth(sc, 0)?;
        let o0 = h.slist_nth_int(ints, 0)? as u32;
        let fidx = h.slist_nth_int(ints, 32)? as u32;
        let sum = h.slist_nth_int(ints, 34)? as u32;
        let _ = h.ext(
            PA_PLAN_PATH_IO,
            root,
            0,
            1,
            &[],
            &[o0 as i32, sum as i32, fidx as i32],
            &mut [],
        )?;
    }
    let _ = h.ext0(PA_PLAN_PATH_IO, root, spec, 2)?;
    Ok(cs)
}
