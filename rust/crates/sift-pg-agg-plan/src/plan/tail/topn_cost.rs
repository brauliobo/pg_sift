//! Rust implementation of `topn_rows` (`sift_agg_rows_*`,
//! `sift_agg_add_rows_paths`), replacing `src/host_pg/agg_plan_pl_topn_rows.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_SIFTORDEROPS_LEAD_ATT;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;

use sift_abi::pg::INT4OID;
use sift_cost::plan_tail::rows_topn::{
    topn_heap_cost, topn_incremental_sort_first_input, topn_rows_path_prices, topn_rows_sizing,
};
use sift_host::SiftError;

use crate::hooks::sift_gtopk_row_bytes;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::hooks::{
    sift_agg_par_add_rows, sift_agg_par_rows_serial_why, sift_agg_pgexpr_item, sift_agg_topn_desc,
};
use crate::ile::host_spec::sift_agg_spec_pack;
use crate::ile::util::{sift_agg_force_price, sift_agg_rel_sorted_by};
use crate::plan::abi::rewrite::{
    CAggPlan, F_EQSEL, SAGG_SRC_ATTR, SIFT_AGG_ROWS_ALL, SIFT_ROWS_MORSELS, SVD_PG_EXPR, TAG_CONST,
    TAG_OP_EXPR, TAG_VAR, agg_kind_reads_column, agg_spec_rows_fetch, zero_col,
};
use crate::plan::bridge::pg_ops::{
    lappend, list_copy_head, list_len, list_make3, list_nth, list_to_vec, make_var, tag_of,
};
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::ir::emit_cost::{sift_agg_plan_bound_scan, sift_agg_star_pass_cost};
use crate::plan::pb::core_bridge::sift_agg_cold_share;
use crate::plan::pb::cost_scan::sift_agg_topk_offset_cost;
use crate::plan::pb::read::sift_agg_fetch_cost;
use crate::plan::rewrites::path_build::make_path_impl;
use crate::plan::unnest::exists::plan::sift_agg_unnest_exists_cost;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

pub fn rows_sorted(root: u64, out_rel: u64, path: u64, tie_rows: f64) -> Result<u64, SiftError> {
    let spks = node_get(47, root, 2)[1];
    let p0 = node_get(51, path, 0);
    let lim = node_get(47, root, 5)[0];
    let cnt = pg_try(108, &[spks, p0[3]])?;
    if cnt[0] != 0 {
        return Ok(path);
    }
    let presorted = cnt[1] as i64 as i32;
    if presorted == 0 {
        return Ok(pg_try(97, &[root, out_rel, path, spks, lim, 0, 0])?[0]);
    }
    let sort = pg_try(97, &[root, out_rel, path, spks, presorted as u64, lim, 1])?[0];
    let p1 = node_get(51, path, 1);
    let (first_rows, first_input) = topn_incremental_sort_first_input(
        f64::from_bits(p1[1]),
        f64::from_bits(p1[2]),
        f64::from_bits(p1[0]),
        tie_rows,
    );
    let width = node_get(51, p0[2], 3)[1] as u32 as u64;
    let wm = node_get(55, 0, 0)[2];
    let fc = pg_try(
        125,
        &[
            root,
            first_input.to_bits(),
            first_rows.to_bits(),
            width,
            0.0f64.to_bits(),
            wm,
            lim,
        ],
    )?;
    let s1 = node_get(51, sort, 1);
    let ns = f64::from_bits(s1[1]).max(f64::from_bits(fc[0]));
    let nt = f64::from_bits(s1[2]).max(f64::from_bits(fc[1]) + f64::from_bits(p1[2]) - first_input);
    node_set(23, sort, 6, ns.to_bits(), nt.to_bits());
    Ok(sort)
}

pub fn heap_fetch_cost(rel: u64, rows: f64) -> Result<f64, SiftError> {
    let r2 = node_get(48, rel, 2);
    let spc_rnd = f64::from_bits(pg_try(114, &[r2[2] >> 32])?[0]);
    let pages = r2[3] as f64;
    let fc = f64::from_bits(try_fn(51, sift_agg_fetch_cost as *mut c_void, &[0])?[0]);
    let cold =
        f64::from_bits(try_fn(50, sift_agg_cold_share as *mut c_void, &[pages.to_bits()])?[0]);
    Ok(rows * fc + cold * rows.min(pages) * spc_rnd)
}

fn fetch_cost(p: &CAggPlan, rows: f64) -> Result<f64, SiftError> {
    if !agg_spec_rows_fetch(&p.spec) {
        return Ok(0.0);
    }
    if p.is_table {
        let fc = f64::from_bits(try_fn(51, sift_agg_fetch_cost as *mut c_void, &[1])?[0]);
        Ok(rows * fc)
    } else {
        heap_fetch_cost(p2u(p.rel), rows)
    }
}

