//! Rust implementation of `tail_b` (`rows_out`, `placeholder`,
//! `having_filter_push`) and `tail_c` (`lineage`, `union_partials`), replacing
//! `src/host_pg/agg_plan_pl_tail_b.c` and `src/host_pg/agg_plan_pl_tail_c.c`.

#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;
use crate::pg::PlanRootOpt;
use crate::pg::borrow_node;

use crate::plan::cte::{cols_api, tree};
use crate::plan::host::fields;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;

use sift_abi::pg::INT8OID;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::plan::tail::plan::{rows_dim_wide_ref_slot_rs, rows_upsert_col_key_rs, rows_upsert_dim_key_rs};
use sift_pg_agg_abi::agg::CSiftAggRowOut;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_TOPN_SHAPE, CAggPlan, FIRST_LOW_INVALID_HEAP_ATTNO, RELKIND_RELATION,
    REWRITE_TAG_FROM_EXPR as TAG_FROM_EXPR, REWRITE_TAG_JOIN_EXPR as TAG_JOIN_EXPR, REWRITE_TAG_PHV as TAG_PHV,
    SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP, SAGG_OUT_TOTAL, SAGG_SRC_DIM, SELF_ITEM_PTR_ATTNO, SIFT_AGG_ELEM_PRESENT, TIDOID,
    agg_ext_stream, agg_star_preserves_dim, zero_col,
};
use crate::plan::bridge::pg::{
    bms_add_member, bms_copy, bms_is_empty, bms_is_member, bms_is_subset, bms_make_singleton, copy_node, copy_object,
    expr_type_mod_coll, lappend, lappend_oid, list_len, list_nth, list_ptrs, make_tlist_entry, make_var, palloc,
    tag_of, tlist_add,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::join::search::exports::{join_in_target, placeholder_is_expr};
use crate::plan::pb::exports::card::sift_agg_score_col;
use crate::plan::rewrites::plan_compile::{compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl};
use crate::plan::star::columns;

fn window_aggref<'pg>(wf: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, ptr::null_mut())?;
    let w0 = nodes::window_function(wf);
    let w1 = nodes::window_collation(crate::pg::planner_node(&crate::pg::node_ptr(wf)));
    let (mut args, mut argtypes) = (ptr::null_mut::<PgNode>(), 0u64);
    for (i, arg) in list_ptrs(crate::pg::u64_const::<PgNode>(w0[2])).enumerate() {
        args = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((args.cast::<sift_abi::PgList>()).cast()) },
            make_tlist_entry(crate::plan::join::pg::u64_p(arg), (i + 1) as i16, None, false)?,
        )?)
        .as_ptr()
        .cast();
        argtypes =
            lappend_oid(argtypes, expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(arg) })?.0)?;
    }
    let agg = crate::pg::required_node(&a)?;
    set::agg_function(agg, w0[0] & 0xFFFF_FFFF, w0[0] >> 32);
    set::agg_collations(agg, w1[0], w1[1]);
    set::agg_transition(agg, 0, (w0[1] >> 33) & 1);
    set::agg_filter(agg, w0[3]);
    set::agg_args(agg, args.cast());
    set::agg_types(agg, argtypes, 0);
    set::agg_location(agg, 0, w1[2]);
    Ok(unsafe { borrow_node(a) })
}

fn push_out(ap: &mut CAggPlan, ro: CSiftAggRowOut, entry: u64) -> Result<bool, SiftError> {
    // SAFETY: `ap.spec.out` has capacity for `ap.spec.nout`.
    unsafe { *ap.spec.out.add(ap.spec.nout as usize) = ro };
    ap.spec.nout += 1;
    let mut list = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.scan_tlist.cast()) };
    tlist_add(&mut list, entry, None, false)?;
    ap.scan_tlist = list.as_ptr().cast();
    Ok(true)
}

fn add_dim_key(ap: &mut CAggPlan, col: CSiftAggCol, from: u32, entry: u64) -> Result<bool, SiftError> {
    let k = rows_upsert_dim_key_rs(&mut ap.spec, &col)?;
    if k >= 0 { push_out(ap, CSiftAggRowOut { from, at: k }, entry) } else { Ok(false) }
}

