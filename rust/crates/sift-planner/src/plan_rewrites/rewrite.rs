//! Safe-Rust rewrite engine for `src/agg/plan/rewrite.c`:
//! offset-sum collapse, `COUNT(x)`/`COUNT(DISTINCT x)` row-count analysis,
//! affine key bounds, and `sift_agg_affine_of`.

use super::{
    BR_CATALOG, BR_NODE_META, BR_READ_NODE, FN_FLOAT8_FLOAT4, FN_INT2_NUMERIC, FN_INT4_INT2,
    FN_INT4_NUMERIC, FN_INT8_INT2, FN_INT8_INT4, FN_INT8_NUMERIC, FN_SUM_INT2, NT_CONST, NT_FUNC,
    NT_OP, NT_RELABEL, NT_VAR, PlanHost, PlanHostOps,
};
use sift_abi::pg::{FIRST_NORMAL_OID, INT2OID, INT4OID, INT8OID, TEXTOID, UUIDOID, VARCHAROID};

/// Strategy / class / derive constants verified against C headers by `rust-abi.py`.
pub const BTEQUAL_STRAT: u64 = 3;
pub use sift_abi::agg::{SAGG_C_I32, SAGG_C_TEXT};
pub(crate) const SVD_STRLEN: i32 = 1;
pub const SVD_URL_HOST: i32 = 2;
pub(crate) const SVD_EXTRACT: i32 = sift_abi::agg::DERIVE_EXTRACT as i32;
pub const SVD_CASE_STR: i32 = 4;
pub(crate) const SVD_ARITH: i32 = sift_abi::agg::DERIVE_ARITH as i32;
pub(crate) const SIFT_ARITH_COL: u8 = 0x10;
pub(crate) const SIFT_ARITH_CONST: u8 = 0x20;
pub(crate) const SIFT_ARITH_ADD: u8 = 0x30;
pub(crate) const SIFT_ARITH_SUB: u8 = 0x31;
pub(crate) const SIFT_ARITH_MUL: u8 = 0x32;
pub const SIFT_AGG_ELSE_BYTES: usize = 12;

/// Module-local extension opcodes handled by `src/agg/plan/rewrite.c`.
pub(crate) const RW_COLLAPSE_WALK: u32 = 600;
pub(crate) const RW_COLLAPSE_MAKE: u32 = 601;
pub(crate) const RW_ROOT_REL: u32 = 602;
pub(crate) const RW_REL_INFO: u32 = 603;
pub(crate) const RW_INDEX_INFO: u32 = 604;
pub(crate) const RW_EC_INFO: u32 = 605;
pub(crate) const RW_SGC_INFO: u32 = 606;
pub(crate) const RW_RI_INFO: u32 = 607;
pub(crate) const RW_RESOLVE_COL: u32 = 608;
pub(crate) const RW_DATE_TRUNC: u32 = 609;
pub(crate) const RW_DERIVE_ENV: u32 = 610;
pub(crate) const RW_DERIVE_WRITE: u32 = 611;
pub(crate) const RW_VN_DERIVE: u32 = 612;

/// Tightens `[lo, hi]` so `x + delta` remains within the bounds of `INT4OID` or `INT8OID`.
pub fn affine_range(typid: u32, delta: i64, lo: i64, hi: i64) -> (i64, i64) {
    let (tmin, tmax) = if typid == INT4OID {
        (i64::from(i32::MIN), i64::from(i32::MAX))
    } else {
        (i64::MIN, i64::MAX)
    };
    if delta > 0 {
        (lo, hi.min(tmax - delta))
    } else if delta < 0 {
        (lo.max(tmin - delta), hi)
    } else {
        (lo, hi)
    }
}

/// Checks whether a PostgreSQL function OID is an error-free 1:1 widening cast.
pub fn is_widen_cast(fnoid: u32) -> bool {
    matches!(
        fnoid,
        FN_INT4_INT2
            | FN_INT8_INT2
            | FN_INT8_INT4
            | FN_INT2_NUMERIC
            | FN_INT4_NUMERIC
            | FN_INT8_NUMERIC
            | FN_FLOAT8_FLOAT4
    )
}

/// Validates an int2 offset-sum `delta` stays inside `INT4` without overflow.
pub fn offset_sum_delta_valid(delta: i64) -> bool {
    delta <= i64::from(i32::MAX) - i64::from(i16::MAX)
        && delta >= i64::from(i32::MIN) - i64::from(i16::MIN)
}

