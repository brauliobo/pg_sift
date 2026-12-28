//! Safe JSONB cast-raising evaluation order proof engine moved out of
//! `src/agg/jsonb_order.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use std::collections::BTreeSet;

use crate::ast::EK_BOOL_AND;
use crate::ast::EK_BOOL_NOT;
use crate::ast::EK_BOOL_OR;
use crate::ast::EK_CASE;
use crate::ast::EK_COALESCE;
use crate::ast::EK_JSONEXPR;
use crate::ast::EK_MINMAX;
use crate::ast::EK_OP;
use crate::ast::EK_ROWCMP;
use crate::ast::EK_VAR;
use crate::ast::F_JSONB_EXISTS;
use crate::ast::PgAstHost;
use crate::ast::PgPtr;
use crate::pipe::mode_keeps_fact;
use crate::pipe::mode_preserves_dim;

pub(crate) const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
pub(crate) const SIFT_AGG_ELEM_VATT: i32 = 8192;
pub(crate) const SIFT_AGG_XELEM_COLS: i32 = sift_abi::agg::MAX_ELEMENT_COLUMNS as i32;
pub(crate) const SIFT_AGG_PGX_INTS: usize = 5;

#[derive(Copy, Clone, Debug, Default)]
pub struct JsonOrderPlanMeta {
    pub nkeys: usize,
    pub naggs: usize,
    pub nderive: usize,
    pub nfilters: usize,
    pub ntop_sort: usize,
    pub rows_mode: bool,
    pub has_text: bool,
    pub has_ext: bool,
    pub has_xseed: bool,
    pub xseed_unnest: bool,
    pub xseed_row_tests: bool,
    pub xseed_has_resid: bool,
    pub xseed_ndims: usize,
    pub ext_nrcol: usize,
    pub ext_ndims: usize,
    pub ext_unnest: bool,
    pub ext_row_tests: bool,
    pub raise_after_quals: bool,
    pub raise_after_filter: bool,
    pub raise_in_groups: bool,
    pub tests_raise_in_groups: bool,
    pub unnest_raise_rows: bool,
    pub vqual_list: PgPtr,
    pub filter_list: PgPtr,
    pub pgexpr_list: PgPtr,
    pub base_rinfos: PgPtr,
    pub ext_kexpr: PgPtr,
    pub ext_resid: PgPtr,
    pub ext_jexpr: PgPtr,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct AggSpecReads {
    pub fclause: i32,
    pub arg_read: i32,
    pub arg_typid: u32,
    pub arg_derive: i32,
    pub arg2_read: i32,
    pub arg2_typid: u32,
    pub arg2_derive: i32,
    pub xcol_reads: [i32; 8],
    pub xcol_typids: [u32; 8],
    pub xcol_derives: [i32; 8],
    pub nxcols: usize,
}

/// Abstract host for `sift_agg_json_cast_order_ok` on top of `PgAstHost`.
pub trait JsonOrderHost: PgAstHost {
    fn plan_meta(&mut self, p: PgPtr) -> Result<JsonOrderPlanMeta, Self::Err>;
    fn key_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, u32), Self::Err>;
    fn agg_read_info(&mut self, p: PgPtr, a: usize) -> Result<AggSpecReads, Self::Err>;
    fn derive_src_read(&mut self, p: PgPtr, d: usize) -> Result<(i32, u32), Self::Err>;
    fn derive_reads(&mut self, p: PgPtr, derive_1based: i32) -> Result<Vec<i32>, Self::Err>;
    fn rcol_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, bool, bool), Self::Err>;
    fn ext_on_list(&mut self, p: PgPtr, d: usize) -> Result<PgPtr, Self::Err>;
    fn xseed_dim_mode(&mut self, p: PgPtr, d: usize) -> Result<i32, Self::Err>;
    fn vatt_read(&mut self, p: PgPtr, attno: i32) -> Result<i32, Self::Err>;
    fn vatt_presence_leaf(&mut self, attno: i32) -> Result<i32, Self::Err>;
    fn elem_col_read(&mut self, p: PgPtr, typid: u32, slot: i32) -> Result<i32, Self::Err>;
    fn member_conv_id(&mut self, p: PgPtr, read: i32) -> Result<i32, Self::Err>;
    fn const_is_true_bool(&mut self, n: PgPtr) -> Result<bool, Self::Err>;

    fn expr_short_circuits(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn expr_raising_vars(&mut self, p: PgPtr, n: PgPtr) -> Result<Vec<PgPtr>, Self::Err>;
    fn expr_var_attnos_all(&mut self, n: PgPtr) -> Result<Vec<(i32, u32)>, Self::Err>;
    fn case_info(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr, PgPtr), Self::Err>;
    fn casewhen_info(&mut self, w: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn coalesce_first(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn rowcompare_firsts(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn jsonexpr_formatted(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn expr_direct_children(
        &mut self,
        n: PgPtr,
    ) -> Result<sift_host::StackVec<PgPtr, 16>, Self::Err>;

    fn contain_leaked_vars(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn contain_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn clause_cost(&mut self, p: PgPtr, ri: PgPtr) -> Result<f64, Self::Err>;
    fn ri_info(
        &mut self,
        p: PgPtr,
        ri: PgPtr,
    ) -> Result<(bool, PgPtr, PgPtr, bool, bool), Self::Err>;
    fn plan_json_vars(&mut self, p: PgPtr, clause: PgPtr) -> Result<PgPtr, Self::Err>;
    fn rows_extra_safe(&mut self, p: PgPtr, has_casts: bool) -> Result<bool, Self::Err>;
}

struct ReadAcc {
    leaves: BTreeSet<i32>,
    inputs: bool,
    rcols: bool,
    ints: PgPtr,
    guarded: bool,
}

impl ReadAcc {
    fn plain() -> Self {
        Self {
            leaves: BTreeSet::new(),
            inputs: false,
            rcols: false,
            ints: 0,
            guarded: false,
        }
    }
}

fn note_var<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    attno: i32,
    vartype: u32,
    r: &mut ReadAcc,
) -> Result<(), H::Err> {
    if r.rcols {
        if attno >= 1 && (attno as usize) <= ext_nrcol {
            let (rd, _, _) = h.rcol_read_info(p, (attno - 1) as usize)?;
            if rd >= 0 {
                r.leaves.insert(rd);
            }
        }
    } else if r.inputs {
        r.leaves.insert(attno);
    } else {
        let rd = h.vatt_read(p, attno)?;
        if rd >= 0 {
            r.leaves.insert(rd);
        } else if (SIFT_AGG_ELEM_VATT..SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS).contains(&attno) {
            let erd = h.elem_col_read(p, vartype, attno - SIFT_AGG_ELEM_VATT)?;
            if erd >= 0 {
                r.leaves.insert(erd);
            }
        }
    }
    Ok(())
}

fn expr_leaves_acc<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    n: PgPtr,
    r: &mut ReadAcc,
) -> Result<(), H::Err> {
    if n == 0 {
        return Ok(());
    }
    for (attno, vartype) in h.expr_var_attnos_all(n)? {
        note_var(h, p, ext_nrcol, attno, vartype, r)?;
    }
    Ok(())
}

fn input_leaf<H: JsonOrderHost>(h: &mut H, p: PgPtr, ints: PgPtr, idx: i32) -> Result<i32, H::Err> {
    let i = 1 + ((idx - 1) as usize) * SIFT_AGG_PGX_INTS;
    let attno = h.list_nth_int(ints, i)?;
    let rd = h.vatt_read(p, attno)?;
    if rd >= 0 {
        return Ok(rd);
    }
    let typid = h.list_nth_int(ints, i + 1)? as u32;
    let src = h.list_nth_int(ints, i + 3)?;
    let slot = h.list_nth_int(ints, i + 4)?;
    if src == 2 {
        return h.elem_col_read(p, typid, slot);
    }
    Ok(-1)
}

fn presence_leaf<H: JsonOrderHost>(h: &mut H, r: &ReadAcc, mut n: PgPtr) -> Result<i32, H::Err> {
    if n == 0 {
        return Ok(-1);
    }
    if h.expr_kind(n)? == EK_OP {
        let oi = h.op_or_func_info(n)?;
        if oi.nargs == 2 {
            let a1 = h.list_nth(oi.args, 1)?;
            if h.const_is_true_bool(a1)? {
                n = h.list_nth(oi.args, 0)?;
            }
        }
    }
    if n == 0 || h.expr_kind(n)? != EK_VAR {
        return Ok(-1);
    }
    let vi = h.var_info(n)?;
    let attno = if r.inputs {
        h.list_nth_int(r.ints, 1 + ((vi.varattno - 1) as usize) * SIFT_AGG_PGX_INTS)?
    } else {
        i32::from(vi.varattno)
    };
    h.vatt_presence_leaf(attno)
}

fn guarded_reads<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    n: PgPtr,
    r: &mut ReadAcc,
    leaf: i32,
) -> Result<(), H::Err> {
    if leaf < 0 {
        return Ok(());
    }
    let mut g = ReadAcc {
        leaves: BTreeSet::new(),
        inputs: r.inputs,
        rcols: r.rcols,
        ints: r.ints,
        guarded: false,
    };
    always_reads(h, p, ext_nrcol, n, &mut g)?;
    for m in g.leaves {
        let mapped = if r.inputs {
            input_leaf(h, p, r.ints, m)?
        } else {
            m
        };
        if mapped == leaf {
            r.leaves.insert(m);
            r.guarded = true;
        }
    }
    Ok(())
}

fn always_conjuncts<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    quals: PgPtr,
    r: &mut ReadAcc,
) -> Result<(), H::Err> {
    let n = h.list_len(quals)?;
    if n == 0 {
        return Ok(());
    }
    let q0 = h.list_nth(quals, 0)?;
    always_reads(h, p, ext_nrcol, q0, r)?;
    if n > 1 {
        let q1 = h.list_nth(quals, 1)?;
        let pl = presence_leaf(h, r, q0)?;
        guarded_reads(h, p, ext_nrcol, q1, r, pl)?;
    }
    Ok(())
}

fn always_reads<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    n: PgPtr,
    r: &mut ReadAcc,
) -> Result<(), H::Err> {
    if n == 0 {
        return Ok(());
    }
    match h.expr_kind(n)? {
        EK_MINMAX => Ok(()),
        EK_COALESCE => {
            let first = h.coalesce_first(n)?;
            always_reads(h, p, ext_nrcol, first, r)
        }
        EK_ROWCMP => {
            let (l, rr) = h.rowcompare_firsts(n)?;
            always_reads(h, p, ext_nrcol, l, r)?;
            always_reads(h, p, ext_nrcol, rr, r)
        }
        EK_JSONEXPR => {
            let fe = h.jsonexpr_formatted(n)?;
            always_reads(h, p, ext_nrcol, fe, r)
        }
        EK_CASE => {
            let (arg, whens, defres) = h.case_info(n)?;
            if arg != 0 {
                always_reads(h, p, ext_nrcol, arg, r)?;
            } else {
                let nw = h.list_len(whens)?;
                if nw > 0 {
                    let w0 = h.list_nth(whens, 0)?;
                    let (wexpr, wres) = h.casewhen_info(w0)?;
                    always_reads(h, p, ext_nrcol, wexpr, r)?;
                    let pl = presence_leaf(h, r, wexpr)?;
                    guarded_reads(h, p, ext_nrcol, wres, r, pl)?;
                    if nw == 1 && defres != 0 && h.expr_kind(wexpr)? == EK_BOOL_NOT {
                        let na = h.not_arg(wexpr)?;
                        let npl = presence_leaf(h, r, na)?;
                        guarded_reads(h, p, ext_nrcol, defres, r, npl)?;
                    }
                }
            }
            Ok(())
        }
        EK_VAR => {
            let vi = h.var_info(n)?;
            note_var(h, p, ext_nrcol, i32::from(vi.varattno), vi.vartype, r)
        }
        EK_BOOL_AND => {
            let args = h.bool_args(n)?;
            always_conjuncts(h, p, ext_nrcol, args, r)
        }
        EK_BOOL_OR | EK_BOOL_NOT => {
            let args = h.bool_args(n)?;
            if h.list_len(args)? > 0 {
                let a0 = h.list_nth(args, 0)?;
                always_reads(h, p, ext_nrcol, a0, r)?;
            }
            Ok(())
        }
        _ => {
            for ch in h.expr_direct_children(n)? {
                always_reads(h, p, ext_nrcol, ch, r)?;
            }
            Ok(())
        }
    }
}

