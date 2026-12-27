//! Safe Rust window-cut, first-value-distinct, and grouped top-K planner rewrites
//! (`src/agg/order/latest.c`).

use crate::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID, VARHDRSZ,
};
pub use crate::pg::{SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS};
use sift_host::SiftError;

pub(crate) const SIFT_CUT_MAX: i64 = i32::MAX as i64 >> 3;
pub(crate) const SIFT_CUT_RANK_MAX: i64 = 1000;

// PostgreSQL built-in OIDs.
const RECORDOID: u32 = 2249;
use sift_abi::pg::UUIDOID;

/// Whether an expression of `(typid, typmod, text_bytes_eq)` is tie-safe for top-K array rewrites.
#[inline]
pub(crate) const fn topk_tie_safe(typid: u32, typmod: i32, text_bytes_eq: bool) -> bool {
    match typid {
        TEXTOID | VARCHAROID => text_bytes_eq,
        NUMERICOID => typmod >= VARHDRSZ,
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        | UUIDOID => true,
        _ => false,
    }
}

pub(crate) type FvdPrecheck = (u64, u64, u64, u64, u64, u32);

/// Abstract host over PostgreSQL `Query` / `WindowClause` / `TargetEntry` / `Expr` handles.
pub trait LatestHost {
    fn q_is_select_with_jointree(&mut self, q: u64) -> Result<bool, SiftError>;
    fn q_fromlist(&mut self, q: u64) -> Result<u64, SiftError>;
    fn q_quals_implicit(&mut self, q: u64) -> Result<u64, SiftError>;
    fn list_len(&mut self, list: u64) -> Result<usize, SiftError>;
    fn list_nth(&mut self, list: u64, idx: usize) -> Result<u64, SiftError>;
    fn node_is_rtr(&mut self, node: u64) -> Result<Option<u32>, SiftError>;
    fn node_is_inner_join(&mut self, node: u64) -> Result<Option<(u64, u64)>, SiftError>;
    fn rte_subquery_non_lateral(
        &mut self,
        q: u64,
        rti: u32,
    ) -> Result<Option<(u64, u64)>, SiftError>;
    fn sub_has_window_funcs(&mut self, sub: u64) -> Result<bool, SiftError>;
    fn row_bound(&mut self, qual: u64, rti: u32) -> Result<Option<(i16, i64)>, SiftError>;
    fn sub_tlist(&mut self, sub: u64) -> Result<u64, SiftError>;
    fn te_info(&mut self, te: u64) -> Result<(u64, bool, u32), SiftError>;
    /// Returns `Some(cut_kind)` if `expr` is a WindowFunc with no filter matching row_number/rank/dense_rank.
    fn wf_cut_kind(&mut self, expr: u64) -> Result<i32, SiftError>;
    fn count_window_funcs(&mut self, tlist: u64) -> Result<i32, SiftError>;
    fn sub_single_window_clause(&mut self, sub: u64) -> Result<Option<(u64, u64, u64)>, SiftError>;
    fn beyond_window_node(&mut self, sub: u64, wc: u64) -> Result<bool, SiftError>;
    fn sub_cut_eligible(&mut self, sub: u64) -> Result<bool, SiftError>;
    fn sgc_expr(&mut self, sgc: u64, tlist: u64) -> Result<u64, SiftError>;
    fn expr_type_mod_texteq(&mut self, expr: u64) -> Result<(u32, i32, bool), SiftError>;
    fn expr_equal_image(&mut self, expr: u64) -> Result<bool, SiftError>;
    fn expr_equal(&mut self, a: u64, b: u64) -> Result<bool, SiftError>;
    /// Returns `(ok_array_elem, is_rowtype, is_rowexpr, field_count)`.
    fn expr_col_shape(&mut self, expr: u64) -> Result<(bool, bool, bool, i32), SiftError>;
    fn has_sgref(&mut self, sgref: u32, clause_list: u64) -> Result<bool, SiftError>;
    fn sgc_ref(&mut self, sgc: u64) -> Result<u32, SiftError>;
    fn build_cut_query(
        &mut self,
        sub: u64,
        wc: u64,
        rn: u64,
        cut_kind: i32,
        cut_n: i32,
        keys: &[u64],
        cols: &[u64],
        nfields: i32,
    ) -> Result<u64, SiftError>;
    fn install_cut(
        &mut self,
        q: u64,
        rte: u64,
        new_sub: u64,
        drop_bounds: bool,
        keep_quals: &[u64],
    ) -> Result<(), SiftError>;
    fn int4_const_zero(&mut self) -> Result<u64, SiftError>;
    fn fvd_precheck(&mut self, q: u64) -> Result<Option<FvdPrecheck>, SiftError>;
    fn te_is_first_value_var(&mut self, expr: u64, winref: u32) -> Result<bool, SiftError>;
    fn apply_fvd(&mut self, q: u64, wc: u64, outputs: &[u64]) -> Result<(), SiftError>;
    /// Evaluates top-K limit prechecks. Returns `Some((k, tlist, sort_clause))` if eligible.
    fn topk_precheck(&mut self, q: u64) -> Result<Option<(i32, u64, u64)>, SiftError>;
    fn expr_is_plain_var(&mut self, expr: u64) -> Result<bool, SiftError>;
    fn topk_unique_check(
        &mut self,
        q: u64,
        sort_clause: u64,
        tlist: u64,
    ) -> Result<Option<bool>, SiftError>;
    fn grouped_topk_prepare(&mut self, sub: u64, unique: bool) -> Result<u64, SiftError>;
}