fn push_col_key(ap: &mut CAggPlan, col: &CSiftAggCol, allow_insert: bool, entry: u64) -> Result<bool, SiftError> {
    let k = rows_upsert_col_key_rs(&mut ap.spec, col, allow_insert)?;
    if k >= 0 { push_out(ap, CSiftAggRowOut { from: SAGG_OUT_KEY, at: k }, entry) } else { Ok(false) }
}

fn dim_wide_ref(ap: &mut CAggPlan, v: NodeOpt<'_>, entry: u64) -> Result<bool, SiftError> {
    let v0 = nodes::var(crate::pg::tagged(v).and_then(|node| node.cast()));
    let vatt = v0[1] as i64 as i16;
    let vno = v0[0] as u32;
    // SAFETY: the plan owns its optional extension and its dimension list is live.
    let Some(x) = (unsafe { ap.spec.ext.as_mut() }) else {
        return Ok(false);
    };
    if vatt <= 0 || x.ndims <= 0 {
        return Ok(false);
    }
    let Some((d, drel)) = ap
        .dimensions()
        .iter()
        .flatten()
        .take(x.ndims as usize)
        .enumerate()
        .find(|&(_, rel)| rel.relid() & 0xffff == vno)
    else {
        return Ok(false);
    };
    let Some(var) = crate::plan::pb::typed::<sys::Var>(v) else { return Ok(false) };
    let Some(path) = drel.cheapest_total_path() else { return Ok(false) };
    if drel.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
        || !join_in_target(drel, var)
        || path.pathtype() == sys::NodeTag::T_IndexOnlyScan
    {
        return Ok(false);
    }
    let rt0 = nodes::rte(ap.inputs().planner.and_then(|root| root.rte(vno)))[0];
    if (rt0 & 0xFF) != 1 || ((rt0 >> 8) & 0xFF) as u8 != RELKIND_RELATION || ((rt0 >> 16) & 1) != 0 {
        return Ok(false);
    }
    let typlen = catalog::type_layout(v0[2] >> 32)?.0 as i64 as i16;
    let Some((c, is_new)) = rows_dim_wide_ref_slot_rs(&mut x.dim[d], vatt, typlen) else {
        return Ok(false);
    };
    if is_new {
        let tidv = crate::pg::node_ptr(make_var(drel.relid() & 0xffff, SELF_ITEM_PTR_ATTNO, TIDOID, -1, 0, 0)?);
        ap.dim_pexpr[d][c] = tidv.cast();
    }
    let mut col = zero_col();
    col.typid = INT8OID;
    col.src = SAGG_SRC_DIM;
    col.dim = d as i32;
    col.slot = c as i32;
    add_dim_key(ap, col, SAGG_OUT_DIM_HEAP, entry)
}

/// Notes why the scan keeps no top-N; the statement keeps its window.
fn topn_refused(message: Option<&str>, why: u32) -> Result<[u64; 4], SiftError> {
    crate::plan::pb::refuse::arm_refused_rs("topn", why, message, false, 0.0)?;
    Ok([0; 4])
}

fn function_name<'pg>(function: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { borrow_node(crate::pg::node_ptr(catalog::function_info(function)?.0)) })
}

