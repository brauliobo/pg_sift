//! Replaces `src/host_pg/plan_bridge_range_win.c`:
//! period window enumeration for range joins, window frame planning & serial
//! window runner shims, `ScopeSpec` pack/unpack, scope WHERE rewrite,
//! `sift_datebin_raise`, and `sift_numavg_datum`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

use sift_host::SiftError;

use crate::f2f_scope_unnest_ffi::scope_spec_pack_ffi::{
    sift_rs_scope_spec_pack_extra, sift_rs_scope_spec_pack_prim,
    sift_rs_scope_spec_unpack_extra_body, sift_rs_scope_spec_unpack_extra_counts,
    sift_rs_scope_spec_unpack_prim_body, sift_rs_scope_spec_unpack_prim_hdr,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::c_bridges::sift_rs_win_validate_rolling_frame;
use crate::r3_aex_ffi::unnest_leaf_ffi::CSiftAggWindowSpec;
use crate::r3_aex_ffi::win_plan_ffi::{sift_rs_win_parse_frame, sift_rs_win_prefix_func_ok};
use crate::r3_aex_ffi::window_abi::CSiftWinVal;

use super::range::{
    range_join_clause_vars, range_join_dim_range_consts, range_join_list_vals, range_join_strip_var,
};
use super::{
    PB_CALL_DATEBIN_RAISE, PB_CALL_NUMAVG_DATUM, PB_CALL_RANGE_JOIN_PERIODS,
    PB_CALL_SCOPE_READ_INDEXES, PB_CALL_SCOPE_SPEC_PACK, PB_CALL_SCOPE_SPEC_UNPACK,
    PB_CALL_WIN_COMPAT_ORDER, PB_CALL_WIN_DATUM, PB_CALL_WIN_FRAME, PB_CALL_WIN_OPEN,
    PB_CALL_WIN_ROLLING_FRAME, PB_CALL_WIN_STEP, PB_CALL_WINDOW_ALLOC, PBO_CAT_OID, PBO_CAT_STR,
    PBO_EXPR_EXTRACT, PBO_LIST, PBO_RANGE_PG, PBO_RANGE_WIN_PG, PBO_SIFT_PLAN_CALL,
    PBQ_CATALOG_OIDS, PBQ_CONST_INFO, PBQ_LIMIT_VAL, PBQ_MISC_NODE_INFO, PBQ_NODE_SET_PTR,
    PBQ_OP_FUNC_INFO, PBQ_PLANNER_INFO, PBQ_PLANNER_RT, PBQ_REL_INFO, PBQ_REL_LISTS,
    PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_OPEXPR,
    TAG_QUERY, TAG_RTE, TAG_WINDOWFUNC, list_len, list_nth, list_nth_int, list_nth_oid, node_tag,
    pb_op, pb_q, pg_cat_oid, pg_cat_str, pg_equal, pg_expr_walk, pg_lappend, pg_query_walk,
};

const PG_CATALOG_NAMESPACE: u32 = 11;
const USECS_PER_DAY_F: f64 = 86_400_000_000.0;
const FRAMEOPTION_ROWS: i32 = 0x00004;
const RTE_RELATION: u64 = 0;
const RELKIND_RELATION: u64 = b'r' as u64;
const RELKIND_PARTITIONED_TABLE: u64 = b'p' as u64;
const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;

// ============================================================================
// 1. Range-Join Period Windows
// ============================================================================

fn period_const_day(c: *const c_void) -> Option<f64> {
    if c.is_null() || node_tag(c) != TAG_CONST {
        return None;
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, c.cast_mut());
    if ci.u[1] != 0 {
        return None;
    }
    match ci.u[0] as u32 {
        DATEOID => Some(ci.i[0] as f64),
        TIMESTAMPOID | TIMESTAMPTZOID => Some((ci.i[0] as f64 / USECS_PER_DAY_F).floor()),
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
    pb_op(PBO_RANGE_WIN_PG, &mut ca)?;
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
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let joininfo = rli.p[1];
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let nrels = pi.i[0] as u32;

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
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(joininfo, j));
            let cl = rii.p[0];
            if node_tag(cl) != TAG_OPEXPR {
                continue;
            }
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
            if list_len(oi.p[0]) != 2 {
                continue;
            }
            if let Some((col, other)) = range_join_clause_vars(cl, relid) {
                if let Some(ranges) = range_join_dim_range_consts(root, other)? {
                    let cvi = super::pb_q1(PBQ_VAR_INFO, col.cast_mut());
                    for k in 0..list_len(ranges) {
                        let dv = super::pb_op1(PBO_RANGE_WIN_PG, 16, list_nth(ranges, k))?;
                        if dv.u[0] != 0 && dv.d[1] >= dv.d[0] {
                            window_days += dv.d[1] - dv.d[0] + 1.0;
                            cb_sum += invoke_period_cb(cb, ctx, dv.d[0], dv.d[1])?;
                            found_att = cvi.i[0] as i16;
                        }
                    }
                }
                continue;
            }
            let col = range_join_strip_var(list_nth(oi.p[0], 0));
            let other = range_join_strip_var(list_nth(oi.p[0], 1));
            if col.is_null() || other.is_null() {
                continue;
            }
            let (mut cvi, mut ovi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
            cvi.p[0] = col.cast_mut();
            ovi.p[0] = other.cast_mut();
            pb_q(PBQ_VAR_INFO, &mut cvi);
            pb_q(PBQ_VAR_INFO, &mut ovi);
            if cvi.u[0] as u32 != relid || ovi.u[0] as u32 == relid || ovi.i[0] <= 0 {
                continue;
            }
            let mut st = SiftPbLeafArgs::default();
            st.u[0] = 17; // op_date_strategy(opno, vartype)
            st.u[1] = oi.u[0];
            st.u[2] = cvi.u[1];
            pb_op(PBO_RANGE_WIN_PG, &mut st)?;
            match st.i[0] {
                4 | 5 => {
                    lo_var = other;
                    lo_strict = st.i[0] == 5;
                    pair_att = cvi.i[0] as i16;
                }
                1 | 2 => {
                    hi_var = other;
                    hi_strict = st.i[0] == 1;
                    pair_att = cvi.i[0] as i16;
                }
                _ => {}
            }
        }
        if !lo_var.is_null() && !hi_var.is_null() {
            let (mut lvi, mut hvi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
            lvi.p[0] = lo_var.cast_mut();
            hvi.p[0] = hi_var.cast_mut();
            pb_q(PBQ_VAR_INFO, &mut lvi);
            pb_q(PBQ_VAR_INFO, &mut hvi);
            let vn = lvi.u[0] as u32;
            if vn == hvi.u[0] as u32 && vn > 0 && vn < nrels {
                let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, vn as u64);
                if let (Some(los), Some(his)) = (
                    range_join_list_vals(root, rta.p[0], lvi.i[0] as i32, false)?,
                    range_join_list_vals(root, rta.p[0], hvi.i[0] as i32, false)?,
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
    let ci = super::pb_q1(PBQ_CONST_INFO, n.cast_mut());
    if ci.u[1] != 0 || (ci.u[0] as u32 != INT8OID && ci.u[0] as u32 != INT4OID) {
        None
    } else {
        Some(ci.i[0])
    }
}

fn win_frame_rs(
    wc: *const c_void,
    range_out: *mut c_int,
    has_frame_out: *mut bool,
    fr_out: *mut c_void,
) -> bool {
    let wi = super::pb_q_sub(PBQ_MISC_NODE_INFO, wc.cast_mut(), 24);
    let opts = wi.i[0] as c_int;
    let start_off = wi.p[0];
    let end_off = wi.p[1];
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

fn win_rolling_frame_rs(wc: *const c_void, out: *mut c_void) -> Result<bool, SiftError> {
    let mut lim_a = SiftPbLeafArgs::default();
    lim_a.u[0] = 2; // win_offset
    let limit = pb_q(PBQ_LIMIT_VAL, &mut lim_a) as i32;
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
    let _wr = super::pb_op_run(
        PBO_RANGE_WIN_PG,
        SiftPbLeafArgs {
            u: [1, u64::from(custom), 0, 0, 0, 0, 0, 0],
            p: [
                out,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            i: [i64::from(range), i64::from(fstart), i64::from(fend), 0],
            ..Default::default()
        },
    )?;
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

fn win_compat_order_rs(
    wcs: *const c_void,
    target_exprs: *const c_void,
    best_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    let n = list_len(wcs);
    let mut best = list_nth(wcs, 0);
    let get_wc = |w: *mut c_void| {
        let wi = super::pb_q_sub(PBQ_MISC_NODE_INFO, w, 24);
        (wi.i[0] as i32, wi.p[2], wi.p[3], wi.u[0] as u32) // (frameOptions, orderClause, partitionClause, winref)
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
            let ex = super::pb_op1(PBO_EXPR_EXTRACT, 11, target_exprs.cast_mut())?;
            let wfs = ex.p[0];
            for j in 0..list_len(wfs) {
                let e = list_nth(wfs, j);
                if node_tag(e) != TAG_WINDOWFUNC {
                    continue;
                }
                let wfi = super::pb_q_sub(PBQ_MISC_NODE_INFO, e, 25);
                if wfi.u[1] as u32 != winref {
                    continue;
                }
                let ns = pg_cat_oid(10, wfi.u[0], 0, 0, 0)? as u32;
                let name = if ns == PG_CATALOG_NAMESPACE {
                    pg_cat_str(4, wfi.u[0], 0, ptr::null())?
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
        let mut la = SiftPbLeafArgs::default();
        la.u[0] = 1; // lappend_int
        la.p[0] = l;
        la.i[0] = x as i64;
        pb_op(PBO_LIST, &mut la)?;
        l = la.p[0];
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

fn scope_spec_pack_rs(s: *const c_void) -> Result<*mut c_void, SiftError> {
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
    let pa = super::pb_op3(PBO_RANGE_WIN_PG, 5, s.cast_mut(), ints, eints)?;
    Ok(pa.p[0])
}

pub(crate) fn scope_spec_unpack_rs(packed: *const c_void) -> Result<*mut c_void, SiftError> {
    let v = scope_list_to_i32(list_nth(packed, 0));
    let mut counts: [c_int; 3] = [0; 3];
    let pa = super::pb_op1(PBO_RANGE_WIN_PG, 6, packed.cast_mut())?;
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
        let nper = super::pb_op2(PBO_RANGE_WIN_PG, 7, s, extra)?;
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
        let ea = super::pb_op2(PBO_RANGE_WIN_PG, 8, s, ec.as_ptr().cast_mut().cast())?;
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
            pb_op(PBO_RANGE_WIN_PG, &mut sq)?;
        }
    }
    let pb_a = super::pb_op2(PBO_RANGE_WIN_PG, 10, s, counts.as_ptr().cast_mut().cast())?;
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

pub(crate) fn scope_read_indexes_rs(heap: *mut c_void) -> Result<*mut c_void, SiftError> {
    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    if cat.u[0] == 0 && cat.u[1] == 0 {
        return Ok(ptr::null_mut());
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 11; // RelationGetIndexList + filter col_am/scope_am + indisvalid && indislive
    a.p[0] = heap;
    a.u[1] = cat.u[0];
    a.u[2] = cat.u[1];
    pb_op(PBO_RANGE_WIN_PG, &mut a)?;
    Ok(a.p[0])
}

pub(crate) fn scope_rewrite_rs(q: *mut c_void) -> Result<bool, SiftError> {
    let a = super::pb_op1(PBO_RANGE_WIN_PG, 12, q)?;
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
    pb_op(PBO_RANGE_WIN_PG, &mut oa)?;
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
        *key_rel = super::pb_list_append_oid(*key_rel, lr)?;
        *key_att = super::pb_list_append_int(*key_att, lk)?;
        *rels = super::pb_list_append_unique_oid(*rels, lr)?;
        if vr != 0 {
            *rels = super::pb_list_append_unique_oid(*rels, vr)?;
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
    let rti = super::pb_q1(PBQ_RTE_INFO, n);
    if rti.u[0] == RTE_RELATION && rti.u[1] == RELKIND_RELATION {
        scope_rw_see_table(rti.u[3] as u32, seen, key_rel, key_att, rels)?;
    } else if rti.u[0] == RTE_RELATION && rti.u[1] == RELKIND_PARTITIONED_TABLE {
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 24; // find_all_inheritors
        fa.u[1] = rti.u[3];
        pb_op(PBO_SIFT_PLAN_CALL, &mut fa)?;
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
        let rti = super::pb_q1(PBQ_RTE_INFO, n);
        let mut lm = SiftPbLeafArgs::default();
        lm.p[0] = rels;
        lm.u[0] = rti.u[3];
        return Ok(rti.u[0] == RTE_RELATION && pb_q(super::PBQ_LIST_MEM_OID, &mut lm) != 0);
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

pub(crate) fn scope_rw_ext_cb_rs(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let (op, ua, ub, c) = (a.u[0] as u32, a.u[1], a.u[2], a.i[0] as i32);
    let out = a.p[4].cast::<u64>();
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
            let ba = super::pb_op2(
                PBO_RANGE_WIN_PG,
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
            let mut wr = SiftPbLeafArgs::default();
            wr.u[0] = 3; // FromExpr->quals = b
            wr.p[0] = ua as usize as *mut c_void;
            wr.p[1] = ub as usize as *mut c_void;
            pb_q(PBQ_NODE_SET_PTR, &mut wr);
        }
        _ => {}
    }
    Ok(())
}

fn win_datum_rs(s_p: *const c_void, f: i32, v_p: *const c_void) -> Result<u64, SiftError> {
    // SAFETY: caller provides valid `SiftAggWindowSpec *`, `f`, and `SiftWinVal *`.
    let s = unsafe { &*s_p.cast::<CSiftAggWindowSpec>() };
    let fu = f as usize;
    let fs = unsafe { &*s.win.funcs.add(fu) };
    let v = unsafe { *v_p.cast::<CSiftWinVal>() };
    const SWIN_LAG: u32 = 3;
    const SWIN_LEAD: u32 = 4;
    const SWIN_FIRST_VALUE: u32 = 5;
    const SWIN_LAST_VALUE: u32 = 6;
    const SWIN_NTH_VALUE: u32 = 7;
    const SWIN_NTILE: u32 = 8;
    const SWIN_PERCENT_RANK: u32 = 9;
    const SWIN_CUME_DIST: u32 = 10;
    const SWIN_SUM: u32 = 13;
    const SWIN_AVG: u32 = 14;
    const SWIN_MIN: u32 = 15;
    const SWIN_MAX: u32 = 16;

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
                pb_op(PBO_RANGE_WIN_PG, &mut da)?;
                return Ok(da.u[0]);
            }
            let sign_ext = if (lo as i64) < 0 { -1i64 } else { 0i64 };
            if hi != sign_ext {
                let mut da = SiftPbLeafArgs::default();
                da.u[0] = 21; // ereport bigint out of range
                pb_op(PBO_RANGE_WIN_PG, &mut da)?;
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
            pb_op(PBO_RANGE_WIN_PG, &mut da)?;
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
                pb_op(PBO_RANGE_WIN_PG, &mut da)?;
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
                pb_op(PBO_RANGE_WIN_PG, &mut da)?;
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
            pb_op(PBO_RANGE_WIN_PG, &mut da)?;
            Ok(da.u[0])
        }
        _ => Ok(v.raw[0]),
    }
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_RANGE_JOIN_PERIODS => {
            a.u[0] = u64::from(range_join_periods_rs(a)?);
            Ok(())
        }
        PB_CALL_WIN_FRAME => {
            a.u[0] = u64::from(win_frame_rs(a.p[0], a.p[1].cast(), a.p[2].cast(), a.p[3]));
            Ok(())
        }
        PB_CALL_WIN_ROLLING_FRAME => {
            a.u[0] = u64::from(win_rolling_frame_rs(a.p[0], a.p[1])?);
            Ok(())
        }
        PB_CALL_WIN_COMPAT_ORDER => {
            a.u[0] = u64::from(win_compat_order_rs(a.p[0], a.p[1], a.p[2].cast())?);
            Ok(())
        }
        PB_CALL_WIN_DATUM => {
            a.u[0] = win_datum_rs(a.p[0], a.i[0] as i32, a.p[1])?;
            Ok(())
        }
        PB_CALL_WINDOW_ALLOC | PB_CALL_WIN_OPEN | PB_CALL_WIN_STEP => {
            let mut wa = SiftPbLeafArgs::default();
            wa.u[0] = match op {
                PB_CALL_WINDOW_ALLOC => 2,
                PB_CALL_WIN_OPEN => 4,
                _ => 13,
            };
            wa.p = a.p;
            wa.i = a.i;
            pb_op(PBO_RANGE_WIN_PG, &mut wa)?;
            a.p[0] = wa.p[0];
            a.u[0] = wa.u[0];
            Ok(())
        }
        PB_CALL_SCOPE_SPEC_PACK => {
            a.p[0] = scope_spec_pack_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_SCOPE_SPEC_UNPACK => {
            a.p[0] = scope_spec_unpack_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_SCOPE_READ_INDEXES => {
            a.p[0] = scope_read_indexes_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_DATEBIN_RAISE => {
            let mut da = SiftPbLeafArgs::default();
            da.u[0] = 14;
            da.u[1] = a.u[0];
            pb_op(PBO_RANGE_WIN_PG, &mut da)
        }
        PB_CALL_NUMAVG_DATUM => {
            let da = super::pb_op1(PBO_RANGE_WIN_PG, 15, a.p[0])?;
            a.u[0] = da.u[0];
            Ok(())
        }
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown range_win op {op}"),
        }),
    }
}
