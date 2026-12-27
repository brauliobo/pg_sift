//! Replaces `src/host_pg/plan_bridge_range_win.c`:
//! period window enumeration for range joins, window frame planning & serial
//! window runner shims, `ScopeSpec` pack/unpack, scope WHERE rewrite,
//! `sift_datebin_raise`, and `sift_numavg_datum`.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{
    pb_list_append_int, pb_list_append_oid, pb_list_append_unique_oid, pb_list_member_oid, pb_op1,
    pb_op2, pb_op3,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

use sift_host::SiftError;

use crate::hooks::sift_rs_win_validate_rolling_frame;
use crate::hooks::{
    sift_rs_scope_spec_pack_extra, sift_rs_scope_spec_pack_prim,
    sift_rs_scope_spec_unpack_extra_body, sift_rs_scope_spec_unpack_extra_counts,
    sift_rs_scope_spec_unpack_prim_body, sift_rs_scope_spec_unpack_prim_hdr,
};
use crate::hooks::{sift_rs_win_parse_frame, sift_rs_win_prefix_func_ok};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggWindowSpec;
use sift_pg_agg_abi::exec_window::CSiftWinVal;

use super::range::{
    range_join_clause_vars, range_join_dim_range_consts, range_join_list_vals, range_join_strip_var,
};
use super::{
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, SiftPbLeafArgs, list_len, list_nth,
    list_nth_int, list_nth_oid, node_tag, pg_cat_oid, pg_cat_str, pg_equal, pg_expr_walk,
    pg_lappend, pg_query_walk,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_WINDOWFUNC};

use crate::plan::consts::{
    PG_CATALOG_NAMESPACE, QTW_EXAMINE_RTES_BEFORE, RELKIND_PARTITIONED_TABLE,
    RTE_RELATION_WORD as RTE_RELATION,
};
const USECS_PER_DAY_F: f64 = 86_400_000_000.0;
const FRAMEOPTION_ROWS: i32 = 0x00004;
use crate::plan::consts::RELKIND_RELATION_WORD as RELKIND_RELATION;

// ============================================================================
// 1. Range-Join Period Windows
// ============================================================================

fn period_const_day(c: *const c_void) -> Option<f64> {
    if c.is_null() || node_tag(c) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(c.cast_mut());
    if ci.is_null != 0 {
        return None;
    }
    match ci.typid as u32 {
        DATEOID => Some(ci.integer as f64),
        TIMESTAMPOID | TIMESTAMPTZOID => Some((ci.integer as f64 / USECS_PER_DAY_F).floor()),
        _ => None,
    }
}

fn invoke_period_cb(cb: *mut c_void, ctx: *mut c_void, lo: f64, hi: f64) -> Result<f64, SiftError> {
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 0; // invoke cb(lo, hi, ctx)
    ca.p[0] = cb;
    ca.p[1] = ctx;
    ca.d[0] = lo;
    ca.d[1] = hi;
    backend::win_scope::range_win::op_range_win(&mut ca)?;
    Ok(ca.d[0])
}

