#![cfg(feature = "host-pg")]
use crate::hooks::sift_gtopk_row_bytes;
use crate::hooks::{
    sift_agg_par_add_rows, sift_agg_par_rows_serial_why, sift_agg_pgexpr_item, sift_agg_topn_desc,
};
use crate::ile::host_spec;
use crate::ile::util::{sift_agg_force_price, sift_agg_rel_sorted_by};
use crate::plan::abi::rewrite::{
    CAggPlan, F_EQSEL, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SAGG_SRC_ATTR,
    SIFT_AGG_ROWS_ALL, SIFT_ROWS_MORSELS, SVD_PG_EXPR, TAG_OPER_EXPR, agg_kind_reads_column,
    agg_spec_rows_fetch, zero_col,
};
use crate::plan::bridge::pg::{
    lappend, list_copy_head, list_len, list_make3, list_nth, list_to_vec, make_var, tag_of,
};
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::read;
use crate::plan::host::fields::FD_SIFTORDEROPS_LEAD_ATT;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::snapshot;
use crate::plan::ir::emit_cost::{sift_agg_plan_bound_scan, sift_agg_star_pass_cost};
use crate::plan::pb::core::sift_agg_cold_share;
use crate::plan::pb::cost_scan::sift_agg_topk_offset_cost;
use crate::plan::rewrites::path_build::{MakePathImplArgs, make_path_impl};
use crate::plan::unnest::exists::plan::sift_agg_unnest_exists_cost;
use core::ffi::c_int;
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::INT4OID;
use sift_cost::plan_tail::rows_topn::{
    TopnRowsPathPricesArgs, topn_heap_cost, topn_incremental_sort_first_input,
    topn_rows_path_prices, topn_rows_sizing,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_base::guard;
pub fn rows_sorted(
    root: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
    path: *mut sift_abi::PgNode,
    tie_rows: f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let spks = read::planner_sort_keys(root).cast::<c_void>();
    let p0 = nodes::path(path.cast());
    let lim = nodes::planner_limits(root.cast())[0];
    let cnt = catalog::pathkeys_prefix(spks.cast(), p0[3] as usize as *mut sift_abi::PgNode)?;
    if cnt.0 != 0 {
        return Ok(path);
    }
    let presorted = cnt.1 as i64 as i32;
    if presorted == 0 {
        return Ok(catalog::sort_path(root, out_rel, path, spks.cast(), lim)?);
    }
    let sort = catalog::incremental_sort(root, out_rel, path, spks.cast(), presorted as u64, lim)?;
    let p1 = nodes::path_cost(path.cast());
    let (first_rows, first_input) = topn_incremental_sort_first_input(
        f64::from_bits(p1[1]),
        f64::from_bits(p1[2]),
        f64::from_bits(p1[0]),
        tie_rows,
    );
    let width = nodes::path_target(p0[2] as *const _)[1] as u32 as u64;
    let wm = snapshot::planner_settings().work_mem as u64;
    let fc = catalog::sort_cost(
        root,
        first_input.to_bits(),
        first_rows.to_bits(),
        width,
        0.0f64.to_bits(),
        wm,
        lim,
    )?;
    let s1 = nodes::path_cost(sort.cast());
    let ns = f64::from_bits(s1[1]).max(f64::from_bits(fc.0));
    let nt = f64::from_bits(s1[2]).max(f64::from_bits(fc.1) + f64::from_bits(p1[2]) - first_input);
    set::path_cost(sort, ns.to_bits(), nt.to_bits());
    Ok(sort)
}
pub fn heap_fetch_cost(rel: *mut sift_abi::PgNode, rows: f64) -> Result<f64, SiftError> {
    let r2 = nodes::relation_target(rel);
    let spc_rnd = f64::from_bits(catalog::page_costs(r2[2] >> 32)?);
    let pages = r2[3] as f64;
    let fc = crate::plan::pb::read::sift_agg_fetch_cost(false);
    let cold = f64::from_bits(invoke::f64_f64(
        sift_agg_cold_share as *mut sift_abi::PgNode,
        pages.to_bits(),
    )?);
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
        heap_fetch_cost(p.rel.cast(), rows)
    }
}
fn is_att(n: *mut sift_abi::PgNode, relid: u32, att: i32) -> bool {
    if tag_of(n) != TAG_VAR {
        return false;
    }
    let v0 = nodes::var(n);
    (v0[0] as u32) == relid && (v0[1] as i64 as i32) == att && (v0[2] as u32) == 0
}
fn worst_first(p: &CAggPlan) -> Result<bool, SiftError> {
    let lead = if !p.ops.is_null() {
        let ord = nodes::store_ops(p.ops.cast())[1] as usize as *mut sift_abi::PgNode;
        if !ord.is_null() {
            let lf = field_pointer(ord, FD_SIFTORDEROPS_LEAD_ATT);
            invoke::int_u32_bool(lf, u64::from(p.relid), u64::from(p.is_table))? as i64 as i32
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
    let eq_d = catalog::equality_operator(u64::from(p.spec.topk_item[0].sortop))?;
    if eq_d.0 == 0 || eq_d.1 == 0 {
        return Ok(false);
    }
    let r0 = nodes::relation(p.rel.cast());
    let relid = (r0[0] & 0xFFFF) as u32;
    let mut bound = false;
    for ri in list_to_vec(r0[3] as usize as *mut sift_abi::PgList)? {
        let op = nodes::restriction(ri)[0] as usize as *mut sift_abi::PgNode;
        if tag_of(op) != TAG_OPER_EXPR {
            continue;
        }
        let eo = nodes::operator(op);
        if list_len(eo[3] as usize as *mut sift_abi::PgNode) == 2
            && catalog::pg_try_cat_operator_info(eo[0])?.1 as u32 == F_EQSEL
        {
            let x0 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
            let x1 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
            bound |= (is_att(x0.cast(), relid, lead) && tag_of(x1.cast()) == TAG_CONST)
                || (tag_of(x0.cast()) == TAG_CONST && is_att(x1.cast(), relid, lead));
        }
    }
    if !bound {
        return Ok(false);
    }
    let atts: [c_int; 2] = [lead, a1];
    Ok(invoke::bool_u32_bool_ptr_int(
        sift_agg_rel_sorted_by as *mut sift_abi::PgNode,
        u64::from(p.relid),
        u64::from(p.is_table),
        atts.as_ptr().cast_mut().cast(),
        2,
    )? != 0)
}
use super::topn_rows::sort_exprs_cost;
pub fn offset_rows(q: *mut sift_abi::PgNode) -> f64 {
    let off = (read::query_limit_offset(q)).cast::<c_void>();
    if !off.is_null() && tag_of(off.cast()) == TAG_CONST {
        let k = nodes::constant(off.cast());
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
    let (mut width, mut copied) = (8i32, 0usize);
    for i in 0..p.spec.nkeys as usize {
        let typ = unsafe { (*p.spec.key.add(i)).typid };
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
    if kept * (sift_gtopk_row_bytes(p.spec.nkeys + 1, copied) as f64) > budget {
        let s = catalog::sort_cost(
            p.root.cast(),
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
    let off_c = f64::from_bits(invoke::f64_f64_f64_f64(
        sift_agg_topk_offset_cost as *mut sift_abi::PgNode,
        fed.to_bits(),
        bound.to_bits(),
        page.to_bits(),
    )?);
    Ok(hc.max(cpu_op * fed * (page + 1.0).log2() + off_c))
}
#[derive(Debug)]
pub struct RowsPathArgs {
    pub p: *mut CAggPlan,
    pub k: u32,
    pub offered: f64,
    pub scan: f64,
    pub fed: f64,
    pub dims: *mut sift_abi::PgNode,
    pub dims_startup: f64,
    pub dims_total: f64,
}
pub fn rows_path(
    RowsPathArgs {
        p,
        k,
        offered,
        scan,
        fed,
        dims,
        dims_startup,
        dims_total,
    }: RowsPathArgs,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let ap = &mut *p;
        let root = ap.root.cast::<c_void>();
        let parse = read::planner_parse(root).cast::<c_void>();
        let sc = read::query_sort_clause(parse).cast::<c_void>();
        let tl = read::query_target_list(parse).cast::<c_void>();
        let spks = read::planner_sort_keys(root).cast::<c_void>();
        let order = if ap.spec.ntopk < list_len(sc.cast()) {
            catalog::sort_pathkeys(
                root.cast(),
                list_copy_head(sc.cast(), ap.spec.ntopk)?,
                tl.cast(),
            )?
        } else {
            spks.cast()
        };
        let mut est_groups = 1.0f64;
        if ap.spec.topk_ties {
            let mut exprs = ptr::null_mut::<sift_abi::PgNode>();
            for sgc in list_to_vec(list_copy_head(sc.cast(), ap.spec.ntopk)?.cast())? {
                exprs = (lappend(
                    exprs.cast(),
                    throwing::sort_expression(sgc, tl.cast())? as usize as u64,
                )?)
                .cast();
            }
            est_groups = f64::from_bits(catalog::estimate_groups(
                root.cast(),
                exprs.cast(),
                offered.to_bits(),
            )?);
        }
        let off = offset_rows(parse.cast());
        let (sz0, sz1, sz2, sz3) = topn_rows_sizing(k, offered, off, ap.spec.topk_ties, est_groups);
        ap.spec.topn_desc = (invoke::ptr_ptr_int(
            sift_agg_topn_desc as *mut sift_abi::PgNode,
            root.cast(),
            ap.spec.ntopk as u64,
        )?)
        .cast();
        let has_tests = !ap.tests.is_null() && dims.is_null();
        let ex_c = if has_tests {
            f64::from_bits(invoke::f64_ptr(
                sift_agg_unnest_exists_cost as *mut sift_abi::PgNode,
                p.cast(),
            )?)
        } else {
            0.0
        };
        let roc = rows_order_cost(ap, sz0, sz1, fed, sz2)?;
        let sec = sort_exprs_cost(root.cast(), fed)?;
        let fc_unit = crate::plan::pb::read::sift_agg_fetch_cost(ap.is_table);
        let out3 = nodes::relation_cost(ap.out.cast());
        let cpu_tup = snapshot::planner_settings().tuple_cost;
        let fc_tot = fetch_cost(ap, (sz1 - off).max(0.0))?;
        let (pr0, pr1, pr2) = topn_rows_path_prices(TopnRowsPathPricesArgs {
            base_scan: scan,
            unnest_exists_cost: ex_c,
            key_share: ap.spec.key_share,
            has_tests_no_dims: has_tests,
            order_cost: roc,
            sort_exprs_cost: sec,
            fetch_unit: fc_unit,
            bound: sz0,
            kept: sz1,
            target_startup: f64::from_bits(out3[2]),
            target_per_tuple: f64::from_bits(out3[3]),
            cpu_tuple_cost: cpu_tup,
            winner_fetch_cost: fc_tot,
            dims_startup,
            dims_total,
        });
        let gm = snapshot::plan_methods().group;
        let path = make_path_impl(MakePathImplArgs {
            output_rel: ap.out.cast(),
            methods: gm.cast(),
            startup: pr1,
            total: pr2,
            rows: sz1,
            pathkeys: order,
            custom_private: ptr::null_mut(),
            custom_paths: dims,
        })?;
        let has_morsels = !ap.ops.is_null()
            && ((nodes::features(ap.ops.cast())[1] as u8) & SIFT_ROWS_MORSELS) != 0;
        let not_unnest = ap.spec.ext.is_null() || !((*ap.spec.ext).unnest);
        ap.spec.serial_because =
            if k != SIFT_AGG_ROWS_ALL && has_morsels && order == spks.cast() && not_unnest {
                let bscan =
                    invoke::ptr_ptr(sift_agg_plan_bound_scan as *mut sift_abi::PgNode, p.cast())?;
                invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64(
                    sift_agg_par_add_rows as *mut sift_abi::PgNode,
                    root.cast(),
                    ap.rel.cast(),
                    (&raw const ap.spec).cast_mut().cast(),
                    bscan,
                    path,
                    ap.scan_tlist.cast(),
                    pr0.to_bits(),
                    dims_startup.to_bits(),
                )?
                .cast()
            } else {
                invoke::ptr_ptr_ptr_bool(
                    sift_agg_par_rows_serial_why as *mut sift_abi::PgNode,
                    root.cast(),
                    ap.rel.cast(),
                    u64::from(!dims.is_null()),
                )?
                .cast()
            };
        let _ = invoke::void_ptr(sift_agg_force_price as *mut sift_abi::PgNode, path)?;
        let pk = host_spec::spec_pack_impl(&raw const ap.spec)?;
        set::custom_private(path, list_make3(pk, ap.scan_tlist.cast(), ptr::null_mut())?);
        rows_sorted(root.cast(), ap.out.cast(), path, sz3)
    }
}
#[derive(Debug)]
pub struct RowsAddImplArgs {
    pub p: *mut CAggPlan,
    pub k: u32,
    pub offered: f64,
    pub fed: f64,
    pub scan: f64,
    pub dims: *mut sift_abi::PgNode,
    pub dims_startup: f64,
    pub dims_total: f64,
}
pub fn rows_add_impl(
    RowsAddImplArgs {
        p,
        k,
        offered,
        fed,
        scan,
        dims,
        dims_startup,
        dims_total,
    }: RowsAddImplArgs,
) -> Result<(), SiftError> {
    let mut passes = 1.0f64;
    let (ext, out_rel) = unsafe { ((*p).spec.ext.cast::<c_void>(), (*p).out) };
    let extra = f64::from_bits(invoke::f64_ptr_ptr_f64_ptr(
        sift_agg_star_pass_cost as *mut sift_abi::PgNode,
        ext.cast(),
        dims,
        scan.to_bits(),
        (&raw mut passes).cast(),
    )?);
    if extra >= 0.0 {
        let rp = rows_path(RowsPathArgs {
            p,
            k,
            offered,
            scan,
            fed,
            dims,
            dims_startup: dims_startup + extra,
            dims_total: dims_total + extra,
        })?;
        let _ = catalog::add_path(out_rel.cast(), rp)?;
    }
    Ok(())
}
fn rows_target_add(
    rel: *mut sift_abi::PgNode,
    ix: *mut sift_abi::HostIndexOptInfo,
    col: CSiftAggCol,
    target_exprs: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let heap_att = if col.src == SAGG_SRC_ATTR && col.attno > 0 {
        if !ix.is_null() {
            let i0 = nodes::index(ix.cast_const());
            if col.attno <= (i0[1] & 0xFFFF) as i32 {
                let ik = nodes::index_columns(ix.cast_const())[0] as usize as *mut sift_abi::PgNode;
                unsafe { *ik.cast::<c_int>().add((col.attno - 1) as usize) }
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
    for e in list_to_vec((*target_exprs).cast())? {
        if tag_of(e as usize as *mut sift_abi::PgNode) == TAG_VAR
            && (read::var_attno(e as usize as *mut sift_abi::PgNode) as i64 as i32) == heap_att
        {
            return Ok(());
        }
    }
    let relid = (read::relopt_relid(rel) & 0xFFFF) as u32;
    *target_exprs = lappend(
        *target_exprs,
        make_var(relid, heap_att as i16, INT4OID, -1, 0, 0)?,
    )?;
    Ok(())
}
pub fn rows_scan_target(
    rel: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    spec: *const CSiftAggSpec,
) -> Result<u64, SiftError> {
    let sp = unsafe { &*spec };
    if !agg_spec_rows_fetch(sp) {
        return Ok(nodes::relation_target(rel)[0]);
    }
    let mut exprs = ptr::null_mut::<sift_abi::PgNode>();
    for i in 0..sp.nkeys as usize {
        rows_target_add(rel, ix.cast(), unsafe { *sp.key.add(i) }, unsafe {
            &mut *(&raw mut exprs).cast()
        })?;
    }
    for &a in unsafe { guard::opt_slice(sp.agg, sp.naggs as usize) } {
        if agg_kind_reads_column(a.kind) {
            rows_target_add(rel, ix.cast(), a.arg, unsafe {
                &mut *(&raw mut exprs).cast()
            })?;
            rows_target_add(rel, ix.cast(), a.arg2, unsafe {
                &mut *(&raw mut exprs).cast()
            })?;
            for c in 0..a.nxcols as usize {
                rows_target_add(rel, ix.cast(), a.xcol[c], unsafe {
                    &mut *(&raw mut exprs).cast()
                })?;
            }
        }
    }
    for i in 0..sp.nderive as usize {
        let d = &sp.derive[i];
        if d.kind == SVD_PG_EXPR {
            let mut it: CSiftAggPgItem = unsafe { MaybeUninit::zeroed().assume_init() };
            let _ = invoke::void_ptr_ptr_ptr(
                sift_agg_pgexpr_item as *mut sift_abi::PgNode,
                spec.cast_mut().cast(),
                ptr::from_ref(d).cast_mut().cast(),
                (&raw mut it).cast(),
            )?;
            for k in 0..it.nin as usize {
                rows_target_add(rel, ix.cast(), it.col[k], unsafe {
                    &mut *(&raw mut exprs).cast()
                })?;
            }
        } else {
            rows_target_add(rel, ix.cast(), d.src, unsafe {
                &mut *(&raw mut exprs).cast()
            })?;
            for c in 0..d.ncond as usize {
                rows_target_add(rel, ix.cast(), d.cond[c], unsafe {
                    &mut *(&raw mut exprs).cast()
                })?;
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
                    rows_target_add(rel, ix.cast(), c, unsafe { &mut *(&raw mut exprs).cast() })?;
                }
            }
        }
        for i in 0..x.nrcol as usize {
            rows_target_add(rel, ix.cast(), x.rcol[i], unsafe {
                &mut *(&raw mut exprs).cast()
            })?;
        }
    }
    let pt = crate::plan::host::pg::make_or_copy(31, ptr::null_mut())?;
    set::target_exprs(pt, (exprs) as usize as u64);
    Ok((pt) as usize as u64)
}
