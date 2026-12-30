//! Safe Rust structured-qual pushdown classification for Hybrid Scan / Aggregate
//! (`src/agg/hybrid/store_pg_ext.c`).

use crate::pg::{
    BT_EQ, BT_GT, BT_LT, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TAG_BOOLEXPR, TAG_CONST,
    TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR, TEXTOID, VARCHAROID,
};
use sift_host::SiftError;

pub(crate) const SHQ_STD: i32 = 0;
pub(crate) const SHQ_IPREFIX: i32 = 1;
pub(crate) const SHQ_IEQ: i32 = 2;
pub(crate) const SHQ_IIN: i32 = 3;
pub(crate) const SHQ_ARR_OVERLAP: i32 = 4;
pub(crate) const SHQ_ARR_CONTAINS: i32 = 5;
pub(crate) const SHQ_CARD: i32 = 6;
pub(crate) const SHQ_NE: i32 = 7;
pub(crate) const SHQ_NOTIN: i32 = 8;

use sift_abi::pg::FLOAT4OID;

const INT4ARRAYOID: u32 = 1007;
const INT8ARRAYOID: u32 = 1016;
const TEXTARRAYOID: u32 = 1009;

const TEXT_EQ_OP: u32 = 98;
const TEXT_LIKE_OP: u32 = 1209;
const TEXT_ICLIKE_OP: u32 = 1627;
const ARRAY_OVERLAP_OP: u32 = 2750;
const ARRAY_CONTAINS_OP: u32 = 2751;
const F_LOWER_TEXT: u32 = 870;
const F_CARDINALITY: u32 = 3179;

const COL_STRAT_LIKE: i32 = 7;
const COL_STRAT_STARTS_WITH: i32 = 8;

#[inline]
const fn is_text(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}

#[inline]
const fn is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

/// Host abstraction over PG `IndexOptInfo`, `Relation`, and expression nodes for `store_pg_ext.c`.
pub trait HybridQualsHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError>;
    fn peel(&self, n: u64) -> Result<u64, SiftError>;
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
    fn expr_type(&self, e: u64) -> Result<u32, SiftError>;
    fn elem_type(&self, t: u32) -> Result<u32, SiftError>;
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError>;
    fn func_info(&self, f: u64) -> Result<(u32, u64, u32), SiftError>;
    fn nulltest_info(&self, nt: u64) -> Result<(bool, u64), SiftError>;
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64, u32), SiftError>;
    fn var_attno_if_local(&self, v: u64) -> Result<Option<i16>, SiftError>;
    fn negator(&self, opno: u32) -> Result<u32, SiftError>;
    fn coll_det(&self, coll: u32) -> Result<bool, SiftError>;
    fn collate_is_c(&self, coll: u32) -> Result<bool, SiftError>;
    fn filter_type_ok(&self, typid: u32) -> bool;
    fn type_usable(&self, typid: u32) -> bool;
    // Domain-specific callbacks:
    fn bool_qual_to_op(&self, clause: u64) -> Result<u64, SiftError>;
    fn commuted_op(&self, op: u64) -> Result<u64, SiftError>;
    fn store_column(&self, attno: i16) -> Result<i32, SiftError>;
    fn op_strat_for_col(&self, opno: u32, col: i32) -> Result<i32, SiftError>;
    fn op_strat_int(&self, opno: u32) -> Result<i32, SiftError>;
    fn runtime_value(&self, node: u64) -> Result<bool, SiftError>;
    fn numeric_stored_and_fits(&self, col: i32, rhs: u64) -> Result<bool, SiftError>;
    fn float_rhs_ok(&self, rhs: u64) -> Result<bool, SiftError>;
    fn leaf_array_image(&self, col: i32) -> Result<bool, SiftError>;
    fn leaf_arrlen_head(&self, col: i32) -> Result<bool, SiftError>;
}

fn store_col_of(host: &impl HybridQualsHost, node: u64) -> Result<i32, SiftError> {
    let e = host.peel(node)?;
    if e == 0 || host.node_tag(e)? != TAG_VAR {
        return Ok(-1);
    }
    let Some(att) = host.var_attno_if_local(e)? else {
        return Ok(-1);
    };
    host.store_column(att)
}