fn range_join_periods_rs(a: &mut SiftPbLeafArgs) -> Result<bool, SiftError> {
    let (root, rel, spec) = (a.p[0], a.p[1], a.p[2]);
    let (att_out, cb, ctx, wd_out, cs_out) = (a.p[3], a.p[4], a.p[5], a.p[6], a.p[7]);
    if root.is_null() || rel.is_null() || spec.is_null() {
        return Ok(false);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    if sp.ext.is_null() {
        return Ok(false);
    }
    let ext = unsafe { &*sp.ext };
    let ndims = ext.ndims;
    if ndims <= 0 {
        return Ok(false);
    }
    let ri = query::rel_info(rel);
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel);
    let joininfo = rli.joins;
    let pi = query::planner_info(root);
    let nrels = pi.array_size as u32;

    let mut window_days = 0.0f64;
    let mut cb_sum = 0.0f64;
    let mut found_att: i16 = 0;

    for d in 0..(ndims as usize) {
        let xd = &ext.dim[d];
        if xd.mode != 5 || xd.fsrc[0] != 0 || xd.kx[0] != 0 {
            continue; // only SAGG_J_RANGE_SMALL (= 5)
        }
        let mut lo_var: *const c_void = ptr::null();
        let mut hi_var: *const c_void = ptr::null();
        let mut pair_att: i16 = 0;
        let mut lo_strict = false;
        let mut hi_strict = false;

        for j in 0..list_len(joininfo) {
            let rii = query::restrict_info(list_nth(joininfo, j));
            let cl = rii.clause;
            if node_tag(cl) != TAG_OPEXPR {
                continue;
            }
            let oi = query::tail::op_func_info(cl);
            if list_len(oi.args) != 2 {
                continue;
            }
            if let Some((col, other)) = range_join_clause_vars(cl, relid) {
                if let Some(ranges) = range_join_dim_range_consts(root, other)? {
                    let cvi = query::var_info(col.cast_mut());
                    for k in 0..list_len(ranges) {
                        let dv = pb_op1(
                            backend::win_scope::range_win::op_range_win,
                            16,
                            list_nth(ranges, k),
                        )?;
                        if dv.u[0] != 0 && dv.d[1] >= dv.d[0] {
                            window_days += dv.d[1] - dv.d[0] + 1.0;
                            cb_sum += invoke_period_cb(cb, ctx, dv.d[0], dv.d[1])?;
                            found_att = cvi.attno as i16;
                        }
                    }
                }
                continue;
            }
            let col = range_join_strip_var(list_nth(oi.args, 0));
            let other = range_join_strip_var(list_nth(oi.args, 1));
            if col.is_null() || other.is_null() {
                continue;
            }
            let cvi = query::var_info(col.cast_mut());
            let ovi = query::var_info(other.cast_mut());
            if cvi.varno as u32 != relid || ovi.varno as u32 == relid || ovi.attno <= 0 {
                continue;
            }
            let mut st = SiftPbLeafArgs::default();
            st.u[0] = 17; // op_date_strategy(opno, vartype)
            st.u[1] = oi.op_or_result_type;
            st.u[2] = cvi.typid;
            backend::win_scope::range_win::op_range_win(&mut st)?;
            match st.i[0] {
                4 | 5 => {
                    lo_var = other;
                    lo_strict = st.i[0] == 5;
                    pair_att = cvi.attno as i16;
                }
                1 | 2 => {
                    hi_var = other;
                    hi_strict = st.i[0] == 1;
                    pair_att = cvi.attno as i16;
                }
                _ => {}
            }
        }
        if !lo_var.is_null() && !hi_var.is_null() {
            let lvi = query::var_info(lo_var.cast_mut());
            let hvi = query::var_info(hi_var.cast_mut());
            let vn = lvi.varno as u32;
            if vn == hvi.varno as u32 && vn > 0 && vn < nrels {
                let rta = query::planner_rt(root, vn as u64);
                if let (Some(los), Some(his)) = (
                    range_join_list_vals(root, rta, lvi.attno as i32, false)?,
                    range_join_list_vals(root, rta, hvi.attno as i32, false)?,
                ) {
                    let nl = list_len(los);
                    if nl > 0 && nl == list_len(his) {
                        for i in 0..nl {
                            let (Some(mut lo), Some(mut hi)) = (
                                period_const_day(list_nth(los, i)),
                                period_const_day(list_nth(his, i)),
                            ) else {
                                continue;
                            };
                            if lo_strict {
                                lo += 1.0;
                            }
                            if hi_strict {
                                hi -= 1.0;
                            }
                            if hi >= lo {
                                window_days += hi - lo + 1.0;
                                cb_sum += invoke_period_cb(cb, ctx, lo, hi)?;
                                found_att = pair_att;
                            }
                        }
                    }
                }
            }
        }
    }
    if window_days <= 0.0 || found_att <= 0 {
        return Ok(false);
    }
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *att_out.cast::<i16>() = found_att;
        *wd_out.cast::<f64>() = window_days;
        *cs_out.cast::<f64>() = cb_sum;
    }
    Ok(true)
}

