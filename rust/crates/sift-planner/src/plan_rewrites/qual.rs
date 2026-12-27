//! Safe-Rust WHERE/FILTER qual compilation and error-ordering engine
//! for `src/agg/plan/qual.c`.

use super::{
    BR_CATALOG, BR_NODE_META, BR_READ_NODE, BR_WALK_COLLECT, NT_CONST, NT_NULLTEST, NT_OP,
    NT_RELABEL, NT_VAR, PlanHost, PlanHostOps,
};
use sift_abi::pg::{BOOLOID, JSONBOID, NUMERICOID};

/// Strategy and execution-stage constants verified against C headers by `rust-abi.py`.
pub const BTLESS_STRAT: i32 = 1;
pub(crate) const BTLESS_EQUAL_STRAT: i32 = 2;
pub const BTEQUAL_STRAT: i32 = 3;
pub(crate) const BTGREATER_EQUAL_STRAT: i32 = 4;
pub const BTGREATER_STRAT: i32 = 5;
pub(crate) const BTMAX_STRAT: i32 = 5;
pub const COL_STRAT_NE: i32 = 6;
pub const COL_STRAT_LIKE: i32 = 7;
pub const COL_STRAT_NOT_LIKE: i32 = 9;
pub use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
pub const SIFT_BQ_SCAN: i32 = 0;
pub const SIFT_BQ_VX: i32 = 1;
pub const SIFT_BQ_PGX: i32 = 5;

/// Module-local extension opcodes handled by `src/agg/plan/qual.c`.
pub(crate) const QL_PLAN_FLAGS: u32 = 900;
pub(crate) const QL_OPERAND_CHECK: u32 = 901;
pub(crate) const QL_KEY_COL: u32 = 902;
pub(crate) const QL_COMPARE_META: u32 = 903;
pub(crate) const QL_MAKE_CMP: u32 = 904;
pub(crate) const QL_MAKE_IN: u32 = 905;
pub(crate) const QL_DOC_PRESENT: u32 = 906;
pub(crate) const QL_NULL_TEST_BUILD: u32 = 907;
pub(crate) const QL_JSON_TEXT: u32 = 908;
pub(crate) const QL_BOOL_EQ: u32 = 909;
pub(crate) const QL_RI_META: u32 = 911;
pub(crate) const QL_INITPLAN_UNSAFE: u32 = 912;
pub(crate) const QL_COMPILE_SETUP: u32 = 913;
pub(crate) const QL_COMPILE_STEP: u32 = 914;
pub(crate) const QL_COMPILE_FINAL: u32 = 915;
pub(crate) const QL_CLAUSE_HELP: u32 = 916;
pub(crate) const QL_BATCH_TRY: u32 = 917;

/// Input descriptor for [`decide_compare_strategy`].
#[derive(Copy, Clone, Debug)]
pub struct CompareStrategyIn {
    pub is_table: bool,
    pub in_filter: bool,
    pub col_class: u64,
    pub col_typid: u32,
    pub op_typid: u32,
    pub pub_strat: i32,
    pub priv_strat: i32,
    pub text_bytes_eq: bool,
    pub numeric_exact_ok: bool,
    pub stable_op: bool,
    pub is_const_op: bool,
    pub like_exact: bool,
    pub int_pair: bool,
}

/// Pure strategy classifier matching `compare_strategy()` in `qual.c`.
pub fn decide_compare_strategy(i: CompareStrategyIn) -> i32 {
    let text = i.col_class == u64::from(SAGG_C_TEXT);
    let index = !i.is_table;
    let mut strat = i.pub_strat;
    if strat == 0 && (index || !text) && !i.stable_op {
        strat = i.priv_strat;
    }
    if text && (i.is_table || !i.text_bytes_eq) {
        return 0;
    }
    if i.col_typid == NUMERICOID && !i.numeric_exact_ok {
        return 0;
    }
    if i.in_filter && strat > BTMAX_STRAT && strat != COL_STRAT_NE {
        return 0;
    }
    match strat {
        BTLESS_STRAT | BTLESS_EQUAL_STRAT | BTGREATER_EQUAL_STRAT | BTGREATER_STRAT if !text => {
            strat
        }
        BTEQUAL_STRAT => strat,
        COL_STRAT_NE
            if i.col_class != u64::from(SAGG_C_F64)
                && (i.op_typid == i.col_typid || i.int_pair) =>
        {
            strat
        }
        COL_STRAT_LIKE | COL_STRAT_NOT_LIKE if index && text && i.is_const_op && i.like_exact => {
            strat
        }
        _ => 0,
    }
}

