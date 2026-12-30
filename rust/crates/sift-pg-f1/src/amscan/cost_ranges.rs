use crate::amscan::scan_init_pg;
use crate::consts::{BT_EQUAL, BT_GREATER, BT_LESS};
use crate::core::store_card::SiftColZonesC;
use crate::scan::{
    SIFT_CORDER_MAX_KEYS, SIFT_CORDER_MAX_ROWS, SIFT_CPOINT_MAX_KEYS, SIFT_CPOINT_MIN_KEYS,
};
use crate::seg::SiftColLeafStatsC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostPlannerInfo;
pub use sift_f1_col::scan_cost::{
    COL_SCAN_EMIT, COL_SCAN_EMIT_IOS, COL_SCAN_EMIT_IOS_COL, COL_SCAN_EMIT_IOS_VAR, COL_SCAN_FETCH,
    COL_SCAN_FETCH_ROW, COL_SCAN_FIXED, COL_SCAN_FIXED_TID, COL_SCAN_IOS_PROBE, COL_SCAN_KEY,
    COL_SCAN_KEY_UNITS, COL_SCAN_PROBE, COL_SCAN_UNIT, COL_SCAN_UNIT_PAGES, COL_SCAN_UNIT_RESCAN,
    COL_SCAN_WALK, COL_SCAN_WORD,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CostQualC {
    pub col: c_int,
    pub leaf: c_int,
    pub strategy: c_int,
    pub nset: c_int,
    pub is_op: bool,
    pub is_sao: bool,
    pub is_nulltest: bool,
    pub use_or: bool,
    pub is_prefix: bool,
    pub has_range: bool,
    pub is_param_eq: bool,
    pub _pad: u8,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub sel: f64,
    pub arr_len: f64,
    pub ri_ptr: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CostPlanInC {
    pub skip_stale: bool,
    pub is_ordered: bool,
    pub ordered_whole: bool,
    pub is_index_scan: bool,
    pub is_index_only: bool,
    pub _pad: [u8; 3],
    pub nkeycolumns: c_int,
    pub nleaves: c_int,
    pub ios_var_cols: c_int,
    pub nquals: c_int,
    pub rel_pages: f64,
    pub rel_tuples: f64,
    pub index_pages: f64,
    pub num_index_tuples: f64,
    pub index_selectivity: f64,
    pub num_sa_scans: f64,
    pub ordered_groups: f64,
    pub scale: f64,
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub rescan: f64,
    pub ls: *const SiftColLeafStatsC,
    pub z: *const SiftColZonesC,
    pub first: *const c_int,
    pub quals: *const CostQualC,
}
use crate::amscan::pg_cost_paths::{sift_cpg_amcost_extract, sift_cpg_amcost_range_sel};
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_col_cost_combine(
    units: f64,
    kept: f64,
    nprobes: c_int,
    tid: f64,
    extra: f64,
    idx_rows: f64,
    rel_tuples: f64,
    index_pages: f64,
    num_sa_scans: f64,
    redundant: f64,
    loop_count: f64,
    row_cost: f64,
    scale: f64,
    seq_page_cost: f64,
    cpu_tuple_cost: f64,
    cpu_index_tuple_cost: f64,
    is_index_scan: bool,
    is_index_only: bool,
    nkeycolumns: c_int,
    ios_var_cols: c_int,
    rescan: f64,
    startup_out: &mut f64,
    total_out: &mut f64,
) {
    let (startup, total) = sift_f1_col::scan_cost::combine_scan_cost(
        units,
        kept,
        nprobes,
        tid,
        extra,
        idx_rows,
        rel_tuples,
        index_pages,
        num_sa_scans,
        redundant,
        loop_count,
        row_cost,
        scale,
        seq_page_cost,
        cpu_tuple_cost,
        cpu_index_tuple_cost,
        is_index_scan,
        is_index_only,
        nkeycolumns,
        ios_var_cols,
        rescan,
    );
    *startup_out = startup;
    *total_out = total;
}
pub unsafe fn sift_rs_range_meets_i64(
    lo: i64,
    hi: i64,
    set: *const i64,
    nset: c_int,
    zlo: i64,
    zhi: i64,
) -> bool {
    let set_slice = if set.is_null() {
        None
    } else if nset <= 0 {
        Some(&[][..])
    } else {
        // SAFETY: Caller passes a valid sorted array of `nset` elements.
        Some(unsafe { crate::guard::opt_slice(set, nset as usize) })
    };
    sift_f1_col::scan_cost::range_meets_i64(lo, hi, set_slice, zlo, zhi)
}
fn param_zones_kept(z: &SiftColZonesC, leaf: usize) -> f64 {
    unsafe {
        let n = z.n as usize;
        let (lo_arr, hi_arr) = (*z.lo.add(leaf), *z.hi.add(leaf));
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut width = 0.0f64;
        for k in 0..n {
            let (zlo, zhi) = (*lo_arr.add(k), *hi_arr.add(k));
            if zlo > zhi {
                continue;
            }
            lo = lo.min(zlo);
            hi = hi.max(zhi);
            width += zhi as f64 - zlo as f64 + 1.0;
        }
        if lo > hi {
            1.0
        } else {
            (width / (hi as f64 - lo as f64 + 1.0) / (n as f64)).min(1.0)
        }
    }
}
fn compute_zones_kept(z_ptr: *const SiftColZonesC, quals: &[CostQualC]) -> f64 {
    unsafe {
        if z_ptr.is_null() {
            return 1.0;
        }
        let z = &*z_ptr;
        let zn = z.n as usize;
        if zn == 0 {
            return 1.0;
        }
        let mut alive = vec![true; zn];
        let (mut tested, mut mean) = (false, 1.0f64);
        for q in quals {
            if q.leaf < 0 || q.leaf >= z.ncols {
                continue;
            }
            let leaf = q.leaf as usize;
            let lo_arr = *z.lo.add(leaf);
            if lo_arr.is_null() {
                continue;
            }
            if !q.has_range {
                if q.is_param_eq {
                    mean *= param_zones_kept(z, leaf);
                }
                continue;
            }
            tested = true;
            let hi_arr = *z.hi.add(leaf);
            for (k, al) in alive.iter_mut().enumerate() {
                if *al {
                    let (zlo, zhi) = (*lo_arr.add(k), *hi_arr.add(k));
                    *al = sift_rs_range_meets_i64(q.lo, q.hi, q.set, q.nset, zlo, zhi);
                }
            }
        }
        if !tested {
            mean
        } else {
            let left = alive.iter().filter(|&&a| a).count();
            (left as f64) / (zn as f64) * mean
        }
    }
}
fn compute_sets_kept(ls: *const SiftColLeafStatsC, quals: &[CostQualC]) -> f64 {
    let mut kept = 1.0f64;
    for q in quals {
        if q.leaf < 0 || q.strategy != BT_EQUAL {
            continue;
        }
        let l = unsafe { &*ls.add(q.leaf as usize) };
        if l.set_units <= 0.0 || l.set_sampled <= 0.0 {
            continue;
        }
        let cover = l.set_units / l.set_sampled;
        let held = 1.0 - (-q.sel * l.set_keys / l.set_units).exp();
        if held < 0.85 {
            kept = kept.min(1.0 - cover + cover * held);
        }
    }
    kept
}
fn compute_point_kept(
    root: *mut HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    inp: &CostPlanInC,
    quals: &[CostQualC],
    units: f64,
) -> Result<(f64, c_int, f64, f64), sift_host::SiftError> {
    unsafe {
        let mut kept = 1.0f64;
        let mut nprobes: c_int = 0;
        let (mut tid, mut extra) = (0.0f64, 0.0f64);
        let ls = inp.ls;
        for q in quals {
            if q.leaf < 0 {
                continue;
            }
            let l = &*ls.add(q.leaf as usize);
            if l.point_units <= 0.0 || l.nunits <= 0.0 {
                continue;
            }
            if q.strategy != BT_EQUAL && !(q.is_op && q.is_prefix) {
                continue;
            }
            let cover = (l.point_units / l.nunits).min(1.0);
            let rows = q.sel * inp.rel_tuples;
            let nkeys = if q.strategy != BT_EQUAL {
                let ratio = if l.point_rows > 0.0 {
                    l.point_keys / l.point_rows
                } else {
                    1.0
                };
                (rows * ratio).ceil().max(1.0)
            } else if q.is_sao {
                q.arr_len
            } else {
                1.0
            };
            if nkeys > f64::from(SIFT_CPOINT_MAX_KEYS)
                || (nkeys > f64::from(SIFT_CPOINT_MIN_KEYS) && nkeys > inp.rel_tuples / 16.0)
            {
                continue;
            }
            let share = 1.0 - (-rows / units).exp();
            let cand = 1.0 - cover + cover * share;
            if cand < kept || (cand <= kept && (nprobes == 0 || nkeys < f64::from(nprobes))) {
                kept = cand;
                nprobes = nkeys.ceil() as c_int;
                tid = if inp.is_index_only {
                    0.0
                } else {
                    l.point_tid_units / l.point_units
                };
            }
        }
        let nk = inp.nkeycolumns.max(0) as usize;
        let nl = inp.nleaves.max(0) as usize;
        for col in 0..nk {
            let leaf_idx = *inp.first.add(col + 1);
            if leaf_idx < 0 {
                continue;
            }
            let l = &*ls.add(leaf_idx as usize);
            let mut ranges: Vec<*mut c_void> = Vec::new();
            let (mut other, mut eqonly, mut keys) = (false, true, 0.0f64);
            for q in quals {
                if q.col != col as c_int {
                    continue;
                }
                if q.is_op && q.strategy >= BT_LESS && q.strategy <= BT_GREATER {
                    ranges.push(q.ri_ptr);
                    eqonly &= q.strategy == BT_EQUAL;
                } else if q.is_sao
                    && q.use_or
                    && q.strategy == BT_EQUAL
                    && q.arr_len <= f64::from(SIFT_CORDER_MAX_KEYS)
                {
                    ranges.push(q.ri_ptr);
                    keys += q.arr_len;
                } else {
                    other = true;
                }
            }
            let mut gcover = 0.0f64;
            for lj in sift_pg_base::guard::opt_slice(ls, nl) {
                if lj.gord_gcol == leaf_idx {
                    gcover = gcover.max((lj.gord_grp_rows / inp.rel_tuples.max(1.0)).min(1.0));
                }
            }
            if !ranges.is_empty()
                && !other
                && l.nunits > 0.0
                && (l.gord_rows > l.gord_grp_rows || gcover > 0.0)
            {
                let mut rsel = 1.0f64;
                (sift_cpg_amcost_range_sel(
                    root,
                    path,
                    ranges.as_ptr(),
                    ranges.len() as c_int,
                    &mut rsel,
                ))?;
                let rows = rsel * inp.rel_tuples;
                let cover = ((l.gord_rows - l.gord_grp_rows) / inp.rel_tuples.max(1.0))
                    .min(1.0)
                    .max(gcover);
                let share = 1.0 - (-rows / units).exp();
                let cand = 1.0 - cover + cover * share;
                if rows <= f64::from(SIFT_CORDER_MAX_ROWS)
                    && (if nprobes == 0 {
                        cand <= kept
                    } else {
                        cand < kept
                    })
                {
                    kept = cand;
                    nprobes = 1;
                    tid = if inp.is_index_only { 0.0 } else { cover };
                    let base = if eqonly && keys == 0.0 {
                        (rows / 1024.0).ceil().max(1.0)
                    } else {
                        2.0 + (rows / 1024.0).ceil()
                    };
                    extra = base * 10.0 + keys * 2.0 + rows * 0.03;
                }
            }
        }
        Ok((kept, nprobes, tid, extra))
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_amcostestimate(
    root: *mut HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    sel: *mut f64,
    corr: *mut f64,
    pages: *mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut inp = CostPlanInC {
            skip_stale: false,
            is_ordered: false,
            ordered_whole: false,
            is_index_scan: false,
            is_index_only: false,
            _pad: [0; 3],
            nkeycolumns: 0,
            nleaves: 0,
            ios_var_cols: 0,
            nquals: 0,
            rel_pages: 0.0,
            rel_tuples: 0.0,
            index_pages: 0.0,
            num_index_tuples: 0.0,
            index_selectivity: 0.0,
            num_sa_scans: 0.0,
            ordered_groups: 0.0,
            scale: 0.0,
            seq_page_cost: 0.0,
            cpu_tuple_cost: 0.0,
            cpu_index_tuple_cost: 0.0,
            rescan: 0.0,
            ls: ptr::null(),
            z: ptr::null(),
            first: ptr::null(),
            quals: ptr::null(),
        };
        (sift_cpg_amcost_extract(root, path, loop_count, &mut inp))?;
        if inp.skip_stale {
            *startup = 1.0e10;
            *total = 1.0e10;
            *sel = 1.0;
            *corr = 0.0;
            *pages = 1.0;
            return Ok(());
        }
        if inp.is_ordered {
            let walk = inp.num_index_tuples * inp.scale;
            *startup = inp.scale * 24.0 + if inp.ordered_whole { 0.0 } else { walk * 0.042 };
            *total = inp.scale * 24.0
                + if inp.ordered_whole {
                    walk * 0.045
                } else {
                    walk * 0.042
                }
                + inp.ordered_groups * inp.scale * 0.6
                + inp.num_index_tuples * inp.cpu_index_tuple_cost;
            *sel = inp.index_selectivity;
            *corr = 0.0;
            *pages = inp.index_pages.max(1.0);
            return Ok(());
        }
        let quals = crate::guard::opt_slice(inp.quals, inp.nquals.max(0) as usize);
        let nk = inp.nkeycolumns.max(0) as usize;
        let mut narrowed = vec![false; nk];
        let mut redundant = 1.0f64;
        for (col, nar) in narrowed.iter_mut().enumerate() {
            let (mut product, mut fewest, mut tests) = (1.0f64, 0.0f64, 0usize);
            for q in quals {
                if q.col != col as c_int {
                    continue;
                }
                let keys = if q.is_sao && q.use_or && q.strategy == BT_EQUAL {
                    let k = q.arr_len.max(1.0);
                    product *= k;
                    k
                } else if q.is_op && q.strategy == BT_EQUAL {
                    1.0
                } else {
                    0.0
                };
                if keys > 0.0 {
                    fewest = if tests == 0 { keys } else { fewest.min(keys) };
                    tests += 1;
                }
            }
            if tests > 1 {
                redundant *= product / fewest;
                *nar = true;
            }
        }
        let mut cols = vec![false; nk];
        let mut slow = vec![false; nk];
        for q in quals {
            let c = q.col as usize;
            if c >= nk {
                continue;
            }
            cols[c] = true;
            let fast_range = q.is_op && (BT_LESS..=BT_GREATER).contains(&q.strategy);
            if !fast_range && !q.is_nulltest && !(q.is_sao && narrowed[c]) {
                slow[c] = true;
            }
        }
        let fast_cols = (0..nk).filter(|&c| cols[c] && !slow[c]).count();
        let mut row_cost = (fast_cols as f64) * 0.0005;
        let mut seen_ic_col = vec![false; nk];
        for q in quals {
            let c = q.col as usize;
            if c < nk && slow[c] && !seen_ic_col[c] {
                row_cost += 0.009;
                seen_ic_col[c] = true;
            }
        }
        let units = (inp.rel_pages / 256.0).ceil().max(1.0);
        let (pkept, nprobes, tid, extra) = compute_point_kept(root, path, &inp, quals, units)?;
        let zkept = compute_zones_kept(inp.z, quals);
        let skept = compute_sets_kept(inp.ls, quals);
        let kept = zkept.min(skept).min(pkept);
        let idx_rows = inp.num_index_tuples * (inp.num_sa_scans / redundant).max(1.0);
        sift_rs_col_cost_combine(
            units,
            kept,
            nprobes,
            tid,
            extra,
            idx_rows,
            inp.rel_tuples,
            inp.index_pages,
            inp.num_sa_scans,
            redundant,
            loop_count,
            row_cost,
            inp.scale,
            inp.seq_page_cost,
            inp.cpu_tuple_cost,
            inp.cpu_index_tuple_cost,
            inp.is_index_scan,
            inp.is_index_only,
            inp.nkeycolumns,
            inp.ios_var_cols,
            inp.rescan,
            &mut *startup,
            &mut *total,
        );
        *sel = inp.index_selectivity;
        *corr = if nprobes > 0 { tid } else { 0.0 };
        *pages = (kept * inp.index_pages).max(1.0);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_scan_init() {
    scan_init_pg()
}