// ============================================================================
// 2. Window Frame Planning
// ============================================================================

fn win_frame_off_const(n: *const c_void) -> Option<i64> {
    if n.is_null() || node_tag(n) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(n.cast_mut());
    if ci.is_null != 0 || (ci.typid as u32 != INT8OID && ci.typid as u32 != INT4OID) {
        None
    } else {
        Some(ci.integer)
    }
}

pub(super) fn win_frame_rs(
    wc: *const c_void,
    range_out: *mut c_int,
    has_frame_out: *mut bool,
    fr_out: *mut c_void,
) -> bool {
    let wi = query::node_fields::window(wc.cast_mut());
    let opts = wi.options as c_int;
    let start_off = wi.start;
    let end_off = wi.end;
    let s = win_frame_off_const(start_off);
    let e = win_frame_off_const(end_off);
    // SAFETY: caller provides valid output pointers.
    unsafe {
        sift_rs_win_parse_frame(
            opts,
            !start_off.is_null(),
            s.is_some(),
            s.unwrap_or(0),
            !end_off.is_null(),
            e.is_some(),
            e.unwrap_or(0),
            range_out,
            has_frame_out,
            fr_out.cast(),
        )
    }
}

pub(super) fn win_rolling_frame_rs(wc: *const c_void, out: *mut c_void) -> Result<bool, SiftError> {
    let limit = query::window_offset() as i32;
    let mut range: c_int = 0;
    let mut custom = false;
    let mut fr = [0u64; 8];
    if !win_frame_rs(wc, &raw mut range, &raw mut custom, fr.as_mut_ptr().cast()) {
        return Ok(false);
    }
    let (mut fstart, mut fend) = (0i32, 0i32);
    if custom {
        // SAFETY: `fr` holds the `SiftWinFrame` written by `sift_rs_win_parse_frame`.
        if !unsafe {
            sift_rs_win_validate_rolling_frame(
                fr.as_ptr().cast(),
                limit,
                &raw mut fstart,
                &raw mut fend,
            )
        } {
            return Ok(false);
        }
    }
    let mut wr = SiftPbLeafArgs::default();
    wr.u[0] = 1;
    wr.u[1] = u64::from(custom);
    wr.p[0] = out;
    wr.i = [i64::from(range), i64::from(fstart), i64::from(fend), 0];
    backend::win_scope::range_win::op_range_win(&mut wr)?;
    Ok(true)
}