fn folded_col_of(host: &impl HybridQualsHost, node: u64) -> Result<(i32, u64, u32), SiftError> {
    if node == 0 || host.node_tag(node)? != TAG_FUNCEXPR {
        return Ok((-1, 0, 0));
    }
    let (fid, args, fcoll) = host.func_info(node)?;
    if fid != F_LOWER_TEXT {
        return Ok((-1, 0, 0));
    }
    let arg0 = host.list_nth(args, 0)?;
    Ok((store_col_of(host, arg0)?, arg0, fcoll))
}

fn std_exact(
    host: &impl HybridQualsHost,
    col: i32,
    typid: u32,
    collid: u32,
    strat: i32,
    rhs: u64,
    any: bool,
) -> Result<bool, SiftError> {
    if !host.filter_type_ok(typid) || !host.runtime_value(rhs)? {
        return Ok(false);
    }
    if typid == NUMERICOID {
        if any || host.expr_type(rhs)? != NUMERICOID {
            return Ok(false);
        }
        return host.numeric_stored_and_fits(col, rhs);
    }
    if typid == FLOAT4OID || typid == FLOAT8OID {
        if any {
            return Ok(false);
        }
        let rtag = host.node_tag(rhs)?;
        if rtag == TAG_PARAM {
            return Ok(true);
        }
        return Ok(rtag == TAG_CONST && host.float_rhs_ok(rhs)?);
    }
    if is_text(typid) {
        return Ok(host.coll_det(collid)? && (strat == BT_EQ || host.collate_is_c(collid)?));
    }
    Ok(true)
}

fn op_pushable(
    host: &impl HybridQualsHost,
    op0: u64,
) -> Result<Option<(i32, i32, bool, u64)>, SiftError> {
    let op = host.commuted_op(op0)?;
    let (opno, args, opcoll) = host.op_info(op)?;
    if host.list_len(args)? != 2 {
        return Ok(None);
    }
    let l = host.list_nth(args, 0)?;
    let r = host.list_nth(args, 1)?;
    let (fcol, farg0, fcoll) = folded_col_of(host, l)?;
    if fcol >= 0 && is_text(host.expr_type(host.peel(farg0)?)?) {
        if !host.runtime_value(r)?
            || !host.coll_det(fcoll)?
            || !host.coll_det(opcoll)?
            || (opno != TEXT_LIKE_OP && opno != TEXT_EQ_OP)
        {
            return Ok(None);
        }
        let kind = if opno == TEXT_EQ_OP {
            SHQ_IEQ
        } else {
            SHQ_IPREFIX
        };
        return Ok(Some((kind, fcol, false, op0)));
    }
    let col = store_col_of(host, l)?;
    if col >= 0 {
        let typid = host.expr_type(host.peel(l)?)?;
        if opno == TEXT_ICLIKE_OP
            && is_text(typid)
            && host.runtime_value(r)?
            && host.coll_det(opcoll)?
        {
            return Ok(Some((SHQ_IPREFIX, col, true, op)));
        }
        let strat = host.op_strat_for_col(opno, col)?;
        let rtype = host.expr_type(r)?;
        if (strat == COL_STRAT_LIKE || strat == COL_STRAT_STARTS_WITH)
            && is_text(typid)
            && host.runtime_value(r)?
            && is_text(rtype)
            && host.coll_det(opcoll)?
        {
            return Ok(Some((SHQ_STD, col, false, op)));
        }
        if (opno == ARRAY_OVERLAP_OP || opno == ARRAY_CONTAINS_OP)
            && host.runtime_value(r)?
            && host.leaf_array_image(col)?
            && (typid == INT4ARRAYOID
                || typid == INT8ARRAYOID
                || (typid == TEXTARRAYOID && host.coll_det(opcoll)?))
            && rtype == typid
        {
            let kind = if opno == ARRAY_OVERLAP_OP {
                SHQ_ARR_OVERLAP
            } else {
                SHQ_ARR_CONTAINS
            };
            return Ok(Some((kind, col, false, op)));
        }
        if (BT_LT..=BT_GT).contains(&strat)
            && std_exact(host, col, typid, opcoll, strat, r, false)?
            && host.filter_type_ok(rtype)
        {
            return Ok(Some((SHQ_STD, col, false, op)));
        }
        let neg = host.negator(opno)?;
        if neg != 0
            && host.op_strat_for_col(neg, col)? == BT_EQ
            && host.type_usable(typid)
            && host.type_usable(rtype)
            && (typid == rtype
                || (is_int(typid) && is_int(rtype))
                || (is_text(typid) && is_text(rtype)))
            && std_exact(host, col, typid, opcoll, BT_EQ, r, false)?
        {
            return Ok(Some((SHQ_NE, col, false, op)));
        }
    }
    if l != 0 && host.node_tag(l)? == TAG_FUNCEXPR {
        let (fid, fargs, _) = host.func_info(l)?;
        if fid == F_CARDINALITY {
            let ccol = store_col_of(host, host.list_nth(fargs, 0)?)?;
            let rtype = host.expr_type(r)?;
            if ccol >= 0
                && host.leaf_arrlen_head(ccol)?
                && host.runtime_value(r)?
                && (rtype == INT4OID || rtype == INT8OID)
                && (BT_LT..=BT_GT).contains(&host.op_strat_int(opno)?)
            {
                return Ok(Some((SHQ_CARD, ccol, false, op)));
            }
        }
    }
    Ok(None)
}