struct CutPlan {
    keys: Vec<u64>,
    cols: Vec<u64>,
    nfields: i32,
}

impl CutPlan {
    fn new() -> Self {
        Self {
            keys: Vec::new(),
            cols: Vec::new(),
            nfields: 0,
        }
    }

    fn contains(
        &self,
        host: &mut impl LatestHost,
        list: &[u64],
        expr: u64,
    ) -> Result<bool, SiftError> {
        for &x in list {
            if host.expr_equal(x, expr)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn add_column(&mut self, host: &mut impl LatestHost, expr: u64) -> Result<bool, SiftError> {
        if self.contains(host, &self.keys, expr)? || self.contains(host, &self.cols, expr)? {
            return Ok(true);
        }
        let (arr_ok, is_rowtype, is_rowexpr, fc) = host.expr_col_shape(expr)?;
        let (typid, _, _) = host.expr_type_mod_texteq(expr)?;
        if !arr_ok {
            return Ok(false);
        }
        if is_rowtype && (typid != RECORDOID || !is_rowexpr || fc == 0) {
            return Ok(false);
        }
        self.cols.push(expr);
        self.nfields += fc;
        Ok(true)
    }

    fn collect_columns(
        &mut self,
        host: &mut impl LatestHost,
        part_clause: u64,
        tlist: u64,
        rn: u64,
        cut_kind: i32,
    ) -> Result<bool, SiftError> {
        let np = host.list_len(part_clause)?;
        for i in 0..np {
            let sgc = host.list_nth(part_clause, i)?;
            let key = host.sgc_expr(sgc, tlist)?;
            if !host.expr_equal_image(key)? {
                return Ok(false);
            }
            self.keys.push(key);
        }
        let nt = host.list_len(tlist)?;
        let mut junk = false;
        for i in 0..nt {
            let te = host.list_nth(tlist, i)?;
            let (expr, resjunk, _) = host.te_info(te)?;
            if resjunk {
                junk = true;
            } else if junk {
                return Ok(false);
            }
            if te == rn || (resjunk && cut_kind == SIFT_CUT_ROWS) {
                continue;
            }
            if !self.add_column(host, expr)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn dense_text_cut(
    host: &mut impl LatestHost,
    part_clause: u64,
    order_clause: u64,
    tlist: u64,
    rn: u64,
) -> Result<bool, SiftError> {
    let mut text = false;
    let np = host.list_len(part_clause)?;
    for i in 0..np {
        let sgc = host.list_nth(part_clause, i)?;
        let expr = host.sgc_expr(sgc, tlist)?;
        let (typid, typmod, teq) = host.expr_type_mod_texteq(expr)?;
        if !topk_tie_safe(typid, typmod, teq) {
            return Ok(false);
        }
        text |= typid == TEXTOID || typid == VARCHAROID;
    }
    let no = host.list_len(order_clause)?;
    for i in 0..no {
        let sgc = host.list_nth(order_clause, i)?;
        let expr = host.sgc_expr(sgc, tlist)?;
        let (typid, typmod, teq) = host.expr_type_mod_texteq(expr)?;
        if !topk_tie_safe(typid, typmod, teq) {
            return Ok(false);
        }
    }
    let nt = host.list_len(tlist)?;
    let mut payload = 0i32;
    for i in 0..nt {
        let te = host.list_nth(tlist, i)?;
        let (_, _, sgref) = host.te_info(te)?;
        if te != rn
            && !host.has_sgref(sgref, part_clause)?
            && !host.has_sgref(sgref, order_clause)?
        {
            payload += 1;
        }
    }
    Ok(text && payload <= 1)
}

fn cut_of(host: &mut impl LatestHost, q: u64, rti: u32) -> Result<bool, SiftError> {
    let Some((rte, sub)) = host.rte_subquery_non_lateral(q, rti)? else {
        return Ok(false);
    };
    if !host.sub_has_window_funcs(sub)? {
        return Ok(false);
    }
    let quals = host.q_quals_implicit(q)?;
    if quals == 0 {
        return Ok(false);
    }
    let nq = host.list_len(quals)?;
    let mut attno: i16 = 0;
    let mut n: i64 = 0;
    let mut is_bound = vec![false; nq];
    let mut any_bound = false;
    for (i, slot) in is_bound.iter_mut().enumerate() {
        let qual = host.list_nth(quals, i)?;
        if let Some((a, b)) = host.row_bound(qual, rti)?
            && b > 0
            && (attno == 0 || a == attno)
        {
            attno = a;
            *slot = true;
            any_bound = true;
            n = if n == 0 { b } else { n.min(b) };
        }
    }
    let tlist = host.sub_tlist(sub)?;
    let nt = host.list_len(tlist)?;
    if !any_bound || n > SIFT_CUT_MAX || attno < 1 || (attno as usize) > nt {
        return Ok(false);
    }
    let rn = host.list_nth(tlist, (attno - 1) as usize)?;
    let (rn_expr, _, _) = host.te_info(rn)?;
    let cut_kind = host.wf_cut_kind(rn_expr)?;
    if cut_kind == SIFT_CUT_NONE
        || (cut_kind != SIFT_CUT_ROWS && n > SIFT_CUT_RANK_MAX)
        || host.count_window_funcs(tlist)? != 1
    {
        return Ok(false);
    }
    let Some((wc, part_clause, order_clause)) = host.sub_single_window_clause(sub)? else {
        return Ok(false);
    };
    if part_clause == 0 || order_clause == 0 {
        return Ok(false);
    }
    let want_cut = host.beyond_window_node(sub, wc)?
        || (cut_kind == SIFT_CUT_DENSE
            && dense_text_cut(host, part_clause, order_clause, tlist, rn)?);
    if !want_cut || !host.sub_cut_eligible(sub)? {
        return Ok(false);
    }
    let mut plan = CutPlan::new();
    if !plan.collect_columns(host, part_clause, tlist, rn, cut_kind)? || plan.cols.is_empty() {
        return Ok(false);
    }
    let new_sub = host.build_cut_query(
        sub,
        wc,
        rn,
        cut_kind,
        n as i32,
        &plan.keys,
        &plan.cols,
        plan.nfields,
    )?;
    let mut keep_quals = Vec::new();
    if cut_kind == SIFT_CUT_ROWS {
        for (i, &b) in is_bound.iter().enumerate() {
            if !b {
                keep_quals.push(host.list_nth(quals, i)?);
            }
        }
    }
    host.install_cut(q, rte, new_sub, cut_kind == SIFT_CUT_ROWS, &keep_quals)?;
    Ok(true)
}

fn cut_in(host: &mut impl LatestHost, q: u64, node: u64) -> Result<bool, SiftError> {
    if let Some(rti) = host.node_is_rtr(node)? {
        return cut_of(host, q, rti);
    }
    if let Some((larg, rarg)) = host.node_is_inner_join(node)? {
        let left = cut_in(host, q, larg)?;
        let right = cut_in(host, q, rarg)?;
        return Ok(right || left);
    }
    Ok(false)
}

/// Entrypoint for `sift_agg_window_cut`.
pub fn run_window_cut(host: &mut impl LatestHost, q: u64) -> Result<bool, SiftError> {
    if !host.q_is_select_with_jointree(q)? {
        return Ok(false);
    }
    let fromlist = host.q_fromlist(q)?;
    let nf = host.list_len(fromlist)?;
    let mut changed = false;
    for i in 0..nf {
        let item = host.list_nth(fromlist, i)?;
        changed |= cut_in(host, q, item)?;
    }
    Ok(changed)
}

/// Entrypoint for `sift_agg_first_value_distinct`.
pub fn run_first_value_distinct(host: &mut impl LatestHost, q: u64) -> Result<bool, SiftError> {
    let Some((wc, part_clause, distinct_clause, sort_clause, tlist, winref)) =
        host.fvd_precheck(q)?
    else {
        return Ok(false);
    };
    let nt = host.list_len(tlist)?;
    let mut outputs = Vec::new();
    for i in 0..nt {
        let te = host.list_nth(tlist, i)?;
        let (expr, resjunk, sgref) = host.te_info(te)?;
        if resjunk || host.has_sgref(sgref, part_clause)? {
            continue;
        }
        if !host.te_is_first_value_var(expr, winref)? {
            return Ok(false);
        }
        outputs.push(te);
    }
    if outputs.is_empty() {
        return Ok(false);
    }
    let np = host.list_len(part_clause)?;
    for i in 0..np {
        let sgc = host.list_nth(part_clause, i)?;
        let sgref = host.sgc_ref(sgc)?;
        if !host.has_sgref(sgref, distinct_clause)? {
            return Ok(false);
        }
    }
    let ns = host.list_len(sort_clause)?;
    for i in 0..ns {
        let sgc = host.list_nth(sort_clause, i)?;
        let sgref = host.sgc_ref(sgc)?;
        if !host.has_sgref(sgref, part_clause)? {
            return Ok(false);
        }
    }
    host.apply_fvd(q, wc, &outputs)?;
    Ok(true)
}

/// Entrypoint for `sift_agg_topk_limit`. Returns `(limit_k, ordered_unique)`.
pub fn run_topk_limit(
    host: &mut impl LatestHost,
    q: u64,
) -> Result<(i32, Option<bool>), SiftError> {
    let Some((k, tlist, sort_clause)) = host.topk_precheck(q)? else {
        return Ok((0, None));
    };
    let nt = host.list_len(tlist)?;
    let mut image = true;
    for i in 0..nt {
        let te = host.list_nth(tlist, i)?;
        let (expr, resjunk, _) = host.te_info(te)?;
        if !host.expr_is_plain_var(expr)? {
            return Ok((0, None));
        }
        if !resjunk {
            let (arr_ok, is_rowtype, _, _) = host.expr_col_shape(expr)?;
            if !arr_ok || is_rowtype {
                return Ok((0, None));
            }
            let (typid, typmod, teq) = host.expr_type_mod_texteq(expr)?;
            image &= topk_tie_safe(typid, typmod, teq);
        }
    }
    let Some(ordered_unique) = host.topk_unique_check(q, sort_clause, tlist)? else {
        return Ok((0, None));
    };
    if !image && !ordered_unique {
        return Ok((0, Some(ordered_unique)));
    }
    Ok((k, Some(ordered_unique)))
}

/// Entrypoint for `sift_agg_grouped_topk`. Returns rewritten `Query` handle (`0` if unsupported).
pub fn run_grouped_topk(
    host: &mut impl LatestHost,
    sub: u64,
    k: i32,
    unique: bool,
) -> Result<u64, SiftError> {
    let wc = host.grouped_topk_prepare(sub, unique)?;
    let Some((_, part_clause, _)) = host.sub_single_window_clause(wc)? else {
        return Ok(0);
    };
    let tlist = host.sub_tlist(sub)?;
    let mut plan = CutPlan::new();
    if !plan.collect_columns(host, part_clause, tlist, 0, SIFT_CUT_ROWS)? {
        return Ok(0);
    }
    if plan.cols.is_empty() {
        let zero = host.int4_const_zero()?;
        let _ = plan.add_column(host, zero)?;
    }
    host.build_cut_query(
        sub,
        wc,
        0,
        SIFT_CUT_ROWS,
        k,
        &plan.keys,
        &plan.cols,
        plan.nfields,
    )
}
