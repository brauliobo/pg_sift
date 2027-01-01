#![cfg(feature = "host-pg")]
use crate::hooks::{sift_agg_par_add_rows, sift_agg_par_rows_serial_why, sift_agg_topn_desc, sift_gtopk_row_bytes};
use crate::ile::host_spec;
use crate::plan::abi::rewrite::{
    CAggPlan, F_EQSEL, REWRITE_TAG_VAR as TAG_VAR, SAGG_SRC_ATTR, SIFT_AGG_ROWS_ALL, SIFT_ROWS_MORSELS, SVD_PG_EXPR,
    agg_kind_reads_column, agg_spec_rows_fetch, zero_col,
};
use crate::plan::bridge::pg::{lappend, list_copy_head, list_make3, list_ptrs, make_var, tag_of};
use crate::plan::host::client::{field_pointer, read};
use crate::plan::host::fields::FD_SIFTORDEROPS_LEAD_ATT;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{invoke, rewrite as nodes, snapshot};
use crate::plan::rewrites::path_build::make_path_impl;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;

use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::INT4OID;
use sift_cost::plan_tail::rows_topn::{
    topn_heap_cost, topn_incremental_sort_first_input, topn_rows_path_prices, topn_rows_sizing,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
fn rows_sorted(
    planner: PgRef<'_, sys::PlannerInfo>,
    output: PgRef<'_, sys::RelOptInfo>,
    input: PgRef<'_, sys::Path>,
    tie_rows: f64,
) -> Result<*mut PgNode, SiftError> {
    let (root, out_rel, path) = (planner.as_ptr().cast(), output.as_ptr().cast(), input.as_ptr().cast());
    let spks = planner.sort_pathkeys().as_ptr();
    let lim = planner.limit_tuples().to_bits();
    let cnt = catalog::pathkeys_prefix(unsafe { PgRef::from_raw(spks.cast()) }, unsafe {
        PgRef::from_raw(input.pathkeys().as_ptr().cast())
    })?;
    if cnt.0 != 0 {
        return Ok(path);
    }
    let presorted = cnt.1 as i64 as i32;
    if presorted == 0 {
        return Ok(crate::plan::host::pg::sort_path(root, out_rel, path, spks.cast(), f64::from_bits(lim))?);
    }
    let sort = crate::plan::host::pg::incremental_sort(
        root,
        out_rel,
        path,
        spks.cast(),
        presorted as u64 as i64,
        f64::from_bits(lim),
    )?;
    let (first_rows, first_input) =
        topn_incremental_sort_first_input(input.startup_cost(), input.total_cost(), input.rows(), tie_rows);
    let width = input.pathtarget().map_or(0, |t| t.width() as u32 as u64);
    let wm = snapshot::planner_settings().work_mem as u64;
    let fc = catalog::sort_cost(root, first_input.to_bits(), first_rows.to_bits(), width, 0.0f64.to_bits(), wm, lim)?;
    let s1 = nodes::path_cost(unsafe { PgRef::from_raw(sort.cast()) });
    let ns = f64::from_bits(s1[1]).max(f64::from_bits(fc.0));
    let nt = f64::from_bits(s1[2]).max(f64::from_bits(fc.1) + input.total_cost() - first_input);
    set::path_cost(sort, ns.to_bits(), nt.to_bits());
    Ok(sort)
}
pub fn heap_fetch_cost(rel: PgRef<'_, sys::RelOptInfo>, rows: f64) -> Result<f64, SiftError> {
    let spc_rnd = f64::from_bits(catalog::page_costs(u64::from(rel.reltablespace()))?);
    let pages = f64::from(rel.pages());
    let fc = crate::plan::pb::read::sift_agg_fetch_cost(false);
    let cold = crate::plan::pb::core::sift_agg_cold_share(pages);
    Ok(rows * fc + cold * rows.min(pages) * spc_rnd)
}
fn fetch_cost(p: &CAggPlan, rows: f64) -> Result<f64, SiftError> {
    if !agg_spec_rows_fetch(&p.spec) {
        return Ok(0.0);
    }
    if p.is_table {
        let fc = crate::plan::pb::read::sift_agg_fetch_cost(true);
        Ok(rows * fc)
    } else {
        heap_fetch_cost(p.inputs().base.ok_or_else(|| SiftError::invariant("missing scan relation"))?, rows)
    }
}
pub(super) fn leading_attribute(p: &CAggPlan, table: bool) -> Result<i32, SiftError> {
    let Some(store) = p.inputs().store else { return Ok(0) };
    let ord = crate::pg::node_ptr(nodes::store_ops(store.as_ptr().cast())[1]);
    if ord.is_null() {
        return Ok(0);
    }
    let lf = field_pointer(ord, FD_SIFTORDEROPS_LEAD_ATT);
    Ok(invoke::int_u32_bool(lf, u64::from(p.relid), u64::from(table))? as i32)
}
fn worst_first(p: &CAggPlan) -> Result<bool, SiftError> {
    let lead = leading_attribute(p, p.is_table)?;
    let a1 = if p.spec.ntopk > 0 { p.spec.keys[p.spec.topk_item[0].pos as usize].attno } else { 0 };
    if lead <= 0 || a1 <= 0 || a1 == lead {
        return Ok(false);
    }
    let eq_d = catalog::equality_operator(u64::from(p.spec.topk_item[0].sortop))?;
    if eq_d.0 == 0 || eq_d.1 == 0 {
        return Ok(false);
    }
    let Some(base) = p.inputs().base else { return Ok(false) };
    let is_att = |n: PgRef<'_, sys::Node>| {
        n.cast::<sys::Var>().is_some_and(|v| {
            v.varno() as u32 == (base.relid() & 0xffff) && i32::from(v.varattno()) == lead && v.varlevelsup() == 0
        })
    };
    let mut bound = false;
    for ri in base.baserestrictinfo().of::<sys::RestrictInfo>() {
        let Some(op) = ri.clause().and_then(|e| e.node().cast::<sys::OpExpr>()) else { continue };
        let args = op.args();
        if args.len() == 2 && catalog::pg_try_cat_operator_info(u64::from(op.opno()))?.1 as u32 == F_EQSEL {
            let (Some(x), Some(y)) = (args.get(0), args.get(1)) else { continue };
            bound |= (is_att(x) && y.cast::<sys::Const>().is_some()) || (x.cast::<sys::Const>().is_some() && is_att(y));
        }
    }
    if !bound {
        return Ok(false);
    }
    let mut atts: [c_int; 2] = [lead, a1];
    crate::ile::util::rel_sorted_by_impl(p.relid, p.is_table, atts.as_mut_ptr().cast(), 2)
}
use super::topn_rows::sort_exprs_cost;
pub fn offset_rows(q: PgRef<'_, sys::Query>) -> f64 {
    q.limit_offset()
        .and_then(|n| n.cast::<sys::Const>())
        .filter(|c| !c.constisnull())
        .map_or(0.0, |c| c.constvalue() as i64 as f64)
}
fn rows_order_cost(p: &CAggPlan, bound: f64, kept: f64, fed: f64, page: f64) -> Result<f64, SiftError> {
    let (mut width, mut copied) = (8i32, 0usize);
    for i in 0..p.spec.keys.len() {
        let typ = p.spec.keys[i].typid;
        let ti = catalog::type_layout(u64::from(typ))?;
        let avg = ti.3 as i64 as i32;
        width += avg;
        if ti.1 == 0 {
            copied += ((avg.max(0) as usize) + 7) & !7;
        }
    }
    let settings = snapshot::planner_settings();
    let cpu_op = settings.operator_cost;
    let wm = settings.work_mem as u64;
    let budget = snapshot::planner_settings().work_budget as f64;
    if kept * (sift_gtopk_row_bytes(p.spec.keys.count() + 1, copied) as f64) > budget {
        let s = catalog::sort_cost(
            p.inputs().planner.ok_or_else(|| SiftError::invariant("missing row planner"))?.as_ptr().cast(),
            0.0f64.to_bits(),
            fed.to_bits(),
            width as u64,
            (cpu_op * f64::from(p.spec.ntopk - 1)).to_bits(),
            wm,
            (if p.spec.topk_ties { -1.0 } else { bound }).to_bits(),
        )?;
        return Ok(f64::from_bits(s.0));
    }
    let hc = topn_heap_cost(worst_first(p)?, cpu_op, bound, fed);
    let off_c = crate::plan::pb::cost_scan::sift_agg_topk_offset_cost(fed, bound, page);
    Ok(hc.max(cpu_op * fed * (page + 1.0).log2() + off_c))
}
pub fn rows_path(
    ap: &mut CAggPlan,
    k: u32,
    offered: f64,
    scan: f64,
    fed: f64,
    dims: PgListRef<'_, sift_pg_sys::pg::Node>,
    dims_startup: f64,
    dims_total: f64,
) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let planner = ap.inputs().planner.ok_or_else(|| SiftError::invariant("missing row planner"))?;
        let query = planner.parse().ok_or_else(|| SiftError::invariant("missing row query"))?;
        let root = planner.as_ptr();
        let sc = query.sort_clause();
        let tl = query.target_list().as_ptr();
        let spks = planner.sort_pathkeys().as_ptr();
        let order = if (ap.spec.ntopk as usize) < sc.len() {
            catalog::sort_pathkeys(root.cast(), list_copy_head(sc.as_ptr().cast(), ap.spec.ntopk)?, tl.cast())?
        } else {
            spks.cast()
        };
        let mut est_groups = 1.0f64;
        if ap.spec.topk_ties {
            let exprs = throwing::sort_expressions(list_copy_head(sc.as_ptr().cast(), ap.spec.ntopk)?, tl.cast())?;
            est_groups = f64::from_bits(catalog::estimate_groups(
                PgRef::from_raw(root.cast()),
                PgRef::from_raw(exprs.cast()),
                offered.to_bits(),
            )?);
        }
        let off = offset_rows(query);
        let (sz0, sz1, sz2, sz3) = topn_rows_sizing(k, offered, off, ap.spec.topk_ties, est_groups);
        ap.spec.topn_desc = sift_agg_topn_desc(planner, ap.spec.ntopk as i32)?.as_ptr().cast();
        let has_tests = !ap.tests.is_null() && dims.is_empty();
        let ex_c = if has_tests { crate::plan::unnest::exists::plan::unnest_exists_cost_inner(ap)? } else { 0.0 };
        let roc = rows_order_cost(ap, sz0, sz1, fed, sz2)?;
        let sec =
            sort_exprs_cost(ap.inputs().planner.ok_or_else(|| SiftError::invariant("missing row planner"))?, fed)?;
        let fc_unit = crate::plan::pb::read::sift_agg_fetch_cost(ap.is_table);
        let output = ap.inputs().output.ok_or_else(|| SiftError::invariant("missing row output"))?.as_ptr();
        let out3 = nodes::relation_cost(PgRef::from_raw(output.cast()));
        let cpu_tup = snapshot::planner_settings().tuple_cost;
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
        let gm = snapshot::plan_methods().group;
        let custom = make_path_impl(
            PgRef::from_raw(ap.out.cast()),
            PgRef::from_raw(gm.cast()),
            pr1,
            pr2,
            sz1,
            PgListRef::from_raw(order.cast()),
            PgListRef::NIL,
            PgListRef::from_raw(dims.as_ptr()),
        )?;
        let path = custom.as_ptr().cast();
        let has_morsels = ap
            .inputs()
            .store
            .is_some_and(|store| (nodes::features(store.as_ptr().cast())[1] as u8) & SIFT_ROWS_MORSELS != 0);
        let not_unnest = ap.spec.ext.is_null() || !((*ap.spec.ext).unnest);
        ap.spec.serial_because = if k != SIFT_AGG_ROWS_ALL && has_morsels && order == spks.cast() && not_unnest {
            let bscan = crate::plan::ir::emit_cost::plan_bound_scan(ap)?.map_or(ptr::null_mut(), |v| v.as_ptr().cast());
            invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64(
                sift_agg_par_add_rows as *mut PgNode,
                root.cast(),
                ap.rel.cast(),
                (&raw const ap.spec) as *mut PgNode,
                bscan,
                path,
                ap.scan_targets().as_ptr().cast(),
                pr0.to_bits(),
                dims_startup.to_bits(),
            )?
            .cast()
        } else {
            pg_try_call(|| sift_agg_par_rows_serial_why(root.cast(), ap.rel.cast(), !dims.is_empty()))?.cast()
        };
        crate::ile::util::force_price_impl(sift_pg_base::pg::planner::live(path)?)?;
        let pk = host_spec::spec_pack_impl(&raw const ap.spec)?;
        set::custom_private(path, list_make3(pk, ap.scan_targets().as_ptr().cast(), ptr::null_mut())?);
        let inputs = ap.inputs();
        let (Some(planner), Some(output)) = (inputs.planner, inputs.output) else {
            return Err(SiftError::invariant("incomplete row path"));
        };
        rows_sorted(planner, output, custom.path(), sz3)
    }
}
pub fn rows_add_impl(
    ap: &mut CAggPlan,
    k: u32,
    offered: f64,
    fed: f64,
    scan: f64,
    dims: PgListRef<'_, sift_pg_sys::pg::Node>,
    dims_startup: f64,
    dims_total: f64,
) -> Result<(), SiftError> {
    let (_, extra) = crate::plan::ir::emit_cost::star_pass_cost_impl(unsafe { ap.spec.ext.as_ref() }, dims, scan)?;
    if extra >= 0.0 {
        let rp = rows_path(ap, k, offered, scan, fed, dims, dims_startup + extra, dims_total + extra)?;
        let output = ap.inputs().output.ok_or_else(|| SiftError::invariant("missing row output"))?;
        crate::plan::host::pg::add_path(output.as_ptr().cast(), rp)?;
    }
    Ok(())
}
pub fn rows_scan_target(
    rel: PgRef<'_, sys::RelOptInfo>,
    ix: Option<PgRef<'_, sys::IndexOptInfo>>,
    sp: &CSiftAggSpec,
) -> Result<u64, SiftError> {
    if !agg_spec_rows_fetch(sp) {
        return Ok(crate::plan::host::client::fd_get(
            rel.as_ptr().cast(),
            crate::plan::host::fields::FD_RELOPTINFO_RELTARGET,
        ));
    }
    let mut exprs = ptr::null_mut::<PgNode>();
    let mut add = |col: CSiftAggCol| -> Result<(), SiftError> {
        if col.src != SAGG_SRC_ATTR || col.attno <= 0 {
            return Ok(());
        }
        let heap_att = ix.map_or(col.attno, |ix| ix.key_columns().get((col.attno - 1) as usize).unwrap_or_default());
        if heap_att <= 0 {
            return Ok(());
        }
        for e in list_ptrs(exprs.cast()) {
            if tag_of(e) == TAG_VAR && (read::var_attno(e) as i64 as i32) == heap_att {
                return Ok(());
            }
        }
        let relid = rel.relid() & 0xffff;
        exprs = lappend(exprs, make_var(relid, heap_att as i16, INT4OID, -1, 0, 0)?)?;
        Ok(())
    };
    for i in 0..sp.keys.len() {
        add(sp.keys[i])?;
    }
    for &a in &*sp.calls {
        if agg_kind_reads_column(a.kind) {
            add(a.arg)?;
            add(a.arg2)?;
            for c in 0..a.nxcols as usize {
                add(a.xcol[c])?;
            }
        }
    }
    for i in 0..sp.nderive as usize {
        let d = &sp.derive[i];
        if d.kind == SVD_PG_EXPR {
            let mut it: CSiftAggPgItem = sift_pg_base::zero::FromZeros::new_zeroed();
            crate::plan::expr::compile::pgexpr_item_at(sp, d.aux as c_int, &mut it)?;
            for k in 0..it.nin as usize {
                add(it.col[k])?;
            }
        } else {
            add(d.src)?;
            for c in 0..d.ncond as usize {
                add(d.cond[c])?;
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
                    add(c)?;
                }
            }
        }
        for i in 0..x.nrcol as usize {
            add(x.rcol[i])?;
        }
    }
    let pt = crate::plan::host::pg::make_or_copy(31, ptr::null_mut())?;
    set::target_exprs(pt, (exprs) as usize as u64);
    Ok((pt) as usize as u64)
}