fn filter_is_presence<H: JsonOrderHost>(
    h: &mut H,
    m: &JsonOrderPlanMeta,
    fclause: i32,
    own: &BTreeSet<i32>,
) -> Result<bool, H::Err> {
    if own.len() != 1 || fclause <= 0 {
        return Ok(false);
    }
    let quals = h.list_nth(m.filter_list, (fclause - 1) as usize)?;
    if h.list_len(quals)? != 1 {
        return Ok(false);
    }
    let op = h.list_nth(quals, 0)?;
    if h.expr_kind(op)? != EK_OP {
        return Ok(false);
    }
    let leaf = presence_leaf(h, &ReadAcc::plain(), op)?;
    Ok(leaf >= 0 && own.contains(&leaf))
}

fn filter_quiet<H: JsonOrderHost>(
    h: &mut H,
    m: &JsonOrderPlanMeta,
    fclause: i32,
) -> Result<bool, H::Err> {
    let f = h.list_nth(m.filter_list, (fclause - 1) as usize)?;
    if h.contain_leaked_vars(f)? {
        return Ok(false);
    }
    if m.has_ext && m.ext_jexpr != 0 && h.contain_leaked_vars(m.ext_jexpr)? {
        return Ok(false);
    }
    for i in 0..h.list_len(m.pgexpr_list)? {
        let item = h.list_nth(m.pgexpr_list, i)?;
        let expr = h.list_nth(item, 0)?;
        if h.expr_kind(expr)? == EK_OP {
            let oi = h.op_or_func_info(expr)?;
            if oi.funcid == F_JSONB_EXISTS && oi.nargs == 2 {
                let a0 = h.list_nth(oi.args, 0)?;
                let a1 = h.list_nth(oi.args, 1)?;
                if h.expr_kind(a0)? == EK_VAR && h.expr_kind(a1)? == crate::ast::EK_CONST {
                    continue;
                }
            }
        }
        if h.contain_leaked_vars(expr)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn filter_arg_raise_ok(m: &JsonOrderPlanMeta) -> bool {
    if !m.raise_after_filter {
        return false;
    }
    if !m.has_xseed {
        return true;
    }
    if !m.xseed_unnest {
        m.raise_in_groups
    } else if m.xseed_row_tests {
        m.tests_raise_in_groups
    } else {
        m.unnest_raise_rows
    }
}

fn filter_arm_always<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    ext_nrcol: usize,
    q: PgPtr,
    guarded: &mut bool,
) -> Result<bool, H::Err> {
    if h.expr_kind(q)? == EK_BOOL_OR {
        let args = h.bool_args(q)?;
        let n = h.list_len(args)?;
        for i in 0..n {
            let arm = h.list_nth(args, i)?;
            if !filter_arm_always(h, p, ext_nrcol, arm, guarded)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let (mut all, mut alw) = (ReadAcc::plain(), ReadAcc::plain());
    expr_leaves_acc(h, p, ext_nrcol, q, &mut all)?;
    if all.leaves.is_empty() {
        return Ok(true);
    }
    always_reads(h, p, ext_nrcol, q, &mut alw)?;
    *guarded |= alw.guarded;
    Ok(all.leaves.is_subset(&alw.leaves))
}

fn filter_leaves<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    m: &JsonOrderPlanMeta,
    filtered: &mut bool,
    guarded: &mut bool,
) -> Result<BTreeSet<i32>, H::Err> {
    let mut leaves = BTreeSet::new();
    let conj_ok = filter_arg_raise_ok(m) && m.raise_in_groups;
    for i in 0..h.list_len(m.filter_list)? {
        let quals = h.list_nth(m.filter_list, i)?;
        let mut alw = ReadAcc::plain();
        always_conjuncts(h, p, m.ext_nrcol, quals, &mut alw)?;
        let mut all = ReadAcc::plain();
        expr_leaves_acc(h, p, m.ext_nrcol, quals, &mut all)?;
        if !all.leaves.is_subset(&alw.leaves) {
            let mut arms_ok = conj_ok && filter_quiet(h, m, (i + 1) as i32)?;
            if arms_ok {
                for j in 0..h.list_len(quals)? {
                    let q = h.list_nth(quals, j)?;
                    if !filter_arm_always(h, p, m.ext_nrcol, q, guarded)? {
                        arms_ok = false;
                        break;
                    }
                }
            }
            if !arms_ok {
                *filtered = true;
            }
        }
        *guarded |= alw.guarded;
        leaves.extend(all.leaves);
    }
    Ok(leaves)
}

fn jexpr_lazy_ok<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    m: &JsonOrderPlanMeta,
    skipped: &BTreeSet<i32>,
) -> Result<bool, H::Err> {
    let ok_fmt = if m.ext_unnest {
        m.ext_row_tests && m.tests_raise_in_groups
    } else {
        m.raise_in_groups
    };
    if !ok_fmt
        || m.rows_mode
        || h.contain_leaked_vars(m.ext_jexpr)?
        || h.contain_subplans(m.ext_jexpr)?
    {
        return Ok(false);
    }
    let mut lazy = BTreeSet::new();
    for i in 0..m.ext_nrcol {
        let (rd, _, is_arrlen) = h.rcol_read_info(p, i)?;
        if is_arrlen && rd >= 0 {
            lazy.insert(rd);
        }
    }
    Ok(skipped.is_subset(&lazy))
}

fn join_exprs_computed<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    m: &JsonOrderPlanMeta,
    exprs: PgPtr,
    allow_lazy: bool,
) -> Result<bool, H::Err> {
    for i in 0..h.list_len(exprs)? {
        let e = h.list_nth(exprs, i)?;
        if !h.expr_short_circuits(e)? {
            continue;
        }
        let mut all = ReadAcc {
            rcols: true,
            ..ReadAcc::plain()
        };
        let mut alw = ReadAcc {
            rcols: true,
            ..ReadAcc::plain()
        };
        expr_leaves_acc(h, p, m.ext_nrcol, e, &mut all)?;
        always_reads(h, p, m.ext_nrcol, e, &mut alw)?;
        if !all.leaves.is_subset(&alw.leaves) {
            let skipped: BTreeSet<i32> = all.leaves.difference(&alw.leaves).copied().collect();
            if !(allow_lazy && jexpr_lazy_ok(h, p, m, &skipped)?) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn conversions<H: JsonOrderHost>(
    h: &mut H,
    p: PgPtr,
    reads: &BTreeSet<i32>,
) -> Result<BTreeSet<i32>, H::Err> {
    let mut out = BTreeSet::new();
    for &r in reads {
        if r < SIFT_AGG_JVIRT_SPAN {
            out.insert(r);
        } else {
            out.insert(h.member_conv_id(p, r)?);
        }
    }
    Ok(out)
}

/// Implements `sift_agg_json_cast_order_ok` (`src/agg/jsonb_order.c`).
pub fn json_cast_order_ok<H: JsonOrderHost>(h: &mut H, p: PgPtr) -> Result<bool, H::Err> {
    let m = h.plan_meta(p)?;
    let mut filtered = false;
    let mut computed = false;
    let mut guarded = false;

    let mut other = filter_leaves(h, p, &m, &mut filtered, &mut guarded)?;
    let mut made: Vec<(i32, u32)> = Vec::new();
    for i in 0..m.nkeys {
        let (rd, _) = h.key_read_info(p, i)?;
        if rd >= 0 {
            other.insert(rd);
        }
    }
    if m.has_ext {
        let skip_unnest = m.ext_unnest && !m.ext_row_tests && m.unnest_raise_rows;
        for i in 0..m.ext_nrcol {
            let (rd, in_join, _) = h.rcol_read_info(p, i)?;
            if !skip_unnest && (m.raise_in_groups || in_join) && rd >= 0 {
                other.insert(rd);
            }
        }
        computed |= join_exprs_computed(h, p, &m, m.ext_kexpr, false)?
            || join_exprs_computed(h, p, &m, m.ext_resid, false)?
            || join_exprs_computed(h, p, &m, m.ext_jexpr, true)?;
        for d in 0..m.ext_ndims {
            let on_l = h.ext_on_list(p, d)?;
            computed |= join_exprs_computed(h, p, &m, on_l, false)?;
        }
    }
    for a in 0..m.naggs {
        let ai = h.agg_read_info(p, a)?;
        let mut own = BTreeSet::new();
        let mut derived = BTreeSet::new();
        let mut add_col = |rd: i32, drv: i32, h: &mut H| -> Result<(), H::Err> {
            if drv <= 0 {
                if rd >= 0 {
                    own.insert(rd);
                }
            } else {
                for r in h.derive_reads(p, drv)? {
                    if r >= 0 {
                        derived.insert(r);
                    }
                }
            }
            Ok(())
        };
        add_col(ai.arg_read, ai.arg_derive, h)?;
        add_col(ai.arg2_read, ai.arg2_derive, h)?;
        for c in 0..ai.nxcols {
            add_col(ai.xcol_reads[c], ai.xcol_derives[c], h)?;
        }
        if (!own.is_empty() || !derived.is_empty()) && ai.fclause != 0 {
            let fq = h.list_nth(m.filter_list, (ai.fclause - 1) as usize)?;
            let mut falw = ReadAcc::plain();
            always_conjuncts(h, p, m.ext_nrcol, fq, &mut falw)?;
            if !(own.is_subset(&falw.leaves) && derived.is_subset(&falw.leaves))
                && (!derived.is_empty()
                    || !(filter_is_presence(h, &m, ai.fclause, &own)?
                        || (filter_arg_raise_ok(&m) && filter_quiet(h, &m, ai.fclause)?)))
            {
                filtered = true;
            }
        }
        if ai.arg_read >= 0 && (ai.fclause == 0 || filter_is_presence(h, &m, ai.fclause, &own)?) {
            made.push((ai.arg_read, ai.arg_typid));
        }
        other.extend(own);
        other.extend(derived);
    }
    for d in 0..m.nderive {
        let (rd, _) = h.derive_src_read(p, d)?;
        if rd >= 0 {
            other.insert(rd);
        }
    }
    let npg = h.list_len(m.pgexpr_list)?;
    for pass in 0..2 {
        for idx in 0..npg {
            let item = h.list_nth(m.pgexpr_list, idx)?;
            let expr = h.list_nth(item, 0)?;
            let ints = h.list_nth(item, 1)?;
            let mut alw = ReadAcc {
                inputs: true,
                ints,
                ..ReadAcc::plain()
            };
            always_reads(h, p, m.ext_nrcol, expr, &mut alw)?;
            guarded |= alw.guarded;
            let ilen = h.list_len(ints)?;
            let mut i = 1usize;
            while i < ilen {
                let in_idx = 1 + ((i - 1) / SIFT_AGG_PGX_INTS) as i32;
                let rd = input_leaf(h, p, ints, in_idx)?;
                let typid = h.list_nth_int(ints, i + 1)? as u32;
                let every = alw.leaves.contains(&in_idx);
                if rd >= 0 && !(pass == 0 && !every) {
                    if pass == 0 {
                        made.push((rd, typid));
                    } else if !every
                        && !made.contains(&(rd, typid))
                        && h.expr_short_circuits(expr)?
                    {
                        computed = true;
                    }
                    other.insert(rd);
                }
                i += SIFT_AGG_PGX_INTS;
            }
        }
    }

    // Collect raising WHERE clauses (`casts`)
    let mut casts: Vec<PgPtr> = Vec::new();
    let mut cast_vars: Vec<PgPtr> = Vec::new();
    let mut cast_leaves = BTreeSet::new();
    let mut same_vars = true;
    let mut all_casts_batch = m.has_xseed && m.xseed_unnest && m.raise_after_quals;
    let nbase = h.list_len(m.base_rinfos)?;
    let mut base_rinfos = Vec::with_capacity(nbase);
    for i in 0..nbase {
        let ri = h.list_nth(m.base_rinfos, i)?;
        base_rinfos.push(ri);
        let (pseudo, clause, _, is_batch, _) = h.ri_info(p, ri)?;
        if pseudo {
            continue;
        }
        let e = h.plan_json_vars(p, clause)?;
        if e == 0 {
            continue;
        }
        let mut lr = ReadAcc::plain();
        expr_leaves_acc(h, p, m.ext_nrcol, e, &mut lr)?;
        if lr.leaves.is_empty() {
            continue;
        }
        let vars = h.expr_raising_vars(p, e)?;
        if !casts.is_empty() {
            let mut eq = true;
            for &v in &vars {
                let mut f = false;
                for &cv in &cast_vars {
                    if h.equal_nodes(v, cv)? {
                        f = true;
                        break;
                    }
                }
                if !f {
                    eq = false;
                    break;
                }
            }
            if eq {
                for &cv in &cast_vars {
                    let mut f = false;
                    for &v in &vars {
                        if h.equal_nodes(cv, v)? {
                            f = true;
                            break;
                        }
                    }
                    if !f {
                        eq = false;
                        break;
                    }
                }
            }
            same_vars &= eq;
        }
        casts.push(ri);
        cast_vars = vars;
        cast_leaves.extend(lr.leaves);
        all_casts_batch &= is_batch;
    }

    let raise = all_casts_batch;
    if !same_vars && !raise {
        return Ok(false);
    }
    if !other.is_empty() && m.has_xseed && m.xseed_unnest && !m.unnest_raise_rows {
        return Ok(false);
    }
    if guarded {
        let both: BTreeSet<i32> = other.union(&cast_leaves).copied().collect();
        if conversions(h, p, &both)?.len() > 1 {
            return Ok(false);
        }
    }
    let mut join_drops = m.has_xseed && m.xseed_has_resid;
    if m.has_xseed {
        for d in 0..m.xseed_ndims {
            let md = h.xseed_dim_mode(p, d)?;
            if !mode_keeps_fact(md) {
                join_drops = true;
            }
        }
    }
    if join_drops && (!casts.is_empty() || !other.is_empty()) {
        let rig = if !m.xseed_unnest {
            m.raise_in_groups
        } else if other.is_empty() && !casts.is_empty() && (raise || m.unnest_raise_rows) {
            true
        } else {
            let mut held = casts.is_empty()
                && !m.xseed_has_resid
                && if m.xseed_row_tests {
                    m.tests_raise_in_groups
                } else {
                    m.unnest_raise_rows
                };
            if !m.xseed_row_tests {
                for d in 0..m.xseed_ndims {
                    let md = h.xseed_dim_mode(p, d)?;
                    held &= !mode_preserves_dim(md);
                }
            }
            held
        };
        if !rig {
            return Ok(false);
        }
    }
    if m.rows_mode && (!other.is_empty() || !casts.is_empty()) {
        if conversions(h, p, &other)?.len() > 1 {
            return Ok(false);
        }
        let mut seen_t = 0u32;
        let check_t = |rd: i32, t: u32, seen: &mut u32| -> bool {
            if rd < 0 || !other.contains(&rd) {
                return true;
            }
            if *seen == 0 {
                *seen = t;
            }
            *seen == t
        };
        for i in 0..m.nkeys {
            let (rd, t) = h.key_read_info(p, i)?;
            if !check_t(rd, t, &mut seen_t) {
                return Ok(false);
            }
        }
        for a in 0..m.naggs {
            let ai = h.agg_read_info(p, a)?;
            if !check_t(ai.arg_read, ai.arg_typid, &mut seen_t) {
                return Ok(false);
            }
        }
        if !h.rows_extra_safe(p, !casts.is_empty())? {
            return Ok(false);
        }
    }
    if casts.is_empty() {
        return Ok(other.is_empty()
            || (!filtered && !computed && (m.vqual_list == 0 || m.raise_after_quals)));
    }
    if filtered || computed || m.has_text {
        return Ok(false);
    }
    let nvqual = h.list_len(m.vqual_list)?;
    if nvqual != 1 {
        if !m.raise_after_quals {
            return Ok(false);
        }
        for i in 0..nvqual {
            let q = h.list_nth(m.vqual_list, i)?;
            let mut lr = ReadAcc::plain();
            expr_leaves_acc(h, p, m.ext_nrcol, q, &mut lr)?;
            if lr.leaves.is_empty() && h.contain_leaked_vars(q)? {
                return Ok(false);
            }
        }
    }
    let rows_first = m.raise_after_quals && (!m.has_xseed || !m.xseed_unnest);
    let diff: BTreeSet<i32> = other.difference(&cast_leaves).copied().collect();
    let one_err = if rows_first && conversions(h, p, &diff)?.len() <= 1 {
        true
    } else {
        let co = conversions(h, p, &other)?;
        let cc = conversions(h, p, &cast_leaves)?;
        co.is_subset(&cc)
    };
    if !one_err {
        return Ok(false);
    }
    if casts.len() > 1 {
        let want_t = h.var_info(cast_vars[0])?.vartype;
        let mut dummy_f = false;
        let mut dummy_g = false;
        let fl = filter_leaves(h, p, &m, &mut dummy_f, &mut dummy_g)?;
        if !fl.is_disjoint(&cast_leaves) {
            return Ok(false);
        }
        let reads_else =
            |rd: i32, t: u32, want: u32| rd >= 0 && cast_leaves.contains(&rd) && t != want;
        for i in 0..m.nkeys {
            let (rd, t) = h.key_read_info(p, i)?;
            if reads_else(rd, t, want_t) {
                return Ok(false);
            }
        }
        for a in 0..m.naggs {
            let ai = h.agg_read_info(p, a)?;
            if reads_else(ai.arg_read, ai.arg_typid, want_t)
                || reads_else(ai.arg2_read, ai.arg2_typid, want_t)
            {
                return Ok(false);
            }
            for c in 0..ai.nxcols {
                if reads_else(ai.xcol_reads[c], ai.xcol_typids[c], want_t) {
                    return Ok(false);
                }
            }
        }
        for d in 0..m.nderive {
            let (rd, t) = h.derive_src_read(p, d)?;
            if reads_else(rd, t, 0) {
                return Ok(false);
            }
        }
    }

    // tested_first + casts_last
    let mut first_clauses = Vec::new();
    for &ri in &base_rinfos {
        let (_, _, _, is_batch, is_utest) = h.ri_info(p, ri)?;
        if !raise || casts.contains(&ri) || !(is_batch || is_utest) {
            first_clauses.push(ri);
        }
    }
    for &cast in &casts {
        let (_, _, guarded_q, _, _) = h.ri_info(p, cast)?;
        if h.expr_short_circuits(guarded_q)? {
            return Ok(false);
        }
        let limit = h.clause_cost(p, cast)?;
        let mut written = false;
        for &ri in &first_clauses {
            written |= ri == cast;
            let (pseudo, _, _, _, _) = h.ri_info(p, ri)?;
            if !pseudo && !casts.contains(&ri) {
                let c = h.clause_cost(p, ri)?;
                if !(c < limit || (c == limit && !written)) {
                    return Ok(false);
                }
            }
        }
    }
    if raise {
        for &ri in &base_rinfos {
            let (_, _, _, _, is_utest) = h.ri_info(p, ri)?;
            if !is_utest {
                continue;
            }
            let rcost = h.clause_cost(p, ri)?;
            for &cast in &casts {
                let limit = h.clause_cost(p, cast)?;
                let mut seen = 0u64;
                for &c in &base_rinfos {
                    if seen == 0 && (c == cast || c == ri) {
                        seen = c;
                    }
                }
                if !(rcost > limit || (rcost == limit && seen == cast)) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
