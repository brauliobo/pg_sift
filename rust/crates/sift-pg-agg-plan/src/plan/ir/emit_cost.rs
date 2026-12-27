//! Rust replacement for `plan_emit.c`:
//! Top-level `plan_statement` CTE trial orchestration, partitioned/table/index scan
//! pricing, star-join pass costing, and rank-sort plan rewriting.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use sift_host::SiftError;

use crate::hooks::sift_f2d_granule_rows;
use crate::plan::abi::star::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR};
use crate::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan,
    sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use crate::plan::cte::trial::sift_rs_rank_sort_eligible;
use crate::plan::star::exec::{sift_star_dense_est, sift_star_table_est};
use crate::plan::star::row::sift_star_int_width;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::plan_star::CSiftStarShape;

use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::sift_agg_rel_card_view;
use crate::plan::bridge::support::sift_star_chunks;
use crate::plan::bridge::support::sift_star_parts_split;
use crate::plan::bridge::support::sift_store_ops_for_oid;
use crate::plan::scope::scan_shell::{sift_star_cls_of_type, sift_star_shape_of};
use crate::plan::star::run_exports::sift_agg_star_budget;

use crate::plan::ir::emit::*;
/* ---- 2. Partitioned Scan Pricing ---- */

fn leaves_alike(
    p: *const c_void,
    part_leaves: *const sift_abi::PgList,
    n: c_int,
) -> Result<bool, SiftError> {
    let lead = list_nth(part_leaves.cast(), 0);
    let m0 = leaf_q(7, p, lead, 0);
    let oid0 = (m0 >> 32) as u32;
    let tbl0 = (m0 & 1) != 0;
    let nc0 = ((m0 >> 8) & 0xff) as i32;
    let nkc0 = ((m0 >> 16) & 0xff) as i32;
    // SAFETY: pure lookup.
    let ops0 = unsafe { sift_store_ops_for_oid(oid0, tbl0) };
    for k in 0..n {
        let leaf = list_nth(part_leaves.cast(), k);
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
            let mut a = planner::AggTopAttnoOf::default();
            a.arg0 = p.cast_mut();
            a.arg1 = rel;
            a.number1 = k as i64;
            a.execute()?;
            Ok(a.number1)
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
    let mut a = planner::AggSpecOfSource::default();

    a.arg0 = p.cast_mut();
    a.arg1 = leaf;
    a.arg2 = core::ptr::from_mut(out).cast();
    a.number1 = i64::from(k);
    a.number2 = i64::from(kind);
    a.value0 = groups.to_bits();
    a.execute()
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
    let part_leaves = pi[3] as usize as *const sift_abi::PgList;
    let n = list_len(part_leaves.cast());
    let alike = n > 8 && leaves_alike(p, part_leaves, n)?;
    // SAFETY: `p` has `spec` embedded — check `sift_agg_part_prune_at_start` via leaf or query?
    // Use op 21 sub 2 only when start_prune is true; read start_prune via `sift_agg_part_prune_at_start`!
    let start_prune = leaf_q(6, p, ptr::null(), 8) != 0;
    let prune_share = if start_prune {
        let mut a = planner::AggPartPruneStartShare::default();

        a.arg0 = p.cast_mut();
        a.number1 = i64::from(n);
        a.execute()?;
        f64::from_bits(a.value0)
    } else {
        1.0
    };
    let mut leaves = vec![SiftRsPartLeafPrice::default(); n.max(0) as usize];
    if alike {
        let (mut min_i, mut max_i, med_i) = (0, 0, n / 2);
        let (mut min_t, mut max_t) = (-1.0f64, -1.0f64);
        for k in 0..n {
            let leaf = list_nth(part_leaves.cast(), k);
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
            list_nth(part_leaves.cast(), min_i),
            min_i,
            kind,
            groups,
            &mut leaves[min_i as usize],
        )?;
        if med_i != min_i && med_i != max_i {
            price_leaf_one(
                p,
                list_nth(part_leaves.cast(), med_i),
                med_i,
                kind,
                groups,
                &mut leaves[med_i as usize],
            )?;
        }
        if max_i != min_i {
            price_leaf_one(
                p,
                list_nth(part_leaves.cast(), max_i),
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
                list_nth(part_leaves.cast(), k),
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

pub unsafe extern "C" fn sift_agg_partition_rows_cost(p: *const c_void, total: *mut f64) -> f64 {
    let mut rows = 0.0f64;
    crate::plan::bridge::support::pg_call(|| {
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
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::AggAggPrice::default();

        a.arg0 = p;
        a.value0 = 1;
        a.execute()?;
        out = a.arg1;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_read_share(p: *const c_void, join_rows: f64) -> f64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut pi = [0u64; 16];
        let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
        let mut read = 1.0f64;
        let key_runs = pi[8] as i64 as i32;
        let key_share = f64::from_bits(pi[9]);
        if key_runs > 0 {
            let v = sift_agg_rel_card_view(pi[6] as u32, pi[5] != 0);
            let granules = if !v.is_null() {
                (*v).total_granules.max(1) as f64
            } else {
                let gr = sift_f2d_granule_rows() as f64;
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

            pg_result(ptr::null_mut(), || {
                let mut a = planner::AggScopePlanRouteShare::default();

                a.arg0 = p.cast_mut();
                a.value0 = (join_rows / denom).min(1.0).to_bits();
                a.execute()?;
                rshare = f64::from_bits(a.value0);
                Ok(())
            });

            read = read.min(rshare);
        }
        read
    }
}

pub unsafe extern "C" fn sift_agg_plan_rows_scan_price(p: *const c_void, join_rows: f64) -> f64 {
    let mut pi = [0u64; 16];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    crate::plan::bridge::support::pg_call(|| {
        if pi[3] != 0 {
            let _ = sum_leaves_rs(p, 1, 0.0, &mut open, &mut scan)?;
        } else {
            let mut a = planner::AggRowsSourceScanPrice::default();

            a.arg0 = p.cast_mut();
            a.value2 = 0;
            a.execute()?;
            open = f64::from_bits(a.value0);
            scan = f64::from_bits(a.value1);
        }
        Ok(())
    });
    // SAFETY: `p` is valid.
    open + (scan - open) * unsafe { sift_agg_plan_read_share(p, join_rows) }
}

pub unsafe extern "C" fn sift_agg_plan_scan_cost(
    p: *mut c_void,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut pi = [0u64; 16];
        let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
        crate::plan::bridge::support::pg_call(|| {
            if pi[3] != 0 {
                let _ = sum_leaves_rs(p, 0, groups, startup, total)?;
            } else {
                let mut a = planner::AggRowsSourceScanPrice::default();

                a.arg0 = p;
                a.value0 = groups.to_bits();
                a.value2 = 1;
                a.execute()?;

                *startup = f64::from_bits(a.value0);
                *total = f64::from_bits(a.value1);
            }
            if pi[7] != 0 {
                let mut ta = planner::AggTextCost::default();

                ta.arg0 = p;
                ta.execute()?;
                let touch = f64::from_bits(ta.value0);
                let tc = f64::from_bits(ta.value1);
                *total = (*total * touch + tc).max(*startup);
            }
            Ok(())
        });
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut sh: CSiftStarShape = core::mem::zeroed();
        sh.mode = mode;
        sh.nkeys = 1;
        sh.npay = npay;
        sh.budget = budget;
        sh.lo_inc = true;
        sh.hi_inc = true;
        sh.kcls[0] = sift_star_cls_of_type(ktype);
        for (c, &pt) in sift_pg_base::guard::opt_slice(ptypes, npay as usize)
            .iter()
            .enumerate()
        {
            sh.pcls[c] = sift_star_cls_of_type(pt);
            sh.pwidth[c] = sift_star_int_width(pt);
        }
        let strs = star_str_bytes(&sh, width);
        sift_star_dense_est(&sh, rows, span, strs)
    }
}

fn star_dim_bytes_and_reads(
    x: *const CSiftAggExt,
    d: c_int,
    rows: f64,
    width: f64,
) -> Result<(f64, f64, f64), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ndims, span) = ((*x).ndims, (*x).dim[d as usize].span);
        let budget = sift_agg_star_budget(ndims);
        let mut la = planner::Limit::default();

        la.execute()?;
        let maxparts = la.value0 as f64;
        let mut sh: CSiftStarShape = core::mem::zeroed();
        sift_star_shape_of(x, d, budget, &mut sh);
        let strs = star_str_bytes(&sh, width);
        let mut bytes = if span > 0.0 {
            sift_star_dense_est(&sh, rows, span, strs)
        } else {
            -1.0
        };
        if bytes < 0.0 {
            bytes = sift_star_table_est(&sh, rows, strs);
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
                while parts < maxparts
                    && sift_star_table_est(&sh, rows / parts, strs) > (budget as f64) / 2.0
                {
                    parts *= 2.0;
                }
                passes = parts;
            }
        }
        Ok((1.0, passes, bytes))
    }
}

pub unsafe extern "C" fn sift_agg_star_reads(
    x: *const CSiftAggExt,
    d: c_int,
    rows: f64,
    width: f64,
    passes: *mut f64,
) -> f64 {
    let mut reads = 1.0f64;
    crate::plan::bridge::support::pg_call(|| {
        let (r, pa, _) = star_dim_bytes_and_reads(x, d, rows, width)?;
        reads = r;
        // SAFETY: `passes` is writable.
        unsafe { *passes = pa };
        Ok(())
    });
    reads
}

pub unsafe extern "C" fn sift_agg_star_pass_cost(
    x: *const CSiftAggExt,
    children: *mut sift_abi::PgList,
    scan: f64,
    passes: *mut f64,
) -> f64 {
    let mut out_cost = -1.0f64;
    crate::plan::bridge::support::pg_call(|| {
        let n = list_len(children.cast()) as usize;
        let mut dims = [SiftRsStarDimPassIn {
            reads: 0.0,
            parts: 0.0,
            bytes: 0.0,
            reread_cost: 0.0,
        }; SIFT_STAR_MAX_DIMS];
        for (d, slot) in dims.iter_mut().enumerate().take(n) {
            let child = list_nth(children.cast(), d as c_int);
            let mut pi = [0u64; 6];
            let _ = leaf_q(4, child, pi.as_mut_ptr().cast(), 8);
            let (reads, parts, bytes) = star_dim_bytes_and_reads(
                x,
                d as c_int,
                f64::from_bits(pi[0]),
                (pi[1] as i64) as f64,
            )?;
            let mut ca = planner::StripDisableCost::default();

            ca.arg0 = child;
            ca.execute()?;
            *slot = SiftRsStarDimPassIn {
                reads,
                parts,
                bytes,
                reread_cost: f64::from_bits(ca.value0),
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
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
            let (op, att) = (*sort_ops.add(i), *col_idx.add(i));
            if op == 0 {
                keys_ok = false;
                break;
            }
            let mut a = planner::GetTleByResno::default();

            a.arg0 = child.cast_mut();
            a.number1 = i64::from(att);
            a.execute()?;
            if a.value0 == 0 {
                keys_ok = false;
            }
        }
        let single_int_cmp = if keys_ok && num_cols == 1 {
            let mut a = planner::PrepareSortSupportFromOrderingOp::default();

            a.value0 = u64::from(*sort_ops);
            a.value1 = u64::from(*colls);
            a.execute()?;
            a.value2 != 0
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
}

fn rank_walk_list(plans: *mut sift_abi::PgList, parallel: bool) -> Result<(), SiftError> {
    let n = list_len(plans.cast());
    for i in 0..n {
        let p = list_nth(plans.cast(), i);
        let np = rank_walk(p, false, parallel)?;
        let _ = leaf_q(5, plans.cast(), np, 10 + i64::from(i));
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
        6..=8 => rank_walk_list(pi[6] as usize as *mut sift_abi::PgList, par)?,
        9 => {
            if !lt.is_null() && rank_sort_ok(p, lt, &pi, bound, par)? {
                let mut a = planner::MakeNode::default();

                a.arg0 = p;
                a.execute()?;
                return Ok(a.arg1);
            }
        }
        _ => {}
    }
    Ok(p)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rank_sorts(stmt: *mut c_void) {
    crate::plan::bridge::support::pg_call(|| {
        let mut si = [0u64; 3];
        let _ = leaf_q(5, stmt, si.as_mut_ptr().cast(), 4);
        let top = rank_walk(si[0] as usize as *mut c_void, false, false)?;
        let _ = leaf_q(5, stmt, top, 5);
        let subs = si[1] as usize as *mut sift_abi::PgList;
        let par_needed = si[2] != 0;
        let n = list_len(subs.cast());
        for i in 0..n {
            let sp = list_nth(subs.cast(), i);
            let par = if par_needed && !sp.is_null() {
                let mut pi = [0u64; 10];
                let _ = leaf_q(5, sp, pi.as_mut_ptr().cast(), 0);
                pi[4] != 0
            } else {
                false
            };
            let nsp = rank_walk(sp, false, par)?;
            let _ = leaf_q(5, subs.cast(), nsp, 10 + i64::from(i));
        }
        Ok(())
    });
}