/// Pure execution-stage monotonic error-ordering tracker matching the main loop
/// of `sift_agg_compile_quals()` in `qual.c`.
#[derive(Copy, Clone, Debug)]
pub struct QualStageState {
    pub prev_max_stage: i32,
    pub prev_max_raising: i32,
    pub vqual_ordered: bool,
    pub vqual_prune_n: i32,
}

impl Default for QualStageState {
    fn default() -> Self {
        Self {
            prev_max_stage: -1,
            prev_max_raising: -1,
            vqual_ordered: false,
            vqual_prune_n: 0,
        }
    }
}

impl QualStageState {
    /// Updates stage bounds after one clause compiled with `[min_st, max_st]`.
    /// Returns `false` when the clause violates PostgreSQL's error-ordering guarantee.
    pub fn record(
        &mut self,
        mut min_st: i32,
        mut max_st: i32,
        ri_raises: bool,
        vqual_len: i32,
    ) -> bool {
        let violation = min_st < self.prev_max_raising
            || (ri_raises
                && (min_st < self.prev_max_stage
                    || min_st < max_st
                    || (self.prev_max_raising >= SIFT_BQ_VX && max_st > self.prev_max_raising)));
        if violation {
            if min_st >= SIFT_BQ_VX
                && max_st <= SIFT_BQ_PGX
                && self.prev_max_stage <= SIFT_BQ_PGX
                && self.prev_max_raising <= SIFT_BQ_PGX
            {
                self.vqual_ordered = true;
                let m = self.prev_max_stage.max(max_st);
                min_st = m;
                max_st = m;
            } else {
                return false;
            }
        }
        if !ri_raises && self.prev_max_raising < 0 {
            self.vqual_prune_n = vqual_len;
        }
        self.prev_max_stage = self.prev_max_stage.max(max_st);
        if ri_raises {
            self.prev_max_raising = self.prev_max_raising.max(max_st);
        }
        let _ = min_st;
        true
    }
}

fn domain_column<H: PlanHost>(host: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 || host.node_tag(n)? != NT_RELABEL {
        return Ok(n);
    }
    let rl = host.br0(BR_READ_NODE, n, 8, 0)?;
    if host.node_tag(rl[0])? != NT_VAR {
        return Ok(n);
    }
    let atype = host.br0(BR_NODE_META, rl[0], 0, 0)?[0] as u32;
    let base = host.br0(BR_CATALOG, u64::from(atype), 3, 0)?[1] as u32;
    let rtype = rl[1] as u32;
    if base == rtype || host.br0(BR_CATALOG, u64::from(base), 11, rtype as i32)?[0] != 0 {
        Ok(rl[0])
    } else {
        Ok(n)
    }
}

fn col_opfamily<H: PlanHost>(
    host: &H,
    p: u64,
    attno: i32,
    typid: u32,
    jleaf: i32,
) -> Result<u32, H::Error> {
    if jleaf > 0 {
        Ok(host.br0(BR_CATALOG, u64::from(typid), 10, 0)?[0] as u32)
    } else {
        Ok(host.ext0(QL_PLAN_FLAGS, p, attno as u64, 1)?[0] as u32)
    }
}

type KeyColInfo = (i32, u32, i32, i32);

fn lookup_key_col<H: PlanHost>(
    host: &H,
    p: u64,
    expr: u64,
    numeric_ok: bool,
) -> Result<Option<KeyColInfo>, H::Error> {
    let kc = host.ext0(QL_KEY_COL, p, expr, i32::from(numeric_ok))?;
    if kc[0] == 0 {
        return Ok(None);
    }
    Ok(Some((
        kc[1] as i32,
        (kc[1] >> 32) as u32,
        kc[2] as i32,
        (kc[2] >> 32) as i32,
    )))
}

