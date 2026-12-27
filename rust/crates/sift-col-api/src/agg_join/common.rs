//! Pure-Rust logic for `src/agg/join/common.c`:
//! key-type compatibility, equivalence-class checks, clause iteration,
//! dimension readability & dense-byte budgeting, target lookup, and probe charging.

use crate::agg_join::host::AggJoinOp;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::VARCHAROID;
use std::collections::HashSet;

use crate::agg_join::host::CLS_BOOL;
use crate::agg_join::host::CLS_F64;
use crate::agg_join::host::CLS_I32;
use crate::agg_join::host::CLS_I64;
use crate::agg_join::host::CLS_TEXT;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::MAX_STAR_PAY;
use crate::agg_join::host::NTAG_DISTINCT;
use crate::agg_join::host::NTAG_NOT;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::RELOPT_KIND_BASEREL;
use crate::agg_join::host::RELOPT_KIND_JOINREL;
use crate::agg_join::host::RTE_KIND_CTE;
use crate::agg_join::host::RTE_KIND_FUNCTION;
use crate::agg_join::host::RTE_KIND_RELATION;
use crate::agg_join::host::RTE_KIND_SUBQUERY;
use crate::agg_join::host::RTE_KIND_VALUES;
use crate::agg_join::host::star_chunks;
use crate::agg_join::host::star_period;
use crate::agg_join::host::star_preserves_dim;

// Module-local ext ops for common.c
pub const CMN_EXT_EC_INFO: u32 = 100;
pub(crate) const CMN_EXT_FOR_CLAUSE_CB: u32 = 101;
pub(crate) const CMN_EXT_REL_VOL_SOURCE: u32 = 102;
pub(crate) const CMN_EXT_RESOLVE_STEP: u32 = 103;
pub(crate) const CMN_EXT_STAT_INT_SPAN: u32 = 104;
pub(crate) const CMN_EXT_STAR_DIM_BYTES: u32 = 105;
pub(crate) const CMN_EXT_STAR_BUDGET: u32 = 106;
pub(crate) const CMN_EXT_CHARGE_PROBES: u32 = 108;

#[inline]
pub const fn is_text_oid(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}