pub(crate) fn func_named<H: PlanHost>(host: &H, fnoid: u32, want: &str) -> Result<bool, H::Error> {
    let mut buf = [0u8; 64];
    let r = host.br(BR_CATALOG, u64::from(fnoid), 0, 0, &[], &[], &mut buf)?;
    if r[0] == 0 {
        return Ok(false);
    }
    let len = (buf[0] as usize).min(buf.len() - 1);
    Ok(core::str::from_utf8(&buf[1..1 + len]).ok() == Some(want))
}

pub(crate) fn op_func_name<H: PlanHost>(
    host: &H,
    opno: u32,
    buf: &mut [u8; 64],
) -> Result<usize, H::Error> {
    let fnoid = host.br0(BR_CATALOG, u64::from(opno), 1, 0)?[0];
    if fnoid == 0 {
        return Ok(0);
    }
    let _ = host.br(BR_CATALOG, fnoid, 0, 0, &[], &[], buf)?;
    Ok((buf[0] as usize).min(buf.len() - 1))
}

/// Checks if an `Aggref` is `SUM(int2_var +/- int4_const)` and collapses it.
pub(crate) fn run_collapse_offset_sums<H: PlanHost>(host: &H, node: u64) -> Result<u64, H::Error> {
    if node == 0 {
        return Ok(0);
    }
    let mut ag_buf = [0u8; 64];
    let ag = host.br(BR_READ_NODE, node, 0, 0, &[], &[], &mut ag_buf)?;
    if (ag[1] & (1 << 8)) != 0 {
        let fnoid = ag[0] as u32;
        let flags = ag[1];
        let args = ag[3];
        let nlen = (ag_buf[0] as usize).min(ag_buf.len() - 1);
        let is_sum = (flags & (1 << 5)) != 0
            && core::str::from_utf8(&ag_buf[1..1 + nlen]).ok() == Some("sum");
        if fnoid != FN_SUM_INT2
            && is_sum
            && ag[2] == 0
            && (flags & (1 << 2)) == 0
            && (flags & (1 << 3)) == 0
            && host.len_of(args)? == 1
        {
            let te = host.tle_head(host.nth_ptr(args, 0)?)?;
            if host.node_tag(te.expr)? == NT_OP {
                let op = host.op_fields(te.expr)?;
                let opargs = op[0];
                let opno = op[1] as u32;
                if host.len_of(opargs)? == 2
                    && host.ext0(RW_COLLAPSE_WALK, u64::from(opno), 1, 0)?[0] != 0
                {
                    let mut fbuf = [0u8; 64];
                    let flen = op_func_name(host, opno, &mut fbuf)?;
                    let fname = core::str::from_utf8(&fbuf[1..1 + flen]).unwrap_or("");
                    let a0 = host.nth_ptr(opargs, 0)?;
                    let a1 = host.nth_ptr(opargs, 1)?;
                    let (t0, t1) = (host.node_tag(a0)?, host.node_tag(a1)?);
                    let parsed = if fname == "int24pl" && t0 == NT_VAR && t1 == NT_CONST {
                        Some((a0, a1, false))
                    } else if fname == "int42pl" && t0 == NT_CONST && t1 == NT_VAR {
                        Some((a1, a0, false))
                    } else if fname == "int24mi" && t0 == NT_VAR && t1 == NT_CONST {
                        Some((a0, a1, true))
                    } else {
                        None
                    };
                    if let Some((x_ptr, k_ptr, negate)) = parsed {
                        let kh = host.const_head(k_ptr)?;
                        let xh = host.var_head(x_ptr)?;
                        let xtype = host.br0(BR_NODE_META, x_ptr, 0, 0)?[0] as u32;
                        let raw = i64::from(kh.datum as i32);
                        let delta = if negate { -raw } else { raw };
                        if !kh.is_null
                            && xtype == INT2OID
                            && xh.levelsup == 0
                            && offset_sum_delta_valid(delta)
                        {
                            return Ok(host.ext(
                                RW_COLLAPSE_MAKE,
                                node,
                                x_ptr,
                                0,
                                &[delta as u64],
                                &[],
                                &mut [],
                            )?[0]);
                        }
                    }
                }
            }
        }
    }
    Ok(host.ext0(RW_COLLAPSE_WALK, node, 0, 0)?[0])
}