fn qual_compare<H: PlanHost>(host: &H, p: u64, op_node: u64) -> Result<u64, H::Error> {
    let pf = host.ext0(QL_PLAN_FLAGS, p, 0, 0)?;
    let is_table = (pf[0] & 1) != 0;
    let in_filter = (pf[0] & 2) != 0;
    let op = host.op_fields(op_node)?;
    if host.len_of(op[0])? != 2 {
        return Ok(0);
    }
    let mut l = domain_column(host, host.nth_ptr(op[0], 0)?)?;
    let mut r = domain_column(host, host.nth_ptr(op[0], 1)?)?;
    let mut opno = op[1] as u32;
    let mut commuted = false;
    if host.node_tag(r)? == NT_VAR && host.ext0(QL_OPERAND_CHECK, p, l, 0)?[0] != 0 {
        opno = host.br0(BR_CATALOG, u64::from(opno), 1, 0)?[2] as u32;
        if opno == 0 {
            return Ok(0);
        }
        core::mem::swap(&mut l, &mut r);
        commuted = true;
    }
    let Some((attno, col_typid, scale, jleaf)) = lookup_key_col(host, p, l, true)? else {
        return Ok(0);
    };
    let op_chk = host.ext0(QL_OPERAND_CHECK, p, r, 1)?;
    if op_chk[0] == 0 {
        return Ok(0);
    }
    let stable_op = op_chk[1] != 0;
    let family = col_opfamily(host, p, attno, col_typid, jleaf)?;
    let cm = host.ext(
        QL_COMPARE_META,
        p,
        op_node,
        0,
        &[
            u64::from(opno),
            u64::from(family),
            u64::from(col_typid),
            scale as u32 as u64,
            l,
            r,
        ],
        &[],
        &mut [],
    )?;
    let pub_strat = cm[0] as i32;
    let priv_strat = (cm[0] >> 32) as i32;
    let incoll = cm[1] as u32;
    let like_exact = (cm[1] >> 32) != 0;
    let num_exact_filter = (cm[2] & 1) != 0;
    let num_key_fits = (cm[2] & 2) != 0;
    let is_const = host.node_tag(r)? == NT_CONST;
    let col_cls = host.br0(BR_CATALOG, u64::from(col_typid), 6, 0)?[2];
    let op_typid = host.br0(BR_NODE_META, r, 0, 0)?[0] as u32;
    let text_bytes_eq = host.br0(BR_CATALOG, u64::from(incoll), 4, 0)?[0] != 0;
    let int_pair = host.br0(BR_CATALOG, u64::from(col_typid), 11, op_typid as i32)?[1] != 0;
    let numeric_exact_ok = if in_filter {
        num_exact_filter
    } else {
        !is_table
            && (BTLESS_STRAT..=BTGREATER_STRAT).contains(&pub_strat)
            && is_const
            && num_key_fits
    };
    let strat = decide_compare_strategy(CompareStrategyIn {
        is_table,
        in_filter,
        col_class: col_cls,
        col_typid,
        op_typid,
        pub_strat,
        priv_strat,
        text_bytes_eq,
        numeric_exact_ok,
        stable_op,
        is_const_op: is_const,
        like_exact,
        int_pair,
    });
    if strat == 0 {
        return Ok(0);
    }
    if is_table && !in_filter {
        let te = host.ext(
            QL_COMPARE_META,
            r,
            u64::from(col_typid),
            scale,
            &[u64::from(strat == BTEQUAL_STRAT)],
            &[],
            &mut [],
        )?;
        if te[0] == 0 {
            return Ok(0);
        }
    }
    Ok(host.ext(
        QL_MAKE_CMP,
        op_node,
        l,
        strat,
        &[
            r,
            u64::from(opno),
            attno as u32 as u64,
            u64::from(col_typid),
            u64::from(family),
            u64::from(commuted),
        ],
        &[],
        &mut [],
    )?[0])
}

