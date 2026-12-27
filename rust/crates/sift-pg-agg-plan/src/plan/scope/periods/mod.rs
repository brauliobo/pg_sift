//! Rust host implementations replacing `src/host_pg/agg_plan_scope_a.c`
//! (periods & key_rels), `agg_plan_scope_cover.c`, and `agg_plan_scope_window.c`.
//!
//! All pure planning logic runs in `#![forbid(unsafe_code)]` crates
//! (`sift_vec::scope_plan_ops` and `sift_scope_plan::window_core`), using
//! `scope_pg_leaf` (`SIFT_HOST_TRY`) for irreducible PostgreSQL AST/catalog ops.
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod cover;
#[cfg(feature = "host-pg")]
pub mod window;

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_host::SiftError;
use sift_scope_plan::window::classify_month_group;
use sift_scope_plan::window::classify_period_interval_op;
use sift_scope_plan::window::eval_range_bounds;
use sift_scope_plan::window::normalize_interval;
use sift_scope_plan::window::parse_time_grain;
use sift_scope_plan::window::shift_ts_safe;
use sift_scope_plan::window::time_type_ok;
use sift_scope_plan::window::unwrap_date_cast_bound;
use sift_scope_plan::window::unwrap_date_trunc_bound;
use sift_vec::scope_plan::cover_engine::run_compile_member_cover;
use sift_vec::scope_plan::cover_engine::run_cover_semi;
use sift_vec::scope_plan::cover_engine::run_match_mat_cte;
use sift_vec::scope_plan::cover_engine::run_nested_arm;
use sift_vec::scope_plan::cover_engine::run_outer_join;
use sift_vec::scope_plan::cover_engine::run_topk_in_reach;
use sift_vec::scope_plan::cover_engine::semi_ok_check;
use sift_vec::scope_plan::periods_engine::is_period_values_label;
use sift_vec::scope_plan::periods_engine::run_compile_periods;
use sift_vec::scope_plan::periods_engine::run_period_case_label;
use sift_vec::scope_plan::periods_engine::run_period_col;
use sift_vec::scope_plan::periods_engine::run_period_rel_rows;
use sift_vec::scope_plan::periods_engine::run_period_same_labels;
use sift_vec::scope_plan::periods_engine::run_periods_begin;
use sift_vec::scope_plan::periods_engine::run_try_periods;
use sift_vec::scope_plan::periods_math::SpanNorm;
use sift_vec::scope_plan::periods_math::TimeBound;
use sift_vec::scope_plan::periods_math::TimeSpan;
use sift_vec::scope_plan::periods_math::norm_span;
use sift_vec::scope_plan::periods_math::period_label_type_ok;
use sift_vec::scope_plan::rewrite_keyrels::run_try_key_rels;

use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg, CSiftScopeSemi};
use crate::plan::scope::dim_compose::{scope_ec_equality, scope_unique_col};
use crate::plan::scope::keys_cube::keys::{
    any_sublink_lhs, key_bound, key_count_ok, key_var, pairs_attno, runtime_stable_expr,
};
use crate::plan::scope::match_driver::{
    sift_agg_scope_folded_semi, sift_agg_scope_match_two_paths, sift_agg_scope_pairs_joined,
    sift_agg_scope_pairs_ok, sift_agg_scope_rel_is_semi,
};
use crate::plan::scope::matching::pairs::{member_equality, plain_relation};
use crate::plan::scope::matching::{
    key_clause, only_varno, plain_rel_rte, plain_select, pred_exact,
};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, PgScopeHost, TryAuxCtx, bms_add, bms_copy, bms_del,
    bms_free, bms_intersect, bms_is_member, bms_is_subset, bms_next, bms_overlap, bms_singleton,
    bms_union, cat, copy_obj, exec, expr_eq, expr_type_mod_coll, init_aux_scope_plan, lappend,
    lappend_int, list_len, list_make1, list_member, list_nth, list_nth_oid, make_time_const, p2u,
    pg, pg_alloc_typed, pg_free, pg_only_host, rel_at, rte_fetch, scope_pg_call, strip_relabel,
    tag, text_datum_to_string, u2p,
};
use crate::plan::scope::plan_driver::sift_agg_scope_compile_summary_rel;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_ok, index_col, opfamily};
use crate::plan::scope::route_plan::route_keys_eval;
use crate::plan::scope::union_probe::sift_agg_scope_match_union_probe;

