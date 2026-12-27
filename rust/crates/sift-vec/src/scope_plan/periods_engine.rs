//! Safe-Rust AST orchestration for `src/agg/scope/periods.c` via [`PgAstHost`] +
//! [`super::periods_math`].

use crate::cte_plan::pg::PgAstHost;

use crate::scope_plan::BOUND_FLAG_UTC_ONLY;
use crate::scope_plan::BT_GREATER;
use crate::scope_plan::BT_GREATER_EQUAL;
use crate::scope_plan::BT_LESS;
use crate::scope_plan::BT_LESS_EQUAL;
use crate::scope_plan::COL_KIND_PERIOD;
use crate::scope_plan::OID_DATE;
use crate::scope_plan::OID_INTERVAL;
use crate::scope_plan::OID_TEXT;
use crate::scope_plan::OID_VARCHAR;
use crate::scope_plan::SE_COLL_IS_DET;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_DEF_BTREE_OPF;
use crate::scope_plan::SE_IS_AND;
use crate::scope_plan::SE_IS_OR;
use crate::scope_plan::SE_OPF_BTORDER;
pub(crate) use crate::scope_plan::SN_BOOLEXPR;
pub(crate) use crate::scope_plan::SN_CASEEXPR;
pub(crate) use crate::scope_plan::SN_CASEWHEN;
pub(crate) use crate::scope_plan::SN_FROMEXPR;
pub(crate) use crate::scope_plan::SN_FUNCEXPR;
pub(crate) use crate::scope_plan::SN_NULLTEST;
pub(crate) use crate::scope_plan::SN_OPEXPR;
pub(crate) use crate::scope_plan::SN_RESTRICTINFO;
pub(crate) use crate::scope_plan::SN_TLE;
use crate::scope_plan::ST_CONST;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_RTREF;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::ScopeHostExt;
use crate::scope_plan::periods_case_engine::refine_one_label;
pub use crate::scope_plan::periods_case_engine::run_period_case_label;
pub use crate::scope_plan::periods_case_engine::run_period_same_labels;
use crate::scope_plan::periods_math::PG_DATE_NOBEGIN;
use crate::scope_plan::periods_math::PG_DATE_NOEND;
use crate::scope_plan::periods_math::PG_TS_NOBEGIN;
use crate::scope_plan::periods_math::PG_TS_NOEND;
use crate::scope_plan::periods_math::SpanNorm;
use crate::scope_plan::periods_math::TimeSpan;
use crate::scope_plan::periods_math::negate_interval_checked;
use crate::scope_plan::periods_math::norm_span;
use crate::scope_plan::periods_math::period_label_type_ok;
use crate::scope_plan::periods_math::span_contains;
use crate::scope_plan::periods_math::spans_pairwise_disjoint;
use crate::scope_plan::periods_math::tighten_hi;
use crate::scope_plan::periods_math::tighten_lo;
use crate::scope_plan::scope_col_slot;

pub(crate) const SN_COERCE_IO: i32 = 3;
pub(crate) const SN_BOOLTEST: i32 = 8;
pub(crate) const SN_COALESCE: i32 = 9;
pub(crate) const SN_RELABEL: i32 = 10;
pub(crate) const SN_RTREF: i32 = 14;

/// Periods/case extension opcodes (`ext_cb`).
pub(crate) const PE_TIME_VAR: u32 = 100;
pub(crate) const PE_PLAN_INFO: u32 = 101;
pub(crate) const PE_PLAN_LISTS: u32 = 102;
pub(crate) const PE_PLAN_SET_LISTS: u32 = 103;
pub(crate) const PE_PLAN_SET_META: u32 = 104;
pub(crate) const PE_ADD_PERIOD_EXPR: u32 = 105;
pub(crate) const PE_SET_PERIOD_OR: u32 = 106;
pub(crate) const PE_CTE_ROOT_PARSE: u32 = 107;
pub(crate) const PE_VALUES_MUTATE: u32 = 108;
pub(crate) const PE_COMPILE_WINDOW_QUAL: u32 = 109;
pub(crate) const PE_MAKE_SPAN_CONST: u32 = 110;
pub(crate) const PE_SET_PERIOD_SHIFT: u32 = 111;
pub(crate) const PE_READ_INTERVAL: u32 = 112;
pub(crate) const PE_TEXT_DATE_IN: u32 = 113;
pub(crate) const PE_SHIFT_TS_CONST: u32 = 114;
pub(crate) const PE_MAKE_NULL_CONST: u32 = 115;
pub(crate) const PE_CONST_DATUM_EQ: u32 = 116;
pub(crate) const PE_DERIVED_SUBST_EVAL: u32 = 117;
pub(crate) const PE_TRY_PERIOD_PAIR: u32 = 118;
pub(crate) const PE_CONST_TEXT_BYTES: u32 = 119;
pub(crate) const PE_SET_TIME_TYPE: u32 = 120;