fn qual_in_list<H: PlanHost>(host: &H, p: u64, sa: u64) -> Result<u64, H::Error> {
    let pf = host.ext0(QL_PLAN_FLAGS, p, 0, 0)?;
    let is_table = (pf[0] & 1) != 0;
    let in_filter = (pf[0] & 2) != 0;
    let am_sa = (pf[0] & 4) != 0;
    let is_unnest = (pf[0] & 8) != 0;
    let si = host.ext0(QL_MAKE_IN, sa, 0, 0)?;
    let (use_or, opno, incoll, args) = (si[0] != 0, si[1] as u32, si[2] as u32, si[3]);
    if (!use_or && !in_filter) || !am_sa || host.len_of(args)? != 2 {
        return Ok(0);
    }
    let lhs = domain_column(host, host.nth_ptr(args, 0)?)?;
    let arr = host.nth_ptr(args, 1)?;
    let arr_ok = if host.node_tag(arr)? == NT_CONST {
        !host.const_head(arr)?.is_null
    } else if is_table {
        host.ext0(QL_OPERAND_CHECK, p, arr, 2)?[0] != 0
    } else if is_unnest && host.ext0(QL_OPERAND_CHECK, p, arr, 3)?[0] != 0 {
        host.ext0(QL_OPERAND_CHECK, p, arr, 2)?[0] != 0 && !in_filter
    } else {
        host.ext0(QL_OPERAND_CHECK, p, arr, 1)?[0] != 0
    };
    if !arr_ok {
        return Ok(0);
    }
    let Some((attno, col_typid, scale, jleaf)) = lookup_key_col(host, p, lhs, in_filter)? else {
        return Ok(0);
    };
    let cls = host.br0(BR_CATALOG, u64::from(col_typid), 6, 0)?[2];
    if cls == u64::from(SAGG_C_F64) {
        return Ok(0);
    }
    if col_typid == NUMERICOID {
        let cm = host.ext(
            QL_COMPARE_META,
            p,
            sa,
            0,
            &[
                u64::from(opno),
                0,
                u64::from(col_typid),
                scale as u32 as u64,
                lhs,
                arr,
            ],
            &[],
            &mut [],
        )?;
        let ok = if in_filter {
            (cm[2] & 1) != 0
        } else {
            !is_table && host.node_tag(arr)? == NT_CONST && (cm[2] & 2) != 0
        };
        if !ok {
            return Ok(0);
        }
    }
    if !in_filter {
        let atype = host.br0(BR_NODE_META, arr, 0, 0)?[0] as u32;
        let btype = host.br0(BR_CATALOG, u64::from(atype), 3, 0)?[1] as u32;
        let etype = host.br0(BR_CATALOG, u64::from(btype), 3, 0)?[2] as u32;
        let eb = host.br0(BR_CATALOG, u64::from(etype), 3, 0)?[1] as u32;
        if host.ext0(QL_MAKE_IN, u64::from(col_typid), u64::from(eb), -2)?[0] != 0 {
            return Ok(0);
        }
    }
    let eff_op = if use_or {
        opno
    } else {
        host.br0(BR_CATALOG, u64::from(opno), 1, 0)?[3] as u32
    };
    let family = col_opfamily(host, p, attno, col_typid, jleaf)?;
    if host.br0(BR_CATALOG, u64::from(eff_op), 2, family as i32)?[0] as i32 != BTEQUAL_STRAT {
        return Ok(0);
    }
    if cls == u64::from(SAGG_C_TEXT)
        && (is_table || host.br0(BR_CATALOG, u64::from(incoll), 4, 0)?[0] == 0)
    {
        return Ok(0);
    }
    Ok(host.ext0(QL_MAKE_IN, sa, lhs, attno)?[0])
}