use crate::plan::consts::OID_DATE;
use crate::plan::consts::OID_TIMESTAMP;
const OID_INTERVAL: u32 = 1186;
use crate::plan::consts::OID_DATERANGE;
use crate::plan::consts::OID_JSONB;
use crate::plan::consts::OID_TSRANGE;
use crate::plan::consts::OID_TSTZRANGE;
const PG_CATALOG_NS: u32 = 11;
use crate::abi::consts::F_DATE_TIMESTAMP;
use crate::abi::consts::F_DATE_TIMESTAMPTZ;
use crate::abi::consts::F_TIMESTAMP_DATE;
use crate::abi::consts::F_TIMESTAMPTZ_DATE;
use crate::plan::consts::F_ELEM_CONTAINED_BY_RANGE;
use crate::plan::consts::F_RANGE_CONTAINS_ELEM;
const SCOPE_BOUND_UTC_ONLY: i32 = 0x100;

pub use sift_pg_core::sys::root::col::abi::PgInterval;
const ZERO_INTERVAL: PgInterval = PgInterval {
    time: 0,
    day: 0,
    month: 0,
};

#[inline]
pub fn is_int_type(t: u32) -> bool {
    t == 20 || t == 21 || t == 23
}

#[inline]
pub fn is_var_att(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    if t != 1 {
        return Ok(false);
    }
    let v = pg(4, bare, 0, 0)?;
    Ok(v[0] as i32 == varno && v[1] as i16 == attno && v[2] == 0)
}

#[inline]
pub fn is_not_null(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    if tag(n)? != 6 {
        return Ok(false);
    }
    let nt = pg(7, n, 0, 7)?;
    Ok(nt[1] == 1 && nt[2] == 0 && is_var_att(nt[0], varno, attno)?)
}

#[inline]
pub fn is_int_eq_op(op: u64) -> Result<bool, SiftError> {
    let o = pg(7, op, 0, 1)?;
    if list_len(o[0])? != 2 {
        return Ok(false);
    }
    let l = list_nth(o[0], 0)?;
    let r = list_nth(o[0], 1)?;
    let lt = expr_type_mod_coll(l)?.0;
    let rt = expr_type_mod_coll(r)?.0;
    Ok(is_int_type(lt) && is_int_type(rt) && pg(6, o[1], 1976, 23)?[0] == 3)
}

pub fn eval_const_node(expr: u64, like: u64) -> Result<u64, SiftError> {
    Ok(cat(2, expr, like, 0, &[0, 0, 0, 0, 0, 0, 0, 10])?[0])
}

/* ---- Periods engine (`agg_plan_scope_a.c`) ---- */

