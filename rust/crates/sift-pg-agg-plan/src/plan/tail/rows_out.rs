//! Rust implementation of `tail_b` (`rows_out`, `placeholder`,
//! `having_filter_push`) and `tail_c` (`lineage`, `union_partials`), replacing
//! `src/host_pg/agg_plan_pl_tail_b.c` and `src/host_pg/agg_plan_pl_tail_c.c`.

#![cfg(feature = "host-pg")]

use crate::plan::cte::cols_api;
use crate::plan::cte::tree;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_abi::PgList;

use sift_abi::pg::INT8OID;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::plan::tail::plan::rows_dim_wide_ref_slot_rs;
use crate::plan::tail::plan::rows_upsert_col_key_rs;
use crate::plan::tail::plan::rows_upsert_dim_key_rs;
use sift_pg_agg_abi::agg::CSiftAggRowOut;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::hooks::{sift_agg_in_target, sift_agg_placeholder_is_expr};
use crate::ile::safety_pred::agg_node_null_on_null;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_TOPN_SHAPE, CAggPlan, FIRST_LOW_INVALID_HEAP_ATTNO,
    RELKIND_RELATION, RELOPT_BASEREL, REWRITE_TAG_FROM_EXPR as TAG_FROM_EXPR,
    REWRITE_TAG_JOIN_EXPR as TAG_JOIN_EXPR, REWRITE_TAG_PHV as TAG_PHV, SAGG_OUT_DIM_HEAP,
    SAGG_OUT_HEAP, SAGG_OUT_TOTAL, SAGG_SRC_DIM, SELF_ITEM_PTR_ATTNO, SIFT_AGG_ARM_TOPN,
    SIFT_AGG_ELEM_PRESENT, TIDOID, agg_ext_stream, agg_star_preserves_dim, zero_col,
};
use crate::plan::bridge::pg::{
    bms_add_member, bms_copy, bms_is_empty, bms_is_member, bms_is_subset, bms_make_singleton,
    bms_next_member, copy_object, expr_kids, expr_type_mod_coll, lappend, lappend_oid, list_len,
    list_nth, list_to_vec, make_tlist_entry, make_var, palloc, run_pg, tag_of, tlist_add,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::card::sift_agg_score_col;
use crate::plan::pb::exports::sift_agg_arm_refused_by;
use crate::plan::qual::exports::sift_agg_values_exact;
use crate::plan::rewrites::plan_compile::{
    compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl,
};
use crate::plan::star::plan::sift_agg_star_column;

fn window_aggref(wf: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, ptr::null_mut())?;
    let w0 = nodes::window_function(wf);
    let w1 = nodes::window_collation(wf as usize as *mut sift_abi::PgNode);
    let (mut args, mut argtypes) = (ptr::null_mut::<sift_abi::PgNode>(), 0u64);
    for (i, arg) in list_to_vec(w0[2] as usize as *mut PgList)?
        .into_iter()
        .enumerate()
    {
        args = (lappend(
            args.cast(),
            make_tlist_entry(arg, (i + 1) as i16, ptr::null_mut(), false)?,
        )?)
        .cast();
        argtypes = lappend_oid(
            argtypes,
            expr_type_mod_coll(arg as usize as *mut sift_abi::PgNode)?.0,
        )?;
    }
    set::agg_function(a, w0[0] & 0xFFFF_FFFF, w0[0] >> 32);
    set::agg_collations(a, w1[0], w1[1]);
    set::agg_transition(a, 0, (w0[1] >> 33) & 1);
    set::agg_filter(a, w0[3]);
    set::agg_args(a, args.cast());
    set::agg_types(a, argtypes, 0);
    set::agg_location(a, 0, w1[2]);
    Ok(a)
}

fn push_out(p: *mut CAggPlan, ro: CSiftAggRowOut, entry: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid and `spec.out` has capacity.
    unsafe {
        let ap = &mut *p;
        *ap.spec.out.add(ap.spec.nout as usize) = ro;
        ap.spec.nout += 1;
        let mut tl = ap.scan_tlist;
        tlist_add(&mut tl, entry, ptr::null_mut(), false)?;
        ap.scan_tlist = tl;
    }
    Ok(true)
}