fn qual_null_test<H: PlanHost>(host: &H, p: u64, nt: u64) -> Result<u64, H::Error> {
    let dp = host.ext0(QL_DOC_PRESENT, p, nt, 1)?;
    if dp[0] != 0 {
        return Ok(host.ext0(QL_NULL_TEST_BUILD, p, nt, -1)?[0]);
    }
    let (arg, flags) = host.nulltest_fields(nt)?;
    if (flags & 4) != 0 {
        return Ok(0);
    }
    if host.node_tag(arg)? == NT_VAR && (host.br0(BR_NODE_META, arg, 0, 0)?[0] as u32) == JSONBOID {
        let pf = host.ext0(QL_PLAN_FLAGS, p, 0, 0)?;
        let is_table = (pf[0] & 1) != 0;
        let in_filter = (pf[0] & 2) != 0;
        let exact_vals = (pf[0] & 16) != 0;
        let relid = pf[1] as u32;
        let natts = pf[2] as i16;
        let vh = host.var_head(arg)?;
        if !is_table
            || !exact_vals
            || in_filter
            || vh.varno != relid
            || vh.levelsup != 0
            || vh.attno < 1
            || vh.attno > natts
        {
            return Ok(0);
        }
        return Ok(host.ext0(QL_NULL_TEST_BUILD, nt, arg, i32::from(vh.attno))?[0]);
    }
    let kc = host.ext0(QL_KEY_COL, p, arg, 1)?;
    if kc[0] == 0 {
        return Ok(0);
    }
    Ok(host.ext0(QL_NULL_TEST_BUILD, nt, arg, kc[1] as i32)?[0])
}

fn qual_bool_column<H: PlanHost>(host: &H, p: u64, clause: u64) -> Result<u64, H::Error> {
    if (host.br0(BR_NODE_META, clause, 0, 0)?[0] as u32) != BOOLOID {
        return Ok(0);
    }
    if let Some(arg) = host.not_arg(clause)? {
        let eq = host.ext0(QL_BOOL_EQ, arg, 0, 0)?[0];
        return qual_compare(host, p, eq);
    }
    let eq_t = host.ext0(QL_BOOL_EQ, clause, 1, 0)?[0];
    let q = qual_compare(host, p, eq_t)?;
    if q != 0 || host.node_tag(clause)? == NT_VAR {
        return Ok(q);
    }
    let neg = host.br0(BR_NODE_META, clause, 16, 0)?[0];
    let eq_f = host.ext0(QL_BOOL_EQ, neg, 0, 0)?[0];
    qual_compare(host, p, eq_f)
}

/// Safe-Rust implementation of `sift_agg_index_qual`.
pub(crate) fn run_index_qual<H: PlanHost>(host: &H, p: u64, clause: u64) -> Result<u64, H::Error> {
    let pf = host.ext0(QL_PLAN_FLAGS, p, 0, 0)?;
    let is_table = (pf[0] & 1) != 0;
    let in_filter = (pf[0] & 2) != 0;
    if is_table && !in_filter {
        let vars = host.br0(BR_WALK_COLLECT, clause, 2, 0)?[0];
        let n = host.len_of(vars)?;
        let mut has_num = false;
        for i in 0..n {
            if (host.br0(BR_NODE_META, host.nth_ptr(vars, i)?, 0, 0)?[0] as u32) == NUMERICOID {
                has_num = true;
                break;
            }
        }
        host.drop_list(vars)?;
        if has_num {
            return Ok(0);
        }
    }
    let tag = host.node_tag(clause)?;
    if tag == NT_OP {
        let q = qual_compare(host, p, clause)?;
        if q != 0 {
            return Ok(q);
        }
        let jt = host.ext0(QL_JSON_TEXT, p, clause, 0)?[0];
        if jt != 0 {
            return Ok(jt);
        }
        return qual_bool_column(host, p, clause);
    }
    if host.ext0(QL_MAKE_IN, clause, 0, -1)?[0] != 0 {
        return qual_in_list(host, p, clause);
    }
    if tag == NT_NULLTEST {
        let q = qual_null_test(host, p, clause)?;
        if q != 0 {
            return Ok(q);
        }
        return qual_bool_column(host, p, clause);
    }
    qual_bool_column(host, p, clause)
}

/// Safe-Rust implementation of `sift_agg_conjuncts`.
pub(crate) fn run_conjuncts<H: PlanHost>(host: &H, clause: u64) -> Result<u64, H::Error> {
    fn collect<H: PlanHost>(host: &H, c: u64, out: &mut Vec<u64>) -> Result<(), H::Error> {
        if c == 0 {
            return Ok(());
        }
        let bx = host.br0(BR_READ_NODE, c, 7, 0)?;
        if bx[0] == 0 && bx[1] != 0 {
            let n = host.len_of(bx[1])?;
            for i in 0..n {
                collect(host, host.nth_ptr(bx[1], i)?, out)?;
            }
        } else {
            out.push(c);
        }
        Ok(())
    }
    let mut items = Vec::new();
    collect(host, clause, &mut items)?;
    let mut list = 0u64;
    for x in items {
        list = host.push_ptr(list, x)?;
    }
    Ok(list)
}