#[inline]
pub const fn is_int_oid(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
pub const fn is_float_oid(t: u32) -> bool {
    t == FLOAT4OID || t == FLOAT8OID
}

#[inline]
pub const fn date_ts_pair(a: u32, b: u32) -> bool {
    (a == DATEOID && b == TIMESTAMPOID) || (a == TIMESTAMPOID && b == DATEOID)
}

pub fn key_types_agree<H: JoinHost>(
    h: &H,
    ftype: u32,
    dtype: u32,
    inputcollid: u32,
) -> Result<bool, H::Error> {
    if is_text_oid(ftype) && is_text_oid(dtype) {
        return Ok(h.pg(AggJoinOp::TextBytesEqual as u32, inputcollid as u64, 0, 0)?[0] != 0);
    }
    if is_int_oid(ftype) {
        return Ok(is_int_oid(dtype));
    }
    if is_float_oid(ftype) {
        return Ok(is_float_oid(dtype));
    }
    if date_ts_pair(ftype, dtype) {
        return Ok(true);
    }
    if ftype != dtype {
        return Ok(false);
    }
    if matches!(
        ftype,
        DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID | NUMERICOID
    ) {
        return Ok(true);
    }
    Ok(h.pg(AggJoinOp::ImageKeyType as u32, ftype as u64, 0, 0)?[0] != 0)
}

pub fn key_type_ok<H: JoinHost>(h: &H, typid: u32) -> Result<bool, H::Error> {
    let cls = h.pg(AggJoinOp::SiftClass as u32, typid as u64, 0, 0)?[0] as u32;
    if matches!(cls, CLS_I32 | CLS_I64 | CLS_F64 | CLS_BOOL | CLS_TEXT) {
        return Ok(true);
    }
    Ok(h.pg(AggJoinOp::ImageKeyType as u32, typid as u64, 0, 0)?[0] != 0)
}

pub fn ec_equates<H: JoinHost>(h: &H, ec: u64) -> Result<bool, H::Error> {
    let info = h.ext(CMN_EXT_EC_INFO, ec, 0, 0, &[], &[], &mut [])?;
    Ok(info[0] > 1)
}

pub fn std_ec_ops<H: JoinHost>(h: &H, ec: u64) -> Result<bool, H::Error> {
    let info = h.ext(CMN_EXT_EC_INFO, ec, 1, 0, &[], &[], &mut [])?;
    let opfs = h.list_oids(info[0])?;
    if !opfs.iter().any(|&opf| opf < FIRST_NORMAL_OID) {
        return Ok(false);
    }
    for ri in h.list_ptrs(info[1])? {
        let clause = h.pg(crate::agg_join::host::AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        if h.node_tag(clause)? != NTAG_OPEXPR {
            return Ok(false);
        }
        let opno = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?[0] as u32;
        if opno >= FIRST_NORMAL_OID {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn join_for_clauses<H: JoinHost>(h: &H, root: u64, base_bms: u64) -> Result<bool, H::Error> {
    let base = h.bms_read(base_bms)?;
    let mut seen: HashSet<u64> = HashSet::new();
    for r in base.members() {
        let rel = h.pg(AggJoinOp::RootRel as u32, root, 0, r as i32)?[0];
        if rel == 0 {
            continue;
        }
        let jlist = h.pg(AggJoinOp::RelsJoininfo as u32, rel, 0, 0)?[0];
        for ri in h.list_ptrs(jlist)? {
            if seen.insert(ri) && h.ext(CMN_EXT_FOR_CLAUSE_CB, ri, 0, 0, &[], &[], &mut [])?[0] == 0
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn join_key_op<H: JoinHost>(
    h: &H,
    ri: u64,
    want_null_safe: bool,
) -> Result<(u64, bool), H::Error> {
    let clause = h.pg(crate::agg_join::host::AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    let tag = h.node_tag(clause)?;
    let (ns, op) = if want_null_safe && tag == NTAG_NOT {
        let arg = h.pg(AggJoinOp::BoolArgs as u32, clause, 0, 0)?[0];
        if h.node_tag(arg)? == NTAG_DISTINCT {
            (true, arg)
        } else {
            (false, clause)
        }
    } else {
        (false, clause)
    };
    if tag != NTAG_OPEXPR && !ns {
        return Ok((0, ns));
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, op, 0, 0)?;
    let opno = oi[0] as u32;
    let nargs = (oi[1] & 0xffff_ffff) as u32;
    if nargs != 2 || opno >= FIRST_NORMAL_OID {
        return Ok((0, ns));
    }
    let lt = h.pg(AggJoinOp::ExprType as u32, oi[2], 0, 0)?[0] as u32;
    let rt = h.pg(AggJoinOp::ExprType as u32, oi[3], 0, 0)?[0] as u32;
    let j = h.pg(AggJoinOp::OpJoinable as u32, opno as u64, lt as u64, 0)?;
    let hashable = j[0] != 0;
    let mergeable = j[1] != 0;
    if hashable || (date_ts_pair(lt, rt) && mergeable) {
        Ok((op, ns))
    } else {
        Ok((0, ns))
    }
}

fn reads_volatile<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    limited: &mut bool,
) -> Result<bool, H::Error> {
    let r = h.pg(AggJoinOp::RelInfo as u32, rel, 0, 0)?;
    let rtekind = ((r[0] >> 8) & 0xff) as u32;
    if h.pg(AggJoinOp::ContainVolatile as u32, r[2], 0, 0)?[0] != 0
        || h.pg(AggJoinOp::ContainVolatile as u32, r[3], 0, 0)?[0] != 0
    {
        return Ok(true);
    }
    if matches!(
        rtekind,
        RTE_KIND_FUNCTION | RTE_KIND_VALUES | RTE_KIND_SUBQUERY
    ) {
        let vs = h.ext(
            CMN_EXT_REL_VOL_SOURCE,
            root,
            rel,
            rtekind as i32,
            &[],
            &[],
            &mut [],
        )?;
        if vs[1] != 0 {
            *limited = true;
        }
        return Ok(vs[0] != 0);
    }
    Ok(false)
}

fn base_rel_readable<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    limited: &mut bool,
) -> Result<bool, H::Error> {
    let r = h.pg(AggJoinOp::RelInfo as u32, rel, 0, 0)?;
    let rtekind = ((r[0] >> 8) & 0xff) as u32;
    if !matches!(
        rtekind,
        RTE_KIND_RELATION | RTE_KIND_VALUES | RTE_KIND_CTE | RTE_KIND_SUBQUERY | RTE_KIND_FUNCTION
    ) {
        return Ok(false);
    }
    Ok(!reads_volatile(h, root, rel, limited)?)
}

pub(crate) fn dim_rel_readable_lim<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    limited: &mut bool,
) -> Result<bool, H::Error> {
    let r = h.pg(AggJoinOp::RelInfo as u32, rel, 0, 0)?;
    let fl = r[0];
    let reloptkind = (fl & 0xff) as u32;
    let has_lat = ((fl >> 16) & 1) != 0;
    let has_cheapest = ((fl >> 17) & 1) != 0;
    let cheapest_param = ((fl >> 18) & 1) != 0;
    if has_lat || !has_cheapest || cheapest_param {
        return Ok(false);
    }
    if reloptkind == RELOPT_KIND_BASEREL {
        return base_rel_readable(h, root, rel, limited);
    }
    if reloptkind != RELOPT_KIND_JOINREL {
        return Ok(false);
    }
    let relids = h.bms_read(r[1])?;
    for id in relids.members() {
        let br = h.pg(AggJoinOp::RootRel as u32, root, 0, id as i32)?[0];
        if br != 0 && !base_rel_readable(h, root, br, limited)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline]
pub fn dim_hash_bytes_calc(rows: f64, width: i32) -> f64 {
    rows * (width as f64 + 48.0)
}

fn resolve_dim_key_span<H: JoinHost>(
    h: &H,
    root: u64,
    dvar: u64,
) -> Result<Option<(i64, i64, bool)>, H::Error> {
    let mut cur = root;
    let mut v = dvar;
    for depth in 0..8 {
        if cur == 0 || v == 0 {
            return Ok(None);
        }
        let step = h.ext(CMN_EXT_RESOLVE_STEP, cur, v, depth, &[], &[], &mut [])?;
        match step[0] {
            1 => {
                // Reached RTE_RELATION
                let span = h.ext(CMN_EXT_STAT_INT_SPAN, cur, v, 0, &[], &[], &mut [])?;
                if span[0] != 0 {
                    return Ok(Some((span[1] as i64, span[2] as i64, depth == 0)));
                }
                return Ok(None);
            }
            2 => {
                // Follow CTE or subquery
                cur = step[1];
                v = step[2];
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn dim_dense_bytes<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    mode: u32,
    nkeys: i32,
    dvar: u64,
    ftype: u32,
    budget: u64,
) -> Result<(f64, f64, bool), H::Error> {
    let r = h.pg(AggJoinOp::RelInfo as u32, rel, 1, 0)?;
    let rows = f64::from_bits(r[0]);
    let width = r[1] as i32;
    let reloptkind = r[2] as u32;
    let target_exprs = r[3];
    let hash_bytes = dim_hash_bytes_calc(rows, width);
    let mut span = 0.0f64;
    let mut sparse = false;
    let mut direct_rel = false;
    let mut bytes = hash_bytes;

    if nkeys == 1
        && !star_period(mode)
        && !star_preserves_dim(mode)
        && (reloptkind == RELOPT_KIND_BASEREL || reloptkind == RELOPT_KIND_JOINREL)
        && dvar != 0
        && h.node_tag(dvar)? == NTAG_VAR
    {
        let vi = h.pg(AggJoinOp::VarInfo as u32, dvar, 0, 0)?;
        let d_attno = (vi[0] >> 32) as i32;
        let d_type = (vi[1] & 0xffff_ffff) as u32;
        if d_attno > 0
            && ftype == d_type
            && matches!(d_type, INT2OID | INT4OID | INT8OID | DATEOID)
            && let Some((lo, hi, dir)) = resolve_dim_key_span(h, root, dvar)?
        {
            direct_rel = dir;
            span = ((hi as f64) - (lo as f64) + 1.0).max(rows);
        }
    }

    if span > 0.0 {
        let vi = h.pg(AggJoinOp::VarInfo as u32, dvar, 0, 0)?;
        let d_varno = (vi[0] & 0xffff_ffff) as u32;
        let d_attno = (vi[0] >> 32) as i32;
        let d_type = (vi[1] & 0xffff_ffff) as u32;
        let mut ptypes: Vec<i32> = Vec::with_capacity(MAX_STAR_PAY);
        for n in h.list_ptrs(target_exprs)? {
            if ptypes.len() >= MAX_STAR_PAY {
                break;
            }
            if h.node_tag(n)? == NTAG_VAR {
                let nvi = h.pg(AggJoinOp::VarInfo as u32, n, 0, 0)?;
                if (nvi[0] & 0xffff_ffff) as u32 == d_varno && (nvi[0] >> 32) as i32 == d_attno {
                    continue;
                }
            }
            let et = h.pg(AggJoinOp::ExprType as u32, n, 0, 0)?[0] as u32;
            ptypes.push(et as i32);
        }
        let uargs = [
            mode as u64,
            d_type as u64,
            rows.to_bits(),
            span.to_bits(),
            budget,
        ];
        let dense = f64::from_bits(
            h.ext(
                CMN_EXT_STAR_DIM_BYTES,
                0,
                0,
                width,
                &uargs,
                &ptypes,
                &mut [],
            )?[0],
        );
        sparse = dense < 0.0 || dense > hash_bytes * 2.0;
        if !sparse {
            if direct_rel {
                bytes = hash_bytes.min(dense);
            }
        } else {
            span = 0.0;
        }
    }
    Ok((bytes, span, sparse))
}

pub(crate) fn dim_rel_ok<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    ndims: i32,
) -> Result<bool, H::Error> {
    let budget = h.ext(CMN_EXT_STAR_BUDGET, 0, 0, ndims, &[], &[], &mut [])?[0];
    let mut limited = false;
    if !dim_rel_readable_lim(h, root, rel, &mut limited)? {
        return Ok(false);
    }
    let r = h.pg(AggJoinOp::RelInfo as u32, rel, 1, 0)?;
    let hb = dim_hash_bytes_calc(f64::from_bits(r[0]), r[1] as i32);
    Ok(hb * (if limited { 2.0 } else { 1.0 }) <= budget as f64)
}

pub(crate) fn dim_rel_passes<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    ndims: i32,
    mode: u32,
    on_pairs: bool,
) -> Result<bool, H::Error> {
    if dim_rel_ok(h, root, rel, ndims)? {
        return Ok(true);
    }
    let mut limited = false;
    Ok(
        dim_rel_readable_lim(h, root, rel, &mut limited)?
            && !limited
            && star_chunks(mode, on_pairs),
    )
}

pub(crate) fn in_target<H: JoinHost>(h: &H, rel: u64, v: u64) -> Result<bool, H::Error> {
    let vi = h.pg(AggJoinOp::VarInfo as u32, v, 0, 0)?;
    let varno = (vi[0] & 0xffff_ffff) as u32;
    let varattno = (vi[0] >> 32) as i32;
    let exprs = h.pg(AggJoinOp::RelInfo as u32, rel, 1, 0)?[3];
    for n in h.list_ptrs(exprs)? {
        let pv = h.pg(AggJoinOp::PlainVar as u32, n, 0, 0)?[0];
        if pv != 0 {
            let tvi = h.pg(AggJoinOp::VarInfo as u32, pv, 0, 0)?;
            if (tvi[0] >> 32) as i32 == varattno && (tvi[0] & 0xffff_ffff) as u32 == varno {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn charge_and_lift<H: JoinHost>(
    h: &H,
    fact: u64,
    output_rel: u64,
    guess: f64,
    skew: f64,
    input_rows: f64,
    charge_ptr: u64,
) -> Result<f64, H::Error> {
    if charge_ptr != 0 {
        let g = guess.max(skew);
        let uargs = [fact, output_rel, g.to_bits(), charge_ptr];
        let _ = h.ext(CMN_EXT_CHARGE_PROBES, 0, 0, 0, &uargs, &[], &mut [])?;
    }
    Ok(if guess > 1.0 { input_rows * guess } else { 0.0 })
}
