//! Safe Rust batch-qual pipeline orchestration, binary-search machine-compile prefix split,
//! optional-parameter indexqual promotion, and source qual splitting (`src/agg/qual/pg_hooks.c`).

use crate::pg::{
    OR_EXPR, TAG_BOOLEXPR, TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
use sift_host::SiftError;

const PARAM_EXTERN: u8 = 0;

/// Host abstraction over PG clauses and `SiftAggBq` execution primitives.
pub trait QualPipeHost {
    fn list_len(&self, l: u64) -> Result<usize, SiftError>;
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError>;

    #[inline]
    fn list_items(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for item in self.list_items(l)? {
            out.push(item);
        }
        Ok(out)
    }

    #[inline]
    fn list_pair(&self, l: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if self.list_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
    }
    fn node_tag(&self, n: u64) -> Result<u64, SiftError>;
    fn peel(&self, n: u64) -> Result<u64, SiftError>;
    fn expr_type(&self, e: u64) -> Result<u32, SiftError>;
    fn base_type(&self, t: u32) -> Result<u32, SiftError>;
    fn elem_type(&self, t: u32) -> Result<u32, SiftError>;
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError>;
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError>;
    fn param_kind(&self, p: u64) -> Result<u8, SiftError>;
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError>;
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64, u32), SiftError>;
    fn var_info(&self, v: u64) -> Result<(u16, i16, u32), SiftError>;
    fn commutator(&self, opno: u32) -> Result<u32, SiftError>;
    fn text_bytes_eq(&self, coll: u32) -> Result<bool, SiftError>;
    fn agg_class(&self, t: u32) -> Result<i32, SiftError>;
    // Domain-specific callbacks:
    fn bq_has_exec(&self, clause: u64) -> Result<bool, SiftError>;
    fn bq_add_text(&self, clause: u64, clause_idx: i32) -> Result<bool, SiftError>;
    fn bq_is_step(&self, clause: u64) -> Result<bool, SiftError>;
    fn bq_add_step(&self, clause: u64) -> Result<(), SiftError>;
    fn bq_machine_eligible(&self, clause: u64) -> Result<bool, SiftError>;
    fn bq_machine_runs_one(&self, clause: u64) -> Result<bool, SiftError>;
    fn bq_machine_open_slice(&self, clauses: &[u64]) -> Result<bool, SiftError>;
    fn bq_machine_probe_slice(&self, clauses: &[u64]) -> Result<bool, SiftError>;
    fn bq_finish_open(&self, pg: &[u64], needs_exec: &[u64]) -> Result<(), SiftError>;
    fn eval_const_nulltest(&self, nt: u64) -> Result<Option<bool>, SiftError>;
    /// Finds `varattno` in `index`'s key attributes; returns `Some((1-based att, col_base_type, strat, amsearcharray))`.
    fn bq_index_lookup(
        &self,
        varattno: i16,
        opno: u32,
    ) -> Result<Option<(i16, u32, i32, bool)>, SiftError>;
    fn promote_op_ok(&self, strat: i32, ct: u32, cls: i32, teq: bool) -> bool;
    fn promote_saop_ok(
        &self,
        use_or: bool,
        amsearcharray: bool,
        ct: u32,
        et: u32,
        cls: i32,
        strat: i32,
        teq: bool,
    ) -> bool;
    fn build_promoted_op(
        &self,
        op: u64,
        opno: u32,
        var: u64,
        att: i16,
        rhs: u64,
    ) -> Result<u64, SiftError>;
    fn build_promoted_saop(&self, sa: u64, var: u64, att: i16, rhs: u64) -> Result<u64, SiftError>;
    fn try_spec_install_iq(&self, iq: u64) -> Result<bool, SiftError>;
    fn split_check_clause(&self, clause: u64) -> Result<i32, SiftError>;
    fn split_add_text_and_compile(&self, machine: &[u64], texts: &[u64])
    -> Result<bool, SiftError>;
}

const SIFT_AGG_BQ_RELID: u16 = 1;