/// Safe-Rust implementation of `sift_agg_guarded_qual`.
pub(crate) fn run_guarded_qual<H: PlanHost>(
    host: &H,
    root: u64,
    rel: u64,
    ri: u64,
) -> Result<u64, H::Error> {
    let rm = host.ext0(QL_RI_META, ri, rel, 0)?;
    let (clause, sec_lvl, br_list) = (rm[0], rm[1], rm[2]);
    let ci = host.br0(BR_READ_NODE, clause, 1, 0)?;
    if ci[0] == 0
        || ci[1] != 0
        || host.len_of(ci[2])? != 1
        || ci[3] == 0
        || host.node_tag(ci[3])? != NT_CONST
        || !host.const_head(ci[3])?.is_null
    {
        return Ok(clause);
    }
    let wf = host.br0(BR_READ_NODE, host.nth_ptr(ci[2], 0)?, 2, 0)?;
    let guards = host.ands_implicit(wf[0])?;
    let ng = host.len_of(guards)?;
    let nbr = host.len_of(br_list)?;
    for i in 0..ng {
        let guard = host.nth_ptr(guards, i)?;
        let mut found = false;
        for j in 0..nbr {
            let g = host.nth_ptr(br_list, j)?;
            let gm = host.ext0(QL_RI_META, g, root, 1)?;
            let (g_pseudo, g_sec, g_clause) = (gm[0] != 0, gm[1], gm[2]);
            if !g_pseudo && g_sec == sec_lvl && host.nodes_equal(g_clause, guard)? {
                found = !host.is_volatile(guard)? && host.ext0(QL_RI_META, root, guard, 2)?[0] == 0;
                break;
            }
        }
        if !found {
            return Ok(clause);
        }
    }
    Ok(wf[1])
}

fn batch_clause<H: PlanHost>(
    host: &H,
    p: u64,
    clause: u64,
    allow_imply: bool,
    imply_idx: &mut i32,
    bq_stage: &mut i32,
) -> Result<bool, H::Error> {
    if host.is_volatile(clause)? {
        return Ok(false);
    }
    let br = host.ext0(QL_BATCH_TRY, p, clause, i32::from(allow_imply))?;
    if br[0] == 0 {
        return Ok(false);
    }
    *bq_stage = br[1] as i32;
    *imply_idx += br[2] as i32;
    Ok(true)
}