fn add_dim_key(
    p: *mut CAggPlan,
    col: CSiftAggCol,
    from: u32,
    entry: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let k = rows_upsert_dim_key_rs(unsafe { &mut (*p).spec }, &col);
    if k >= 0 {
        push_out(p, CSiftAggRowOut { from, at: k }, entry)
    } else {
        Ok(false)
    }
}

fn push_col_key(
    p: *mut CAggPlan,
    col: &CSiftAggCol,
    allow_insert: bool,
    entry: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let k = rows_upsert_col_key_rs(unsafe { &mut (*p).spec }, col, allow_insert);
    if k >= 0 {
        push_out(
            p,
            CSiftAggRowOut {
                from: SAGG_OUT_KEY,
                at: k,
            },
            entry,
        )
    } else {
        Ok(false)
    }
}

fn dim_wide_ref(p: *mut CAggPlan, v: *mut sift_abi::PgNode, entry: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    if ap.spec.ext.is_null() {
        return Ok(false);
    }
    let v0 = nodes::var(v);
    let vatt = v0[1] as i64 as i16;
    let vno = v0[0] as u32;
    // SAFETY: `ext` is non-null.
    let x = unsafe { &mut *ap.spec.ext };
    if x.ndims == 0 || vatt <= 0 {
        return Ok(false);
    }
    let (mut d, mut drel) = (-1i32, ptr::null_mut());
    for i in 0..x.ndims {
        let cand = list_nth(ap.dim_rels.cast(), i)?.cast::<c_void>();
        if (read::relopt_relid(cand) & 0xFFFF) as u32 == vno {
            d = i;
            drel = cand;
            break;
        }
    }
    if d < 0 {
        return Ok(false);
    }
    let dr0 = nodes::relation(drel.cast())[0];
    let ctp = read::relopt_cheapest_total_path(drel);
    // T_IndexOnlyScan = 84 in pl_tag_code
    if ((dr0 >> 16) & 0xFF) as u32 != RELOPT_BASEREL
        || invoke::bool_ptr_ptr(sift_agg_in_target as *mut sift_abi::PgNode, drel.cast(), v)? == 0
        || ctp.is_null()
        || tag_of(ctp.cast()) == 84
    {
        return Ok(false);
    }
    let rte = catalog::planner_rte(dr0 & 0xFFFF, ap.root.cast())?;
    let rt0 = nodes::rte(rte)[0];
    if (rt0 & 0xFF) != 1 || ((rt0 >> 8) & 0xFF) as u8 != RELKIND_RELATION || ((rt0 >> 16) & 1) != 0
    {
        return Ok(false);
    }
    let typlen = catalog::type_layout(v0[2] >> 32)?.0 as i64 as i16;
    let mut is_new = false;
    let c = rows_dim_wide_ref_slot_rs(&mut x.dim[d as usize], vatt, typlen, &mut is_new);
    if c < 0 {
        return Ok(false);
    }
    if is_new {
        let tidv = make_var((dr0 & 0xFFFF) as u32, SELF_ITEM_PTR_ATTNO, TIDOID, -1, 0, 0)? as usize
            as *mut sift_abi::PgNode;
        ap.dim_pexpr[d as usize][c as usize] = tidv.cast();
    }
    let mut col = zero_col();
    col.typid = INT8OID;
    col.src = SAGG_SRC_DIM;
    col.dim = d;
    col.slot = c;
    add_dim_key(p, col, SAGG_OUT_DIM_HEAP, entry)
}

