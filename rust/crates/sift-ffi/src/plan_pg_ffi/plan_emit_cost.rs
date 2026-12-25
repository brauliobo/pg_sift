//! Rust replacement for `plan_emit.c`:
//! Top-level `plan_statement` CTE trial orchestration, partitioned/table/index scan
//! pricing, star-join pass costing, and rank-sort plan rewriting.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg2_planner_ffi::star_abi::{
    CSiftStarShape, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR,
};
use crate::agg2_planner_ffi::star_exec::{sift_star_dense_est, sift_star_table_est};
use crate::agg2_planner_ffi::star_row::sift_star_int_width;
use crate::ffi_guard;
use crate::planner_ir_ffi::cost_scope_ffi::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan,
    sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use crate::planner_ir_ffi::cte_ffi::{
    SiftRsCteStep, SiftRsPlannedStmtSummary, sift_rs_cte_driver_begin, sift_rs_cte_driver_drop,
    sift_rs_cte_driver_feed, sift_rs_cte_driver_new, sift_rs_rank_sort_eligible,
};
use crate::planner_ir_ffi::ir_builder::{sift_rs_catalog_drop, sift_rs_query_ir_drop};
use crate::planner_ir_ffi::{SiftRsCatalog, SiftRsCteDriver, SiftRsPathCost};
use crate::r3_aex_ffi::agg_abi::CSiftAggExt;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_rs_call};

use super::agg2_scope::{sift_star_cls_of_type, sift_star_shape_of};
use super::plan_extract::sift_pg_extract_query_ir;
use super::{
    SiftPmLeafArgs, agg_query_reads_rls, cte_runs_agg_scan, cur_mcxt, leaf_op, leaf_q, list_len,
    list_nth, node_kind, sift_agg_part_prune_at_start, sift_agg_query_has_or,
    sift_agg_rel_card_view, sift_agg_rel_scannable, sift_agg_scope_planned, sift_agg_star_budget,
    sift_agg_union_scans_safe, sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin,
    sift_cte_probe_once_end, sift_json_build_object_calls, sift_pg_planner_config,
    sift_plan_disabled_rs, sift_star_chunks, sift_star_parts_split, sift_store_ops_for_oid,
};

use super::plan_emit::*;
/* ---- 2. Partitioned Scan Pricing ---- */