fn injective_var<H: PlanHost>(host: &H, mut e: u64) -> Result<Option<(u64, bool)>, H::Error> {
    let mut mapped = false;
    while e != 0 {
        let tag = host.node_tag(e)?;
        if tag == NT_VAR {
            return Ok(Some((e, mapped)));
        }
        if tag == NT_RELABEL {
            let rd = host.br0(BR_READ_NODE, e, 8, 0)?;
            let c = host.br0(BR_NODE_META, e, 0, 0)?[2] as u32;
            let ac = host.br0(BR_NODE_META, rd[0], 0, 0)?[2] as u32;
            if c != 0 && c != ac && host.br0(BR_CATALOG, u64::from(c), 4, 0)?[2] == 0 {
                return Ok(None);
            }
            e = rd[0];
        } else if tag == NT_FUNC {
            let f = host.func_fields(e)?;
            if host.len_of(f[0])? != 1 || !is_widen_cast(f[1] as u32) {
                return Ok(None);
            }
            e = host.nth_ptr(f[0], 0)?;
        } else {
            let rd = host.br0(BR_READ_NODE, e, 8, 1)?;
            if rd[3] == 0 {
                return Ok(None);
            }
            let src = host.br0(BR_NODE_META, rd[0], 0, 0)?[0] as u32;
            let rtype = rd[1] as u32;
            let rcoll = rd[2] as u32;
            if !matches!(src, INT2OID | INT4OID | INT8OID | UUIDOID)
                || !matches!(rtype, TEXTOID | VARCHAROID)
                || (rcoll != 0 && host.br0(BR_CATALOG, u64::from(rcoll), 4, 0)?[2] == 0)
            {
                return Ok(None);
            }
            e = rd[0];
        }
        mapped = true;
    }
    Ok(None)
}

fn is_rel_var<H: PlanHost>(
    host: &H,
    e: u64,
    relid: u32,
    att: i16,
) -> Result<Option<bool>, H::Error> {
    let Some((vptr, mapped)) = injective_var(host, e)? else {
        return Ok(None);
    };
    let vh = host.var_head(vptr)?;
    if vh.levelsup == 0 && vh.nullingrels == 0 && vh.varno == relid && vh.attno == att {
        Ok(Some(mapped))
    } else {
        Ok(None)
    }
}