fn is_att(n: u64, relid: u32, att: i32) -> bool {
    if tag_of(n) != TAG_VAR {
        return false;
    }
    let v0 = node_get(11, n, 0);
    (v0[0] as u32) == relid && (v0[1] as i64 as i32) == att && (v0[2] as u32) == 0
}

fn worst_first(p: &CAggPlan) -> Result<bool, SiftError> {
    let lead = if !p.ops.is_null() {
        let ord = node_get(54, p2u(p.ops), 0)[1];
        if ord != 0 {
            let lf = u2p(fd_get(u2p(ord), FD_SIFTORDEROPS_LEAD_ATT));
            try_fn(71, lf, &[u64::from(p.relid), u64::from(p.is_table)])?[0] as i64 as i32
        } else {
            0
        }
    } else {
        0
    };
    let a1 = if p.spec.ntopk > 0 {
        unsafe { (*p.spec.key.add(p.spec.topk_item[0].pos as usize)).attno }
    } else {
        0
    };
    if lead <= 0 || a1 <= 0 || a1 == lead {
        return Ok(false);
    }
    let eq_d = pg_try(75, &[u64::from(p.spec.topk_item[0].sortop)])?;
    if eq_d[0] == 0 || eq_d[1] == 0 {
        return Ok(false);
    }
    let r0 = node_get(48, p2u(p.rel), 0);
    let relid = (r0[0] & 0xFFFF) as u32;
    let mut bound = false;
    for ri in list_to_vec(r0[3])? {
        let op = node_get(44, ri, 0)[0];
        if tag_of(op) != TAG_OP_EXPR {
            continue;
        }
        let eo = node_get(14, op, 0);
        if list_len(eo[3]) == 2 && pg_try(71, &[eo[0], 0, 0])?[1] as u32 == F_EQSEL {
            let x0 = list_nth(eo[3], 0)?;
            let x1 = list_nth(eo[3], 1)?;
            bound |= (is_att(x0, relid, lead) && tag_of(x1) == TAG_CONST)
                || (tag_of(x0) == TAG_CONST && is_att(x1, relid, lead));
        }
    }
    if !bound {
        return Ok(false);
    }
    let atts: [c_int; 2] = [lead, a1];
    Ok(try_fn(
        17,
        sift_agg_rel_sorted_by as *mut c_void,
        &[
            u64::from(p.relid),
            u64::from(p.is_table),
            p2u(atts.as_ptr()),
            2,
        ],
    )?[0]
        != 0)
}

use super::topn_rows::sort_exprs_cost;

pub fn offset_rows(q: u64) -> f64 {
    let off = node_get(1, q, 2)[3];
    if off != 0 && tag_of(off) == TAG_CONST {
        let k = node_get(13, off, 0);
        if ((k[2] >> 32) & 1) == 0 {
            return (k[3] as i64) as f64;
        }
    }
    0.0
}

fn rows_order_cost(
    p: &CAggPlan,
    bound: f64,
    kept: f64,
    fed: f64,
    page: f64,
) -> Result<f64, SiftError> {
    let mut width = 8i32;
    let mut copied = 0usize;
    for i in 0..p.spec.nkeys as usize {
        let typ = unsafe { (*p.spec.key.add(i)).typid };
        let ti = pg_try(81, &[u64::from(typ)])?;
        let avg = ti[3] as i64 as i32;
        width += avg;
        if ti[1] == 0 {
            copied += ((avg.max(0) as usize) + 7) & !7;
        }
    }
    let g0 = node_get(55, 0, 0);
    let cpu_op = f64::from_bits(g0[0]);
    let wm = g0[2];
    let budget = node_get(55, 0, 1)[2] as f64;
    if kept * (sift_gtopk_row_bytes(p.spec.nkeys + 1, copied) as f64) > budget {
        let s = pg_try(
            125,
            &[
                p2u(p.root),
                0.0f64.to_bits(),
                fed.to_bits(),
                width as u64,
                (cpu_op * f64::from(p.spec.ntopk - 1)).to_bits(),
                wm,
                (if p.spec.topk_ties { -1.0 } else { bound }).to_bits(),
            ],
        )?;
        return Ok(f64::from_bits(s[0]));
    }
    let hc = topn_heap_cost(worst_first(p)?, cpu_op, bound, fed);
    let off_c = f64::from_bits(
        try_fn(
            53,
            sift_agg_topk_offset_cost as *mut c_void,
            &[fed.to_bits(), bound.to_bits(), page.to_bits()],
        )?[0],
    );
    Ok(hc.max(cpu_op * fed * (page + 1.0).log2() + off_c))
}