/// Safe Rust orchestration of `bq_open` (including the binary-search machine-compile prefix split).
pub fn run_bq_open(host: &impl QualPipeHost, quals: u64, ordered: bool) -> Result<(), SiftError> {
    let nq = host.list_len(quals)?;
    let mut machine = Vec::new();
    let mut pg = Vec::new();
    let mut needs_exec = Vec::new();
    if ordered {
        let mut has_exec = false;
        let mut all = Vec::with_capacity(nq);
        for c in host.list_items(quals)? {
            has_exec |= host.bq_has_exec(c)?;
            all.push(c);
        }
        if has_exec {
            needs_exec = all;
        } else {
            pg = all;
        }
    } else {
        for i in 0..nq {
            let cl = host.list_nth(quals, i)?;
            if host.bq_add_text(cl, i as i32)? {
                continue;
            }
            if host.bq_is_step(cl)? {
                host.bq_add_step(cl)?;
            } else if host.bq_has_exec(cl)? {
                needs_exec.push(cl);
            } else if host.bq_machine_eligible(cl)? {
                machine.push(cl);
            } else {
                pg.push(cl);
            }
        }
    }
    if !machine.is_empty() && !host.bq_machine_open_slice(&machine)? {
        let mut valid = Vec::new();
        for &c in &machine {
            if host.bq_machine_runs_one(c)? {
                valid.push(c);
            } else {
                pg.push(c);
            }
        }
        if !valid.is_empty() && !host.bq_machine_open_slice(&valid)? {
            let mut lo = 0usize;
            let mut hi = valid.len() - 1;
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if host.bq_machine_probe_slice(&valid[..mid])? {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo > 0 && !host.bq_machine_open_slice(&valid[..lo])? {
                lo = 0;
            }
            pg.extend_from_slice(&valid[lo..]);
        }
    }
    host.bq_finish_open(&pg, &needs_exec)
}

fn null_test_arg(host: &impl QualPipeHost, n: u64) -> Result<u64, SiftError> {
    if n == 0 || host.node_tag(n)? != TAG_NULLTEST {
        return Ok(0);
    }
    let (_, isrow, arg) = host.nulltest_info(n)?;
    if isrow {
        return Ok(0);
    }
    host.peel(arg)
}

fn rhs_cp(host: &impl QualPipeHost, n: u64, allow_param: bool) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_CONST {
        return Ok(true);
    }
    Ok(allow_param && tag == TAG_PARAM && host.param_kind(n)? == PARAM_EXTERN)
}

fn optional_or_other(
    host: &impl QualPipeHost,
    clause: u64,
    param_mode: bool,
) -> Result<Option<(u64, bool)>, SiftError> {
    if host.node_tag(clause)? != TAG_BOOLEXPR {
        return Ok(None);
    }
    let (bop, args) = host.bool_info(clause)?;
    if bop != OR_EXPR || host.list_len(args)? != 2 {
        return Ok(None);
    }
    let a = host.list_nth(args, 0)?;
    let b = host.list_nth(args, 1)?;
    for (cand, other) in [(a, b), (b, a)] {
        let na = null_test_arg(host, cand)?;
        if na == 0 {
            continue;
        }
        if param_mode {
            if host.node_tag(na)? == TAG_PARAM && host.param_kind(na)? == PARAM_EXTERN {
                return Ok(Some((other, false)));
            }
        } else if host.node_tag(na)? == TAG_CONST
            && let Some(g) = host.eval_const_nulltest(cand)?
        {
            return Ok(Some((other, g)));
        }
    }
    Ok(None)
}

/// Index column matching `opno` over a base-qual `Var` compared with a usable constant side.
fn bq_index_match(
    host: &impl QualPipeHost,
    var: u64,
    rhs: u64,
    opno: u32,
    allow_param: bool,
) -> Result<Option<(i16, u32, i32, bool)>, SiftError> {
    if var == 0 || host.node_tag(var)? != TAG_VAR || !rhs_cp(host, rhs, allow_param)? {
        return Ok(None);
    }
    let (varno, attno, _) = host.var_info(var)?;
    if varno != SIFT_AGG_BQ_RELID || attno <= 0 {
        return Ok(None);
    }
    host.bq_index_lookup(attno, opno)
}