pub(crate) fn check_label_type_ok<H: PgAstHost>(
    h: &H,
    typid: u32,
    coll: u32,
) -> Result<bool, H::Error> {
    if typid == OID_TEXT || typid == OID_VARCHAR {
        let det = coll == 0 || h.sexpr_bool(SE_COLL_IS_DET, u64::from(coll), 0)?;
        return Ok(period_label_type_ok(typid, det));
    }
    Ok(period_label_type_ok(typid, true))
}

/// Matches `sift_agg_scope_period_values_label`.
pub fn is_period_values_label<H: PgAstHost>(
    h: &H,
    p: u64,
    period_relid: u32,
    n: u64,
) -> Result<bool, H::Error> {
    let _ = p;
    if period_relid == 0 || h.stag(n)? != ST_VAR {
        return Ok(false);
    }
    let v = h.svar(n)?;
    if v[0] as u32 != period_relid || v[2] != 0 || (v[1] as i32) <= 0 {
        return Ok(false);
    }
    let vt = h.svar_type(n)?;
    check_label_type_ok(h, vt[0] as u32, vt[2] as u32)
}

/// Matches `sift_agg_scope_period_col`.
pub fn run_period_col<H: PgAstHost>(h: &H, p: u64, n: u64) -> Result<i32, H::Error> {
    let info = h.ext0(PE_PLAN_INFO, p, 0, 0)?;
    let period_relid = info[0] as u32;
    let nperiods = info[2] as i32;
    let lists = h.ext0(PE_PLAN_LISTS, p, 0, 1)?;
    let pexprs = lists[0];
    let len = h.slist_len(pexprs)?;
    for i in 0..len {
        let e = h.slist_nth(pexprs, i)?;
        if h.sexpr_eq(e, n)? {
            return Ok(scope_col_slot(COL_KIND_PERIOD, i));
        }
    }
    if nperiods > 0 {
        return Ok(0);
    }
    let ok = (period_relid != 0 && is_period_values_label(h, p, period_relid, n)?)
        || run_period_case_label(h, p, n)?;
    if !ok {
        return Ok(0);
    }
    let idx = h.ext0(PE_ADD_PERIOD_EXPR, p, n, 0)?[0] as i32;
    Ok(scope_col_slot(COL_KIND_PERIOD, idx))
}

/// Matches `sift_agg_scope_periods_begin`.
pub fn run_periods_begin<H: PgAstHost>(h: &H, p: u64) -> Result<(), H::Error> {
    let info = h.ext0(PE_PLAN_INFO, p, 0, 0)?;
    if info[1] != 0 {
        return Ok(());
    }
    let fact_br = h.ext0(PE_PLAN_LISTS, p, 0, 2)?[0];
    let n = h.slist_len(fact_br)?;
    for i in 0..n {
        let ri = h.slist_nth(fact_br, i)?;
        let clause = h.snode(ri, SN_RESTRICTINFO)?[0];
        if h.sexpr_bool(SE_IS_OR, clause, 0)? {
            let _ = h.ext0(PE_SET_PERIOD_OR, p, clause, 0)?;
            return Ok(());
        }
    }
    Ok(())
}

