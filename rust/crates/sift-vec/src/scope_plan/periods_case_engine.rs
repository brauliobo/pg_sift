//! Safe-Rust CASE/derived period label matching and span refinement for
//! `src/agg/scope/periods_case.c` via [`PgAstHost`] + [`super::periods_math`].

use crate::cte_plan::pg::PgAstHost;

use crate::scope_plan::BT_EQUAL;
use crate::scope_plan::BT_GREATER;
use crate::scope_plan::BT_GREATER_EQUAL;
use crate::scope_plan::BT_LESS;
use crate::scope_plan::OID_CSTRING;
use crate::scope_plan::OID_DATE;
use crate::scope_plan::OID_INTERVAL;
use crate::scope_plan::OID_JSONB;
use crate::scope_plan::OID_TEXT;
use crate::scope_plan::OID_TIMESTAMP;
use crate::scope_plan::OID_TIMESTAMPTZ;
use crate::scope_plan::OID_VARCHAR;
use crate::scope_plan::SE_ACT_STRAT;
use crate::scope_plan::SE_CHECK_INTERRUPTS;
use crate::scope_plan::SE_COLL_DET;
use crate::scope_plan::SE_COMMUTATOR;
use crate::scope_plan::SE_CONTAIN_SUBPLANS;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_DEF_BTREE_OPF;
use crate::scope_plan::SE_EXPR_MAY_RAISE;
use crate::scope_plan::SE_FUNC_VOLATILE;
use crate::scope_plan::SE_GUC_INDEP_IO;
use crate::scope_plan::SE_HAS_PARAM;
use crate::scope_plan::SE_IS_AND;
use crate::scope_plan::SE_NODE_COLLS_DET;
use crate::scope_plan::SE_OPCODE;
use crate::scope_plan::SE_OPF_BTORDER;
use crate::scope_plan::SE_RETURNS_SET;
use crate::scope_plan::ST_BOOLEXPR;
use crate::scope_plan::ST_BOOLTEST;
use crate::scope_plan::ST_CASEEXPR;
use crate::scope_plan::ST_CASETEST;
use crate::scope_plan::ST_CASEWHEN;
use crate::scope_plan::ST_COALESCE;
use crate::scope_plan::ST_COERCE_IO;
use crate::scope_plan::ST_CONST;
use crate::scope_plan::ST_DISTINCT;
use crate::scope_plan::ST_FUNCEXPR;
use crate::scope_plan::ST_INT_OID_XID_LIST;
use crate::scope_plan::ST_LIST;
use crate::scope_plan::ST_NULLIF;
use crate::scope_plan::ST_NULLTEST;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_RELABEL;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::ScopeHostExt;
use crate::scope_plan::periods_engine::PE_CONST_DATUM_EQ;
use crate::scope_plan::periods_engine::PE_CONST_TEXT_BYTES;
use crate::scope_plan::periods_engine::PE_DERIVED_SUBST_EVAL;
use crate::scope_plan::periods_engine::PE_MAKE_NULL_CONST;
use crate::scope_plan::periods_engine::PE_PLAN_INFO;
use crate::scope_plan::periods_engine::PE_READ_INTERVAL;
use crate::scope_plan::periods_engine::PE_SHIFT_TS_CONST;
use crate::scope_plan::periods_engine::PE_TEXT_DATE_IN;
use crate::scope_plan::periods_engine::PE_TIME_VAR;
use crate::scope_plan::periods_engine::SN_BOOLEXPR;
use crate::scope_plan::periods_engine::SN_BOOLTEST;
use crate::scope_plan::periods_engine::SN_CASEEXPR;
use crate::scope_plan::periods_engine::SN_CASEWHEN;
use crate::scope_plan::periods_engine::SN_COALESCE;
use crate::scope_plan::periods_engine::SN_COERCE_IO;
use crate::scope_plan::periods_engine::SN_FUNCEXPR;
use crate::scope_plan::periods_engine::SN_NULLTEST;
use crate::scope_plan::periods_engine::SN_OPEXPR;
use crate::scope_plan::periods_engine::SN_RELABEL;
use crate::scope_plan::periods_engine::check_label_type_ok;
use crate::scope_plan::periods_engine::is_period_values_label;
use crate::scope_plan::periods_math::PG_TS_NOBEGIN;
use crate::scope_plan::periods_math::PG_TS_NOEND;
use crate::scope_plan::periods_math::SpanNorm;
use crate::scope_plan::periods_math::TimeSpan;
use crate::scope_plan::periods_math::bound_finite;
use crate::scope_plan::periods_math::date_to_ts_checked;
use crate::scope_plan::periods_math::guc_indep_io_or_uuid;
use crate::scope_plan::periods_math::guc_indep_jsonb_arg;
use crate::scope_plan::periods_math::negate_interval_checked;
use crate::scope_plan::periods_math::norm_span;
use crate::scope_plan::periods_math::refine_span_by_arms;
use crate::scope_plan::periods_math::text_is_safe_date_literal;
use crate::scope_plan::periods_math::tighten_hi;
use crate::scope_plan::periods_math::tighten_lo;