fn promote_bq_to_indexqual(
    host: &impl QualPipeHost,
    other: u64,
    allow_param: bool,
) -> Result<u64, SiftError> {
    if other == 0 {
        return Ok(0);
    }
    let tag = host.node_tag(other)?;
    if tag == TAG_OPEXPR {
        let (mut opno, args, coll) = host.op_info(other)?;
        if host.list_len(args)? != 2 {
            return Ok(0);
        }
        let mut l = host.peel(host.list_nth(args, 0)?)?;
        let mut r = host.peel(host.list_nth(args, 1)?)?;
        if rhs_cp(host, l, allow_param)? && r != 0 && host.node_tag(r)? == TAG_VAR {
            opno = host.commutator(opno)?;
            if opno == 0 {
                return Ok(0);
            }
            core::mem::swap(&mut l, &mut r);
        }
        let Some((att, ct, strat, _)) = bq_index_match(host, l, r, opno, allow_param)? else {
            return Ok(0);
        };
        let cls = host.agg_class(ct)?;
        let teq = host.text_bytes_eq(coll)?;
        if !host.promote_op_ok(strat, ct, cls, teq) {
            return Ok(0);
        }
        return host.build_promoted_op(other, opno, l, att, r);
    }
    if tag == TAG_SAOP {
        let (opno, use_or, args, coll) = host.saop_info(other)?;
        if host.list_len(args)? != 2 {
            return Ok(0);
        }
        let l = host.peel(host.list_nth(args, 0)?)?;
        let r = host.peel(host.list_nth(args, 1)?)?;
        let Some((att, ct, strat, amsearcharray)) = bq_index_match(host, l, r, opno, allow_param)?
        else {
            return Ok(0);
        };
        let r_base = host.base_type(host.expr_type(r)?)?;
        let et = host.base_type(host.elem_type(r_base)?)?;
        let cls = host.agg_class(ct)?;
        let teq = host.text_bytes_eq(coll)?;
        if !host.promote_saop_ok(use_or, amsearcharray, ct, et, cls, strat, teq) {
            return Ok(0);
        }
        return host.build_promoted_saop(other, l, att, r);
    }
    Ok(0)
}

pub(crate) type OptionalPlan = (Vec<u64>, Vec<u64>, i32);

/// Safe Rust orchestration of `sift_agg_qual_plan_optional`.
pub fn run_plan_optional(
    host: &impl QualPipeHost,
    vqual: u64,
    prune_n: i32,
) -> Result<Option<OptionalPlan>, SiftError> {
    if vqual == 0 || prune_n <= 0 {
        return Ok(None);
    }
    let nq = host.list_len(vqual)?;
    let mut extra = Vec::new();
    let mut out = Vec::with_capacity(nq);
    let mut pn = 0i32;
    let mut changed = false;
    for idx in 0..nq {
        let cl = host.list_nth(vqual, idx)?;
        let iq = if (idx as i32) < prune_n {
            if let Some((other, _)) = optional_or_other(host, cl, true)? {
                promote_bq_to_indexqual(host, other, true)?
            } else {
                0
            }
        } else {
            0
        };
        if iq != 0 {
            extra.push(iq);
            changed = true;
            continue;
        }
        out.push(cl);
        if (idx as i32) < prune_n {
            pn += 1;
        }
    }
    Ok(changed.then_some((extra, out, pn)))
}

/// Safe Rust orchestration of `sift_agg_qual_specialize_optional`.
pub fn run_specialize_optional(
    host: &impl QualPipeHost,
    vqual: u64,
    prune_n: i32,
    has_index: bool,
) -> Result<Option<(Vec<u64>, i32)>, SiftError> {
    if vqual == 0 || prune_n <= 0 {
        return Ok(None);
    }
    let nq = host.list_len(vqual)?;
    let mut out = Vec::with_capacity(nq);
    let mut pn = 0i32;
    let mut changed = false;
    for idx in 0..nq {
        let cl = host.list_nth(vqual, idx)?;
        if (idx as i32) < prune_n
            && let Some((other, guard)) = optional_or_other(host, cl, false)?
        {
            changed = true;
            if guard {
                continue;
            }
            if has_index {
                let iq = promote_bq_to_indexqual(host, other, false)?;
                if iq != 0 && host.try_spec_install_iq(iq)? {
                    continue;
                }
            }
            out.push(other);
            pn += 1;
            continue;
        }
        out.push(cl);
        if (idx as i32) < prune_n {
            pn += 1;
        }
    }
    Ok(changed.then_some((out, pn)))
}

/// Safe Rust orchestration of `sift_agg_split_quals`.
pub fn run_split_quals(host: &impl QualPipeHost, quals: u64) -> Result<bool, SiftError> {
    let mut machine = Vec::new();
    let mut texts = Vec::new();
    for cl in host.list_items(quals)? {
        match host.split_check_clause(cl)? {
            1 => machine.push(cl),
            2 => texts.push(cl),
            _ => return Ok(false),
        }
    }
    host.split_add_text_and_compile(&machine, &texts)
}