/// Safe Rust implementation of `sift_hybrid_qual_pushable`.
/// Returns `Some((kind, col, fold, norm_clause))`.
pub fn run_hybrid_qual_pushable(
    host: &impl HybridQualsHost,
    clause: u64,
) -> Result<Option<(i32, i32, bool, u64)>, SiftError> {
    match host.node_tag(clause)? {
        TAG_VAR | TAG_BOOLEXPR => {
            let op = host.bool_qual_to_op(clause)?;
            if op == 0 {
                Ok(None)
            } else {
                op_pushable(host, op)
            }
        }
        TAG_OPEXPR => op_pushable(host, clause),
        TAG_NULLTEST => {
            let (isrow, arg) = host.nulltest_info(clause)?;
            let col = store_col_of(host, arg)?;
            if isrow || col < 0 || !host.filter_type_ok(host.expr_type(host.peel(arg)?)?) {
                return Ok(None);
            }
            Ok(Some((SHQ_STD, col, false, clause)))
        }
        TAG_SAOP => {
            let (opno, use_or, args, scoll) = host.saop_info(clause)?;
            let l = host.list_nth(args, 0)?;
            let r = host.list_nth(args, 1)?;
            let col = store_col_of(host, l)?;
            if col >= 0 {
                let eq_op = if use_or { opno } else { host.negator(opno)? };
                if eq_op == 0
                    || host.op_strat_for_col(eq_op, col)? != BT_EQ
                    || !std_exact(
                        host,
                        col,
                        host.expr_type(host.peel(l)?)?,
                        scoll,
                        BT_EQ,
                        r,
                        true,
                    )?
                    || !host.type_usable(host.elem_type(host.expr_type(r)?)?)
                {
                    return Ok(None);
                }
                return Ok(Some((
                    if use_or { SHQ_STD } else { SHQ_NOTIN },
                    col,
                    false,
                    clause,
                )));
            }
            if use_or {
                let (fcol, farg0, fcoll) = folded_col_of(host, l)?;
                if fcol >= 0 && is_text(host.expr_type(host.peel(farg0)?)?) {
                    let elem = host.elem_type(host.expr_type(r)?)?;
                    if opno == TEXT_EQ_OP
                        && is_text(elem)
                        && host.runtime_value(r)?
                        && host.coll_det(fcoll)?
                        && host.coll_det(scoll)?
                    {
                        return Ok(Some((SHQ_IIN, fcol, false, clause)));
                    }
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}