fn periods_ext(
    tc: Option<&TryAuxCtx>,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            100 => {
                if b != 0 && tag(b)? == 1 {
                    let p = u2p::<CScopePlan>(a);
                    let tc_col = (*p).layout.time_col;
                    if index_col(p, u2p(b))? == tc_col {
                        out[0] = 1;
                    }
                }
            }
            101 => {
                let p = &*u2p::<CScopePlan>(a);
                let pr_id = if p.period_rel.is_null() {
                    0
                } else {
                    pg(10, p2u(p.period_rel), 0, 0)?[0]
                };
                let psv_att = if p.period_shift_var.is_null() {
                    0
                } else {
                    pg(4, p2u(p.period_shift_var), 0, 0)?[1]
                };
                out[0] = match c {
                    0 => pr_id,
                    1 => p2u(p.root),
                    _ => psv_att,
                };
                out[1] = match c {
                    0 => p2u(p.period_or),
                    1 => u64::from(p.spec.time_type),
                    _ => u64::from(p.period_shift_neg),
                };
                out[2] = if c == 0 {
                    p.spec.nperiods as u64
                } else {
                    p2u(p.period_rel)
                };
                out[3] = if c == 0 {
                    u64::from(!p.leaf.is_null())
                        | ((p.ndim_rels as u16 as u64) << 8)
                        | ((p.layout.time_col as u16 as u64) << 24)
                } else {
                    0
                };
            }
            102 => {
                let p = &*u2p::<CScopePlan>(a);
                out[0] = match c {
                    0 => p2u(p.lo_exprs),
                    1 => p2u(p.period_exprs),
                    _ => pg(10, p2u(p.fact), 0, 0)?[1],
                };
                if c == 0 {
                    out[1] = p2u(p.hi_exprs);
                    out[2] = p2u(p.lo_strats);
                    out[3] = p2u(p.hi_strats);
                }
            }
            103 => {
                let p = &mut *u2p::<CScopePlan>(a);
                p.lo_exprs = u2p(in_u64[0]);
                p.hi_exprs = u2p(in_u64[1]);
                p.lo_strats = u2p(in_u64[2]);
                p.hi_strats = u2p(in_u64[3]);
            }
            104 => {
                let p = &mut *u2p::<CScopePlan>(a);
                p.spec.period_labels = u2p(b);
                p.spec.nperiods = c;
                p.spec.nlabels = in_i32[0];
                p.spec.grouped_const = true;
            }
            105 => {
                let p = &mut *u2p::<CScopePlan>(a);
                let nl = lappend(p2u(p.period_exprs), b)?;
                p.period_exprs = u2p(nl);
                out[0] = (list_len(nl)? - 1) as u64;
            }
            106 => {
                (*u2p::<CScopePlan>(a)).period_or = u2p(b);
            }
            107 => {
                let relid = pg(10, b, 0, 0)?[0] as u32;
                let rte = rte_fetch(a, relid)?;
                let r0 = pg(9, rte, 0, 0)?;
                let k = r0[0] & 0xF;
                let body = if k == 3 {
                    crate::plan::scope::pg_leaf::pg_raw(u2p(rte), 10, a, 0, 9)?[0]
                } else {
                    0
                };
                out[0] = (if k == 1 || k == 3 { k } else { 0 }) | (r0[0] & !0xFu64);
                out[1] = if k == 1 { r0[1] } else { 0 };
                out[2] = if body != 0 { pg(10, body, 0, 6)?[0] } else { 0 };
            }
            108 => {
                let p = &*u2p::<CScopePlan>(a);
                let pr_id = pg(10, p2u(p.period_rel), 0, 0)?[0];
                let f_ji = pg(10, p2u(p.fact), 0, 3)?[2];
                let nji = list_len(f_ji)?;
                let mut quals = 0u64;
                let mut ok = true;
                for i in 0..nji {
                    let ri = list_nth(f_ji, i)?;
                    let rinfo = pg(7, ri, 0, 12)?;
                    if bms_is_member(pr_id as i32, rinfo[2])? {
                        let mr = cat(2, rinfo[0], 3, 0, &[pr_id, 0, 0, b, 0, 0, 0, 9])?;
                        if mr[1] == 0 {
                            ok = false;
                        }
                        quals = lappend(quals, mr[0])?;
                    }
                }
                out[0] = u64::from(ok);
                out[1] = quals;
            }
            109 => {
                out[0] = u64::from(compile_window_qual(u2p(a), u2p(b))?);
            }
            110 => {
                let tt = c as u32;
                out[0] = make_time_const(tt, a as i64)?;
                out[1] = make_time_const(tt, b as i64)?;
            }
            111 => {
                let p = &mut *u2p::<CScopePlan>(a);
                let n = c.max(0) as usize;
                let arr = pg_alloc_typed::<PgInterval>(n, false)?;
                let sl = crate::guard::opt_slice_mut(arr, n);
                for i in 0..n {
                    sl[i] = PgInterval {
                        time: in_u64[i] as i64,
                        day: in_i32[i * 2 + 1],
                        month: in_i32[i * 2],
                    };
                }
                p.spec.period_shift = arr.cast();
                p.spec.has_period_shift = true;
                p.spec.month_shifted = true;
            }
            112 => {
                let cv = pg(5, a, 0, 0)?[2];
                let r = cat(4, cv, 0, 1, &[])?;
                if r[0] != 0 {
                    out[0] = 1;
                    out[1] = r[1];
                    out[2] = r[2];
                }
            }
            113 => {
                let cv = pg(5, a, 0, 0)?[2];
                let sp = cat(4, cv, 0, 0, &[])?[0];
                let r = cat(4, sp, 2, 1, &[])?;
                pg_free(sp)?;
                if r[0] != 0 {
                    out[0] = cat(1, u64::from(OID_DATE), 1, 0, &[0, 4, r[1], 0, 1, u64::MAX])?[0];
                }
            }
            114 => {
                let ts = in_u64[0] as i64;
                if shift_ts_safe(ts, in_i32[0], in_i32[1], in_u64[1] as i64).is_some() {
                    let r = cat(
                        4,
                        ts as u64,
                        1,
                        1,
                        &[in_i32[0] as i64 as u64, in_i32[1] as i64 as u64, in_u64[1]],
                    )?;
                    let target_ty = in_i32[2] as u32;
                    out[0] = if target_ty == OID_DATE {
                        cat(1, u64::from(OID_DATE), 1, 0, &[0, 4, r[1], 0, 1, u64::MAX])?[0]
                    } else {
                        cat(
                            1,
                            u64::from(OID_TIMESTAMP),
                            1,
                            0,
                            &[0, 8, r[0], 0, 1, u64::MAX],
                        )?[0]
                    };
                }
            }
            115 => {
                out[0] = cat(1, a, 2, 0, &[u64::MAX, b])?[0];
            }
            116 => {
                let ca = pg(5, a, 0, 0)?;
                let cb = pg(5, b, 0, 0)?;
                out[0] = if ca[1] as u32 == OID_JSONB {
                    cat(4, 0, 6, 0, &[ca[2], cb[2]])?[0]
                } else {
                    let byval = ca[3] & 1;
                    let len = (ca[3] >> 16) as u16 as i16 as i64 as u64;
                    cat(4, 0, 5, 0, &[ca[2], cb[2], byval, len])?[0]
                };
            }
            117 => {
                let p = &*u2p::<CScopePlan>(a);
                let vrow = (in_i32[0] as u32 as u64) | ((in_i32[1] as u32 as u64) << 32);
                let pr_id = if p.period_rel.is_null() {
                    0
                } else {
                    pg(10, p2u(p.period_rel), 0, 0)?[0]
                };
                let copied = copy_obj(b)?;
                let mr = cat(
                    2,
                    copied,
                    4,
                    0,
                    &[
                        pr_id,
                        0,
                        0,
                        vrow,
                        p2u(in_u64.as_ptr()),
                        p2u(in_u64.as_ptr().wrapping_add(c as usize)),
                        c as u64,
                        9,
                    ],
                )?;
                let subst = mr[0];
                if mr[1] != 0
                    && subst != 0
                    && pg(6, subst, 0, 7)?[0] == 0
                    && pg(6, subst, 0, 8)?[0] == 0
                    && pg(6, subst, 0, 17)?[0] == 0
                    && pg(6, p2u(p.root), subst, 15)?[0] == 0
                {
                    let folded = pg(6, subst, 0, 58)?[0];
                    out[0] = if tag(folded)? == 2 {
                        folded
                    } else {
                        eval_const_node(folded, folded)?
                    };
                }
            }
            118 => {
                if let Some(tc) = tc {
                    let mut p =
                        init_aux_scope_plan(tc, in_i32[0], in_i32[1], outer_join(tc.root)?)?;
                    p.period_rel = u2p(a);
                    let pairs_ji = if p.pairs.is_null() {
                        0
                    } else {
                        pg(10, p2u(p.pairs), 0, 3)?[2]
                    };
                    let fact_ji = if p.fact.is_null() {
                        0
                    } else {
                        pg(10, p2u(p.fact), 0, 3)?[2]
                    };
                    if !p.fact.is_null()
                        && !p.pairs.is_null()
                        && pairs_ji == 0
                        && fact_ok(tc.root, p.fact)?
                        && sift_agg_scope_pairs_ok(&mut p)
                        && sift_agg_scope_pairs_joined(&mut p)
                        && !p.outer
                        && fact_ji != 0
                    {
                        let v_id = pg(10, a, 0, 0)?[0] as i32;
                        let two = bms_add(bms_singleton(v_id)?, in_i32[0])?;
                        let mut joined = true;
                        for i in 0..list_len(fact_ji)? {
                            let ri = list_nth(fact_ji, i)?;
                            let req = pg(7, ri, 0, 12)?[2];
                            joined &= bms_is_subset(req, two)?;
                        }
                        if joined && sift_agg_scope_compile_summary_rel(&mut p, tc.extra, tc.out) {
                            add_path_parts(list_make1(p2u(&p))?, tc.input_rel, tc.out, tc.extra)?;
                            out[0] = 1;
                        }
                    }
                }
            }
            119 => {
                let cv = pg(5, a, 0, 0)?[2];
                let s = text_datum_to_string(cv)?;
                out[0] = s.len() as u64;
                if s.len() <= io_u8.len() {
                    io_u8[..s.len()].copy_from_slice(s.as_bytes());
                }
            }
            120 => {
                (*u2p::<CScopePlan>(a)).spec.time_type = b as u32;
            }
            121 => {
                out[0] = 0;
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn period_values_label(p: *const CScopePlan, n: *const c_void) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pr_id = unsafe {
        if (*p).period_rel.is_null() {
            0u32
        } else {
            pg(10, p2u((*p).period_rel), 0, 0)?[0] as u32
        }
    };
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    is_period_values_label(&h, p2u(p), pr_id, p2u(n))
}

pub fn period_col(p: *mut CScopePlan, n: *const c_void) -> Result<i32, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    run_period_col(&h, p2u(p), p2u(n))
}