fn rows_out_ext(
    p: *mut CAggPlan,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        let mut col = zero_col();
        match d {
            1 => out[0] = window_aggref(a)? as usize as u64,
            2 => {
                let ap = &mut *p;
                let w0 = nodes::window_function(a);
                if b == 0 {
                    let msg =
                    b"a window has PARTITION BY, ORDER BY or a frame that is not all the rows\0";
                    let _ = invoke::void_ptr_u32_ptr(
                        sift_agg_arm_refused_by as *mut sift_abi::PgNode,
                        SIFT_AGG_ARM_TOPN.as_ptr().cast_mut().cast(),
                        u64::from(AGG_REFUSE_TOPN_SHAPE),
                        msg.as_ptr().cast_mut().cast(),
                    )?;
                    return Ok(out);
                }
                let fnoid = w0[0] & 0xFFFF_FFFF;
                if ((w0[1] >> 32) & 1) == 0 {
                    let fnm = catalog::function_info(fnoid)?.0 as usize as *mut sift_abi::PgNode;
                    let msg = catalog::format_string(fnm)?;
                    let _ = invoke::void_ptr_u32_ptr(
                        sift_agg_arm_refused_by as *mut sift_abi::PgNode,
                        SIFT_AGG_ARM_TOPN.as_ptr().cast_mut().cast(),
                        u64::from(AGG_REFUSE_TOPN_SHAPE),
                        msg,
                    )?;
                    return Ok(out);
                }
                let ag = window_aggref(a)?;
                if !compile_agg_native_impl(p, ag)? {
                    let fnm = catalog::function_info(fnoid)?.0 as usize as *mut sift_abi::PgNode;
                    let msg = catalog::pg_try_cat_format_string(fnm)?;
                    let _ = invoke::void_ptr_u32_ptr(
                        sift_agg_arm_refused_by as *mut sift_abi::PgNode,
                        SIFT_AGG_ARM_TOPN.as_ptr().cast_mut().cast(),
                        u64::from(AGG_REFUSE_AGGREGATE),
                        msg,
                    )?;
                    return Ok(out);
                }
                let rel0 = nodes::relation(ap.rel.cast());
                let relid = nodes::rte(catalog::planner_rte(rel0[0] & 0xFFFF, ap.root.cast())?)[1];
                let named = copy_object(ag)? as usize as *mut sift_abi::PgNode;
                let vnos = throwing::varnos(ap.root.cast(), ag, u64::MAX)?;
                let desc =
                    if !bms_is_subset(vnos.cast(), rel0[1] as usize as *mut sift_abi::PgBitmapset)?
                    {
                        invoke::ptr_ptr_ptr_bool(
                            sift_agg_deparse_planning as *mut sift_abi::PgNode,
                            ap.root.cast(),
                            ag,
                            1,
                        )?
                    } else {
                        let _ = throwing::change_vars(named, rel0[0] & 0xFFFF)?;
                        throwing::deparse(named, relid)?
                    };
                let snode = throwing::make_string(desc)?;
                ap.spec.agg_desc = lappend(ap.spec.agg_desc.cast(), snode)?.cast();
                let at = ap.spec.naggs - 1;
                out[0] = u64::from(push_out(
                    p,
                    CSiftAggRowOut {
                        from: SAGG_OUT_TOTAL,
                        at,
                    },
                    c,
                )?);
            }
            3 => {
                if invoke::bool_ptr_ptr_ptr(
                    sift_agg_score_col as *mut sift_abi::PgNode,
                    p.cast(),
                    a as usize as *mut sift_abi::PgNode,
                    (&raw mut col).cast(),
                )? != 0
                {
                    out[0] = u64::from(push_col_key(p, &col, true, b)?);
                }
            }
            4 => {
                let ok = dim_wide_ref(p, a as usize as *mut sift_abi::PgNode, b)?
                    || (invoke::bool_ptr_ptr_ptr(
                        sift_agg_star_column as *mut sift_abi::PgNode,
                        p.cast(),
                        a as usize as *mut sift_abi::PgNode,
                        (&raw mut col).cast(),
                    )? != 0
                        && add_dim_key(p, col, SAGG_OUT_KEY, b)?);
                out[0] = u64::from(ok);
            }
            5 => {
                if compile_sort_key_impl(p, a as usize as *mut sift_abi::PgNode, &raw mut col)? {
                    out[0] = u64::from(push_col_key(p, &col, true, b)?);
                }
            }
            6 => {
                let rel = plan_rel_impl(p)?;
                if invoke::bool_ptr(
                    sift_agg_values_exact as *mut sift_abi::PgNode,
                    (&raw const rel).cast_mut().cast(),
                )? != 0
                    && compile_sort_key_impl(p, a as usize as *mut sift_abi::PgNode, &raw mut col)?
                {
                    out[0] = u64::from(push_col_key(p, &col, false, b)?);
                }
            }
            7 => {
                out[0] = invoke::bool_ptr_ptr_ptr(
                    sift_agg_score_col as *mut sift_abi::PgNode,
                    p.cast(),
                    a as usize as *mut sift_abi::PgNode,
                    (&raw mut col).cast(),
                )?
            }
            8 => {
                let ap = &*p;
                out = [
                    nodes::relation_target(ap.out.cast())[1],
                    nodes::relation(ap.rel.cast())[0] & 0xFFFF,
                    u64::from(ap.rows_from_store),
                    nodes::planner(ap.root.cast())[0],
                ];
            }
            9 => {
                let ap = &mut *p;
                if in_i32[0] == 0 {
                    ap.scan_tlist = ptr::null_mut();
                    ap.spec.out =
                        palloc((a as i32).max(1) as usize * mem::size_of::<CSiftAggRowOut>())?
                            .cast();
                } else if in_i32[0] == 1 {
                    out[0] = u64::from(push_out(
                        p,
                        CSiftAggRowOut {
                            from: SAGG_OUT_HEAP,
                            at: 0,
                        },
                        a,
                    )?);
                } else {
                    out[0] = (ap.scan_tlist) as usize as u64;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn rows_window_aggs_impl(
    expr: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let host = PtRestHost::new(&|_, a, b, c, d, _, i| rows_out_ext(ptr::null_mut(), a, b, c, d, i));
    let mut out = [0u64; 2];
    run_plan_tail_entry(28, &host, &[(expr) as usize as u64], &mut out)?;
    Ok(out[0] as usize as *mut sift_abi::PgNode)
}

pub fn rows_outputs_impl(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let _ext = PtRestHost::bind(|_, a, b, c, d, _, i| rows_out_ext(p, a, b, c, d, i));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(29, &host, &[], &mut out)?;
    Ok(out[0] != 0)
}

// ---- Placeholder helpers ----

fn join_quals_for_oj(jt: *mut sift_abi::PgNode, oj: u32) -> Result<u64, SiftError> {
    let t = tag_of(jt);
    if t == TAG_JOIN_EXPR {
        let j = nodes::join(jt);
        if (j[0] >> 32) as u32 == oj {
            return Ok(j[3]);
        }
        let q = join_quals_for_oj(j[1] as usize as *mut sift_abi::PgNode, oj)?;
        return if q != 0 {
            Ok(q)
        } else {
            join_quals_for_oj(j[2] as usize as *mut sift_abi::PgNode, oj)
        };
    }
    if t == TAG_FROM_EXPR {
        for item in list_to_vec(read::from_list(jt))? {
            let q = join_quals_for_oj(item as usize as *mut sift_abi::PgNode, oj)?;
            if q != 0 {
                return Ok(q);
            }
        }
    }
    Ok(0)
}

fn fact_present_expr(p: *mut CAggPlan, oj: u32) -> Result<u64, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let r0 = nodes::relation(ap.rel.cast());
    let relid = (r0[0] & 0xFFFF) as u32;
    let root = ap.root.cast::<c_void>();
    let parse = read::planner_parse(root).cast::<c_void>();
    let jt = read::query_jointree(parse);
    for sj in list_to_vec(read::planner_joins(root))? {
        let s0 = nodes::special_join(sj);
        let sj_oj = s0[0] as u32;
        let sj_jt = s0[0] >> 32;
        if sj_oj == oj
            && (bms_is_member(relid as i32, s0[2] as usize as *mut sift_abi::PgBitmapset)?
                || (sj_jt == 2
                    && bms_is_member(relid as i32, s0[1] as usize as *mut sift_abi::PgBitmapset)?))
        {
            let strict = if sj_jt == 1 {
                throwing::nonnullable(join_quals_for_oj(jt.cast(), sj_oj)?)?
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let mut atts = bms_copy(r0[2])?;
            if (relid as i32) < list_len(strict) {
                let srel = list_nth(strict, relid as i32)?.cast::<c_void>();
                let mut b = -1i32;
                loop {
                    b = bms_next_member(srel.cast(), b)?;
                    if b < 0 {
                        break;
                    }
                    if b + FIRST_LOW_INVALID_HEAP_ATTNO > 0 {
                        atts = bms_add_member(atts, b + FIRST_LOW_INVALID_HEAP_ATTNO)?;
                    }
                }
            }
            let tbl_oid = nodes::rte(catalog::planner_rte(u64::from(relid), root.cast())?)[1];
            let mut att = 0i32;
            loop {
                att = bms_next_member(atts.cast(), att)?;
                if att <= 0 {
                    break;
                }
                let t = catalog::attribute_layout(tbl_oid, att as u64)?;
                let v = make_var(
                    relid,
                    att as i16,
                    t.0 as u32,
                    t.1 as i64 as i32,
                    t.2 as u32,
                    0,
                )?;
                set::var_nulling(v, bms_make_singleton(oj as i32)?);
                let mut col = zero_col();
                if cols_api::read_of_rs(
                    p.cast(),
                    v as usize as *mut sift_abi::PgNode,
                    true,
                    (&raw mut col).cast(),
                )? {
                    return Ok(v);
                }
            }
        }
    }
    Ok(0)
}

fn ph_ext(
    p: *mut CAggPlan,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 => {
            out[0] = (catalog::outer_nulling(
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
            )?) as usize as u64
        }
        2 => {
            out[0] = invoke::bool_ptr_ptr(
                sift_agg_placeholder_is_expr as *mut sift_abi::PgNode,
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
            )?
        }
        3 => {
            out[0] = crate::plan::host::client::fd_get(
                a as usize as *mut sift_abi::PgNode,
                fields::FD_PLANNERINFO_JOIN_INFO_LIST,
            )
        }
        4 => {
            let rte = catalog::planner_rte(b, a as usize as *mut sift_abi::PgNode)?;
            out[0] = if (nodes::rte(rte)[0] & 0xFF) == 4 {
                4
            } else {
                0
            };
        }
        5 => out[0] = (catalog::placeholder_eval(a, b)?) as usize as u64,
        6 => {
            // SAFETY: `p` is valid.
            let ap = unsafe { &*p };
            let mut elem_oj = 0u32;
            let mut preserved = false;
            if !ap.elem_rel.is_null()
                && !ap.xseed.is_null()
                && unsafe { (*agg_ext_stream(ap.xseed, ap.elem_stream)).left }
            {
                let erelid = (nodes::relation(ap.elem_rel.cast())[0] & 0xFFFF) as i32;
                for sj in list_to_vec(
                    nodes::planner_relations(ap.root.cast())[3] as usize as *mut PgList,
                )? {
                    let s0 = nodes::special_join(sj);
                    if (s0[0] >> 32) == 1
                        && bms_is_member(erelid, s0[2] as usize as *mut sift_abi::PgBitmapset)?
                    {
                        elem_oj = s0[0] as u32;
                        break;
                    }
                }
            }
            if !ap.xseed.is_null() {
                let x = unsafe { &*ap.xseed };
                for i in 0..x.ndims as usize {
                    preserved |= agg_star_preserves_dim(x.dim[i].mode);
                }
            }
            let r0 = nodes::relation(ap.rel.cast());
            let erelids = if !ap.elem_rel.is_null() {
                nodes::relation(ap.elem_rel.cast())[1]
            } else {
                0
            };
            out = [
                (ap.root) as usize as u64,
                (r0[0] & 0xFFFF) | (u64::from(elem_oj) << 32),
                r0[1],
                erelids | (u64::from(preserved) << 63),
            ];
        }
        7 => {
            let eval_at = catalog::placeholder_eval(a, b)?;
            out[0] = (catalog::add_nulling(
                c as usize as *mut sift_abi::PgNode,
                eval_at,
                in_u64[0] as usize as *mut sift_abi::PgNode,
            )?) as usize as u64;
        }
        8 => out[0] = fact_present_expr(p, a as u32)?,
        9 => {
            // SAFETY: `p` is valid.
            let erelid = (nodes::relation(unsafe { (*p).elem_rel.cast() })[0] & 0xFFFF) as u32;
            out[0] = make_var(erelid, SIFT_AGG_ELEM_PRESENT, INT8OID, -1, 0, 0)?;
        }
        10 => {
            let bj = copy_object(a as usize as *mut sift_abi::PgNode)?;
            set::placeholder(bj as usize as *mut sift_abi::PgNode, 0, b);
            out[0] = bj;
        }
        _ => {}
    }
    Ok(out)
}

fn has_phv_walk(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if tag_of(n) == TAG_PHV {
        return Ok(true);
    }
    for k in expr_kids(n, false)? {
        if has_phv_walk(k as usize as *mut sift_abi::PgNode)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn ph_below_join(n: *mut sift_abi::PgNode) -> bool {
    !n.is_null() && tag_of(n) == TAG_PHV && bms_is_empty(nodes::placeholder(n)[2])
}

pub(crate) fn below_join_strip_mut(n: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if ph_below_join(x as usize as *mut sift_abi::PgNode) {
            return Ok(Some(below_join_strip_mut(
                nodes::placeholder(x as usize as *mut sift_abi::PgNode)[0] as usize
                    as *mut sift_abi::PgNode,
            )?));
        }
        Ok(None)
    })
}

fn nonstrict_below_join_walk(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if ph_below_join(n) {
        let pe = nodes::placeholder(n)[0] as usize as *mut sift_abi::PgNode;
        return Ok(invoke::bool_ptr(agg_node_null_on_null as *mut sift_abi::PgNode, pe)? == 0);
    }
    for k in expr_kids(n, false)? {
        if nonstrict_below_join_walk(k as usize as *mut sift_abi::PgNode)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn placeholder_values_impl(p: *mut CAggPlan, n: u64) -> Result<(bool, u64), SiftError> {
    if n == 0
        || p.is_null()
        || unsafe { (*p).root.is_null() }
        || nodes::planner_params(unsafe { (*p).root.cast() })[1] == 0
        || !has_phv_walk(n as usize as *mut sift_abi::PgNode)?
    {
        return Ok((true, copy_object(n as usize as *mut sift_abi::PgNode)?));
    }
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, _| ph_ext(p, a, b, c, d, u));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(22, &host, &[n], &mut out)?;
    Ok((out[0] != 0, out[1]))
}

pub fn placeholder_key_impl(
    p: *mut CAggPlan,
    n: *mut sift_abi::PgNode,
) -> Result<(bool, *mut sift_abi::PgNode, bool), SiftError> {
    if n.is_null()
        || p.is_null()
        || unsafe { (*p).root.is_null() }
        || nodes::planner_params(unsafe { (*p).root.cast() })[1] == 0
        || !has_phv_walk(n)?
    {
        return Ok((
            true,
            copy_object(n)? as usize as *mut sift_abi::PgNode,
            false,
        ));
    }
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, _| ph_ext(p, a, b, c, d, u));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 3];
    run_plan_tail_entry(23, &host, &[n as usize as u64], &mut out)?;
    Ok((
        out[0] != 0,
        out[1] as usize as *mut sift_abi::PgNode,
        out[2] != 0,
    ))
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_nulled_placeholder(
    n: *mut c_void,
    root: *mut sift_abi::HostPlannerInfo,
) -> bool {
    if n.is_null() || root.is_null() || nodes::planner_params(root.cast())[1] == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host =
                PtRestHost::new(&|_, a, b, c, d, u, _| ph_ext(ptr::null_mut(), a, b, c, d, u));
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                20,
                &host,
                &[(n) as usize as u64, (root) as usize as u64],
                &mut out,
            )?;
            Ok(out[0] != 0)
        })
    }
}