const F_TIMESTAMP_DATE: u32 = 2024;
const F_DATE_TIMESTAMP: u32 = 2029;
const F_TIMESTAMP_PL_INTERVAL: u32 = 2032;
const F_TIMESTAMP_MI_INTERVAL: u32 = 2033;
const F_DATE_PL_INTERVAL: u32 = 2071;
const F_DATE_MI_INTERVAL: u32 = 2072;
const F_INTERVAL_PL_DATE: u32 = 2546;
const F_INTERVAL_PL_TIMESTAMP: u32 = 2548;
const F_JSONB_BUILD_OBJECT_ANY: u32 = 3273;
const F_JSONB_BUILD_OBJECT_EMPTY: u32 = 3274;

/// Parsed CASE expression with optional text->date cast and +/- interval shift.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CaseShiftSpecRs {
    pub orig: u64,
    pub ce: u64,
    pub has_iv: bool,
    pub neg_iv: bool,
    pub text_to_date: bool,
    pub iv_var_attno: i32,
    pub iv_const: u64,
    pub final_type: u32,
    pub final_coll: u32,
}

fn case_test<H: PgAstHost>(
    h: &H,
    p: u64,
    n: u64,
    time_type_io: &mut u32,
) -> Result<Option<(i32, u64)>, H::Error> {
    if h.stag(n)? != ST_OPEXPR {
        return Ok(None);
    }
    let op = h.snode(n, SN_OPEXPR)?;
    let args = op[0];
    if h.slist_len(args)? != 2 {
        return Ok(None);
    }
    let mut opno = op[1] as u32;
    let (_, mut l) = h.strip_relabel(h.slist_nth(args, 0)?)?;
    let (_, mut r) = h.strip_relabel(h.slist_nth(args, 1)?)?;
    if h.ext0(PE_TIME_VAR, p, l, 0)?[0] == 0 {
        core::mem::swap(&mut l, &mut r);
        opno = h.sexpr_u64(SE_COMMUTATOR, u64::from(opno), 0)? as u32;
    }
    if h.ext0(PE_TIME_VAR, p, l, 0)?[0] == 0 || h.stag(r)? != ST_CONST || opno == 0 {
        return Ok(None);
    }
    let rc = h.sconst(r)?;
    let ltype = h.sexpr_type(l)?.0;
    let rtype = h.sexpr_type(r)?.0;
    if rc[0] != 0 || rtype != ltype {
        return Ok(None);
    }
    if ltype != OID_DATE && ltype != OID_TIMESTAMP && ltype != OID_TIMESTAMPTZ {
        return Ok(None);
    }
    if *time_type_io != 0 && *time_type_io != ltype {
        return Ok(None);
    }
    if !bound_finite(ltype, rc[2] as i64) {
        return Ok(None);
    }
    let opf = h.sexpr_u64(SE_DEF_BTREE_OPF, u64::from(ltype), 0)? as u32;
    let strat = h.sexpr_u64(SE_ACT_STRAT, u64::from(opno), u64::from(opf))? as i32;
    if strat == BT_EQUAL || strat == 0 {
        return Ok(None);
    }
    *time_type_io = ltype;
    Ok(Some((strat, r)))
}