pub fn periods_begin(p: *mut CScopePlan) -> Result<(), SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    run_periods_begin(&h, p2u(p))
}

pub fn period_rel_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const c_void,
) -> Result<u64, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    run_period_rel_rows(&h, p2u(root), p2u(rel))
}

pub fn compile_periods(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    run_compile_periods(&h, p2u(p))
}

pub fn try_periods(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    // SAFETY: `tc.semi` is valid readable `CSiftScopeSemi`.
    let (rels, folded) = unsafe { (p2u((*tc.semi).rels), (*tc.semi).folded) };
    let _ext =
        PgScopeHost::bind(|op, a, b, c, iu, ii, ib| periods_ext(Some(tc), op, a, b, c, iu, ii, ib));
    let h = PgScopeHost::new(&_ext);
    run_try_periods(&h, p2u(tc.root), rels, folded)
}

pub fn period_case_label(p: *const CScopePlan, n: *const c_void) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| periods_ext(None, op, a, b, c, iu, ii, ib));
    run_period_case_label(&h, p2u(p), p2u(n))
}

pub fn period_same_labels(a: u64, b: u64) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&|op, x, y, c, iu, ii, ib| periods_ext(None, op, x, y, c, iu, ii, ib));
    run_period_same_labels(&h, a, b)
}