fn leaves_alike(p: *const c_void, part_leaves: *const c_void, n: c_int) -> Result<bool, SiftError> {
    let lead = list_nth(part_leaves, 0);
    let m0 = leaf_q(7, p, lead, 0);
    let oid0 = (m0 >> 32) as u32;
    let tbl0 = (m0 & 1) != 0;
    let nc0 = ((m0 >> 8) & 0xff) as i32;
    let nkc0 = ((m0 >> 16) & 0xff) as i32;
    // SAFETY: pure lookup.
    let ops0 = unsafe { sift_store_ops_for_oid(oid0, tbl0) };
    for k in 0..n {
        let leaf = list_nth(part_leaves, k);
        let mk = leaf_q(7, p, leaf, i64::from(k));
        let oid = (mk >> 32) as u32;
        let tbl = (mk & 1) != 0;
        // SAFETY: pure lookup.
        if unsafe { sift_store_ops_for_oid(oid, tbl) } != ops0 || tbl != tbl0 {
            return Ok(false);
        }
        if tbl {
            continue;
        }
        let nc = ((mk >> 8) & 0xff) as i32;
        let nkc = ((mk >> 16) & 0xff) as i32;
        if (mk & 2) != 0 || (mk & 4) != 0 || nc != nc0 || nkc != nkc0 {
            return Ok(false);
        }
        let top_att = |rel: *mut c_void, k: u64| -> Result<i64, SiftError> {
            let mut a = SiftPmLeafArgs::default();
            a.p[0] = p.cast_mut();
            a.p[1] = rel;
            a.i[1] = k as i64;
            leaf_op(21, &mut a)?;
            Ok(a.i[1])
        };
        for c in 0..nc {
            let k1 = leaf_q(8, leaf, oid as usize as *const c_void, i64::from(c));
            let k0 = leaf_q(8, lead, oid0 as usize as *const c_void, i64::from(c));
            if top_att(leaf, k1)? != top_att(lead, k0)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn price_leaf_one(
    p: *const c_void,
    leaf: *mut c_void,
    k: c_int,
    kind: c_int,
    groups: f64,
    out: &mut SiftRsPartLeafPrice,
) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 1;
    a.p[0] = p.cast_mut();
    a.p[1] = leaf;
    a.p[2] = (out as *mut SiftRsPartLeafPrice).cast();
    a.i[1] = i64::from(k);
    a.i[2] = i64::from(kind);
    a.u[0] = groups.to_bits();
    leaf_op(21, &mut a)
}

fn sum_leaves_rs(
    p: *const c_void,
    kind: c_int,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) -> Result<f64, SiftError> {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    let part_leaves = pi[3] as usize as *const c_void;
    let n = list_len(part_leaves);
    let alike = n > 8 && leaves_alike(p, part_leaves, n)?;
    // SAFETY: `p` has `spec` embedded — check `sift_agg_part_prune_at_start` via leaf or query?
    // Use op 21 sub 2 only when start_prune is true; read start_prune via `sift_agg_part_prune_at_start`!
    let start_prune = leaf_q(6, p, ptr::null(), 8) != 0;
    let prune_share = if start_prune {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.p[0] = p.cast_mut();
        a.i[1] = i64::from(n);
        leaf_op(21, &mut a)?;
        f64::from_bits(a.u[0])
    } else {
        1.0
    };
    let mut leaves = vec![SiftRsPartLeafPrice::default(); n.max(0) as usize];
    if alike {
        let (mut min_i, mut max_i, med_i) = (0 as c_int, 0 as c_int, n / 2);
        let (mut min_t, mut max_t) = (-1.0f64, -1.0f64);
        for k in 0..n {
            let leaf = list_nth(part_leaves, k);
            let t = f64::from_bits(leaf_q(1, leaf, ptr::null(), 6)).max(0.0);
            leaves[k as usize].tuples = t;
            if k == 0 || t < min_t {
                min_t = t;
                min_i = k;
            }
            if k == 0 || t > max_t {
                max_t = t;
                max_i = k;
            }
        }
        price_leaf_one(
            p,
            list_nth(part_leaves, min_i),
            min_i,
            kind,
            groups,
            &mut leaves[min_i as usize],
        )?;
        if med_i != min_i && med_i != max_i {
            price_leaf_one(
                p,
                list_nth(part_leaves, med_i),
                med_i,
                kind,
                groups,
                &mut leaves[med_i as usize],
            )?;
        }
        if max_i != min_i {
            price_leaf_one(
                p,
                list_nth(part_leaves, max_i),
                max_i,
                kind,
                groups,
                &mut leaves[max_i as usize],
            )?;
        }
        let tmpl = leaves[med_i as usize];
        for l in &mut leaves {
            if l.alone == 0.0 && l.open == 0.0 && l.run == 0.0 {
                let tups = l.tuples;
                *l = tmpl;
                l.tuples = tups;
            }
        }
    } else {
        for k in 0..n {
            price_leaf_one(
                p,
                list_nth(part_leaves, k),
                k,
                kind,
                groups,
                &mut leaves[k as usize],
            )?;
        }
    }
    let cpu_op = f64::from_bits(leaf_q(1, ptr::null(), ptr::null(), 6));
    let mut rows = 0.0f64;
    // SAFETY: `leaves`, `startup`, `total`, `&mut rows` are valid.
    let _ = unsafe {
        sift_rs_price_partitioned_scan(
            leaves.as_ptr(),
            n as u32,
            alike,
            start_prune,
            prune_share,
            cpu_op,
            startup,
            total,
            &mut rows,
        )
    };
    Ok(rows)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_partition_cost(
    p: *const c_void,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    super::pg_call(|| {
        let _ = sum_leaves_rs(p, 0, groups, startup, total)?;
        Ok(())
    });
    let _ = sift_agg_part_prune_at_start;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_partition_rows_cost(p: *const c_void, total: *mut f64) -> f64 {
    let mut rows = 0.0f64;
    super::pg_call(|| {
        let mut startup = 0.0f64;
        rows = sum_leaves_rs(p, 2, 0.0, &mut startup, total)?;
        Ok(())
    });
    rows
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_bound_scan(p: *mut c_void) -> *const c_void {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    if pi[5] != 0 || pi[2] == 0 || pi[3] != 0 {
        return ptr::null();
    }
    if pi[4] != 0 {
        return pi[4] as usize as *const c_void;
    }
    let mut out = ptr::null();
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.p[0] = p;
        a.u[0] = 1;
        leaf_op(21, &mut a)?;
        out = a.p[1];
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_read_share(p: *const c_void, join_rows: f64) -> f64 {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    let mut read = 1.0f64;
    let key_runs = pi[8] as i64 as i32;
    let key_share = f64::from_bits(pi[9]);
    if key_runs > 0 {
        // SAFETY: pure lookup.
        let v = unsafe { sift_agg_rel_card_view(pi[6] as u32, pi[5] != 0) };
        let granules = if !v.is_null() {
            // SAFETY: `v` is non-null.
            unsafe { (*v).total_granules.max(1) as f64 }
        } else {
            // SAFETY: reads granule_rows.
            let gr = unsafe { sift_f2d_granule_rows() } as f64;
            (f64::from_bits(pi[12]).max(1.0) / gr).ceil().max(1.0)
        };
        read = (key_share + f64::from(key_runs) / granules).min(1.0);
    }
    let has_route = pi[10] != 0;
    let route_share = f64::from_bits(pi[11]);
    if has_route && (key_runs == 0 || route_share >= 0.0) {
        let elem_mult = if pi[15] != 0 {
            f64::from_bits(pi[14]).max(1.0)
        } else {
            1.0
        };
        let denom = (f64::from_bits(pi[13]) * elem_mult).max(1.0);
        let mut rshare = read;
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                ffi_guard!(eb, {
                    let mut a = SiftPmLeafArgs::default();
                    a.i[0] = 4;
                    a.p[0] = p.cast_mut();
                    a.u[0] = (join_rows / denom).min(1.0).to_bits();
                    leaf_op(21, &mut a)?;
                    rshare = f64::from_bits(a.u[0]);
                    Ok(())
                })
            });
        }
        read = read.min(rshare);
    }
    read
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_rows_scan_price(p: *const c_void, join_rows: f64) -> f64 {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    super::pg_call(|| {
        if pi[3] != 0 {
            let _ = sum_leaves_rs(p, 1, 0.0, &mut open, &mut scan)?;
        } else {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.p[0] = p.cast_mut();
            a.u[2] = 0;
            leaf_op(21, &mut a)?;
            open = f64::from_bits(a.u[0]);
            scan = f64::from_bits(a.u[1]);
        }
        Ok(())
    });
    // SAFETY: `p` is valid.
    open + (scan - open) * unsafe { sift_agg_plan_read_share(p, join_rows) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_scan_cost(
    p: *mut c_void,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    super::pg_call(|| {
        if pi[3] != 0 {
            let _ = sum_leaves_rs(p, 0, groups, startup, total)?;
        } else {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.p[0] = p;
            a.u[0] = groups.to_bits();
            a.u[2] = 1;
            leaf_op(21, &mut a)?;
            // SAFETY: `startup` and `total` are writable.
            unsafe {
                *startup = f64::from_bits(a.u[0]);
                *total = f64::from_bits(a.u[1]);
            }
        }
        if pi[7] != 0 {
            let mut ta = SiftPmLeafArgs::default();
            ta.i[0] = 6;
            ta.p[0] = p;
            leaf_op(21, &mut ta)?;
            let touch = f64::from_bits(ta.u[0]);
            let tc = f64::from_bits(ta.u[1]);
            // SAFETY: `startup` and `total` are valid.
            unsafe { *total = (*total * touch + tc).max(*startup) };
        }
        Ok(())
    });
}

/* ---- 3. Star-Join Dimension & Pass Costing ---- */

fn star_str_bytes(sh: &CSiftStarShape, width: f64) -> f64 {
    let mut kcls = [0u8; SIFT_STAR_MAX_KEYS];
    let mut pcls = [0u8; SIFT_STAR_MAX_PAY];
    for k in 0..(sh.nkeys as usize) {
        kcls[k] = u8::from(sh.kcls[k] == SSC_STR);
    }
    for c in 0..(sh.npay as usize) {
        pcls[c] = u8::from(sh.pcls[c] == SSC_STR);
    }
    let max_align = f64::from_bits(leaf_q(1, ptr::null(), ptr::null(), 7));
    // SAFETY: slices are valid.
    unsafe {
        sift_rs_star_str_bytes(
            kcls.as_ptr(),
            sh.nkeys as u32,
            pcls.as_ptr(),
            sh.npay as u32,
            width,
            max_align,
        )
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_star_dim_bytes(
    mode: u32,
    ktype: u32,
    ptypes: *const u32,
    npay: c_int,
    rows: f64,
    width: f64,
    span: f64,
    budget: u64,
) -> f64 {
    // SAFETY: `CSiftStarShape` is POD.
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    sh.mode = mode;
    sh.nkeys = 1;
    sh.npay = npay;
    sh.budget = budget;
    sh.lo_inc = true;
    sh.hi_inc = true;
    // SAFETY: calls PG type metadata via `pg_rs_call`.
    sh.kcls[0] = unsafe { sift_star_cls_of_type(ktype) };
    for c in 0..(npay as usize) {
        // SAFETY: `ptypes` has `npay` elements.
        let pt = unsafe { *ptypes.add(c) };
        // SAFETY: calls PG type metadata via `pg_rs_call`.
        sh.pcls[c] = unsafe { sift_star_cls_of_type(pt) };
        sh.pwidth[c] = sift_star_int_width(pt);
    }
    let strs = star_str_bytes(&sh, width);
    // SAFETY: `sh` is valid.
    unsafe { sift_star_dense_est(&sh, rows, span, strs) }
}

fn star_dim_bytes_and_reads(
    x: *const CSiftAggExt,
    d: c_int,
    rows: f64,
    width: f64,
) -> Result<(f64, f64, f64), SiftError> {
    // SAFETY: `x` is valid.
    let (ndims, span) = unsafe { ((*x).ndims, (*x).dim[d as usize].span) };
    // SAFETY: pure calculation.
    let budget = unsafe { sift_agg_star_budget(ndims) };
    let mut la = SiftPmLeafArgs::default();
    la.i[0] = 8;
    leaf_op(6, &mut la)?;
    let maxparts = la.u[0] as f64;
    // SAFETY: `CSiftStarShape` is POD.
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    // SAFETY: `x` and `sh` are valid.
    unsafe { sift_star_shape_of(x, d, budget, &mut sh) };
    let strs = star_str_bytes(&sh, width);
    // SAFETY: `sh` is valid.
    let mut bytes = if span > 0.0 {
        unsafe { sift_star_dense_est(&sh, rows, span, strs) }
    } else {
        -1.0
    };
    if bytes < 0.0 {
        // SAFETY: `sh` is valid.
        bytes = unsafe { sift_star_table_est(&sh, rows, strs) };
    }
    let mut passes = 1.0f64;
    if bytes > budget as f64 {
        if !sift_star_parts_split(&sh) {
            passes = if sift_star_chunks(sh.mode, sh.on) {
                (bytes / budget as f64).ceil()
            } else {
                1.0
            };
        } else {
            let mut parts = 2.0f64;
            // SAFETY: `sh` is valid.
            while parts < maxparts
                && unsafe { sift_star_table_est(&sh, rows / parts, strs) } > (budget as f64) / 2.0
            {
                parts *= 2.0;
            }
            passes = parts;
        }
    }
    Ok((1.0, passes, bytes))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_reads(
    x: *const CSiftAggExt,
    d: c_int,
    rows: f64,
    width: f64,
    passes: *mut f64,
) -> f64 {
    let mut reads = 1.0f64;
    super::pg_call(|| {
        let (r, pa, _) = star_dim_bytes_and_reads(x, d, rows, width)?;
        reads = r;
        // SAFETY: `passes` is writable.
        unsafe { *passes = pa };
        Ok(())
    });
    reads
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_pass_cost(
    x: *const CSiftAggExt,
    children: *mut c_void,
    scan: f64,
    passes: *mut f64,
) -> f64 {
    let mut out_cost = -1.0f64;
    super::pg_call(|| {
        let n = list_len(children) as usize;
        let mut dims = [SiftRsStarDimPassIn {
            reads: 0.0,
            parts: 0.0,
            bytes: 0.0,
            reread_cost: 0.0,
        }; SIFT_STAR_MAX_DIMS];
        for (d, slot) in dims.iter_mut().enumerate().take(n) {
            let child = list_nth(children, d as c_int);
            let mut pi = [0u64; 6];
            let _ = leaf_q(4, child, pi.as_mut_ptr().cast(), 8);
            let (reads, parts, bytes) = star_dim_bytes_and_reads(
                x,
                d as c_int,
                f64::from_bits(pi[0]),
                (pi[1] as i64) as f64,
            )?;
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 7;
            ca.p[0] = child;
            leaf_op(21, &mut ca)?;
            *slot = SiftRsStarDimPassIn {
                reads,
                parts,
                bytes,
                reread_cost: f64::from_bits(ca.u[0]),
            };
        }
        let seq_cost = f64::from_bits(leaf_q(1, 1usize as *const c_void, ptr::null(), 7));
        let mut cost = 0.0f64;
        // SAFETY: `dims`, `passes`, `cost` are valid.
        if unsafe {
            sift_rs_star_pass_cost(dims.as_ptr(), n as u32, scan, seq_cost, passes, &mut cost)
        } {
            out_cost = cost;
        }
        Ok(())
    });
    out_cost
}

/* ---- 4. Rank Sort Plan Rewriter ---- */

fn rank_sort_ok(
    srt: *const c_void,
    child: *const c_void,
    pi: &[u64; 10],
    bound: bool,
    parallel: bool,
) -> Result<bool, SiftError> {
    let num_cols = pi[6] as i64 as c_int;
    let col_idx = pi[7] as usize as *const i16;
    let sort_ops = pi[8] as usize as *const u32;
    let colls = pi[9] as usize as *const u32;
    let mut keys_ok = (1..=RANK_MAX_KEYS).contains(&num_cols);
    let _ = srt;
    for i in 0..(num_cols.max(0) as usize) {
        if !keys_ok {
            break;
        }
        // SAFETY: `sort_ops` and `col_idx` have `num_cols` entries.
        let op = unsafe { *sort_ops.add(i) };
        let att = unsafe { *col_idx.add(i) };
        if op == 0 {
            keys_ok = false;
            break;
        }
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.p[0] = child.cast_mut();
        a.i[1] = i64::from(att);
        leaf_op(22, &mut a)?;
        if a.u[0] == 0 {
            keys_ok = false;
        }
    }
    let single_int_cmp = if keys_ok && num_cols == 1 {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        // SAFETY: `num_cols == 1`.
        a.u[0] = u64::from(unsafe { *sort_ops });
        // SAFETY: `num_cols == 1`.
        a.u[1] = u64::from(unsafe { *colls });
        leaf_op(22, &mut a)?;
        a.u[2] != 0
    } else {
        false
    };
    Ok(sift_rs_rank_sort_eligible(
        bound,
        parallel,
        f64::from_bits(pi[3]),
        SIFT_RANK_MIN_ROWS,
        num_cols,
        RANK_MAX_KEYS,
        keys_ok,
        single_int_cmp,
    ))
}

fn rank_walk_list(plans: *mut c_void, parallel: bool) -> Result<(), SiftError> {
    let n = list_len(plans);
    for i in 0..n {
        let p = list_nth(plans, i);
        let np = rank_walk(p, false, parallel)?;
        let _ = leaf_q(5, plans, np, 10 + i64::from(i));
    }
    Ok(())
}

fn rank_walk(p: *mut c_void, bound: bool, parallel: bool) -> Result<*mut c_void, SiftError> {
    if p.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut pi = [0u64; 10];
    let _ = leaf_q(5, p, pi.as_mut_ptr().cast(), 0);
    let tag = pi[5];
    let below = tag == 1 || (bound && matches!(tag, 2 | 3 | 4 | 5));
    let par = parallel || matches!(tag, 4 | 5);
    let lt = rank_walk(pi[0] as usize as *mut c_void, below, par)?;
    let _ = leaf_q(5, p, lt, 1);
    let rt = rank_walk(pi[1] as usize as *mut c_void, false, par)?;
    let _ = leaf_q(5, p, rt, 2);
    match tag {
        2 => {
            let sub = rank_walk(pi[6] as usize as *mut c_void, below, par)?;
            let _ = leaf_q(5, p, sub, 3);
        }
        6..=8 => rank_walk_list(pi[6] as usize as *mut c_void, par)?,
        9 => {
            if !lt.is_null() && rank_sort_ok(p, lt, &pi, bound, par)? {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 2;
                a.p[0] = p;
                leaf_op(22, &mut a)?;
                return Ok(a.p[1]);
            }
        }
        _ => {}
    }
    Ok(p)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rank_sorts(stmt: *mut c_void) {
    super::pg_call(|| {
        let mut si = [0u64; 3];
        let _ = leaf_q(5, stmt, si.as_mut_ptr().cast(), 4);
        let top = rank_walk(si[0] as usize as *mut c_void, false, false)?;
        let _ = leaf_q(5, stmt, top, 5);
        let subs = si[1] as usize as *mut c_void;
        let par_needed = si[2] != 0;
        let n = list_len(subs);
        for i in 0..n {
            let sp = list_nth(subs, i);
            let par = if par_needed && !sp.is_null() {
                let mut pi = [0u64; 10];
                let _ = leaf_q(5, sp, pi.as_mut_ptr().cast(), 0);
                pi[4] != 0
            } else {
                false
            };
            let nsp = rank_walk(sp, false, par)?;
            let _ = leaf_q(5, subs, nsp, 10 + i64::from(i));
        }
        Ok(())
    });
}