fn case_arm_span<H: PgAstHost>(
    h: &H,
    p: u64,
    n: u64,
    time_type_io: &mut u32,
) -> Result<(SpanNorm, TimeSpan), H::Error> {
    let is_and = h.sexpr_bool(SE_IS_AND, n, 0)?;
    let conj = if is_and {
        h.snode(n, SN_BOOLEXPR)?[0]
    } else {
        0
    };
    let count = if is_and { h.slist_len(conj)? } else { 1 };
    if count <= 0 {
        return Ok((SpanNorm::Invalid, TimeSpan::default()));
    }
    let mut raw = TimeSpan::default();
    let mut ttype = *time_type_io;
    let mut cmp_checked = false;
    for i in 0..count {
        let q = if is_and { h.slist_nth(conj, i)? } else { n };
        let Some((strat, c)) = case_test(h, p, q, &mut ttype)? else {
            return Ok((SpanNorm::Invalid, TimeSpan::default()));
        };
        if !cmp_checked {
            let opf = h.sexpr_u64(SE_DEF_BTREE_OPF, u64::from(ttype), 0)? as u32;
            let cmp = h.sexpr_u64(SE_OPF_BTORDER, u64::from(opf), u64::from(ttype))? as u32;
            if cmp == 0 {
                return Ok((SpanNorm::Invalid, TimeSpan::default()));
            }
            cmp_checked = true;
        }
        let val = h.sconst(c)?[2] as i64;
        if strat == BT_GREATER_EQUAL || strat == BT_GREATER {
            tighten_lo(&mut raw, val, strat == BT_GREATER, ttype);
        } else {
            tighten_hi(&mut raw, val, strat == BT_LESS, ttype);
        }
    }
    *time_type_io = ttype;
    Ok(norm_span(raw, ttype))
}

fn cast_text_to_date<H: PgAstHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    let ci = h.sconst(c)?;
    if ci[0] != 0 {
        return Ok(h.ext0(PE_MAKE_NULL_CONST, u64::from(OID_DATE), 0, 0)?[0]);
    }
    let ctype = ci[1] as u32;
    if ctype != OID_TEXT && ctype != OID_VARCHAR {
        return Ok(0);
    }
    let mut buf = [0u8; 64];
    let r = h.ext(PE_CONST_TEXT_BYTES, c, 0, 0, &[], &[], &mut buf)?;
    let len = r[0] as usize;
    if len > buf.len() || !text_is_safe_date_literal(&buf[..len]) {
        return Ok(0);
    }
    Ok(h.ext0(PE_TEXT_DATE_IN, c, 0, 0)?[0])
}

fn unwrap_date_cast<H: PgAstHost>(h: &H, n: u64) -> Result<(u64, bool), H::Error> {
    if n == 0 || h.stag(n)? != ST_COERCE_IO {
        return Ok((n, false));
    }
    let cv = h.snode(n, SN_COERCE_IO)?;
    let arg_raw = cv[0];
    let restype = cv[1] as u32;
    let fmt = cv[2] as i32;
    let (_, arg) = h.strip_relabel(arg_raw)?;
    // COERCE_EXPLICIT_CAST = 1, COERCE_IMPLICIT_CAST = 2, COERCE_SQL_SYNTAX = 3
    if restype == OID_DATE && (fmt == 1 || fmt == 2 || fmt == 3) && arg != 0 {
        let raw_t = h.sexpr_type(arg_raw)?.0;
        let inner_t = h.sexpr_type(arg)?.0;
        if raw_t == OID_TEXT && (inner_t == OID_TEXT || inner_t == OID_VARCHAR) {
            return Ok((arg, true));
        }
    }
    Ok((0, false))
}