fn fixed_by_restrict<H: PlanHost>(
    host: &H,
    relid: u32,
    baserestrict: u64,
    att: i16,
    opfamily: u32,
    coll: u32,
) -> Result<bool, H::Error> {
    let n = host.len_of(baserestrict)?;
    for i in 0..n {
        let ri = host.nth_ptr(baserestrict, i)?;
        let clause = host.ext0(RW_RI_INFO, ri, 0, 0)?[0];
        if host.node_tag(clause)? != NT_OP {
            continue;
        }
        let op = host.op_fields(clause)?;
        let opno = op[1] as u32;
        if host.len_of(op[0])? != 2 || host.br0(BR_CATALOG, u64::from(opno), 1, 0)?[1] == 0 {
            continue;
        }
        let a0 = host.nth_ptr(op[0], 0)?;
        let a1 = host.nth_ptr(op[0], 1)?;
        let (other, mapped) = if let Some(m) = is_rel_var(host, a0, relid, att)? {
            (a1, m)
        } else if let Some(m) = is_rel_var(host, a1, relid, att)? {
            (a0, m)
        } else {
            continue;
        };
        if host.contains_var(other)? || host.is_volatile(other)? {
            continue;
        }
        let incoll = host.ext0(RW_RI_INFO, clause, 1, 0)?[0] as u32;
        if !mapped
            && opfamily != 0
            && host.br0(BR_CATALOG, u64::from(opno), 2, opfamily as i32)?[0] == BTEQUAL_STRAT
            && (coll == 0 || incoll == coll)
        {
            return Ok(true);
        }
        if mapped && opno < FIRST_NORMAL_OID {
            let det = incoll == coll || host.br0(BR_CATALOG, u64::from(incoll), 4, 0)?[1] != 0;
            let otype = host.br0(BR_NODE_META, other, 0, 0)?[0] as u32;
            let mj = host.br0(BR_CATALOG, u64::from(opno), 7, otype as i32)?;
            if det && (mj[0] != 0 || mj[1] != 0) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn col_fixed<H: PlanHost>(
    host: &H,
    root: u64,
    relid: u32,
    relids: u64,
    baserestrict: u64,
    notnull: u64,
    att: i16,
    opfamily: u32,
    coll: u32,
    nulls_not_distinct: bool,
) -> Result<bool, H::Error> {
    if fixed_by_restrict(host, relid, baserestrict, att, opfamily, coll)? {
        return Ok(true);
    }
    if root == 0 {
        return Ok(false);
    }
    let rr = host.ext0(RW_ROOT_REL, root, 0, 1)?;
    let eq_classes = rr[0];
    let nec = host.len_of(eq_classes)?;
    for i in 0..nec {
        let ec = host.nth_ptr(eq_classes, i)?;
        let eci = host.ext0(RW_EC_INFO, ec, u64::from(opfamily), coll as i32)?;
        if eci[0] == 0 {
            continue;
        }
        let members = eci[1];
        let nm = host.len_of(members)?;
        for j in 0..nm {
            let em = host.nth_ptr(members, j)?;
            let emi = host.ext0(RW_EC_INFO, em, relids, -1)?;
            if emi[0] != 0 && is_rel_var(host, emi[1], relid, att)? == Some(false) {
                return Ok(true);
            }
        }
    }
    if !nulls_not_distinct && !host.bms_member(notnull, i32::from(att))? {
        return Ok(false);
    }
    let (proc_gc, gsets) = (rr[1], rr[2]);
    let ngc = host.len_of(proc_gc)?;
    for i in 0..ngc {
        let sgc = host.nth_ptr(proc_gc, i)?;
        let si = host.ext0(RW_SGC_INFO, root, sgc, 0)?;
        let (e, eqop, sgref) = (si[0], si[1] as u32, si[2] as i32);
        let Some(mapped) = is_rel_var(host, e, relid, att)? else {
            continue;
        };
        let nsets = host.len_of(gsets)?;
        let mut all_sets = true;
        for s in 0..nsets {
            let set = host.nth_ptr(gsets, s)?;
            if host.ext0(RW_SGC_INFO, set, sgref as u64, 1)?[0] == 0 {
                all_sets = false;
                break;
            }
        }
        if !all_sets {
            continue;
        }
        let ecoll = host.br0(BR_NODE_META, e, 0, 0)?[2] as u32;
        let ok = if mapped {
            ecoll == coll || host.br0(BR_CATALOG, u64::from(ecoll), 4, 0)?[1] != 0
        } else {
            eqop != 0
                && host.br0(BR_CATALOG, u64::from(eqop), 2, opfamily as i32)?[0] == BTEQUAL_STRAT
                && (coll == 0 || ecoll == coll)
        };
        if ok {
            return Ok(true);
        }
    }
    Ok(false)
}

fn unique_key<H: PlanHost>(
    host: &H,
    root: u64,
    rel: u64,
    attno: i16,
    cast_noncoll: bool,
    eqop: u32,
    coll: u32,
) -> Result<bool, H::Error> {
    let ri = host.ext0(RW_REL_INFO, rel, 0, 0)?;
    let (relid, relids, notnull, baserestrict) = (ri[0] as u32, ri[1], ri[2], ri[3]);
    let idxlist = host.ext0(RW_REL_INFO, rel, 0, 1)?[0];
    if eqop == 0 || !host.bms_member(notnull, i32::from(attno))? {
        return Ok(false);
    }
    let nix = host.len_of(idxlist)?;
    for i in 0..nix {
        let ix = host.nth_ptr(idxlist, i)?;
        let ii = host.ext0(RW_INDEX_INFO, ix, baserestrict, 0)?;
        if ii[0] == 0 {
            continue;
        }
        let nkeys = ii[1] as usize;
        let nnd = ii[2] != 0;
        let mut has_x = false;
        let mut ok = true;
        for k in 0..nkeys {
            let ki = host.ext0(RW_INDEX_INFO, ix, k as u64, 1)?;
            let (ikey, opf, icoll) = (ki[0] as i32, ki[1] as u32, ki[2] as u32);
            if ikey <= 0 {
                ok = false;
                break;
            }
            if ikey == i32::from(attno) {
                has_x = (cast_noncoll && icoll == 0)
                    || (host.br0(BR_CATALOG, u64::from(eqop), 2, opf as i32)?[0] == BTEQUAL_STRAT
                        && (icoll == 0 || coll == icoll));
                if !has_x {
                    ok = false;
                    break;
                }
            } else if !col_fixed(
                host,
                root,
                relid,
                relids,
                baserestrict,
                notnull,
                ikey as i16,
                opf,
                icoll,
                nnd,
            )? {
                ok = false;
                break;
            }
        }
        if ok && has_x {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Top-level safe-Rust entry point for `sift_agg_count_counts_rows`.
pub(crate) fn run_count_counts_rows<H: PlanHost>(
    host: &H,
    root: u64,
    agg: u64,
) -> Result<bool, H::Error> {
    let mut abuf = [0u8; 64];
    let ag = host.br(BR_READ_NODE, agg, 0, 0, &[], &[], &mut abuf)?;
    let (args, has_distinct, has_order) = (ag[3], (ag[1] & 4) != 0, (ag[1] & 8) != 0);
    let arg = if host.len_of(args)? == 1 {
        host.tle_head(host.nth_ptr(args, 0)?)?.expr
    } else {
        0
    };
    if arg != 0 && host.node_tag(arg)? == NT_CONST {
        return Ok(!has_distinct && !host.const_head(arg)?.is_null);
    }
    let Some((xptr, mapped)) = injective_var(host, arg)? else {
        return Ok(false);
    };
    let x = host.var_head(xptr)?;
    if x.levelsup != 0 || x.nullingrels != 0 || has_order || x.attno < 0 {
        return Ok(false);
    }
    let rr = host.ext0(RW_ROOT_REL, root, u64::from(x.varno), 0)?;
    if rr[0] == 0 {
        return Ok(false);
    }
    let (rel, single_base) = (rr[1], rr[2] != 0);
    if has_distinct {
        let dinfo = host.ext0(RW_SGC_INFO, agg, 0, 2)?;
        if !single_base || x.attno <= 0 || dinfo[0] == 0 {
            return Ok(false);
        }
        let arg_meta = host.br0(BR_NODE_META, arg, 0, 0)?;
        let x_type = host.br0(BR_NODE_META, xptr, 0, 0)?[0] as u32;
        return unique_key(
            host,
            root,
            rel,
            x.attno,
            mapped && (arg_meta[0] as u32) != x_type,
            dinfo[1] as u32,
            arg_meta[2] as u32,
        );
    }
    let notnull = host.ext0(RW_REL_INFO, rel, 0, 0)?[2];
    Ok((!mapped && x.attno == 0) || host.bms_member(notnull, i32::from(x.attno))?)
}

/// Top-level safe-Rust entry point for `sift_agg_distinct_key_of_row`.
pub(crate) fn run_distinct_key_of_row<H: PlanHost>(
    host: &H,
    agg: u64,
    rel: u64,
) -> Result<bool, H::Error> {
    let mut abuf = [0u8; 64];
    let ag = host.br(BR_READ_NODE, agg, 0, 0, &[], &[], &mut abuf)?;
    if (ag[1] & 8) != 0 || host.len_of(ag[3])? != 1 {
        return Ok(false);
    }
    let dinfo = host.ext0(RW_SGC_INFO, agg, 0, 2)?;
    if dinfo[0] == 0 {
        return Ok(false);
    }
    let arg0 = host.tle_head(host.nth_ptr(ag[3], 0)?)?.expr;
    let arg = host.br0(BR_NODE_META, arg0, 15, 0)?[0];
    if arg == 0 || host.node_tag(arg)? != NT_VAR {
        return Ok(false);
    }
    let x = host.var_head(arg)?;
    let relid = host.ext0(RW_REL_INFO, rel, 0, 0)?[0] as u32;
    if x.levelsup != 0 || x.varno != relid || x.attno <= 0 {
        return Ok(false);
    }
    let coll = host.br0(BR_NODE_META, arg0, 0, 0)?[2] as u32;
    unique_key(host, 0, rel, x.attno, false, dinfo[1] as u32, coll)
}

/// Top-level safe-Rust entry point for `sift_agg_count_present_vars`.
pub(crate) fn run_count_present_vars<H: PlanHost>(
    host: &H,
    root: u64,
    agg: u64,
) -> Result<u64, H::Error> {
    let mut abuf = [0u8; 64];
    let ag = host.br(BR_READ_NODE, agg, 0, 0, &[], &[], &mut abuf)?;
    if (ag[1] & 4) != 0 || (ag[1] & 8) != 0 || host.len_of(ag[3])? != 1 {
        return Ok(0);
    }
    let xptr = host.tle_head(host.nth_ptr(ag[3], 0)?)?.expr;
    if xptr == 0 || host.node_tag(xptr)? != NT_VAR {
        return Ok(0);
    }
    let x = host.var_head(xptr)?;
    if x.levelsup != 0 || x.nullingrels == 0 || x.attno < 0 {
        return Ok(0);
    }
    let rr = host.ext0(RW_ROOT_REL, root, u64::from(x.varno), 0)?;
    if rr[0] == 0 {
        return Ok(0);
    }
    let rel = rr[1];
    let ri = host.ext0(RW_REL_INFO, rel, 0, 0)?;
    let (relid, notnull) = (ri[0] as u32, ri[2]);
    if x.attno > 0 && !host.bms_member(notnull, i32::from(x.attno))? {
        return Ok(0);
    }
    let joininfo = host.ext0(RW_REL_INFO, rel, 0, 1)?[1];
    let table_oid = host.ext0(RW_ROOT_REL, root, u64::from(relid), 2)?[0] as u32;
    let mut present_atts = std::collections::BTreeSet::new();
    let mut m = -1i32;
    loop {
        let nxt = host.next_member(notnull, m)?;
        if nxt < 0 {
            break;
        }
        if nxt > 0 {
            present_atts.insert(nxt as i16);
        }
        m = nxt;
    }
    let nj = host.len_of(joininfo)?;
    for i in 0..nj {
        let jri = host.nth_ptr(joininfo, i)?;
        let jinfo = host.ext0(RW_RI_INFO, jri, u64::from(relid), 2)?;
        if jinfo[0] == 0 {
            continue;
        }
        let op = host.op_fields(jinfo[1])?;
        let opno = op[1] as u32;
        if host.len_of(op[0])? != 2 {
            continue;
        }
        let a0 = host.nth_ptr(op[0], 0)?;
        let a1 = host.nth_ptr(op[0], 1)?;
        let t0 = host.br0(BR_NODE_META, a0, 0, 0)?[0] as u32;
        if host.br0(BR_CATALOG, u64::from(opno), 1, 0)?[1] == 0
            || host.br0(BR_CATALOG, u64::from(opno), 7, t0 as i32)?[0] == 0
        {
            continue;
        }
        for arg in [a0, a1] {
            if host.node_tag(arg)? == NT_VAR {
                let v = host.var_head(arg)?;
                if v.varno == relid && v.attno > 0 {
                    present_atts.insert(v.attno);
                }
            }
        }
    }
    let mut out = 0u64;
    if x.attno > 0 {
        let cp = host.br0(BR_NODE_META, xptr, 1, 0)?[0];
        out = host.push_ptr(out, cp)?;
    }
    for att in present_atts {
        let y = host.br0(BR_NODE_META, xptr, 1, 0)?[0];
        let _ = host.ext(
            RW_ROOT_REL,
            y,
            u64::from(table_oid),
            3,
            &[],
            &[i32::from(att)],
            &mut [],
        )?;
        out = host.push_ptr(out, y)?;
    }
    Ok(out)
}

/// Top-level safe-Rust entry point for `sift_agg_affine_of`.
pub fn run_affine_of<H: PlanHost>(host: &H, e: u64) -> Result<Option<(u64, i64, u32)>, H::Error> {
    if e == 0 || host.node_tag(e)? != NT_OP {
        return Ok(None);
    }
    let op = host.op_fields(e)?;
    if host.len_of(op[0])? != 2 {
        return Ok(None);
    }
    let vptr = host.nth_ptr(op[0], 0)?;
    let kptr = host.nth_ptr(op[0], 1)?;
    if host.node_tag(vptr)? != NT_VAR || host.node_tag(kptr)? != NT_CONST {
        return Ok(None);
    }
    let mut fbuf = [0u8; 64];
    let flen = op_func_name(host, op[1] as u32, &mut fbuf)?;
    let fname = core::str::from_utf8(&fbuf[1..1 + flen]).unwrap_or("");
    let plus = match fname {
        "int4pl" | "int8pl" => true,
        "int4mi" | "int8mi" => false,
        _ => return Ok(None),
    };
    let v = host.var_head(vptr)?;
    let k = host.const_head(kptr)?;
    let vtype = host.br0(BR_NODE_META, vptr, 0, 0)?[0] as u32;
    if k.is_null || v.levelsup != 0 || !matches!(vtype, INT4OID | INT8OID) || k.typid != vtype {
        return Ok(None);
    }
    let mut delta = if vtype == INT4OID {
        i64::from(k.datum as i32)
    } else {
        k.datum as i64
    };
    if !plus {
        if delta == i64::MIN || (vtype == INT4OID && delta == i64::from(i32::MIN)) {
            return Ok(None);
        }
        delta = -delta;
    }
    Ok(Some((vptr, delta, vtype)))
}