fn rows_out_ext(
    mut ap_opt: Option<&mut CAggPlan>,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut col = zero_col();
    match d {
        1 => out[0] = window_aggref(a)?.as_ptr() as usize as u64,
        2 => {
            let Some(ap) = ap_opt.as_deref_mut() else {
                return Ok(out);
            };
            let w0 = nodes::window_function(a);
            if b == 0 {
                let msg = "a window has PARTITION BY, ORDER BY or a frame that is not all the rows";
                return topn_refused(Some(msg), AGG_REFUSE_TOPN_SHAPE);
            }
            let fnoid = w0[0] & 0xFFFF_FFFF;
            if ((w0[1] >> 32) & 1) == 0 {
                return topn_refused(
                    unsafe {
                        sift_pg_base::guard::opt_cstr(catalog::format_string(function_name(fnoid)?.as_ptr())?.cast())
                    },
                    AGG_REFUSE_TOPN_SHAPE,
                );
            }
            let ag = window_aggref(a)?.as_ptr();
            let (expr, root) =
                unsafe { (PgRef::from_raw(ag.cast()), PgRef::<sift_pg_sys::PlannerInfo>::from_raw(ap.root.cast())) };
            if !expr.map_or(Ok(false), |ar| compile_agg_native_impl(ap, ar))? {
                return topn_refused(
                    unsafe {
                        sift_pg_base::guard::opt_cstr(
                            catalog::pg_try_cat_format_string(function_name(fnoid)?.as_ptr())?.cast(),
                        )
                    },
                    AGG_REFUSE_AGGREGATE,
                );
            }
            let rel0 = nodes::relation(ap.inputs().base);
            let relid = crate::plan::host::join::complex::tail::planner_entry(root, rel0[0] & 0xFFFF)
                .map_or(0, |r| u64::from(r.relid()));
            let named = crate::pg::node_ptr(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ag) })?);
            let vnos = throwing::varnos(ap.root.cast(), ag, u64::MAX)?;
            let (vnos_set, rel_set) = unsafe {
                (
                    sift_pg_base::pg::borrow::PgSet::from_raw(vnos.cast()),
                    sift_pg_base::pg::borrow::PgSet::from_raw(crate::pg::u64_ptr(rel0[1])),
                )
            };
            let desc = if !bms_is_subset(vnos_set, rel_set)? {
                {
                    let root = root.ok_or_else(|| SiftError::invariant("missing planner root"))?;
                    let expr = expr.ok_or_else(|| SiftError::invariant("missing expression"))?;
                    crate::plan::node::ca::deparse(true, root, expr)?
                        .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast())
                }
            } else {
                let _ = crate::plan::host::pg::ast_change_vars(named, rel0[0] & 0xFFFF, 1, 0)?;
                crate::plan::host::pg::deparse(named, relid, 1, 0)?
            };
            let snode = throwing::make_string(desc)?;
            ap.spec.agg_desc = lappend(
                unsafe {
                    sift_pg_base::pg::borrow::PgListRef::from_raw((ap.spec.agg_desc.cast::<sift_abi::PgList>()).cast())
                },
                snode,
            )?
            .as_ptr()
            .cast();
            let at = ap.spec.calls.count() - 1;
            out[0] = u64::from(push_out(ap, CSiftAggRowOut { from: SAGG_OUT_TOTAL, at }, c)?);
        }
        3 => {
            if let Some(ap) = ap_opt.as_deref_mut()
                // SAFETY: `ap` and `a` are live planner pointers.
                && unsafe {
                    sift_agg_score_col(PgRef::from_raw(ptr::from_mut(ap).cast()), PgRef::from_raw(crate::pg::node_ptr(a).cast()), PgRef::from_raw((&raw mut col).cast()))
                }
                .map(u64::from)?
                    != 0
            {
                out[0] = u64::from(push_col_key(ap, &col, true, b)?);
            }
        }
        4 => {
            if let Some(ap) = ap_opt.as_deref_mut() {
                let ok = dim_wide_ref(ap, unsafe { borrow_node(crate::pg::node_ptr(a)) }, b)?
                    || match columns::column(ap, crate::pg::node_ptr(a))? {
                        Some(col) => add_dim_key(ap, col, SAGG_OUT_KEY, b)?,
                        None => false,
                    };
                out[0] = u64::from(ok);
            }
        }
        5 => {
            if let Some(ap) = ap_opt.as_deref_mut()
                && unsafe { PgRef::from_raw(crate::pg::node_ptr(a).cast()) }
                    .map_or(Ok(false), |er| compile_sort_key_impl(ap, er, &mut col))?
            {
                out[0] = u64::from(push_col_key(ap, &col, true, b)?);
            }
        }
        6 => {
            if let Some(ap) = ap_opt.as_deref_mut() {
                let rel = plan_rel_impl(ap)?;
                if crate::plan::qual::jsonb::eval::values_exact(Some(&rel))?
                    && unsafe { PgRef::from_raw(crate::pg::node_ptr(a).cast()) }
                        .map_or(Ok(false), |er| compile_sort_key_impl(ap, er, &mut col))?
                {
                    out[0] = u64::from(push_col_key(ap, &col, false, b)?);
                }
            }
        }
        7 => {
            if let Some(ap) = ap_opt.as_deref_mut() {
                // SAFETY: `ap` and `a` are live planner pointers.
                out[0] = unsafe {
                    sift_agg_score_col(
                        PgRef::from_raw(ptr::from_mut(ap).cast()),
                        PgRef::from_raw(crate::pg::node_ptr(a).cast()),
                        PgRef::from_raw((&raw mut col).cast()),
                    )
                }
                .map(u64::from)?;
            }
        }
        8 => {
            if let Some(ap) = ap_opt.as_deref() {
                out = [
                    ap.inputs().output.and_then(|r| r.reltarget()).map_or(0, |t| {
                        crate::plan::host::client::fd_get(t.as_ptr().cast(), fields::FD_PATHTARGET_EXPRS)
                    }),
                    nodes::relation(ap.inputs().base)[0] & 0xFFFF,
                    u64::from(ap.rows_from_store),
                    nodes::planner(ap.inputs().planner)[0],
                ];
            }
        }
        9 => {
            if let Some(ap) = ap_opt.as_deref_mut() {
                if in_i32[0] == 0 {
                    ap.scan_tlist = ptr::null_mut();
                    ap.spec.out =
                        palloc((a as i32).max(1) as usize * mem::size_of::<CSiftAggRowOut>())?.as_ptr().cast();
                } else if in_i32[0] == 1 {
                    out[0] = u64::from(push_out(ap, CSiftAggRowOut { from: SAGG_OUT_HEAP, at: 0 }, a)?);
                } else {
                    out[0] = (ap.scan_tlist) as usize as u64;
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

pub fn rows_window_aggs_impl<'pg>(expr: NodeOpt<'pg>) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let host = PtRestHost::new(&|_, a, b, c, d, _, i| rows_out_ext(None, a, b, c, d, i));
    let mut out = [0u64; 2];
    run_plan_tail_entry(28, &host, &[(expr.as_ptr()) as usize as u64], &mut out)?;
    Ok(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(out[0])) })
}