#[allow(clippy::too_many_arguments)]
pub fn rows_path(
    p: *mut CAggPlan,
    k: u32,
    offered: f64,
    scan: f64,
    fed: f64,
    dims: u64,
    dims_startup: f64,
    dims_total: f64,
) -> Result<u64, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let root = p2u(ap.root);
    let parse = node_get(47, root, 0)[0];
    let sc = node_get(1, parse, 2)[1];
    let tl = node_get(1, parse, 0)[3];
    let spks = node_get(47, root, 2)[1];
    let order = if ap.spec.ntopk < list_len(sc) {
        pg_try(103, &[root, list_copy_head(sc, ap.spec.ntopk)?, tl, 5])?[0]
    } else {
        spks
    };
    let mut est_groups = 1.0f64;
    if ap.spec.topk_ties {
        let mut exprs = 0u64;
        for sgc in list_to_vec(list_copy_head(sc, ap.spec.ntopk)?)? {
            exprs = lappend(exprs, pg_try(57, &[sgc, tl, 0, 0])?[0])?;
        }
        est_groups = f64::from_bits(pg_try(103, &[root, exprs, offered.to_bits(), 8])?[0]);
    }
    let off = offset_rows(parse);
    let (sz0, sz1, sz2, sz3) = topn_rows_sizing(k, offered, off, ap.spec.topk_ties, est_groups);
    ap.spec.topn_desc = u2p(try_fn(
        26,
        sift_agg_topn_desc as *mut c_void,
        &[root, ap.spec.ntopk as u64],
    )?[0]);
    let has_tests = !ap.tests.is_null() && dims == 0;
    let ex_c = if has_tests {
        f64::from_bits(try_fn(41, sift_agg_unnest_exists_cost as *mut c_void, &[p2u(p)])?[0])
    } else {
        0.0
    };
    let roc = rows_order_cost(ap, sz0, sz1, fed, sz2)?;
    let sec = sort_exprs_cost(root, fed)?;
    let fc_unit = f64::from_bits(
        try_fn(
            51,
            sift_agg_fetch_cost as *mut c_void,
            &[u64::from(ap.is_table)],
        )?[0],
    );
    let out3 = node_get(48, p2u(ap.out), 3);
    let cpu_tup = f64::from_bits(node_get(55, 0, 0)[1]);
    let fc_tot = fetch_cost(ap, (sz1 - off).max(0.0))?;
    let (pr0, pr1, pr2) = topn_rows_path_prices(
        scan,
        ex_c,
        ap.spec.key_share,
        has_tests,
        roc,
        sec,
        fc_unit,
        sz0,
        sz1,
        f64::from_bits(out3[2]),
        f64::from_bits(out3[3]),
        cpu_tup,
        fc_tot,
        dims_startup,
        dims_total,
    );
    let gm = node_get(55, 0, 4)[0];
    let path = make_path_impl(p2u(ap.out), gm, pr1, pr2, sz1, order, 0, dims)?;
    let has_morsels =
        !ap.ops.is_null() && ((node_get(54, p2u(ap.ops), 1)[1] as u8) & SIFT_ROWS_MORSELS) != 0;
    let not_unnest = ap.spec.ext.is_null() || !unsafe { (*ap.spec.ext).unnest };
    ap.spec.serial_because = if k != SIFT_AGG_ROWS_ALL && has_morsels && order == spks && not_unnest
    {
        let bscan = try_fn(21, sift_agg_plan_bound_scan as *mut c_void, &[p2u(p)])?[0];
        u2p(try_fn(
            85,
            sift_agg_par_add_rows as *mut c_void,
            &[
                root,
                p2u(ap.rel),
                p2u(&raw const ap.spec),
                bscan,
                path,
                p2u(ap.scan_tlist),
                pr0.to_bits(),
                dims_startup.to_bits(),
            ],
        )?[0])
    } else {
        u2p(try_fn(
            24,
            sift_agg_par_rows_serial_why as *mut c_void,
            &[root, p2u(ap.rel), u64::from(dims != 0)],
        )?[0])
    };
    let _ = try_fn(31, sift_agg_force_price as *mut c_void, &[path])?;
    let pk = try_fn(
        21,
        sift_agg_spec_pack as *mut c_void,
        &[p2u(&raw const ap.spec)],
    )?[0];
    node_set(23, path, 8, list_make3(pk, p2u(ap.scan_tlist), 0)?, 0);
    rows_sorted(root, p2u(ap.out), path, sz3)
}