fn compile_clause<H: PlanHost>(
    host: &H,
    p: u64,
    ri: u64,
    allow_imply: bool,
    imply_idx: &mut i32,
    bq_stage: &mut i32,
) -> Result<bool, H::Error> {
    let ch = host.ext0(QL_CLAUSE_HELP, p, ri, 0)?;
    let (root, rel, is_pseudo, has_zone) = (ch[0], ch[1], (ch[2] & 1) != 0, (ch[2] & 2) != 0);
    let cl = run_guarded_qual(host, root, rel, ri)?;
    let mut q = if !is_pseudo && has_zone {
        run_index_qual(host, p, cl)?
    } else {
        0
    };
    if q == 0 && !is_pseudo {
        q = host.ext0(QL_CLAUSE_HELP, p, cl, 1)?[0];
    }
    if q != 0 {
        let conj = run_conjuncts(host, q)?;
        let _ = host.ext(QL_CLAUSE_HELP, p, q, 2, &[ri, conj], &[], &mut [])?;
        return Ok(true);
    }
    let st = host.ext0(QL_CLAUSE_HELP, p, cl, if is_pseudo { 4 } else { 3 })?;
    let (jq, hd) = (st[0], st[1] != 0);
    if jq != 0 {
        let _ = host.ext0(QL_CLAUSE_HELP, p, jq, 5)?;
        return Ok(true);
    }
    if host.ext0(QL_CLAUSE_HELP, p, ri, 6)?[0] == 0
        && batch_clause(host, p, cl, allow_imply, imply_idx, bq_stage)?
    {
        let _ = host.ext0(QL_CLAUSE_HELP, p, ri, 7)?;
        return Ok(true);
    }
    if hd {
        let _ = host.ext0(QL_CLAUSE_HELP, p, 0, 8)?;
        return Ok(true);
    }
    if is_pseudo {
        return Ok(false);
    }
    let ct = host.ext0(QL_CLAUSE_HELP, p, cl, 9)?;
    let (flags, rest) = (ct[0], ct[1]);
    let src = if flags == 0 { cl } else { rest };
    let tests = if src != 0 {
        let lt = host.ext0(QL_CLAUSE_HELP, p, src, 10)?;
        if lt[0] != 0 {
            lt[0]
        } else if lt[1] != 0 && !host.nodes_equal(lt[1], src)? {
            run_conjuncts(host, lt[1])?
        } else {
            0
        }
    } else {
        0
    };
    if tests == 0 && (flags == 0 || rest != 0) {
        return Ok(false);
    }
    if flags != 0 {
        let _ = host.ext0(QL_CLAUSE_HELP, p, flags, 11)?;
    }
    let nt = host.len_of(tests)?;
    for i in 0..nt {
        let t = host.nth_ptr(tests, i)?;
        let nq = if host.node_tag(t)? == NT_NULLTEST {
            qual_null_test(host, p, t)?
        } else {
            0
        };
        if nq != 0 {
            let _ = host.ext0(QL_CLAUSE_HELP, p, nq, 12)?;
        } else {
            let mut dummy = -1;
            if !batch_clause(host, p, t, allow_imply, imply_idx, &mut dummy)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_compile_quals`.
pub(crate) fn run_compile_quals<H: PlanHost>(host: &H, p: u64) -> Result<bool, H::Error> {
    let setup = host.ext0(QL_COMPILE_SETUP, p, 0, 0)?;
    if setup[0] == 0 {
        return Ok(false);
    }
    let ordered = setup[1];
    let n = host.len_of(ordered)?;
    let mut stage = QualStageState::default();
    let mut doc_batch = 0u64;
    for i in 0..n {
        let ri = host.nth_ptr(ordered, i)?;
        if host.ext0(QL_INITPLAN_UNSAFE, p, ri, 0)?[0] != 0 {
            return Ok(false);
        }
        let pre = host.ext0(QL_COMPILE_STEP, p, ri, 0)?;
        if pre[0] == 1 {
            continue;
        }
        let (idx_b, vq_b, bq_b, tx_tid) =
            (pre[1] as i32, (pre[1] >> 32) as i32, pre[2] as i32, pre[3]);
        let mut imply = 0i32;
        let mut bq_st = -1i32;
        let (min_st, max_st) = if pre[0] == 2 {
            (SIFT_BQ_SCAN, SIFT_BQ_SCAN)
        } else {
            let ok = pre[0] == 3
                || compile_clause(
                    host,
                    p,
                    ri,
                    stage.prev_max_raising <= SIFT_BQ_SCAN,
                    &mut imply,
                    &mut bq_st,
                )?;
            if !ok {
                let _ = host.ext0(QL_COMPILE_FINAL, p, ri, -1)?;
                return Ok(false);
            }
            let sr = host.ext(
                QL_COMPILE_STEP,
                p,
                tx_tid,
                1,
                &[],
                &[idx_b, imply, vq_b, bq_b, bq_st],
                &mut [],
            )?;
            (sr[0] as i32, sr[1] as i32)
        };
        let post = host.ext0(QL_COMPILE_STEP, p, ri, vq_b + 2)?;
        let ri_raises = (post[0] & 1) != 0;
        let vq_len = (post[0] >> 32) as i32;
        if doc_batch == 0 && post[1] != 0 {
            doc_batch = post[1];
        }
        if !stage.record(min_st, max_st, ri_raises, vq_len) {
            let _ = host.ext0(QL_COMPILE_FINAL, p, ri, -1)?;
            return Ok(false);
        }
    }
    Ok(host.ext(
        QL_COMPILE_FINAL,
        p,
        doc_batch,
        i32::from(stage.vqual_ordered),
        &[],
        &[stage.vqual_prune_n, stage.prev_max_raising],
        &mut [],
    )?[0]
        != 0)
}