pub fn rows_outputs_impl(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let cell = core::cell::RefCell::new(ap);
    let _ext = PtRestHost::bind(|_, a, b, c, d, _, i| rows_out_ext(Some(*cell.borrow_mut()), a, b, c, d, i));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(29, &host, &[], &mut out)?;
    Ok(out[0] != 0)
}

// ---- Placeholder helpers ----

fn join_quals_for_oj(jt: NodeOpt<'_>, oj: u32) -> NodeOpt<'_> {
    use crate::plan::cte::leaf::{self, child, node_list};
    match tag_of(crate::pg::planner_node(&jt.as_ptr())) {
        TAG_JOIN_EXPR if leaf::fd_get(jt.as_ptr(), leaf::FD_JOIN_RTI) as u32 == oj => child(jt, leaf::FD_JOIN_QUALS),
        TAG_JOIN_EXPR => join_quals_for_oj(child(jt, leaf::FD_JOIN_LARG), oj)
            .or_else(|| join_quals_for_oj(child(jt, leaf::FD_JOIN_RARG), oj)),
        TAG_FROM_EXPR => node_list(child(jt, leaf::FD_FROM_LIST)).iter().find_map(|item| join_quals_for_oj(item, oj)),
        _ => None,
    }
}

fn fact_present_expr(ap: &CAggPlan, oj: u32) -> Result<u64, SiftError> {
    let r0 = nodes::relation(ap.inputs().base);
    let relid = (r0[0] & 0xFFFF) as u32;
    let root = ap.root.cast::<c_void>();
    let parse = read::planner_parse(crate::pg::planner_node(&root.cast())).cast::<c_void>();
    let jt = read::query_jointree(crate::pg::planner_node(&parse.cast()));
    for sj in list_ptrs(read::planner_joins(crate::pg::planner_node(&root.cast())).cast()) {
        let s0 = nodes::special_join(crate::plan::join::pg::u64_p(sj));
        let sj_oj = s0[0] as u32;
        let sj_jt = s0[0] >> 32;
        let (s2_set, s1_set) = unsafe {
            (
                sift_pg_base::pg::borrow::PgSet::from_raw(crate::pg::u64_ptr(s0[2])),
                sift_pg_base::pg::borrow::PgSet::from_raw(crate::pg::u64_ptr(s0[1])),
            )
        };
        if sj_oj == oj && (bms_is_member(relid as i32, s2_set)? || (sj_jt == 2 && bms_is_member(relid as i32, s1_set)?))
        {
            let strict = if sj_jt == 1 {
                throwing::nonnullable(crate::plan::join::pg::u64_p(
                    join_quals_for_oj(unsafe { borrow_node(jt) }, sj_oj).as_ptr(),
                ))?
            } else {
                ptr::null_mut()
            };
            let mut atts = bms_copy(r0[2])?;
            if (relid as i32) < list_len(crate::pg::planner_node(&strict)) {
                let srel = list_nth(crate::pg::planner_list(&strict), relid as i32).as_ptr().cast::<c_void>();
                // SAFETY: `srel` is a live PG `Bitmapset` from `nonnullable`.
                for b in unsafe { sift_pg_base::pg::ast::bms_iter(srel.cast()) } {
                    if b + FIRST_LOW_INVALID_HEAP_ATTNO > 0 {
                        atts = bms_add_member(atts, b + FIRST_LOW_INVALID_HEAP_ATTNO)?;
                    }
                }
            }
            let tbl_oid = ap.inputs().planner.and_then(|r| r.rte(relid)).map_or(0, |e| u64::from(e.relid()));
            // SAFETY: `atts` is a live PG `Bitmapset` allocated by `bms_copy`/`bms_add_member`.
            for att in unsafe { sift_pg_base::pg::ast::bms_iter(atts.as_ptr().cast()) }.filter(|&a| a > 0) {
                let t = catalog::attribute_layout(tbl_oid, att as u64)?;
                let v = make_var(relid, att as i16, t.0 as u32, t.1 as i64 as i32, t.2 as u32, 0)?;
                set::var_nulling(v, (bms_make_singleton(oj as i32)?).as_ptr());
                let mut col = zero_col();
                if cols_api::read_of_rs(ptr::from_ref(ap).cast_mut().cast(), crate::pg::node_ptr(v), true, &mut col)? {
                    return Ok(v);
                }
            }
        }
    }
    Ok(0)
}

fn ph_ext(ap_opt: Option<&CAggPlan>, a: u64, b: u64, c: u64, d: i32, in_u64: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (ap, bp) = (crate::pg::node_ptr(a), crate::pg::node_ptr(b));
    match d {
        1 => out[0] = (catalog::outer_nulling(ap, bp)?) as usize as u64,
        // SAFETY: operation 2 receives the planner and a live placeholder.
        2 => {
            out[0] = unsafe {
                u64::from(placeholder_is_expr(PgRef::from_raw(ap.cast()), sift_pg_base::pg::planner::live(bp)?)?)
            }
        }
        3 => out[0] = crate::plan::host::client::fd_get(ap, fields::FD_PLANNERINFO_JOIN_INFO_LIST),
        4 => {
            // SAFETY: the placeholder operation supplies its live planner as the first argument.
            let root = unsafe { PgRef::<sys::PlannerInfo>::from_raw(ap.cast()) };
            let entry = crate::plan::host::join::complex::tail::planner_entry(root, b);
            out[0] = if entry.is_some_and(|r| r.rtekind() == sys::RTEKind::RTE_FUNCTION) { 4 } else { 0 };
        }
        5 => {
            out[0] = (crate::plan::host::pg::placeholder_eval(crate::pg::node_ptr(a), crate::pg::node_ptr(b))?) as usize
                as u64
        }
        6 => {
            let Some(ap) = ap_opt else {
                return Ok(out);
            };
            let mut elem_oj = 0u32;
            let mut preserved = false;
            // SAFETY: `ap.xseed` is null or a live `CSiftAggExt` with valid `elem_stream`.
            if !ap.elem_rel.is_null()
                && !ap.xseed.is_null()
                && unsafe { agg_ext_stream(&*ap.xseed, ap.elem_stream).left }
            {
                let erelid = (nodes::relation(ap.inputs().element)[0] & 0xFFFF) as i32;
                let joins = ap.inputs().planner.map(|root| root.join_info_list()).unwrap_or_default();
                for sj in joins.of::<sift_pg_sys::pg::SpecialJoinInfo>() {
                    if sj.jointype().0 == 1 && sj.min_righthand().contains(erelid as u32) {
                        elem_oj = sj.ojrelid();
                        break;
                    }
                }
            }
            // SAFETY: `ap.xseed` is null or a live `CSiftAggExt`.
            if let Some(x) = unsafe { ap.xseed.as_ref() } {
                for i in 0..x.ndims as usize {
                    preserved |= agg_star_preserves_dim(x.dim[i].mode);
                }
            }
            let r0 = nodes::relation(ap.inputs().base);
            let erelids = if !ap.elem_rel.is_null() { nodes::relation(ap.inputs().element)[1] } else { 0 };
            out = [
                (ap.root) as usize as u64,
                (r0[0] & 0xFFFF) | (u64::from(elem_oj) << 32),
                r0[1],
                erelids | (u64::from(preserved) << 63),
            ];
        }
        7 => {
            let eval_at = crate::plan::host::pg::placeholder_eval(crate::pg::node_ptr(a), crate::pg::node_ptr(b))?;
            out[0] = (catalog::add_nulling(crate::pg::node_ptr(c), eval_at, crate::pg::node_ptr(in_u64[0]))?) as usize
                as u64;
        }
        8 => {
            if let Some(ap) = ap_opt {
                out[0] = fact_present_expr(ap, a as u32)?;
            }
        }
        9 => {
            if let Some(ap) = ap_opt {
                let erelid = (nodes::relation(ap.inputs().element)[0] & 0xFFFF) as u32;
                out[0] = make_var(erelid, SIFT_AGG_ELEM_PRESENT, INT8OID, -1, 0, 0)?;
            }
        }
        10 => {
            let bj = copy_node(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ap) })?;
            set::placeholder(crate::pg::required_node(&crate::pg::node_raw(bj))?, 0, b);
            out[0] = crate::plan::join::pg::u64_p((bj).as_ptr());
        }
        _ => {}
    }
    Ok(out)
}