fn win_clause_prefix_of(pref: *const c_void, full: *const c_void) -> Result<bool, SiftError> {
    let np = list_len(pref);
    if np > list_len(full) {
        return Ok(false);
    }
    for i in 0..np {
        if !pg_equal(list_nth(pref, i), list_nth(full, i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn win_compat_order_rs(
    wcs: *const c_void,
    target_exprs: *const c_void,
    best_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    let n = list_len(wcs);
    let mut best = list_nth(wcs, 0);
    let get_wc = |w: *mut c_void| {
        let wi = query::node_fields::window(w);
        (
            wi.options as i32,
            wi.order,
            wi.partition,
            wi.reference as u32,
        ) // (frameOptions, orderClause, partitionClause, winref)
    };
    let mut best_ord_len = list_len(get_wc(best).1);
    for i in 1..n {
        let wc = list_nth(wcs, i);
        let olen = list_len(get_wc(wc).1);
        if olen > best_ord_len {
            best = wc;
            best_ord_len = olen;
        }
    }
    let (_, best_ord, best_part, _) = get_wc(best);
    for i in 0..n {
        let wc = list_nth(wcs, i);
        let (fopts, ord, part, winref) = get_wc(wc);
        if !pg_equal(part, best_part)? || !win_clause_prefix_of(ord, best_ord)? {
            return Ok(false);
        }
        if list_len(ord) < best_ord_len {
            let rows_frame = (fopts & FRAMEOPTION_ROWS) != 0;
            if ord.is_null() {
                return Ok(false);
            }
            let ex = pb_op1(backend::core_ops::expr_extract, 11, target_exprs.cast_mut())?;
            let wfs = ex.p[0];
            for j in 0..list_len(wfs) {
                let e = list_nth(wfs, j);
                if node_tag(e) != TAG_WINDOWFUNC {
                    continue;
                }
                let wfi = query::node_fields::window_function(e);
                if wfi.reference as u32 != winref {
                    continue;
                }
                let ns = pg_cat_oid(10, wfi.function, 0, 0, 0)? as u32;
                let name = if ns == PG_CATALOG_NAMESPACE {
                    pg_cat_str(4, wfi.function, 0, ptr::null())?
                } else {
                    ptr::null_mut()
                };
                // SAFETY: `name` is null or NUL-terminated.
                if !unsafe { sift_rs_win_prefix_func_ok(name.cast(), rows_frame) } {
                    return Ok(false);
                }
            }
        }
    }
    // SAFETY: caller provides writable `best_out`.
    unsafe { *best_out = best };
    Ok(true)
}

// ============================================================================
// 3. ScopeSpec Pack / Unpack & Scope Read Indexes / Rewrite
// ============================================================================

fn scope_i32_to_list(v: &[i32]) -> Result<*mut c_void, SiftError> {
    let mut l: *mut c_void = ptr::null_mut();
    for &x in v {
        l = pg_leaf::append_int(l, x as i64)?;
    }
    Ok(l)
}

fn scope_list_to_i32(il: *const c_void) -> Vec<i32> {
    let n = list_len(il) as usize;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        v.push(list_nth_int(il, i as i32));
    }
    v
}

pub(super) fn scope_spec_pack_rs(s: *const c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: `s` is a valid `const ScopeSpec *`.
    let np = unsafe { sift_rs_scope_spec_pack_prim(s.cast(), ptr::null_mut(), 0) } as usize;
    let mut pv = vec![0i32; np];
    if np > 0 {
        unsafe { sift_rs_scope_spec_pack_prim(s.cast(), pv.as_mut_ptr(), np as c_int) };
    }
    let ints = scope_i32_to_list(&pv)?;
    let ne = unsafe { sift_rs_scope_spec_pack_extra(s.cast(), ptr::null_mut(), 0) } as usize;
    let eints = if ne > 0 {
        let mut ev = vec![0i32; ne];
        unsafe { sift_rs_scope_spec_pack_extra(s.cast(), ev.as_mut_ptr(), ne as c_int) };
        scope_i32_to_list(&ev)?
    } else {
        ptr::null_mut()
    };
    let pa = pb_op3(
        backend::win_scope::range_win::op_range_win,
        5,
        s.cast_mut(),
        ints,
        eints,
    )?;
    Ok(pa.p[0])
}

pub fn scope_spec_unpack_rs(packed: *const c_void) -> Result<*mut c_void, SiftError> {
    let v = scope_list_to_i32(list_nth(packed, 0));
    let mut counts: [c_int; 3] = [0; 3];
    let pa = pb_op1(
        backend::win_scope::range_win::op_range_win,
        6,
        packed.cast_mut(),
    )?;
    let s = pa.p[0];
    // SAFETY: `s` is freshly allocated `ScopeSpec *`; `v` and `counts` are valid.
    let err = unsafe {
        sift_rs_scope_spec_unpack_prim_hdr(
            v.as_ptr(),
            v.len() as c_int,
            s.cast(),
            counts.as_mut_ptr(),
        )
    };
    if !err.is_null() {
        return Err(SiftError::InvalidParam {
            msg: unsafe { super::cstr_opt(err) }
                .unwrap_or("scope spec unpack error")
                .to_string(),
        });
    }
    if list_len(packed) >= 5 && !list_nth(packed, 4).is_null() {
        let extra = list_nth(packed, 4);
        let quals = list_nth(extra, 1);
        let ev = scope_list_to_i32(list_nth(extra, 0));
        let mut ec: [c_int; 5] = [0; 5];
        let nper = pb_op2(backend::win_scope::range_win::op_range_win, 7, s, extra)?;
        let qlen = list_len(quals);
        let eerr = unsafe {
            sift_rs_scope_spec_unpack_extra_counts(
                ev.as_ptr(),
                ev.len() as c_int,
                qlen,
                nper.i[0] as c_int,
                ec.as_mut_ptr(),
            )
        };
        if !eerr.is_null() {
            return Err(SiftError::InvalidParam {
                msg: unsafe { super::cstr_opt(eerr) }
                    .unwrap_or("scope spec extra unpack error")
                    .to_string(),
            });
        }
        let ea = pb_op2(
            backend::win_scope::range_win::op_range_win,
            8,
            s,
            ec.as_ptr().cast_mut().cast(),
        )?;
        // SAFETY: `ea.p[0..5]` hold allocated buffers matching `ec[0..5]`.
        unsafe {
            sift_rs_scope_spec_unpack_extra_body(
                ev.as_ptr(),
                ev.len() as c_int,
                qlen,
                s.cast(),
                ea.p[0].cast(),
                ea.p[1].cast(),
                ea.p[2].cast(),
                ea.p[3].cast(),
                ea.p[4].cast(),
            );
        }
        if ec[1] > 0 {
            let mut sq = SiftPbLeafArgs::default();
            sq.u[0] = 9; // set s->topk_dims[k].quals = list_nth(quals, k)
            sq.p[0] = s;
            sq.p[1] = quals;
            sq.i[0] = ec[1] as i64;
            backend::win_scope::range_win::op_range_win(&mut sq)?;
        }
    }
    let pb_a = pb_op2(
        backend::win_scope::range_win::op_range_win,
        10,
        s,
        counts.as_ptr().cast_mut().cast(),
    )?;
    // SAFETY: `pb_a.p[0..3]` hold allocated buffers matching `counts[0..3]`.
    unsafe {
        sift_rs_scope_spec_unpack_prim_body(
            v.as_ptr(),
            v.len() as c_int,
            pb_a.p[0].cast(),
            pb_a.p[1].cast(),
            pb_a.p[2].cast(),
        );
    }
    Ok(s)
}

pub fn scope_read_indexes_rs(heap: *mut c_void) -> Result<*mut c_void, SiftError> {
    let cat = query::catalog_oids();
    if cat.col_am == 0 && cat.scope_am == 0 {
        return Ok(ptr::null_mut());
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 11; // RelationGetIndexList + filter col_am/scope_am + indisvalid && indislive
    a.p[0] = heap;
    a.u[1] = cat.col_am;
    a.u[2] = cat.scope_am;
    backend::win_scope::range_win::op_range_win(&mut a)?;
    Ok(a.p[0])
}

pub fn scope_rewrite_rs(q: *mut c_void) -> Result<bool, SiftError> {
    let a = pb_op1(backend::win_scope::range_win::op_range_win, 12, q)?;
    Ok(a.u[0] != 0)
}

fn scope_rw_see_table(
    relid: u32,
    seen: &mut Vec<u32>,
    key_rel: &mut *mut c_void,
    key_att: &mut *mut c_void,
    rels: &mut *mut c_void,
) -> Result<(), SiftError> {
    if seen.contains(&relid) {
        return Ok(());
    }
    seen.push(relid);
    let mut oa = SiftPbLeafArgs::default();
    oa.u[0] = 18; // collect scope legs of heap relid -> p[0]=u64 triples, i[0]=n
    oa.u[1] = relid as u64;
    backend::win_scope::range_win::op_range_win(&mut oa)?;
    let n = oa.i[0] as usize;
    let buf = oa.p[0].cast::<u64>();
    for i in 0..n {
        // SAFETY: `buf` holds `n * 3` u64 triples (rel, via_rel, key).
        let (lr, vr, lk) = unsafe {
            (
                *buf.add(i * 3) as u32,
                *buf.add(i * 3 + 1) as u32,
                *buf.add(i * 3 + 2) as i32,
            )
        };
        *key_rel = pb_list_append_oid(*key_rel, lr)?;
        *key_att = pb_list_append_int(*key_att, lk)?;
        *rels = pb_list_append_unique_oid(*rels, lr)?;
        if vr != 0 {
            *rels = pb_list_append_unique_oid(*rels, vr)?;
        }
    }
    Ok(())
}

fn scope_rw_tables_walk(
    n: *mut c_void,
    seen: &mut Vec<u32>,
    key_rel: &mut *mut c_void,
    key_att: &mut *mut c_void,
    rels: &mut *mut c_void,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let tag = node_tag(n);
    if tag == TAG_QUERY {
        return pg_query_walk(n, QTW_EXAMINE_RTES_BEFORE, &mut |ch| {
            scope_rw_tables_walk(ch, seen, key_rel, key_att, rels)
        });
    }
    if tag != TAG_RTE {
        return pg_expr_walk(n, &mut |ch| {
            scope_rw_tables_walk(ch, seen, key_rel, key_att, rels)
        });
    }
    let rti = query::rte_info(n);
    if rti.kind == RTE_RELATION && rti.relkind == RELKIND_RELATION {
        scope_rw_see_table(rti.relid as u32, seen, key_rel, key_att, rels)?;
    } else if rti.kind == RTE_RELATION && rti.relkind == RELKIND_PARTITIONED_TABLE {
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 24; // find_all_inheritors
        fa.u[1] = rti.relid;
        backend::sift_range::op_sift_call(&mut fa)?;
        for i in 0..list_len(fa.p[0]) {
            let leaf = list_nth_oid(fa.p[0], i);
            if pg_cat_oid(8, leaf as u64, 0, 0, 0)? == RELKIND_RELATION {
                scope_rw_see_table(leaf, seen, key_rel, key_att, rels)?;
            }
        }
    }
    Ok(false)
}

fn scope_rw_reads_walk(n: *mut c_void, rels: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let tag = node_tag(n);
    if tag == TAG_QUERY {
        return pg_query_walk(n, QTW_EXAMINE_RTES_BEFORE, &mut |ch| {
            scope_rw_reads_walk(ch, rels)
        });
    }
    if tag == TAG_RTE {
        let rti = query::rte_info(n);
        return Ok(rti.kind == RTE_RELATION && pb_list_member_oid(rels, rti.relid as u32));
    }
    pg_expr_walk(n, &mut |ch| scope_rw_reads_walk(ch, rels))
}

fn scope_rw_collect_queries(n: *mut c_void, qs: &mut *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n) != TAG_QUERY {
        return pg_expr_walk(n, &mut |ch| scope_rw_collect_queries(ch, qs));
    }
    *qs = pg_lappend(*qs, n)?;
    pg_query_walk(n, 0, &mut |ch| scope_rw_collect_queries(ch, qs))
}

pub fn scope_rw_ext_cb_rs(
    op: u32,
    ua: u64,
    ub: u64,
    c: i32,
    out: *mut u64,
) -> Result<(), SiftError> {
    match op {
        100 => {
            let mut seen = Vec::new();
            let (mut kr, mut ka, mut rl) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            scope_rw_tables_walk(
                ua as usize as *mut c_void,
                &mut seen,
                &mut kr,
                &mut ka,
                &mut rl,
            )?;
            // SAFETY: caller provides writable 3-word `out`.
            unsafe {
                *out = kr as usize as u64;
                *out.add(1) = ka as usize as u64;
                *out.add(2) = rl as usize as u64;
            }
        }
        101 => {
            let hit = scope_rw_reads_walk(ua as usize as *mut c_void, ub as usize as *mut c_void)?;
            // SAFETY: caller provides writable `out`.
            unsafe { *out = u64::from(hit) };
        }
        102 | 103 => {
            let ba = pb_op2(
                backend::win_scope::range_win::op_range_win,
                if op == 102 { 19 } else { 20 },
                ua as usize as *mut c_void,
                ub as usize as *mut c_void,
            )?;
            // SAFETY: caller provides writable `out`.
            unsafe { *out = ba.p[0] as usize as u64 };
        }
        104 if c == 0 => {
            let mut qs = ptr::null_mut();
            scope_rw_collect_queries(ua as usize as *mut c_void, &mut qs)?;
            // SAFETY: caller provides writable `out`.
            unsafe { *out = qs as usize as u64 };
        }
        104 => {
            query::node_fields::set_quals(ua as usize as *mut c_void, ub as usize as *mut c_void);
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn win_datum_rs(
    s_p: *const c_void,
    f: i32,
    v_p: *const c_void,
) -> Result<u64, SiftError> {
    // SAFETY: caller provides valid `SiftAggWindowSpec *`, `f`, and `SiftWinVal *`.
    let s = unsafe { &*s_p.cast::<CSiftAggWindowSpec>() };
    let fu = f as usize;
    let fs = unsafe { &*s.win.funcs.add(fu) };
    let v = unsafe { *v_p.cast::<CSiftWinVal>() };
    use sift_pg_agg_exec::consts::SWIN_AVG;
    use sift_pg_agg_exec::consts::SWIN_FIRST_VALUE;
    use sift_pg_agg_exec::consts::SWIN_LAG;
    use sift_pg_agg_exec::consts::SWIN_LEAD;
    use sift_pg_agg_exec::consts::SWIN_MAX;
    use sift_pg_agg_exec::consts::SWIN_MIN;
    use sift_pg_agg_exec::consts::SWIN_SUM;
    use sift_pg_agg_exec::win::stream_abi::SWIN_CUME_DIST;
    use sift_pg_agg_exec::win::stream_abi::SWIN_LAST_VALUE;
    use sift_pg_agg_exec::win::stream_abi::SWIN_NTH_VALUE;
    use sift_pg_agg_exec::win::stream_abi::SWIN_NTILE;
    use sift_pg_agg_exec::win::stream_abi::SWIN_PERCENT_RANK;

    match fs.kind {
        SWIN_NTILE => Ok((v.as_i64() as i32) as u32 as u64),
        SWIN_PERCENT_RANK | SWIN_CUME_DIST => Ok(v.raw[0]),
        SWIN_SUM => {
            if fs.arg_type == SVEC_F64 {
                return Ok(v.raw[0]);
            }
            let res_ty = unsafe { *s.res_typid.add(fu) };
            let lo = v.raw[0];
            let hi = v.raw[1] as i64;
            if res_ty == NUMERICOID {
                let mut da = SiftPbLeafArgs::default();
                da.u[0] = 3; // sift_agg_scaled_numeric(lo, hi, scale=0)
                da.u[1] = lo;
                da.i[0] = hi;
                da.i[1] = 0;
                backend::win_scope::range_win::op_range_win(&mut da)?;
                return Ok(da.u[0]);
            }
            let sign_ext = if (lo as i64) < 0 { -1i64 } else { 0i64 };
            if hi != sign_ext {
                let mut da = SiftPbLeafArgs::default();
                da.u[0] = 21; // ereport bigint out of range
                backend::win_scope::range_win::op_range_win(&mut da)?;
            }
            Ok(lo)
        }
        SWIN_AVG => {
            if fs.arg_type == SVEC_F64 {
                return Ok(v.raw[0]);
            }
            let lo = v.raw[0];
            let hi_w = v.raw[1];
            let coef_hi = (hi_w as u32 as i32) as i64;
            let scale = ((hi_w >> 32) as u32 as i32) as i64;
            let mut da = SiftPbLeafArgs::default();
            da.u[0] = 3; // sift_agg_scaled_numeric
            da.u[1] = lo;
            da.i[0] = coef_hi;
            da.i[1] = scale;
            backend::win_scope::range_win::op_range_win(&mut da)?;
            Ok(da.u[0])
        }
        SWIN_MIN | SWIN_MAX | SWIN_LAG | SWIN_LEAD | SWIN_FIRST_VALUE | SWIN_LAST_VALUE
        | SWIN_NTH_VALUE => {
            let arg_ty = unsafe { *s.arg_typid.add(fu) };
            let arg_sc = unsafe { *s.arg_scale.add(fu) } as i64;
            if fs.arg_type == SVEC_STRVIEW || fs.arg_type == SVEC_DATUM {
                let mut da = SiftPbLeafArgs::default();
                da.u[0] = 22; // datumCopy (strview vs datum by typid)
                da.u[1] = v.raw[0];
                da.u[2] = if fs.arg_type == SVEC_STRVIEW {
                    0
                } else {
                    arg_ty as u64
                };
                backend::win_scope::range_win::op_range_win(&mut da)?;
                return Ok(da.u[0]);
            }
            if fs.arg_type == SVEC_NUM64 || fs.arg_type == SVEC_NUM128 {
                let lo = v.raw[0];
                let hi = if fs.arg_type == SVEC_NUM64 {
                    if (lo as i64) < 0 { -1i64 } else { 0i64 }
                } else {
                    v.raw[1] as i64
                };
                let mut da = SiftPbLeafArgs::default();
                da.u[0] = 3;
                da.u[1] = lo;
                da.i[0] = hi;
                da.i[1] = arg_sc;
                backend::win_scope::range_win::op_range_win(&mut da)?;
                return Ok(da.u[0]);
            }
            if arg_ty == FLOAT8OID {
                return Ok(v.raw[0]);
            }
            if arg_ty == FLOAT4OID {
                return Ok((v.as_f64() as f32).to_bits() as u64);
            }
            let mut da = SiftPbLeafArgs::default();
            da.u[0] = 23; // sift_int_key_datum(arg_ty, v.i)
            da.u[1] = arg_ty as u64;
            da.i[0] = v.as_i64();
            backend::win_scope::range_win::op_range_win(&mut da)?;
            Ok(da.u[0])
        }
        _ => Ok(v.raw[0]),
    }
}

pub(super) fn range_join_periods(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    a.u[0] = u64::from(range_join_periods_rs(a)?);
    Ok(())
}
pub(super) fn window_alloc(a: &mut SiftPbLeafArgs, sub: u64) -> Result<(), SiftError> {
    let mut wa = SiftPbLeafArgs::default();
    wa.u[0] = sub;
    wa.p = a.p;
    wa.i = a.i;
    backend::win_scope::range_win::op_range_win(&mut wa)?;
    a.p[0] = wa.p[0];
    a.u[0] = wa.u[0];
    Ok(())
}

pub(super) fn export_datebin_raise(s: u32) -> Result<(), SiftError> {
    let mut da = SiftPbLeafArgs::default();
    da.u[0] = 14;
    da.u[1] = u64::from(s);
    backend::win_scope::range_win::op_range_win(&mut da)
}

pub(super) fn export_numavg_datum(a: *mut c_void) -> Result<u64, SiftError> {
    let da = pb_op1(backend::win_scope::range_win::op_range_win, 15, a)?;
    Ok(da.u[0])
}