#[allow(clippy::too_many_arguments)]
pub fn rows_add_impl(
    p: *mut CAggPlan,
    k: u32,
    offered: f64,
    fed: f64,
    scan: f64,
    dims: u64,
    dims_startup: f64,
    dims_total: f64,
) -> Result<(), SiftError> {
    let mut passes = 1.0f64;
    // SAFETY: `p` is valid.
    let (ext, out_rel) = unsafe { (p2u((*p).spec.ext), p2u((*p).out)) };
    let extra = f64::from_bits(
        try_fn(
            48,
            sift_agg_star_pass_cost as *mut c_void,
            &[ext, dims, scan.to_bits(), p2u(&raw mut passes)],
        )?[0],
    );
    if extra >= 0.0 {
        let rp = rows_path(
            p,
            k,
            offered,
            scan,
            fed,
            dims,
            dims_startup + extra,
            dims_total + extra,
        )?;
        let _ = pg_try(103, &[out_rel, rp, 0, 0])?;
    }
    Ok(())
}

fn rows_target_add(
    rel: u64,
    ix: u64,
    col: CSiftAggCol,
    target_exprs: &mut u64,
) -> Result<(), SiftError> {
    let heap_att = if col.src == SAGG_SRC_ATTR && col.attno > 0 {
        if ix != 0 {
            let i0 = node_get(50, ix, 0);
            if col.attno <= (i0[1] & 0xFFFF) as i32 {
                let ik = node_get(50, ix, 1)[0];
                // SAFETY: `col.attno - 1 < ncolumns`.
                unsafe { *u2p::<c_int>(ik).add((col.attno - 1) as usize) }
            } else {
                0
            }
        } else {
            col.attno
        }
    } else {
        0
    };
    if heap_att <= 0 {
        return Ok(());
    }
    for e in list_to_vec(*target_exprs)? {
        if tag_of(e) == TAG_VAR && (node_get(11, e, 0)[1] as i64 as i32) == heap_att {
            return Ok(());
        }
    }
    let relid = (node_get(48, rel, 0)[0] & 0xFFFF) as u32;
    *target_exprs = lappend(
        *target_exprs,
        make_var(relid, heap_att as i16, INT4OID, -1, 0, 0)?,
    )?;
    Ok(())
}

pub fn rows_scan_target(rel: u64, ix: u64, spec: *const CSiftAggSpec) -> Result<u64, SiftError> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if !agg_spec_rows_fetch(sp) {
        return Ok(node_get(48, rel, 2)[0]);
    }
    let mut exprs = 0u64;
    for i in 0..sp.nkeys as usize {
        rows_target_add(rel, ix, unsafe { *sp.key.add(i) }, &mut exprs)?;
    }
    for j in 0..sp.naggs as usize {
        let a = unsafe { *sp.agg.add(j) };
        if agg_kind_reads_column(a.kind) {
            rows_target_add(rel, ix, a.arg, &mut exprs)?;
            rows_target_add(rel, ix, a.arg2, &mut exprs)?;
            for c in 0..a.nxcols as usize {
                rows_target_add(rel, ix, a.xcol[c], &mut exprs)?;
            }
        }
    }
    for i in 0..sp.nderive as usize {
        let d = &sp.derive[i];
        if d.kind == SVD_PG_EXPR {
            let mut it: CSiftAggPgItem = unsafe { MaybeUninit::zeroed().assume_init() };
            let _ = try_fn(
                33,
                sift_agg_pgexpr_item as *mut c_void,
                &[p2u(spec), p2u(d), p2u(&raw mut it)],
            )?;
            for k in 0..it.nin as usize {
                rows_target_add(rel, ix, it.col[k], &mut exprs)?;
            }
        } else {
            rows_target_add(rel, ix, d.src, &mut exprs)?;
            for c in 0..d.ncond as usize {
                rows_target_add(rel, ix, d.cond[c], &mut exprs)?;
            }
        }
    }
    if !sp.ext.is_null() {
        let x = unsafe { &*sp.ext };
        for d in 0..x.ndims as usize {
            for k in 0..x.dim[d].nkeys as usize {
                if x.dim[d].fsrc[k] == SAGG_SRC_ATTR && x.dim[d].fatt[k] > 0 {
                    let mut c = zero_col();
                    c.src = SAGG_SRC_ATTR;
                    c.attno = x.dim[d].fatt[k];
                    rows_target_add(rel, ix, c, &mut exprs)?;
                }
            }
        }
        for i in 0..x.nrcol as usize {
            rows_target_add(rel, ix, x.rcol[i], &mut exprs)?;
        }
    }
    let pt = pg_try(21, &[31, 0])?[0];
    node_set(23, pt, 11, exprs, 0);
    Ok(pt)
}