fn has_phv_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    if tag_of(crate::pg::planner_node(&n.as_ptr())) == TAG_PHV {
        return Ok(true);
    }
    super::any_expr_kid(n, &mut has_phv_walk)
}

pub(crate) fn ph_below_join(n: NodeOpt<'_>) -> bool {
    crate::pg::tagged(n)
        .and_then(PgRef::cast::<sift_pg_sys::pg::PlaceHolderVar>)
        .is_some_and(|ph| bms_is_empty(nodes::placeholder(Some(ph))[2]))
}
pub(crate) fn below_join_strip_mut(n: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    let result = tree::mutate_expr(n.as_ptr(), &mut |xp| {
        let node = unsafe { PgRef::from_raw(xp) };
        if ph_below_join(node) {
            let arg = nodes::placeholder(crate::pg::planner_node(&xp))[0];
            return Ok(Some(below_join_strip_mut(unsafe { PgRef::from_raw(crate::pg::node_ptr(arg)) })?.as_ptr()));
        }
        Ok(None)
    })?;
    Ok(unsafe { PgRef::from_raw(result) })
}
fn nonstrict_below_join_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    if ph_below_join(n) {
        let pe = crate::pg::node_ptr(nodes::placeholder(crate::pg::tagged(n).and_then(|node| node.cast()))[0]);
        return Ok(!crate::ile::safety::node_null_on_null_impl(crate::pg::planner_node(&pe))?);
    }
    super::any_expr_kid(n, &mut nonstrict_below_join_walk)
}