/// Direct C-ABI export of `sift_agg_scope_period_col` (called from `plan_bridge_scope.c`).
///
/// # Safety
/// `p` and `n` must be valid PG planner pointers.
pub unsafe extern "C" fn sift_agg_scope_period_col(p: *mut CScopePlan, n: *const c_void) -> c_int {
    unsafe { scope_pg_call(0, || period_col(p, n)) }
}

/* ---- Key-rels engine (`agg_plan_scope_a.c`) ---- */

fn key_side_out_walk(root: u64, rels: u64, grp_exprs: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 21 {
        let ar = pg(7, n, 0, 17)?;
        let a_args = pg(6, 0, ar[0], 5)?;
        let bad = bms_overlap(rels, a_args[0])?
            || (ar[1] != 0 && bms_overlap(rels, pg(6, 0, ar[1], 5)?[0])?);
        if bad {
            return Ok(true);
        }
        // Check aggorder/aggdistinct if present
        if (ar[3] & 3) != 0 {
            let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
            for i in 0..list_len(kids)? {
                let ch = list_nth(kids, i)?;
                if bms_overlap(rels, pg(6, 0, ch, 5)?[0])? {
                    return Ok(true);
                }
            }
        }
        return Ok(false);
    }
    let vnos = pg(6, root, n, 5)?[0];
    let ov = bms_overlap(vnos, rels)?;
    let sub = ov && bms_is_subset(vnos, rels)?;
    bms_free(vnos)?;
    if sub && t != 28 && t != 29 && t != 49 {
        let ok = list_member(grp_exprs, n)? && pg(6, n, 0, 16)?[0] != 0;
        return Ok(!ok);
    }
    if t == 1 && bms_is_member(pg(4, n, 0, 0)?[0] as i32, rels)? {
        return Ok(true);
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if key_side_out_walk(root, rels, grp_exprs, list_nth(kids, i)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn try_key_rels(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let all_base = pg(10, p2u(root), 0, 6)?[1];
    let in_relids = pg(10, p2u(input_rel), 0, 3)?[1];
    let rels = bms_intersect(in_relids, all_base)?;
    let having = pg(12, p2u(extra), 2, 9)?[0];
    let _ext = PgScopeHost::bind(|op, a, b, c, in_u64, in_i32, _| {
        let mut res = [0u64; 4];
        match op {
            200 => {
                let rel = rel_at(a, c)?;
                let mut ok = rel != 0
                    && plain_relation(u2p(a), u2p(rel))?
                    && pg(10, rel, 0, 3)?[3] != 0
                    && pg(6, a, rel, 37)?[0] != 0;
                if ok {
                    let br = pg(10, rel, 0, 0)?[1];
                    for i in 0..list_len(br)? {
                        let cl = pg(7, list_nth(br, i)?, 0, 12)?[0];
                        if pg(6, cl, 0, 7)?[0] != 0 || pg(6, cl, 0, 8)?[0] != 0 {
                            ok = false;
                            break;
                        }
                    }
                }
                res[0] = u64::from(ok);
            }
            201 => {
                res[0] = u64::from(if c == 0 {
                    scope_ec_equality(a, b as u32)?
                } else {
                    let r = rel_at(a, in_i32[0])?;
                    r != 0 && scope_unique_col(r, in_i32[1] as i16, b)?
                });
            }
            202 => {
                let grps = in_u64[2];
                let out_tgt = pg(10, in_u64[0], 0, 5)?[0];
                let out_exprs = pg(12, out_tgt, 1, 9)?[0];
                let mut bad = key_side_out_walk(a, b, grps, out_exprs)?;
                if !bad && in_u64[1] != 0 {
                    bad = key_side_out_walk(a, b, grps, in_u64[1])?;
                }
                if !bad {
                    for i in 0..list_len(grps)? {
                        if key_side_out_walk(a, b, grps, list_nth(grps, i)?)? {
                            bad = true;
                            break;
                        }
                    }
                }
                res[0] = u64::from(!bad);
            }
            203 => {
                let fact = rel_at(p2u(root), c)?;
                if b == 0 {
                    res[0] = u64::from(
                        fact != 0 && fact_ok(root, u2p(fact))? && pg(10, fact, 0, 3)?[2] == 0,
                    );
                } else if b == 1 {
                    let mut p: CScopePlan = unsafe { MaybeUninit::zeroed().assume_init() };
                    p.scope = scope;
                    p.root = root;
                    p.fact = u2p(fact);
                    p.pairs = u2p(rel_at(p2u(root), in_i32[0])?);
                    res[0] = u64::from(
                        !p.pairs.is_null()
                            && pg(10, p2u(p.pairs), 0, 3)?[2] == 0
                            && unsafe { sift_agg_scope_pairs_ok(&mut p) }
                            && unsafe { sift_agg_scope_pairs_joined(&mut p) },
                    );
                } else {
                    let krels = in_u64[0];
                    let pcol = in_u64[1];
                    let rvar = in_u64[2];
                    let mut p: CScopePlan = unsafe { MaybeUninit::zeroed().assume_init() };
                    p.scope = scope;
                    p.root = root;
                    p.fact = u2p(fact);
                    p.pairs = u2p(rel_at(p2u(root), in_i32[0])?);
                    p.key_rel_group_exprs = u2p(in_u64[3]);
                    let rv0 = pg(4, rvar, 0, 0)?;
                    let rv1 = pg(4, rvar, 0, 1)?;
                    let krel = if pg(3, krels, 0, 13)?[0] == 1 {
                        rel_at(p2u(root), rv0[0] as i32)?
                    } else {
                        cat(1, p2u(root), 3, 1, &[krels])?[0]
                    };
                    if unsafe { sift_agg_scope_pairs_ok(&mut p) }
                        && unsafe { sift_agg_scope_pairs_joined(&mut p) }
                        && krel != 0
                        && pg(10, krel, 0, 3)?[3] != 0
                    {
                        let pt = cat(1, 0, 0, 1, &[])?[0];
                        let mv = cat(1, rv0[0], 0, 0, &[rv1[0], rv1[1], rv1[2], 0, rv0[1]])?[0];
                        let _ = cat(1, pt, 20, 1, &[mv])?;
                        for i in 0..list_len(p2u(p.key_rel_group_exprs))? {
                            let ge = copy_obj(list_nth(p2u(p.key_rel_group_exprs), i)?)?;
                            let _ = cat(1, pt, 20, 1, &[ge])?;
                        }
                        let _ = cat(1, p2u(root), 21, 1, &[pt])?;
                        let kcheapest = pg(10, krel, 0, 3)?[3];
                        p.key_path = u2p(cat(1, p2u(root), 4, 1, &[krel, kcheapest, pt])?[0]);
                        if unsafe { sift_agg_scope_compile_summary_rel(&mut p, extra, out_rel) } {
                            let keys_listed = p.spec.key_given && p.spec.key_array;
                            p.spec.key_rel = true;
                            let ok = sift_vec::scope_plan::rewrite_keyrels::side_keys_scope_ok(
                                pairs_attno(&p, u2p(pcol))? == p.leg.key,
                                rv1[0] as u32,
                                p.spec.key_type,
                                p.semi,
                                p.once,
                                p.spec.by_month,
                                p.spec.by_key,
                                p.spec.nkey_rel_groups,
                                keys_listed,
                                key_count_ok(&p, 1)?,
                            );
                            if ok {
                                add_path_parts(list_make1(p2u(&p))?, input_rel, out_rel, extra)?;
                                res[0] = 1;
                            }
                        }
                    }
                }
            }
            204 => {
                let p_parse = pg(10, a, 0, 6)?[0];
                let tlist = pg(8, p_parse, 0, 0)?[3];
                let gc = pg(10, a, 0, 6)?[2];
                let mut l = 0u64;
                for i in 0..list_len(gc)? {
                    let sgc = list_nth(gc, i)?;
                    let e = cat(2, sgc, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
                    l = lappend(l, e)?;
                }
                res[0] = l;
            }
            _ => {}
        }
        Ok(res)
    });
    let h = PgScopeHost::new(&_ext);
    run_try_key_rels(&h, p2u(root), rels, p2u(out_rel), having)
}

pub use crate::plan::scope::periods::cover::*;
pub use crate::plan::scope::periods::window::*;
