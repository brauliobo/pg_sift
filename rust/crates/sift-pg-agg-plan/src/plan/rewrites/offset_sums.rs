#![cfg(feature = "host-pg")]
use crate::plan::abi::rewrite::{F_SUM_INT2, TAG_OPER_EXPR, zero_col};
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, bms_is_member, bms_membership, copy_object, expr_kids, expr_replace_kids, lappend_int,
    list_first, list_len, list_make1, list_make1_oid, list_member_int, list_member_oid, make_arg_list, make_int8_const,
    make_null_const, make_opclause, run_pg, tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts::F_COUNT_ANY;
use crate::plan::expr::compile::{sift_vn_derive_of_rs, strip_zero_interval};
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::host::scope::run::SiftAggResolver;
use crate::plan::host::{invoke, rewrite as nodes, snapshot};
use crate::plan::ir::extract_grain::{date_trunc_source, date_trunc_unit};
use crate::plan::rewrites::planner::{derive_pack_rs, derive_unpack_rs, write_derive_rs};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT2OID, INT8OID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
use sift_planner::plan_rewrites::dispatch_entry;
fn int8_op(nm: &[u8], l: u64, r: u64, ret: u32) -> Result<u64, SiftError> {
    let op = crate::plan::host::pg::lookup_operator(
        u64::from(INT8OID),
        u64::from(INT8OID),
        u64::from(0 != 0),
        nm.as_ptr().cast_mut().cast(),
    )? as u32;
    let e = make_opclause(op, ret, l, r, 0)?;
    set::operator_function(e, catalog::operator_info(u64::from(op))?[0]);
    Ok(e)
}
enum RwState<'a> {
    Column(&'a mut CSiftAggCol),
    Derive(&'a SiftAggResolver, Option<PgRef<'a, sys::Node>>, &'a mut CSiftAggDerive),
}
fn rw_ext_dispatch(
    rc: Option<&mut RwState<'_>>,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let a_p = crate::pg::node_ptr(a);
    let b_p = crate::pg::node_ptr(b);
    match op {
        600 => {
            if b == 1 {
                out[0] = u64::from(catalog::pg_try_cat_operator_info(a)?.0 != 0);
            } else {
                let kids = expr_kids(a_p, true)?;
                let mut nkids = Vec::with_capacity(kids.len());
                for k in kids {
                    nkids.push((collapse_offset_sums_impl(unsafe { PgRef::from_raw(k.cast()) })?) as usize as u64);
                }
                out[0] = expr_replace_kids(a_p, &nkids)?;
            }
        }
        601 => {
            let sum = crate::pg::node_ptr(copy_object(a_p)?);
            let cnt = crate::pg::node_ptr(copy_object(a_p)?);
            set::agg_function(sum, u64::from(F_SUM_INT2), nodes::aggregate(sum)[0] >> 32);
            set::agg_types(sum, list_make1_oid(INT2OID)?, nodes::aggregate_options(sum)[1]);
            set::agg_args(sum, make_arg_list(copy_object(b_p)?)?);
            set::agg_numbers(sum, (-1i64) as u64, (-1i64) as u64);
            set::agg_function(cnt, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            set::agg_transition(cnt, u64::from(INT8OID), 0);
            set::agg_types(cnt, list_make1_oid(INT2OID)?, nodes::aggregate_options(cnt)[1]);
            set::agg_args(cnt, make_arg_list(copy_object(b_p)?)?);
            set::agg_numbers(cnt, (-1i64) as u64, (-1i64) as u64);
            let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut())?;
            let cx = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
            let eq0 = int8_op(b"=\0", copy_object(cnt)?, make_int8_const(0)?, BOOLOID)?;
            set::when_results(w, eq0, make_null_const(INT8OID, -1, 0)?);
            set::when_location(w, (-1i64) as u64);
            let mul = int8_op(b"*\0", make_int8_const(in_u64[0] as i64)?, cnt as usize as u64, INT8OID)?;
            let add = int8_op(b"+\0", sum as usize as u64, mul, INT8OID)?;
            set::case_type(cx, u64::from(INT8OID), ((-1i32) as u32 as u64) << 32);
            set::case_args(cx, list_make1(w)?);
            set::case_results(cx, 0, add);
            out[0] = cx as usize as u64;
        }
        602 => match c {
            0 => {
                let rel = crate::plan::host::inspect::simple_rel(a_p, b as i64);
                let ok =
                    !rel.is_null() && ((nodes::relation(unsafe { PgRef::from_raw(rel.cast()) })[0] >> 24) & 0xFF) == 0;
                let baserels = read::planner_baserels(a_p);
                out = [
                    u64::from(ok),
                    (rel) as usize as u64,
                    u64::from(
                        bms_membership(unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(baserels.cast()) }) == 1,
                    ),
                    0,
                ];
            }
            1 => {
                let p0 = nodes::planner(unsafe { PgRef::from_raw(a_p.cast()) });
                let eqc = read::planner_classes(a_p).cast::<c_void>();
                let gsets = read::query_grouping_sets(crate::pg::node_ptr(p0[0])).cast::<c_void>();
                out = [(eqc) as usize as u64, p0[2], (gsets) as usize as u64, 0];
            }
            2 => {
                let rte = crate::plan::host::pg::planner_rte(a_p.cast(), b)?;
                out[0] = nodes::rte(unsafe { PgRef::from_raw(rte.cast()) })[1];
            }
            _ => {
                let att = in_i32[0] as i16;
                let old_no = read::var_no(a_p);
                set::var_source(a, old_no, i64::from(att) as u64);
                let t = catalog::attribute_layout(b, i64::from(att) as u64)?;
                set::var_type(a_p, t.0, (t.1 & 0xFFFF_FFFF) | (t.2 << 32));
            }
        },
        603 => {
            if c == 0 {
                let r0 = nodes::relation(unsafe { PgRef::from_raw(a_p.cast()) });
                out = [r0[0] & 0xFFFF, r0[1], r0[2], r0[3]];
            } else {
                let r1 = nodes::relation_paths(unsafe { PgRef::from_raw(a_p.cast()) });
                out = [r1[0] as usize as u64, r1[1] as usize as u64, 0, 0];
            }
        }
        604 => {
            if c == 0 {
                let i0 = nodes::index(a_p.cast());
                let nk = (i0[1] >> 16) & 0xFFFF;
                let pred_ok = if i0[3] == 0 {
                    true
                } else {
                    ((i0[1] >> 32) & 1) != 0
                        && crate::plan::host::pg::ast_implied(
                            crate::pg::node_ptr(i0[3]),
                            crate::plan::host::pg::ast_actual_clauses(b_p, 0)?,
                            0,
                        )? != 0
                };
                let ok = ((i0[1] >> 33) & 1) != 0
                    && ((i0[1] >> 34) & 1) != 0
                    && ((i0[1] >> 35) & 1) == 0
                    && nk >= 1
                    && pred_ok;
                let nnd = catalog::nulls_equal(a_p)?;
                out = [u64::from(ok), nk, nnd, 0];
            } else {
                // SAFETY: the index selected by the rewrite remains live for this lookup.
                if let Some(ix) = unsafe { PgRef::<sys::IndexOptInfo>::from_raw(a_p.cast()) } {
                    let k = b as usize;
                    out[0] = u64::from(ix.key_columns().get(k).unwrap_or_default() as u32);
                    out[1] = u64::from(ix.key_opfamilies().get(k).unwrap_or_default());
                    out[2] = u64::from(ix.key_collations().get(k).unwrap_or_default());
                }
            }
        }
        605 => {
            if c == -1 {
                let em = nodes::member(a_p);
                out[0] = u64::from(em[2] == 0 && bms_equal(em[3], b)?);
                out[1] = em[0];
            } else {
                let ec = nodes::equivalence_class(a);
                let has_c = (ec[0] & 1) != 0;
                let has_v = ((ec[0] >> 1) & 1) != 0;
                let ok = has_c
                    && !has_v
                    && list_member_oid(unsafe { PgOidList::from_raw(crate::pg::u64_ptr(ec[1])) }, b as u32)
                    && (c == 0 || ec[2] == c as u32 as u64);
                out[0] = u64::from(ok);
                out[1] = ec[3];
            }
        }
        606 => match c {
            0 => {
                let tl = read::query_target_list(read::planner_parse(a_p)).cast::<c_void>();
                let sg = nodes::sort_group(b);
                out = [
                    crate::plan::host::pg::sort_expression(crate::pg::node_ptr(b), tl.cast())? as usize as u64,
                    sg[1],
                    sg[0],
                    0,
                ];
            }
            1 => out[0] = u64::from(list_member_int(a, b as i32)?),
            _ => {
                let dist = crate::pg::node_ptr(nodes::aggregate_options(a_p)[1]);
                if list_len(dist) == 1 {
                    out[0] = 1;
                    out[1] = nodes::sort_group(list_first(dist)? as usize as u64)[1];
                }
            }
        },
        607 => {
            if c == 2 {
                let r = nodes::restriction(a);
                let pushed = ((r[1] >> 1) & 1) != 0;
                let ok = !pushed
                    && !bms_is_empty(r[2])
                    && !bms_is_member(b as i32, unsafe {
                        sift_pg_base::pg::borrow::PgSet::from_raw(crate::pg::u64_ptr(r[2]))
                    })?
                    && tag_of(crate::pg::node_ptr(r[0])) == TAG_OPER_EXPR;
                out = [u64::from(ok), r[0], 0, 0];
            } else if b == 0 {
                out[0] = nodes::restriction(a)[0];
            } else {
                out[0] = nodes::operator(a_p)[2] >> 32;
            }
        }
        608 => {
            if c == 2 {
                if let Some(RwState::Column(col)) = rc {
                    col.typid = a as u32;
                }
            } else {
                let rs = nodes::resolver(a);
                let mut col = zero_col();
                if invoke::bool_ptr_ptr_bool_ptr(rs.0, rs.1, b_p, 0, (&raw mut col).cast())? != 0 {
                    let jf = i32::from(col.jtype)
                        | (i32::from(col.jsonb_cast) << 1)
                        | (i32::from(col.jint) << 2)
                        | (col.jmember << 3);
                    if c == 1
                        && let Some(RwState::Column(dst)) = rc
                    {
                        **dst = col;
                    }
                    out = [
                        1,
                        if c == 1 {
                            u64::from(col.typid)
                        } else {
                            u64::from(col.attno as u32) | (u64::from(col.typid) << 32)
                        },
                        u64::from(col.src) | (u64::from(col.slot as u32) << 32),
                        u64::from(col.scale as u16)
                            | (u64::from(col.jleaf as u16) << 16)
                            | (u64::from(jf as u32) << 32),
                    ];
                }
            }
        }
        609 => {
            let (found, stride) = if c == 0 {
                (1, date_trunc_unit(unsafe { PgRef::from_raw(a_p.cast()) })?)
            } else {
                let source = date_trunc_source(unsafe { PgRef::from_raw(strip_zero_interval(a_p)?.cast()) })?;
                (source.map_or(0, |(node, _)| crate::pg::p2u(node)), source.map(|(_, stride)| stride))
            };
            if let Some(stride) = stride {
                (out[0], out[1]) = (found, stride as u64);
            }
        }
        610 => {
            let enc = snapshot::planner_constants().encoding;
            let lim = snapshot::expression_limits();
            let arith = nodes::resolver(a).2;
            let utf8 = enc & (1 << 16) != 0;
            out = [
                u64::from(arith) | (u64::from(utf8) << 1) | (u64::from(utf8 || (enc >> 24) & 0xff == 1) << 2),
                lim.case_conds,
                lim.arith_tokens,
                lim.arith_stack,
            ];
        }
        611 | 612 => {
            if let Some(RwState::Derive(rs, expr, dst)) = rc {
                if op == 611 {
                    write_derive_rs(dst, in_u64, io_u8, c);
                } else if let Some(e) = *expr {
                    out[0] = u64::from(sift_vn_derive_of_rs(rs, e, dst)?);
                }
            }
        }
        _ => {}
    }
    Ok(out)
}
fn run_rw(entry: u32, rc: Option<&mut RwState<'_>>, args: &[u64]) -> Result<[u64; 3], SiftError> {
    let cell = core::cell::RefCell::new(rc);
    let _ext = PlanRestHost::bind(|op, a, b, c, u, i, b8| {
        let mut g = cell.borrow_mut();
        rw_ext_dispatch(g.as_deref_mut(), op, a, b, c, u, i, b8)
    });
    let host = PlanRestHost::new(&_ext);
    let mut out = [0; 3];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out)
}
fn has_offset_sum_cand(n_r: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(n_r) = n_r else {
        return Ok(false);
    };
    if let Some(agg) = n_r.cast::<sys::Aggref>()
        && agg.aggfilter().is_none()
        && agg.aggorder().is_empty()
        && agg.aggdistinct().is_empty()
        && agg.args().len() == 1
        && agg
            .args()
            .of::<sys::TargetEntry>()
            .next()
            .and_then(|t| t.expr())
            .is_some_and(|e| e.cast::<sys::OpExpr>().is_some())
    {
        return Ok(true);
    }
    for k in super::children(n_r, false, None)? {
        if has_offset_sum_cand(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn collapse_offset_sums_impl(expr: Option<PgRef<'_, sys::Node>>) -> Result<*mut PgNode, SiftError> {
    if !has_offset_sum_cand(expr)? {
        return Ok(expr.map_or(ptr::null_mut(), |v| v.as_ptr().cast()));
    }
    Ok(crate::pg::node_ptr(run_nodes(7, expr, None)?[0]))
}

fn run_nodes(
    entry: u32,
    a: Option<PgRef<'_, sys::Node>>,
    b: Option<PgRef<'_, sys::Node>>,
) -> Result<[u64; 3], SiftError> {
    let args = [a, b].map(|n| n.map_or(0, |v| v.as_ptr() as u64));
    run_rw(entry, None, &args)
}

pub fn count_counts_rows_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    agg: PgRef<'_, sys::Aggref>,
) -> Result<bool, SiftError> {
    Ok(run_nodes(8, root.map(PgRef::node), Some(agg.node()))?[0] != 0)
}
pub fn distinct_key_of_row_impl(
    agg: PgRef<'_, sys::Aggref>,
    rel: PgRef<'_, sys::RelOptInfo>,
) -> Result<bool, SiftError> {
    Ok(run_nodes(9, Some(agg.node()), Some(rel.node()))?[0] != 0)
}
pub fn count_present_vars_impl<'a>(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    agg: PgRef<'a, sys::Aggref>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let vars = run_nodes(10, root.map(PgRef::node), Some(agg.node()))?[0];
    // SAFETY: the rewrite returns a variable list in the aggregate's planner context.
    Ok(unsafe { PgListRef::from_raw(crate::pg::u64_ptr(vars)) })
}
pub fn affine_of_impl(e: PgRef<'_, sys::Node>) -> Result<(Option<PgRef<'_, sys::Node>>, i64, u32), SiftError> {
    let [var, delta, typid] = run_nodes(11, Some(e), None)?;
    // SAFETY: the affine variable is part of the input expression.
    Ok((unsafe { PgRef::from_raw(crate::pg::u64_ptr(var)) }, delta as i64, typid as u32))
}
pub fn date_trunc_bin_impl(
    rs: &crate::plan::abi::rewrite::CSiftAggResolver,
    e: PgRef<'_, sys::Node>,
    src: &mut CSiftAggCol,
) -> Result<(bool, i64, bool), SiftError> {
    let mut rc = RwState::Column(src);
    let [ok, stride, date] = run_rw(12, Some(&mut rc), &[ptr::from_ref(rs) as u64, e.as_ptr() as u64])?;
    Ok((ok != 0, stride as i64, date != 0))
}
pub fn sift_agg_derive_of(
    rs: &SiftAggResolver,
    e: Option<PgRef<'_, sys::Node>>,
    key: bool,
    d: Option<&mut CSiftAggDerive>,
) -> Result<Option<u32>, sift_host::SiftError> {
    let mut state = d.map(|dst| {
        *dst = FromZeros::new_zeroed();
        RwState::Derive(rs, e, dst)
    });
    let [ok, typid, _] =
        run_rw(13, state.as_mut(), &[ptr::from_ref(rs) as u64, super::node_ptr(e) as u64, u64::from(key)])?;
    Ok((ok != 0).then_some(typid as u32))
}
pub unsafe extern "C" fn sift_agg_derive_pack(ints: *mut c_void, s: *const CSiftAggSpec) -> *mut c_void {
    unsafe {
        run_pg(ints, || {
            let Some(sp) = s.as_ref() else {
                return Ok(ints);
            };
            let encoded = derive_pack_rs(sp)?;
            let mut l = ints;
            for v in encoded {
                l = lappend_int(l.cast(), v)?.cast();
            }
            Ok(l)
        })
    }
}
pub unsafe extern "C" fn sift_agg_derive_unpack(s: *mut CSiftAggSpec, ints: *const c_void, at: c_int) {
    unsafe {
        run_pg((), || {
            let Some(sp) = s.as_mut() else {
                return Ok(());
            };
            let buf: Vec<i32> = sift_pg_base::pg::ast::list_iter_int(ints.cast()).skip(at.max(0) as usize).collect();
            derive_unpack_rs(sp, &buf)
        });
    }
}