fn rewrite_placeholder<'pg>(
    ap: Option<&CAggPlan>,
    n: NodeOpt<'pg>,
    entry: u32,
) -> Result<(bool, NodeOpt<'pg>, bool), SiftError> {
    let Some(ap) = ap.filter(|ap| ap.inputs().planner.is_some_and(|root| !root.placeholder_list().is_empty())) else {
        return Ok((true, copy_node(n)?, false));
    };
    if n.is_none() || !has_phv_walk(n)? {
        return Ok((true, copy_node(n)?, false));
    }
    let ext = PtRestHost::bind(|_, a, b, c, d, u, _| ph_ext(Some(ap), a, b, c, d, u));
    let host = PtRestHost::new(&ext);
    let mut out = [0u64; 3];
    run_plan_tail_entry(entry, &host, &[u64_p(n.as_ptr())], &mut out)?;
    Ok((out[0] != 0, unsafe { borrow_node(crate::pg::node_ptr(out[1])) }, out[2] != 0))
}

pub fn placeholder_values_impl(ap: Option<&CAggPlan>, n: u64) -> Result<(bool, u64), SiftError> {
    let (ok, value, _) = rewrite_placeholder(ap, unsafe { borrow_node(crate::pg::node_ptr(n)) }, 22)?;
    Ok((ok, u64_p(value.as_ptr())))
}