pub(crate) fn placeholder_unwrap_impl(
    root: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null()
        || root.is_null()
        || nodes::planner_params(root.cast())[1] == 0
        || tag_of(n) != TAG_PHV
    {
        return Ok(n);
    }
    let host = PtRestHost::new(&|_, a, b, c, d, u, _| ph_ext(ptr::null_mut(), a, b, c, d, u));
    let mut out = [0u64; 2];
    run_plan_tail_entry(
        21,
        &host,
        &[(root) as usize as u64, (n) as usize as u64],
        &mut out,
    )?;
    Ok(out[0] as usize as *mut sift_abi::PgNode)
}

pub unsafe extern "C" fn sift_agg_placeholder_strip_strict(n: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        (run_pg(0u64, || {
            if nonstrict_below_join_walk(n.cast())? {
                Ok(0)
            } else {
                below_join_strip_mut(n.cast())
            }
        }) as usize as *mut sift_abi::PgNode)
            .cast()
    }
}

pub unsafe extern "C" fn sift_agg_placeholder_above_join(n: *mut c_void) -> *mut c_void {
    if n.is_null() {
        return n;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(n, || {
            if !has_phv_walk(n.cast())? {
                return Ok(n);
            }
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(24, &host, &[(n) as usize as u64], &mut out)?;
            Ok((out[0] as usize as *mut sift_abi::PgNode).cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_placeholder_values(
    p: *mut CAggPlan,
    n: *mut c_void,
    out_n: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, res) = placeholder_values_impl(p, (n) as usize as u64)?;
            if !out_n.is_null() {
                *out_n = u2p(res);
            }
            Ok(ok)
        })
    }
}

pub unsafe extern "C" fn sift_agg_having_filter_push(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(3, &host, &[(q) as usize as u64], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