fn values_all_safe<H: PgAstHost>(h: &H, vlists: u64) -> Result<bool, H::Error> {
    let nr = h.slist_len(vlists)?;
    for r in 0..nr {
        let row = h.slist_nth(vlists, r)?;
        let nc = h.slist_len(row)?;
        for c in 0..nc {
            if h.stag(h.slist_nth(row, c)?)? != ST_CONST {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Matches `sift_agg_scope_period_rel_rows`.
pub fn run_period_rel_rows<H: PgAstHost>(h: &H, root: u64, rel: u64) -> Result<u64, H::Error> {
    let relid = h.srel(rel, 0)?[0];
    let rte = h.srel(root, 100 + relid as i32)?;
    let _ = rte;
    let rinfo = h.ext0(PE_CTE_ROOT_PARSE, root, rel, 0)?;
    let rkind = rinfo[0] & 0xF;
    let flags = rinfo[0];
    let lateral = (flags & (1 << 4)) != 0;
    let has_sec = (flags & (1 << 5)) != 0;
    let self_ref = (flags & (1 << 6)) != 0;
    let sec_barrier = (flags & (1 << 8)) != 0;
    if rkind == 1 {
        let vlists = rinfo[1];
        if !lateral && !has_sec && vlists != 0 && values_all_safe(h, vlists)? {
            return Ok(vlists);
        }
        return Ok(0);
    }
    if rkind != 3 || self_ref || sec_barrier || lateral || has_sec {
        return Ok(0);
    }
    let q = rinfo[2];
    if q == 0 {
        return Ok(0);
    }
    let qi = h.squery(q, 0)?;
    let qf = qi[0];
    // Bit 0: CMD_SELECT; bit 1: plain_values_cte_shape (no aggs/window/srf/distinct/sublinks/modcte/rls/group/gsets/having/sort/setop/limit/offset/rowmarks/ctes/jt_quals, 1 fromlist RangeTblRef)
    if (qf & 1) == 0 || (qf & (1 << 1)) == 0 {
        return Ok(0);
    }
    let jt = qi[2];
    let fromlist = h.snode(jt, SN_FROMEXPR)?[0];
    if h.slist_len(fromlist)? != 1 {
        return Ok(0);
    }
    let f0 = h.slist_nth(fromlist, 0)?;
    if h.stag(f0)? != ST_RTREF {
        return Ok(0);
    }
    let rti = h.snode(f0, SN_RTREF)?[0] as i32;
    let rtable = qi[1];
    if rti < 1 || rti > h.slist_len(rtable)? {
        return Ok(0);
    }
    let vrte = h.slist_nth(rtable, rti - 1)?;
    let vinfo = h.srte(vrte, 0)?;
    let vkind = vinfo[0] & 0xF;
    let vflags = vinfo[0];
    let vlists = vinfo[1];
    let tlist = qi[3];
    if vkind != 1
        || vlists == 0
        || (vflags & (1 << 4)) != 0
        || (vflags & (1 << 5)) != 0
        || !values_all_safe(h, vlists)?
        || h.sexpr_bool(SE_CONTAIN_VOLATILE, tlist, 0)?
    {
        return Ok(0);
    }
    let ncols = h.slist_len(h.slist_nth(vlists, 0)?)?;
    let tlen = h.slist_len(tlist)?;
    if tlen == 0 {
        return Ok(0);
    }
    let mut col_map: Vec<Result<u64, i32>> = Vec::with_capacity(tlen as usize);
    for i in 0..tlen {
        let te = h.slist_nth(tlist, i)?;
        let tf = h.snode(te, SN_TLE)?;
        if tf[2] != 0 || tf[1] as i32 != i + 1 {
            return Ok(0);
        }
        let (tag, inner) = h.strip_relabel(tf[0])?;
        if tag == ST_CONST {
            col_map.push(Ok(inner));
        } else if tag == ST_VAR {
            let v = h.svar(inner)?;
            let att = v[1] as i32;
            if v[0] as i32 != rti || v[2] != 0 || att <= 0 || att > ncols {
                return Ok(0);
            }
            col_map.push(Err(att - 1));
        } else {
            return Ok(0);
        }
    }
    let nr = h.slist_len(vlists)?;
    let mut rows = 0u64;
    for r in 0..nr {
        let vrow = h.slist_nth(vlists, r)?;
        let mut out_row = 0u64;
        for &m in &col_map {
            let item = match m {
                Ok(c) => c,
                Err(idx) => h.slist_nth(vrow, idx)?,
            };
            out_row = h.slist_append(out_row, item)?;
        }
        rows = h.slist_append(rows, out_row)?;
    }
    Ok(rows)
}

fn tighten_bound_list<H: PgAstHost>(
    h: &H,
    exprs: u64,
    strats: u64,
    is_lo: bool,
    time_type: u32,
    s: &mut TimeSpan,
) -> Result<bool, H::Error> {
    let n = h.slist_len(exprs)?;
    for i in 0..n {
        let c = h.slist_nth(exprs, i)?;
        let st = h.slist_nth_int(strats, i)? & !BOUND_FLAG_UTC_ONLY;
        if h.stag(c)? != ST_CONST {
            return Ok(false);
        }
        let ci = h.sconst(c)?;
        if ci[0] != 0 || ci[1] as u32 != time_type {
            if ci[0] != 0 && ci[1] as u32 == time_type {
                s.empty = true;
            }
            return Ok(false);
        }
        if is_lo {
            tighten_lo(s, ci[2] as i64, st == BT_GREATER, time_type);
        } else {
            tighten_hi(s, ci[2] as i64, st == BT_LESS, time_type);
        }
    }
    Ok(true)
}

fn arm_span_from_plan<H: PgAstHost>(
    h: &H,
    p: u64,
    time_type: u32,
) -> Result<(bool, TimeSpan), H::Error> {
    let lists = h.ext0(PE_PLAN_LISTS, p, 0, 0)?;
    let mut s = TimeSpan::default();
    let ok = tighten_bound_list(h, lists[0], lists[2], true, time_type, &mut s)?
        && tighten_bound_list(h, lists[1], lists[3], false, time_type, &mut s)?;
    Ok((ok, s))
}

fn strats_plain<H: PgAstHost>(h: &H, strats: u64) -> Result<bool, H::Error> {
    let n = h.slist_len(strats)?;
    for i in 0..n {
        if (h.slist_nth_int(strats, i)? & BOUND_FLAG_UTC_ONLY) != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn make_span_bounds<H: PgAstHost>(
    h: &H,
    time_type: u32,
    s: TimeSpan,
) -> Result<(u64, u64), H::Error> {
    if s.empty {
        let n1 = h.ext0(PE_MAKE_NULL_CONST, u64::from(time_type), 0, 0)?[0];
        let n2 = h.ext0(PE_MAKE_NULL_CONST, u64::from(time_type), 0, 0)?[0];
        return Ok((n1, n2));
    }
    let (lo_v, hi_v) = if time_type == OID_DATE {
        (
            if s.lo.has {
                s.lo.val as i32 as i64
            } else {
                i64::from(PG_DATE_NOBEGIN)
            },
            if s.hi.has {
                s.hi.val as i32 as i64
            } else {
                i64::from(PG_DATE_NOEND)
            },
        )
    } else {
        (
            if s.lo.has { s.lo.val } else { PG_TS_NOBEGIN },
            if s.hi.has { s.hi.val } else { PG_TS_NOEND },
        )
    };
    let r = h.ext(
        PE_MAKE_SPAN_CONST,
        lo_v as u64,
        hi_v as u64,
        time_type as i32,
        &[],
        &[],
        &mut [],
    )?;
    Ok((r[0], r[1]))
}

fn or_periods_vec<H: PgAstHost>(h: &H, period_or: u64) -> Result<Vec<u64>, H::Error> {
    let args = h.snode(period_or, SN_BOOLEXPR)?[0];
    let n = h.slist_len(args)?;
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let arm = h.slist_nth(args, i)?;
        if h.sexpr_bool(SE_IS_AND, arm, 0)? {
            out.push(h.snode(arm, SN_BOOLEXPR)?[0]);
        } else {
            out.push(h.slist_make1(arm)?);
        }
    }
    Ok(out)
}

fn values_row_labels<H: PgAstHost>(h: &H, pexprs: u64, vrow: u64) -> Result<u64, H::Error> {
    let n = h.slist_len(pexprs)?;
    let mut lbls = 0u64;
    for i in 0..n {
        let e = h.slist_nth(pexprs, i)?;
        let att = h.svar(e)?[1] as i32;
        let c = h.slist_nth(vrow, att - 1)?;
        if c == 0 || h.stag(c)? != ST_CONST || h.sexpr_type(c)?.0 != h.sexpr_type(e)?.0 {
            return Ok(0);
        }
        lbls = h.slist_append(lbls, c)?;
    }
    Ok(lbls)
}

fn assign_period_shifts<H: PgAstHost>(
    h: &H,
    p: u64,
    period_rows: &[u64],
    nperiods: i32,
) -> Result<bool, H::Error> {
    let sh = h.ext0(PE_PLAN_INFO, p, 0, 2)?;
    let shift_att = sh[0] as i32;
    let shift_neg = sh[1] != 0;
    let period_rel = sh[2];
    if shift_att == 0 {
        return Ok(true);
    }
    if period_rel == 0 || period_rows.len() != nperiods.max(0) as usize {
        return Ok(false);
    }
    let mut months = Vec::with_capacity(period_rows.len());
    let mut times = Vec::with_capacity(period_rows.len());
    for &vrow in period_rows {
        if vrow == 0 || shift_att <= 0 || shift_att > h.slist_len(vrow)? {
            return Ok(false);
        }
        let ivn = h.slist_nth(vrow, shift_att - 1)?;
        if ivn == 0 || h.stag(ivn)? != ST_CONST {
            return Ok(false);
        }
        let ci = h.sconst(ivn)?;
        if ci[0] != 0 || ci[1] as u32 != OID_INTERVAL {
            return Ok(false);
        }
        let iv_r = h.ext0(PE_READ_INTERVAL, ivn, 0, 0)?;
        if iv_r[0] == 0 {
            return Ok(false);
        }
        let (mut m, mut d, mut t) = (iv_r[1] as i32, (iv_r[1] >> 32) as i32, iv_r[2] as i64);
        if shift_neg {
            let Some((nm, nd, nt)) = negate_interval_checked(m, d, t) else {
                return Ok(false);
            };
            m = nm;
            d = nd;
            t = nt;
        }
        months.push(m);
        months.push(d);
        times.push(t as u64);
    }
    let _ = h.ext(
        PE_SET_PERIOD_SHIFT,
        p,
        0,
        nperiods,
        &times,
        &months,
        &mut [],
    )?;
    Ok(true)
}

/// Matches `sift_agg_scope_compile_periods` in `src/agg/scope/periods.c`.
pub fn run_compile_periods<H: PgAstHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let info0 = h.ext0(PE_PLAN_INFO, p, 0, 0)?;
    let info1 = h.ext0(PE_PLAN_INFO, p, 0, 1)?;
    let period_relid = info0[0] as u32;
    let period_or = info0[1];
    let has_leaf = (info0[3] & 1) != 0;
    let ndim_rels = ((info0[3] >> 8) & 0xFFFF) as i32;
    let time_col = ((info0[3] >> 24) & 0xFFFF) as i32;
    let mut time_type = info1[1] as u32;
    let period_rel = info1[2];
    let root = info1[0];
    let shift_att = h.ext0(PE_PLAN_INFO, p, 0, 2)?[0] as i32;

    let orig_lists = h.ext0(PE_PLAN_LISTS, p, 0, 0)?;
    let (mut shared_lo, mut shared_hi, mut shared_lo_s, mut shared_hi_s) =
        (orig_lists[0], orig_lists[1], orig_lists[2], orig_lists[3]);
    let pexprs = h.ext0(PE_PLAN_LISTS, p, 0, 1)?[0];
    let npexprs = h.slist_len(pexprs)?;

    let mut rows_vec: Vec<u64> = Vec::new();
    let mut spans: Vec<TimeSpan> = Vec::new();
    let mut lo_acc = 0u64;
    let mut hi_acc = 0u64;
    let mut labels_list = 0u64;
    let mut first_lo = 0u64;
    let mut first_hi = 0u64;
    let mut has_case = false;
    let mut plain_strats = true;
    let mut nperiods: i32;

    if period_rel == 0 && period_or == 0 {
        if shift_att != 0 {
            return Ok(false);
        }
        if pexprs == 0 {
            return Ok(true);
        }
        if has_leaf
            || ndim_rels > 0
            || time_col == 0
            || time_type == 0
            || (shared_lo == 0 && shared_hi == 0)
            || !strats_plain(h, shared_lo_s)?
            || !strats_plain(h, shared_hi_s)?
        {
            return Ok(false);
        }
        let opf = h.sexpr_u64(SE_DEF_BTREE_OPF, u64::from(time_type), 0)? as u32;
        if h.sexpr_u64(SE_OPF_BTORDER, u64::from(opf), u64::from(time_type))? == 0 {
            return Ok(false);
        }
        let (ok, s0) = arm_span_from_plan(h, p, time_type)?;
        if !ok {
            return Ok(false);
        }
        let (rc, norm) = norm_span(s0, time_type);
        if rc != SpanNorm::Ok {
            return Ok(false);
        }
        spans.push(norm);
        shared_lo = 0;
        shared_hi = 0;
        shared_lo_s = 0;
        shared_hi_s = 0;
        has_case = true;
        nperiods = 1;
    } else {
        if has_leaf || pexprs == 0 || ndim_rels > 0 || time_col == 0 {
            return Ok(false);
        }
        let periods: Vec<u64> = if period_rel != 0 {
            let rows = run_period_rel_rows(h, root, period_rel)?;
            if rows == 0 {
                return Ok(false);
            }
            let nr = h.slist_len(rows)?;
            let mut pv = Vec::with_capacity(nr as usize);
            for i in 0..nr {
                let row = h.slist_nth(rows, i)?;
                let mq = h.ext0(PE_VALUES_MUTATE, p, row, 0)?;
                if mq[0] == 0 || mq[1] == 0 {
                    return Ok(false);
                }
                rows_vec.push(row);
                pv.push(mq[1]);
            }
            pv
        } else {
            or_periods_vec(h, period_or)?
        };
        if periods.is_empty() {
            return Ok(false);
        }
        for i in 0..npexprs {
            let e = h.slist_nth(pexprs, i)?;
            if !(period_rel != 0 && is_period_values_label(h, p, period_relid, e)?) {
                has_case = true;
            }
        }
        let mut cmp_proc_ok = false;
        for (idx, &quals) in periods.iter().enumerate() {
            let _ = h.ext(PE_PLAN_SET_LISTS, p, 0, 0, &[0, 0, 0, 0], &[], &mut [])?;
            let nq = h.slist_len(quals)?;
            for qi in 0..nq {
                let q = h.slist_nth(quals, qi)?;
                if h.stag(q)? != ST_OPEXPR || h.ext0(PE_COMPILE_WINDOW_QUAL, p, q, 0)?[0] == 0 {
                    return Ok(false);
                }
            }
            let cur_lists = h.ext0(PE_PLAN_LISTS, p, 0, 0)?;
            time_type = h.ext0(PE_PLAN_INFO, p, 0, 1)?[1] as u32;
            if idx == 0 {
                first_lo = cur_lists[2];
                first_hi = cur_lists[3];
                let opf = h.sexpr_u64(SE_DEF_BTREE_OPF, u64::from(time_type), 0)? as u32;
                cmp_proc_ok =
                    h.sexpr_u64(SE_OPF_BTORDER, u64::from(opf), u64::from(time_type))? != 0;
            }
            if !h.sexpr_eq(cur_lists[2], first_lo)?
                || !h.sexpr_eq(cur_lists[3], first_hi)?
                || !cmp_proc_ok
            {
                return Ok(false);
            }
            plain_strats &= strats_plain(h, cur_lists[2])? && strats_plain(h, cur_lists[3])?;
            let (span_ok, sp) = arm_span_from_plan(h, p, time_type)?;
            if (period_or != 0 && !span_ok) || (has_case && !span_ok && !sp.empty) {
                return Ok(false);
            }
            lo_acc = h.slist_concat(lo_acc, h.slist_concat_copy(shared_lo, cur_lists[0])?)?;
            hi_acc = h.slist_concat(hi_acc, h.slist_concat_copy(shared_hi, cur_lists[1])?)?;
            spans.push(sp);
            if !has_case {
                let lbl = values_row_labels(h, pexprs, rows_vec[idx])?;
                if lbl == 0 {
                    return Ok(false);
                }
                labels_list = h.slist_append(labels_list, lbl)?;
            }
        }
        if period_rel == 0 && period_or != 0 && !spans_pairwise_disjoint(&spans, time_type) {
            return Ok(false);
        }
        if period_rel != 0 && period_or != 0 {
            let cur_lists = h.ext0(PE_PLAN_LISTS, p, 0, 0)?;
            if !strats_plain(h, cur_lists[2])? || !strats_plain(h, cur_lists[3])? {
                return Ok(false);
            }
            let mut arms = Vec::new();
            for qlist in or_periods_vec(h, period_or)? {
                let _ = h.ext(PE_PLAN_SET_LISTS, p, 0, 0, &[0, 0, 0, 0], &[], &mut [])?;
                let nq = h.slist_len(qlist)?;
                if nq == 0 {
                    return Ok(false);
                }
                for qi in 0..nq {
                    let q = h.slist_nth(qlist, qi)?;
                    if h.stag(q)? != ST_OPEXPR || h.ext0(PE_COMPILE_WINDOW_QUAL, p, q, 0)?[0] == 0 {
                        return Ok(false);
                    }
                }
                let t2 = h.ext0(PE_PLAN_INFO, p, 0, 1)?[1] as u32;
                let cl = h.ext0(PE_PLAN_LISTS, p, 0, 0)?;
                if t2 != time_type || !strats_plain(h, cl[2])? || !strats_plain(h, cl[3])? {
                    return Ok(false);
                }
                let (ok, raw) = arm_span_from_plan(h, p, time_type)?;
                if !ok {
                    return Ok(false);
                }
                let (rc, norm) = norm_span(raw, time_type);
                if rc != SpanNorm::Ok {
                    return Ok(false);
                }
                arms.push(norm);
            }
            let _ = h.ext0(PE_SET_TIME_TYPE, p, u64::from(time_type), 0)?;
            for &vs in &spans {
                let (rc, nvs) = norm_span(vs, time_type);
                if rc != SpanNorm::Ok || !arms.iter().any(|&a| span_contains(a, nvs, time_type)) {
                    return Ok(false);
                }
            }
        }
        nperiods = periods.len() as i32;
    }

    let mut period_rows = rows_vec;
    if has_case {
        if !plain_strats {
            return Ok(false);
        }
        let mut out_spans = Vec::new();
        let mut out_labels: Vec<Vec<u64>> = Vec::new();
        let mut out_rows = Vec::new();
        for (idx, &s0) in spans.iter().enumerate() {
            let vrow = period_rows.get(idx).copied().unwrap_or(0);
            let norm = if s0.empty {
                let mut ns = s0;
                ns.empty = true;
                ns
            } else {
                let (rc, mut ns) = norm_span(s0, time_type);
                if rc == SpanNorm::Invalid {
                    return Ok(false);
                }
                if rc == SpanNorm::Empty {
                    ns.empty = true;
                }
                ns
            };
            let mut cur: Vec<(TimeSpan, Vec<u64>)> = vec![(norm, Vec::new())];
            for pi in 0..npexprs {
                let e = h.slist_nth(pexprs, pi)?;
                if period_rel != 0 && is_period_values_label(h, p, period_relid, e)? {
                    let att = h.svar(e)?[1] as i32;
                    let c = h.slist_nth(vrow, att - 1)?;
                    if c == 0 || h.stag(c)? != ST_CONST || h.sexpr_type(c)?.0 != h.sexpr_type(e)?.0
                    {
                        return Ok(false);
                    }
                    for (_, lbls) in &mut cur {
                        lbls.push(c);
                    }
                    continue;
                }
                let Some(next) = refine_one_label(h, p, vrow, e, time_type, &cur)? else {
                    return Ok(false);
                };
                cur = next;
            }
            for (rsp, rlbls) in cur {
                out_spans.push(rsp);
                out_labels.push(rlbls);
                out_rows.push(vrow);
            }
        }
        if out_spans.is_empty() {
            return Ok(false);
        }
        lo_acc = 0;
        hi_acc = 0;
        labels_list = 0;
        for (rsp, rlbls) in out_spans.iter().zip(out_labels.iter()) {
            let (rlo, rhi) = make_span_bounds(h, time_type, *rsp)?;
            lo_acc =
                h.slist_concat(lo_acc, h.slist_concat_copy(shared_lo, h.slist_make1(rlo)?)?)?;
            hi_acc =
                h.slist_concat(hi_acc, h.slist_concat_copy(shared_hi, h.slist_make1(rhi)?)?)?;
            let mut ll = 0u64;
            for &c in rlbls {
                ll = h.slist_append(ll, c)?;
            }
            labels_list = h.slist_append(labels_list, ll)?;
        }
        first_lo = h.slist_make1_int(BT_GREATER_EQUAL)?;
        first_hi = h.slist_make1_int(BT_LESS_EQUAL)?;
        nperiods = out_spans.len() as i32;
        period_rows = out_rows;
    }

    for i in 0..nperiods {
        let li = h.slist_nth(labels_list, i)?;
        for j in 0..i {
            let lj = h.slist_nth(labels_list, j)?;
            if run_period_same_labels(h, li, lj)? {
                return Ok(false);
            }
        }
    }
    let final_lo_s = h.slist_concat_copy(shared_lo_s, first_lo)?;
    let final_hi_s = h.slist_concat_copy(shared_hi_s, first_hi)?;
    let _ = h.ext(
        PE_PLAN_SET_LISTS,
        p,
        0,
        0,
        &[lo_acc, hi_acc, final_lo_s, final_hi_s],
        &[],
        &mut [],
    )?;
    let _ = h.ext(
        PE_PLAN_SET_META,
        p,
        labels_list,
        nperiods,
        &[],
        &[npexprs],
        &mut [],
    )?;
    assign_period_shifts(h, p, &period_rows, nperiods)
}

/// Matches `sift_agg_scope_try_periods`.
pub fn run_try_periods<H: PgAstHost>(
    h: &H,
    root: u64,
    rels: u64,
    folded: u32,
) -> Result<bool, H::Error> {
    let jlen = h.srel(root, 2)?[0] as i32;
    let is_outer = h.srel(root, 2)?[1] != 0;
    if jlen > 1 + i32::from(folded != 0) || is_outer || h.sbms_count(rels)? != 3 {
        return Ok(false);
    }
    let mut values = 0u64;
    let mut rti = [0i32; 2];
    let mut n = 0usize;
    let mut r = -1i32;
    loop {
        r = h.sbms_next(rels, r)?;
        if r < 0 {
            break;
        }
        let rel = h.srel(root, 100 + r)?;
        let rel_ptr = rel[0];
        let rrows = if rel_ptr != 0 {
            run_period_rel_rows(h, root, rel_ptr)?
        } else {
            0
        };
        if rrows != 0 && values == 0 {
            values = rel_ptr;
        } else if n < 2 {
            rti[n] = r;
            n += 1;
        }
    }
    if values == 0 || n != 2 {
        return Ok(false);
    }
    let vinfo = h.srel(values, 0)?;
    // vinfo[1]: baserestrictinfo, vinfo[2]: lateral_relids, vinfo[3] bit 0: has_eclass_joins
    if vinfo[1] != 0 || vinfo[2] != 0 || (vinfo[3] & 1) != 0 {
        return Ok(false);
    }
    for swap in 0..2 {
        let f_rti = rti[swap];
        let p_rti = rti[1 - swap];
        if h.ext(
            PE_TRY_PERIOD_PAIR,
            values,
            0,
            0,
            &[],
            &[f_rti, p_rti],
            &mut [],
        )?[0]
            != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}