fn case_expr_ok<H: PgAstHost>(
    h: &H,
    p: u64,
    ce: u64,
    text_to_date: bool,
    allow_any_type: bool,
) -> Result<bool, H::Error> {
    if ce == 0 {
        return Ok(false);
    }
    let cf = h.snode(ce, SN_CASEEXPR)?;
    let arg = cf[0];
    let args = cf[1];
    let defresult = cf[2];
    let casetype = (cf[3] & 0xFFFF_FFFF) as u32;
    let casecoll = (cf[3] >> 32) as u32;
    if arg != 0 || args == 0 {
        return Ok(false);
    }
    if text_to_date {
        if (casetype != OID_TEXT && casetype != OID_VARCHAR)
            || !h.sexpr_bool(SE_COLL_DET, u64::from(casecoll), 0)?
        {
            return Ok(false);
        }
    } else if allow_any_type {
        if !h.sexpr_bool(SE_COLL_DET, u64::from(casecoll), 0)? {
            return Ok(false);
        }
    } else if !check_label_type_ok(h, casetype, casecoll)? {
        return Ok(false);
    }
    let (dtag, def) = h.strip_relabel(defresult)?;
    if def != 0 && (dtag != ST_CONST || (text_to_date && cast_text_to_date(h, def)? == 0)) {
        return Ok(false);
    }
    let mut ttype = 0u32;
    let nw = h.slist_len(args)?;
    for i in 0..nw {
        let cw = h.slist_nth(args, i)?;
        let wf = h.snode(cw, SN_CASEWHEN)?;
        let (rtag, res) = h.strip_relabel(wf[1])?;
        if res == 0 || rtag != ST_CONST {
            return Ok(false);
        }
        let (rc, _) = case_arm_span(h, p, wf[0], &mut ttype)?;
        if rc == SpanNorm::Invalid {
            return Ok(false);
        }
        if text_to_date && cast_text_to_date(h, res)? == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Matches `unwrap_case_expr` in `periods_case.c`.
pub(crate) fn unwrap_case_expr<H: PgAstHost>(
    h: &H,
    p: u64,
    orig: u64,
    allow_any_type: bool,
) -> Result<Option<CaseShiftSpecRs>, H::Error> {
    let (mut tag, mut n) = h.strip_relabel(orig)?;
    if n == 0
        || (tag != ST_CASEEXPR && tag != ST_COERCE_IO && tag != ST_FUNCEXPR && tag != ST_OPEXPR)
    {
        return Ok(None);
    }
    let (final_type, _, final_coll) = h.sexpr_type(orig)?;
    let mut out = CaseShiftSpecRs {
        orig,
        final_type,
        final_coll,
        ..Default::default()
    };
    let type_ok = if allow_any_type {
        h.sexpr_bool(SE_COLL_DET, u64::from(final_coll), 0)?
    } else {
        check_label_type_ok(h, final_type, final_coll)?
    };
    if !type_ok {
        return Ok(None);
    }
    if tag == ST_COERCE_IO {
        let (u, t2d) = unwrap_date_cast(h, n)?;
        out.text_to_date = t2d;
        if u == 0 || h.stag(u)? != ST_CASEEXPR {
            return Ok(None);
        }
        n = u;
        tag = ST_CASEEXPR;
    }
    if tag == ST_CASEEXPR {
        out.ce = n;
        return Ok(case_expr_ok(h, p, n, out.text_to_date, allow_any_type)?.then_some(out));
    }
    let period_relid = h.ext0(PE_PLAN_INFO, p, 0, 0)?[0] as u32;
    if period_relid == 0 {
        return Ok(None);
    }
    if tag == ST_FUNCEXPR {
        let fe = h.snode(n, SN_FUNCEXPR)?;
        if h.slist_len(fe[0])? == 1 && fe[1] as u32 == F_DATE_TIMESTAMP {
            let (t2, n2) = h.strip_relabel(h.slist_nth(fe[0], 0)?)?;
            tag = t2;
            n = n2;
        }
    }
    if n == 0 || tag != ST_OPEXPR {
        return Ok(None);
    }
    let op = h.snode(n, SN_OPEXPR)?;
    if h.slist_len(op[0])? != 2 {
        return Ok(None);
    }
    let mut fn_oid = op[2] as u32;
    if fn_oid == 0 {
        fn_oid = h.sexpr_u64(SE_OPCODE, op[1], 0)? as u32;
    }
    let a0 = h.slist_nth(op[0], 0)?;
    let a1 = h.slist_nth(op[0], 1)?;
    let (arg_raw, iv_raw, neg) = match fn_oid {
        F_DATE_PL_INTERVAL | F_TIMESTAMP_PL_INTERVAL => (a0, a1, false),
        F_DATE_MI_INTERVAL | F_TIMESTAMP_MI_INTERVAL => (a0, a1, true),
        F_INTERVAL_PL_DATE | F_INTERVAL_PL_TIMESTAMP => (a1, a0, false),
        _ => return Ok(None),
    };
    let (iv_tag, iv_node) = h.strip_relabel(iv_raw)?;
    if iv_node != 0 && iv_tag == ST_VAR {
        let v = h.svar(iv_node)?;
        let vt = h.svar_type(iv_node)?;
        if v[0] as u32 == period_relid
            && v[2] == 0
            && (v[1] as i32) > 0
            && vt[0] as u32 == OID_INTERVAL
        {
            out.iv_var_attno = v[1] as i32;
        } else {
            return Ok(None);
        }
    } else if iv_node != 0 && iv_tag == ST_CONST && h.sconst(iv_node)?[1] as u32 == OID_INTERVAL {
        out.iv_const = iv_node;
    } else {
        return Ok(None);
    }
    let (mut atag, mut arg) = h.strip_relabel(arg_raw)?;
    if arg != 0 && atag == ST_FUNCEXPR {
        let fe = h.snode(arg, SN_FUNCEXPR)?;
        if h.slist_len(fe[0])? == 1 && fe[1] as u32 == F_TIMESTAMP_DATE {
            let (t2, a2) = h.strip_relabel(h.slist_nth(fe[0], 0)?)?;
            atag = t2;
            arg = a2;
        }
    }
    if arg != 0 && atag == ST_COERCE_IO {
        let (u, t2d) = unwrap_date_cast(h, arg)?;
        out.text_to_date = t2d;
        arg = u;
        atag = h.stag(arg)?;
    }
    if arg == 0 || atag != ST_CASEEXPR {
        return Ok(None);
    }
    out.ce = arg;
    let ce_type = (h.snode(arg, SN_CASEEXPR)?[3] & 0xFFFF_FFFF) as u32;
    if (!out.text_to_date && ce_type != OID_DATE && ce_type != OID_TIMESTAMP)
        || (out.final_type != OID_DATE && out.final_type != OID_TIMESTAMP)
    {
        return Ok(None);
    }
    out.has_iv = true;
    out.neg_iv = neg;
    Ok(case_expr_ok(h, p, out.ce, out.text_to_date, false)?.then_some(out))
}

fn derived_label_walk<H: PgAstHost>(
    h: &H,
    p: u64,
    period_relid: u32,
    n: u64,
    specs: &mut Vec<CaseShiftSpecRs>,
) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    let _ = h.sexpr_u64(SE_CHECK_INTERRUPTS, 0, 0)?;
    let tag = h.stag(n)?;
    if tag == ST_INT_OID_XID_LIST {
        return Ok(true);
    }
    if !h.sexpr_bool(SE_NODE_COLLS_DET, n, 0)? {
        return Ok(false);
    }
    if let Some(sp) = unwrap_case_expr(h, p, n, true)? {
        for prev in specs.iter() {
            if h.sexpr_eq(prev.orig, n)? {
                return Ok(true);
            }
        }
        specs.push(sp);
        return Ok(true);
    }
    match tag {
        ST_CONST | ST_CASETEST => Ok(true),
        ST_VAR => Ok(period_relid != 0 && is_period_values_label(h, p, period_relid, n)?),
        ST_LIST => walk_list(h, p, period_relid, n, specs),
        ST_CASEEXPR => {
            let cf = h.snode(n, SN_CASEEXPR)?;
            Ok(derived_label_walk(h, p, period_relid, cf[0], specs)?
                && walk_list(h, p, period_relid, cf[1], specs)?
                && derived_label_walk(h, p, period_relid, cf[2], specs)?)
        }
        ST_CASEWHEN => {
            let wf = h.snode(n, SN_CASEWHEN)?;
            Ok(derived_label_walk(h, p, period_relid, wf[0], specs)?
                && derived_label_walk(h, p, period_relid, wf[1], specs)?)
        }
        ST_BOOLEXPR => walk_list(h, p, period_relid, h.snode(n, SN_BOOLEXPR)?[0], specs),
        ST_NULLTEST => derived_label_walk(h, p, period_relid, h.snode(n, SN_NULLTEST)?[0], specs),
        ST_BOOLTEST => derived_label_walk(h, p, period_relid, h.snode(n, SN_BOOLTEST)?[0], specs),
        ST_COALESCE => walk_list(h, p, period_relid, h.snode(n, SN_COALESCE)?[0], specs),
        ST_RELABEL => derived_label_walk(h, p, period_relid, h.snode(n, SN_RELABEL)?[0], specs),
        ST_FUNCEXPR => {
            let fe = h.snode(n, SN_FUNCEXPR)?;
            let args = fe[0];
            let fid = fe[1] as u32;
            let rtype = fe[2] as u32;
            if rtype == OID_CSTRING {
                return Ok(false);
            }
            if fid == F_JSONB_BUILD_OBJECT_ANY || fid == F_JSONB_BUILD_OBJECT_EMPTY {
                let len = h.slist_len(args)?;
                for i in 0..len {
                    let at = h.sexpr_type(h.slist_nth(args, i)?)?.0;
                    let base = h.sexpr_bool(SE_GUC_INDEP_IO, u64::from(at), 0)?;
                    if !guc_indep_jsonb_arg(base, at) {
                        return Ok(false);
                    }
                }
            } else if h.sexpr_u64(SE_FUNC_VOLATILE, u64::from(fid), 0)? as u8 != b'i' {
                return Ok(false);
            }
            walk_list(h, p, period_relid, args, specs)
        }
        ST_OPEXPR | ST_DISTINCT | ST_NULLIF => {
            let op = h.snode(n, SN_OPEXPR)?;
            let mut fid = op[2] as u32;
            if fid == 0 {
                fid = h.sexpr_u64(SE_OPCODE, op[1], 0)? as u32;
            }
            let opcoll = (op[3] & 0xFFFF_FFFF) as u32;
            let incoll = (op[3] >> 32) as u32;
            if fid == 0
                || h.sexpr_u64(SE_FUNC_VOLATILE, u64::from(fid), 0)? as u8 != b'i'
                || !h.sexpr_bool(SE_COLL_DET, u64::from(opcoll), 0)?
                || !h.sexpr_bool(SE_COLL_DET, u64::from(incoll), 0)?
            {
                return Ok(false);
            }
            walk_list(h, p, period_relid, op[0], specs)
        }
        ST_COERCE_IO => {
            let cv = h.snode(n, SN_COERCE_IO)?;
            let at = h.sexpr_type(cv[0])?.0;
            let rt = cv[1] as u32;
            let a_ok = guc_indep_io_or_uuid(h.sexpr_bool(SE_GUC_INDEP_IO, u64::from(at), 0)?, at);
            let r_ok = guc_indep_io_or_uuid(h.sexpr_bool(SE_GUC_INDEP_IO, u64::from(rt), 0)?, rt);
            if !a_ok || !r_ok {
                return Ok(false);
            }
            derived_label_walk(h, p, period_relid, cv[0], specs)
        }
        _ => Ok(false),
    }
}

fn walk_list<H: PgAstHost>(
    h: &H,
    p: u64,
    period_relid: u32,
    l: u64,
    specs: &mut Vec<CaseShiftSpecRs>,
) -> Result<bool, H::Error> {
    let n = h.slist_len(l)?;
    for i in 0..n {
        if !derived_label_walk(h, p, period_relid, h.slist_nth(l, i)?, specs)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn expr_may_raise<H: PgAstHost>(h: &H, p: u64, n: u64) -> Result<bool, H::Error> {
    let root = h.ext0(PE_PLAN_INFO, p, 0, 1)?[0];
    Ok(h.sexpr_bool(SE_CONTAIN_VOLATILE, n, 0)?
        || h.sexpr_bool(SE_CONTAIN_SUBPLANS, n, 0)?
        || h.sexpr_bool(SE_HAS_PARAM, n, 0)?
        || h.sexpr_bool(SE_EXPR_MAY_RAISE, root, n)?)
}

fn derived_case_label<H: PgAstHost>(
    h: &H,
    p: u64,
    n: u64,
) -> Result<Option<Vec<CaseShiftSpecRs>>, H::Error> {
    if n == 0 {
        return Ok(None);
    }
    let tag = h.stag(n)?;
    if tag != ST_CASEEXPR
        && tag != ST_FUNCEXPR
        && tag != ST_OPEXPR
        && tag != ST_COALESCE
        && tag != ST_RELABEL
        && tag != ST_COERCE_IO
    {
        return Ok(None);
    }
    let (ty, _, coll) = h.sexpr_type(n)?;
    if ty != OID_JSONB
        || !h.sexpr_bool(SE_COLL_DET, u64::from(coll), 0)?
        || h.sexpr_bool(SE_RETURNS_SET, n, 0)?
        || expr_may_raise(h, p, n)?
    {
        return Ok(None);
    }
    let period_relid = h.ext0(PE_PLAN_INFO, p, 0, 0)?[0] as u32;
    let mut specs = Vec::new();
    if !derived_label_walk(h, p, period_relid, n, &mut specs)? || specs.is_empty() {
        return Ok(None);
    }
    Ok(Some(specs))
}

/// Matches `sift_agg_scope_period_case_label`.
pub fn run_period_case_label<H: PgAstHost>(h: &H, p: u64, n: u64) -> Result<bool, H::Error> {
    if unwrap_case_expr(h, p, n, false)?.is_some() {
        return Ok(true);
    }
    Ok(derived_case_label(h, p, n)?.is_some())
}

/// Matches `sift_agg_scope_period_same_labels`.
pub fn run_period_same_labels<H: PgAstHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    let la = h.slist_len(a)?;
    let lb = h.slist_len(b)?;
    let n = la.min(lb);
    for i in 0..n {
        let ca = h.slist_nth(a, i)?;
        let cb = h.slist_nth(b, i)?;
        let ia = h.sconst(ca)?;
        let ib = h.sconst(cb)?;
        if ia[0] != ib[0] || ia[1] != ib[1] {
            return Ok(false);
        }
        if ia[0] == 0 && h.ext0(PE_CONST_DATUM_EQ, ca, cb, 0)?[0] == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn eval_case_shift<H: PgAstHost>(
    h: &H,
    spec: &CaseShiftSpecRs,
    vrow: u64,
    c_raw: u64,
) -> Result<u64, H::Error> {
    let (ctag, mut c) = h.strip_relabel(c_raw)?;
    if c == 0 || ctag != ST_CONST {
        return Ok(0);
    }
    if spec.text_to_date {
        c = cast_text_to_date(h, c)?;
        if c == 0 {
            return Ok(0);
        }
    }
    if !spec.has_iv {
        return Ok(c);
    }
    let iv_c = if spec.iv_var_attno > 0 && vrow != 0 && spec.iv_var_attno <= h.slist_len(vrow)? {
        h.slist_nth(vrow, spec.iv_var_attno - 1)?
    } else {
        spec.iv_const
    };
    if iv_c == 0 || h.stag(iv_c)? != ST_CONST {
        return Ok(0);
    }
    let ici = h.sconst(iv_c)?;
    if ici[1] as u32 != OID_INTERVAL {
        return Ok(0);
    }
    let ci = h.sconst(c)?;
    if ci[0] != 0 || ici[0] != 0 {
        return Ok(h.ext0(
            PE_MAKE_NULL_CONST,
            u64::from(spec.final_type),
            u64::from(spec.final_coll),
            0,
        )?[0]);
    }
    let iv_r = h.ext0(PE_READ_INTERVAL, iv_c, 0, 0)?;
    if iv_r[0] == 0 {
        return Ok(0);
    }
    let mut month = iv_r[1] as i32;
    let mut day = (iv_r[1] >> 32) as i32;
    let mut time = iv_r[2] as i64;
    if spec.neg_iv {
        let Some((m, d, t)) = negate_interval_checked(month, day, time) else {
            return Ok(0);
        };
        month = m;
        day = d;
        time = t;
    }
    let ts = if ci[1] as u32 == OID_DATE {
        let Some(t) = date_to_ts_checked(ci[2] as i32) else {
            return Ok(0);
        };
        t
    } else {
        let t = ci[2] as i64;
        if t == PG_TS_NOBEGIN || t == PG_TS_NOEND {
            return Ok(0);
        }
        t
    };
    let in_u64 = [ts as u64, time as u64];
    let in_i32 = [month, day, spec.final_type as i32];
    let res = h.ext(PE_SHIFT_TS_CONST, 0, 0, 0, &in_u64, &in_i32, &mut [])?;
    Ok(res[0])
}

fn refine_span_with_ce<H: PgAstHost>(
    h: &H,
    p: u64,
    in_span: TimeSpan,
    ce: u64,
    time_type: u32,
) -> Result<Option<Vec<(TimeSpan, u64)>>, H::Error> {
    let cf = h.snode(ce, SN_CASEEXPR)?;
    let args = cf[1];
    let defresult = cf[2];
    let casetype = (cf[3] & 0xFFFF_FFFF) as u32;
    let casecoll = (cf[3] >> 32) as u32;
    if in_span.empty {
        let nc = h.ext0(
            PE_MAKE_NULL_CONST,
            u64::from(casetype),
            u64::from(casecoll),
            0,
        )?[0];
        return Ok(Some(vec![(in_span, nc)]));
    }
    let nw = h.slist_len(args)?;
    let mut arms = Vec::with_capacity(nw as usize);
    let mut arm_results = Vec::with_capacity(nw as usize);
    for i in 0..nw {
        let cw = h.slist_nth(args, i)?;
        let wf = h.snode(cw, SN_CASEWHEN)?;
        let mut tt = time_type;
        let (rc, arm) = case_arm_span(h, p, wf[0], &mut tt)?;
        if rc == SpanNorm::Invalid {
            return Ok(None);
        }
        arms.push((rc, arm));
        arm_results.push(wf[1]);
    }
    let Some(pieces) = refine_span_by_arms(in_span, &arms, time_type) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(pieces.len());
    for (sp, idx) in pieces {
        let val = if idx >= 0 {
            arm_results[idx as usize]
        } else if defresult != 0 {
            defresult
        } else {
            h.ext0(
                PE_MAKE_NULL_CONST,
                u64::from(casetype),
                u64::from(casecoll),
                0,
            )?[0]
        };
        out.push((sp, val));
    }
    Ok(Some(out))
}

type RefinedSpanLabels = Vec<(TimeSpan, Vec<u64>)>;

pub(crate) fn refine_one_label<H: PgAstHost>(
    h: &H,
    p: u64,
    vrow: u64,
    e: u64,
    time_type: u32,
    cur: &[(TimeSpan, Vec<u64>)],
) -> Result<Option<RefinedSpanLabels>, H::Error> {
    let e_type = h.sexpr_type(e)?.0;
    if let Some(spec) = unwrap_case_expr(h, p, e, false)? {
        let mut next = Vec::new();
        for (sp, lbls) in cur {
            let Some(pieces) = refine_span_with_ce(h, p, *sp, spec.ce, time_type)? else {
                return Ok(None);
            };
            for (rsp, rconst) in pieces {
                let lbl = eval_case_shift(h, &spec, vrow, rconst)?;
                if lbl == 0 || h.stag(lbl)? != ST_CONST || h.sexpr_type(lbl)?.0 != e_type {
                    return Ok(None);
                }
                let mut nl = lbls.clone();
                nl.push(lbl);
                next.push((rsp, nl));
            }
        }
        return Ok(Some(next));
    }
    let Some(specs) = derived_case_label(h, p, e)? else {
        return Ok(None);
    };
    let mut next = Vec::new();
    let origs: Vec<u64> = specs.iter().map(|s| s.orig).collect();
    for (sp, lbls) in cur {
        let mut sub: Vec<(TimeSpan, Vec<u64>)> = vec![(*sp, Vec::new())];
        for spec in &specs {
            let mut nsub = Vec::new();
            for (ssp, svals) in &sub {
                let Some(pieces) = refine_span_with_ce(h, p, *ssp, spec.ce, time_type)? else {
                    return Ok(None);
                };
                for (rsp, rconst) in pieces {
                    let val = eval_case_shift(h, spec, vrow, rconst)?;
                    if val == 0 || h.stag(val)? != ST_CONST {
                        return Ok(None);
                    }
                    let mut nv = svals.clone();
                    nv.push(val);
                    nsub.push((rsp, nv));
                }
            }
            sub = nsub;
        }
        for (ssp, svals) in sub {
            let mut packed = Vec::with_capacity(origs.len() * 2);
            packed.extend_from_slice(&origs);
            packed.extend_from_slice(&svals);
            let res = h.ext(
                PE_DERIVED_SUBST_EVAL,
                p,
                e,
                origs.len() as i32,
                &packed,
                &[vrow as u32 as i32, (vrow >> 32) as u32 as i32],
                &mut [],
            )?;
            let lbl = res[0];
            if lbl == 0 || h.stag(lbl)? != ST_CONST || h.sexpr_type(lbl)?.0 != e_type {
                return Ok(None);
            }
            let mut nl = lbls.clone();
            nl.push(lbl);
            next.push((ssp, nl));
        }
    }
    Ok(Some(next))
}