pub fn placeholder_key_impl<'pg>(
    ap: Option<&CAggPlan>,
    n: NodeOpt<'pg>,
) -> Result<(bool, NodeOpt<'pg>, bool), SiftError> {
    rewrite_placeholder(ap, n, 23)
}

// ---- Exported C-ABI entrypoints ----

pub fn sift_agg_nulled_placeholder(n: NodeOpt<'_>, root: PlanRootOpt<'_>) -> Result<bool, sift_host::SiftError> {
    if n.is_none()
        || root.is_none()
        || unsafe { PgRef::<sift_pg_sys::pg::PlannerInfo>::from_raw(root.as_ptr().cast()) }
            .is_none_or(|r| r.placeholder_list().is_empty())
    {
        return Ok(false);
    }
    let host = PtRestHost::new(&|_, a, b, c, d, u, _| ph_ext(None, a, b, c, d, u));
    let mut out = [0u64; 2];
    run_plan_tail_entry(20, &host, &[u64_p(n.as_ptr()), (root.as_ptr()) as usize as u64], &mut out)?;
    Ok(out[0] != 0)
}

pub(crate) fn placeholder_unwrap_impl<'pg>(
    root: crate::pg::NodeOpt<'pg>,
    n: crate::pg::NodeOpt<'pg>,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let root = root.as_ptr();
    let n = n.as_ptr();
    if n.is_null()
        || root.is_null()
        || unsafe { PgRef::<sift_pg_sys::pg::PlannerInfo>::from_raw(root.cast()) }
            .is_none_or(|r| r.placeholder_list().is_empty())
        || tag_of(crate::pg::planner_node(&n)) != TAG_PHV
    {
        return Ok(unsafe { crate::pg::borrow_node(n) });
    }
    let host = PtRestHost::new(&|_, a, b, c, d, u, _| ph_ext(None, a, b, c, d, u));
    let mut out = [0u64; 2];
    run_plan_tail_entry(21, &host, &[(root) as usize as u64, (n) as usize as u64], &mut out)?;
    Ok(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(out[0])) })
}

pub(crate) fn placeholder_strip_strict<'pg>(n: NodeOpt<'pg>) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    if nonstrict_below_join_walk(n)? {
        return Ok(None);
    }
    below_join_strip_mut(n)
}

pub(crate) fn placeholder_above_join(n: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    if n.is_none() || !has_phv_walk(n)? {
        return Ok(n);
    }
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(24, &host, &[n.as_ptr() as usize as u64], &mut out)?;
    Ok(unsafe { borrow_node(crate::pg::node_ptr(out[0])) })
}

pub fn sift_agg_having_filter_push(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(3, &host, &[u64_p(q.as_ptr())], &mut out)?;
    Ok(out[0] != 0)
}
