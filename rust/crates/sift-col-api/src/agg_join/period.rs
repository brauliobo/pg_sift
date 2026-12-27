//! Pure-Rust logic for `src/agg/join/period.c`:
//! period-dimension placement, bound pairing, range-CASE construction orchestration,
//! and unperiodizing when an ON clause coexists with a range.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::BT_GE;
use crate::agg_join::host::BT_GT;
use crate::agg_join::host::BT_LE;
use crate::agg_join::host::BT_LT;
use crate::agg_join::host::FN_DATERANGE_3;
use crate::agg_join::host::FN_INT4RANGE_3;
use crate::agg_join::host::FN_INT8RANGE_3;
use crate::agg_join::host::FN_TSRANGE_3;
use crate::agg_join::host::FN_TSTZRANGE_3;
use crate::agg_join::host::JM_ANTI_EQUI;
use crate::agg_join::host::JM_INNER_EQUI;
use crate::agg_join::host::JM_LEFT_EQUI;
use crate::agg_join::host::JM_RANGE_ANTI;
use crate::agg_join::host::JM_RANGE_LEFT;
use crate::agg_join::host::JM_RANGE_RIGHT;
use crate::agg_join::host::JM_RANGE_SEMI;
use crate::agg_join::host::JM_RANGE_SMALL;
use crate::agg_join::host::JM_RIGHT_EQUI;
use crate::agg_join::host::JM_SEMI_EQUI;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::OID_DATERANGE;
use crate::agg_join::host::OID_INT4RANGE;
use crate::agg_join::host::OID_INT8RANGE;
use crate::agg_join::host::OID_RANGE_CONTAINS_ELEM_OP;
use crate::agg_join::host::OID_RANGE_ELEM_CONTAINED_OP;
use crate::agg_join::host::OID_TSRANGE;
use crate::agg_join::host::OID_TSTZRANGE;
use crate::agg_join::host::RELOPT_KIND_BASEREL;
use crate::agg_join::host::ROLE_FACT;
use sift_abi::pg::DATEOID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

// Module-local ext ops for period.c
pub(crate) const PER_EXT_SET_PERIOD: u32 = 160;
pub(crate) const PER_EXT_SET_BOUND: u32 = 161;
pub(crate) const PER_EXT_PULL_VARS: u32 = 162;
pub(crate) const PER_EXT_IN_TARGET: u32 = 163;
pub(crate) const PER_EXT_EXTRACT_QUALS: u32 = 164;
pub(crate) const PER_EXT_BUILD_BOUNDS_RANGE: u32 = 165;
pub(crate) const PER_EXT_UNPERIOD: u32 = 166;
pub(crate) const PER_EXT_CLEAR_DIM_PERIOD_REFS: u32 = 167;
pub(crate) const PER_EXT_CALL_PLACE: u32 = 168;
pub(crate) const PER_EXT_SET_REORDERED_LIST: u32 = 169;

#[inline]
pub const fn range_of(elem: u32) -> (u32, u32) {
    match elem {
        DATEOID => (OID_DATERANGE, FN_DATERANGE_3),
        INT4OID => (OID_INT4RANGE, FN_INT4RANGE_3),
        INT8OID => (OID_INT8RANGE, FN_INT8RANGE_3),
        TIMESTAMPOID => (OID_TSRANGE, FN_TSRANGE_3),
        TIMESTAMPTZOID => (OID_TSTZRANGE, FN_TSTZRANGE_3),
        _ => (0, 0),
    }
}

#[inline]
pub const fn period_mode(mode: u32) -> u32 {
    match mode {
        JM_INNER_EQUI => JM_RANGE_SMALL,
        JM_LEFT_EQUI => JM_RANGE_LEFT,
        JM_SEMI_EQUI => JM_RANGE_SEMI,
        JM_ANTI_EQUI => JM_RANGE_ANTI,
        JM_RIGHT_EQUI => JM_RANGE_RIGHT,
        _ => 0,
    }
}

#[inline]
pub const fn equi_mode(mode: u32) -> u32 {
    match mode {
        JM_RANGE_SMALL => JM_INNER_EQUI,
        JM_RANGE_LEFT => JM_LEFT_EQUI,
        JM_RANGE_SEMI => JM_SEMI_EQUI,
        JM_RANGE_ANTI => JM_ANTI_EQUI,
        _ => JM_RIGHT_EQUI,
    }
}

#[inline]
const fn clause_level_ok(is_pushed_down: bool, mode: u32) -> bool {
    mode == JM_SEMI_EQUI || is_pushed_down == (mode == JM_INNER_EQUI)
}

#[derive(Clone, Copy, Debug)]
struct Bound {
    col: u64,
    col_type: u32,
    of: u64,
    dim: i32,
    upper: bool,
    inc: bool,
}

fn period_dim_ok<H: JoinHost>(
    h: &H,
    sh: u64,
    ri: u64,
    col: u64,
    dim: i32,
) -> Result<Option<(usize, u32)>, H::Error> {
    if col == 0 || dim < 0 {
        return Ok(None);
    }
    let role = h.pg(AggJoinOp::ShapeRole as u32, sh, col, 0)?[0] as i32;
    if role != ROLE_FACT {
        return Ok(None);
    }
    let d = h.shape_dim(sh, dim as usize)?;
    let pm = period_mode(d.mode);
    if pm == 0 || d.nkeys != 0 {
        return Ok(None);
    }
    let ri_fl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[1];
    let is_pushed_down = ((ri_fl >> 2) & 1) != 0;
    if !clause_level_ok(is_pushed_down, d.mode) {
        return Ok(None);
    }
    Ok(Some((dim as usize, pm)))
}

pub(crate) fn place_period<H: JoinHost>(h: &H, sh: u64, ri: u64) -> Result<bool, H::Error> {
    let clause = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    if h.node_tag(clause)? != NTAG_OPEXPR {
        return Ok(false);
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
    let opno = oi[0] as u32;
    let holds = opno == OID_RANGE_CONTAINS_ELEM_OP;
    if !holds && opno != OID_RANGE_ELEM_CONTAINED_OP {
        return Ok(false);
    }
    let col = h.pg(
        AggJoinOp::PlainVar as u32,
        if holds { oi[3] } else { oi[2] },
        0,
        0,
    )?[0];
    let range = h.pg(
        AggJoinOp::PlainVar as u32,
        if holds { oi[2] } else { oi[3] },
        0,
        0,
    )?[0];
    if range == 0 {
        return Ok(false);
    }
    let rdim = h.pg(AggJoinOp::ShapeRole as u32, sh, range, 0)?[0] as i32;
    let Some((dim, pm)) = period_dim_ok(h, sh, ri, col, rdim)? else {
        return Ok(false);
    };
    let col_ty = (h.pg(AggJoinOp::VarInfo as u32, col, 0, 0)?[1] & 0xffff_ffff) as u32;
    let rng_ty = (h.pg(AggJoinOp::VarInfo as u32, range, 0, 0)?[1] & 0xffff_ffff) as u32;
    if range_of(col_ty).0 != rng_ty {
        return Ok(false);
    }
    let _ = h.ext(
        PER_EXT_SET_PERIOD,
        sh,
        ri,
        dim as i32,
        &[pm as u64, col, range, 0],
        &[],
        &mut [],
    )?;
    Ok(true)
}

fn bound_raises<H: JoinHost>(h: &H, root: u64, rel: u64, of: u64) -> Result<bool, H::Error> {
    if root == 0 {
        return Ok(h.pg(AggJoinOp::ExprRaisesAfter as u32, 0, of, 0)?[0] != 0);
    }
    let mut quals = 0u64;
    if rel != 0 {
        let r = h.pg(AggJoinOp::RelInfo as u32, rel, 0, 0)?;
        let kind = (r[0] & 0xff) as u32;
        let bri = r[2];
        if kind == RELOPT_KIND_BASEREL && h.pg(AggJoinOp::RinfosRaise as u32, root, bri, 0)?[0] == 0
        {
            quals = h.ext(PER_EXT_EXTRACT_QUALS, bri, 0, 0, &[], &[], &mut [])?[0];
        }
    }
    if quals != 0 {
        return Ok(h.ext(PER_EXT_EXTRACT_QUALS, root, of, 1, &[quals], &[], &mut [])?[0] != 0);
    }
    Ok(h.pg(AggJoinOp::ExprRaisesAfter as u32, root, of, 0)?[0] != 0)
}

fn bound_dim<H: JoinHost>(h: &H, root: u64, sh: u64, of: u64) -> Result<i32, H::Error> {
    let v = h.pg(AggJoinOp::PlainVar as u32, of, 0, 0)?[0];
    if v != 0 {
        let lvl = (h.pg(AggJoinOp::VarInfo as u32, v, 0, 0)?[1] >> 32) as u32;
        return Ok(if lvl == 0 {
            h.pg(AggJoinOp::ShapeRole as u32, sh, v, 0)?[0] as i32
        } else {
            -1
        });
    }
    if h.pg(AggJoinOp::ContainVolatile as u32, of, 0, 0)?[0] != 0
        || h.pg(AggJoinOp::PgexprPlanOk as u32, 0, of, 0)?[0] == 0
    {
        return Ok(-1);
    }
    let vars_list = h.ext(PER_EXT_PULL_VARS, of, 0, 0, &[], &[], &mut [])?[0];
    let vars = h.list_ptrs(vars_list)?;
    if vars.is_empty() {
        return Ok(-1);
    }
    let mut dim: i32 = -1;
    for rv in vars {
        let lvl = (h.pg(AggJoinOp::VarInfo as u32, rv, 0, 0)?[1] >> 32) as u32;
        let r = if lvl == 0 {
            h.pg(AggJoinOp::ShapeRole as u32, sh, rv, 0)?[0] as i32
        } else {
            -1
        };
        if r < 0 || (dim >= 0 && r != dim) {
            return Ok(-1);
        }
        let d_rel = h.shape_dim(sh, r as usize)?.rel_ptr;
        if d_rel != 0 && h.ext(PER_EXT_IN_TARGET, d_rel, rv, 0, &[], &[], &mut [])?[0] == 0 {
            return Ok(-1);
        }
        dim = r;
    }
    let d_rel = h.shape_dim(sh, dim as usize)?.rel_ptr;
    if bound_raises(h, root, d_rel, of)? {
        return Ok(-1);
    }
    Ok(dim)
}

fn bound_of<H: JoinHost>(h: &H, root: u64, sh: u64, ri: u64) -> Result<Option<Bound>, H::Error> {
    let clause = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    if h.node_tag(clause)? != NTAG_OPEXPR {
        return Ok(None);
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
    if (oi[1] & 0xffff_ffff) != 2 {
        return Ok(None);
    }
    let opno = oi[0] as u32;
    let l = oi[2];
    let r = oi[3];
    let lc = h.pg(AggJoinOp::PlainVar as u32, l, 0, 0)?[0];
    let rc = h.pg(AggJoinOp::PlainVar as u32, r, 0, 0)?[0];
    let (col, of, commuted) = if rc != 0
        && (h.pg(AggJoinOp::ShapeRole as u32, sh, rc, 0)?[0] as i32) == ROLE_FACT
    {
        (rc, if lc != 0 { lc } else { l }, true)
    } else if lc != 0 && (h.pg(AggJoinOp::ShapeRole as u32, sh, lc, 0)?[0] as i32) == ROLE_FACT {
        (lc, if rc != 0 { rc } else { r }, false)
    } else {
        return Ok(None);
    };
    let col_ty = (h.pg(AggJoinOp::VarInfo as u32, col, 0, 0)?[1] & 0xffff_ffff) as u32;
    let of_ty = h.pg(AggJoinOp::ExprType as u32, of, 0, 0)?[0] as u32;
    if col_ty != of_ty || range_of(col_ty).0 == 0 {
        return Ok(None);
    }
    let dim = bound_dim(h, root, sh, of)?;
    if dim < 0 {
        return Ok(None);
    }
    let strat = h.pg(
        AggJoinOp::BtreeStrategy as u32,
        opno as u64,
        col_ty as u64,
        if commuted { 1 } else { 0 },
    )?[0] as i32;
    let upper = strat == BT_LT || strat == BT_LE;
    let inc = strat == BT_LE || strat == BT_GE;
    if !upper && strat != BT_GT && strat != BT_GE {
        return Ok(None);
    }
    Ok(Some(Bound {
        col,
        col_type: col_ty,
        of,
        dim,
        upper,
        inc,
    }))
}

pub(crate) fn place_bound<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    ri: u64,
) -> Result<bool, H::Error> {
    let Some(b) = bound_of(h, root, sh, ri)? else {
        return Ok(false);
    };
    let Some((dim, _)) = period_dim_ok(h, sh, ri, b.col, b.dim)? else {
        return Ok(false);
    };
    let existing = if b.upper {
        h.shape_dim_key(sh, dim, 0)?.bound1_ri
    } else {
        h.shape_dim(sh, dim)?.bound0_ri
    };
    if existing != 0 {
        return Ok(false);
    }
    let _ = h.ext(
        PER_EXT_SET_BOUND,
        sh,
        ri,
        (dim as i32) | (if b.upper { 1 << 16 } else { 0 }),
        &[],
        &[],
        &mut [],
    )?;
    Ok(true)
}

fn try_pair_bounds<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    dim: usize,
    b0: u64,
    b1: u64,
) -> Result<bool, H::Error> {
    let d = h.shape_dim(sh, dim)?;
    if d.nkeys != 0 || b0 == 0 || b1 == 0 {
        return Ok(false);
    }
    let (Some(lo), Some(hi)) = (bound_of(h, root, sh, b0)?, bound_of(h, root, sh, b1)?) else {
        return Ok(false);
    };
    if !h.pg_equal(lo.col, hi.col)? {
        return Ok(false);
    }
    let (range_oid, ctor_oid) = range_of(lo.col_type);
    let flags_bits = (if lo.inc { 1 } else { 0 }) | (if hi.inc { 2 } else { 0 });
    let kexpr = h.ext(
        PER_EXT_BUILD_BOUNDS_RANGE,
        lo.of,
        hi.of,
        flags_bits,
        &[lo.col_type as u64, range_oid as u64, ctor_oid as u64],
        &[],
        &mut [],
    )?[0];
    if h.pg(AggJoinOp::PgexprPlanOk as u32, 0, kexpr, 0)?[0] == 0 {
        return Ok(false);
    }
    let first_rel = h.bms_read(d.rels_bms)?.first_member().unwrap_or(0);
    let pm = period_mode(d.mode);
    let _ = h.ext(
        PER_EXT_SET_PERIOD,
        sh,
        0,
        dim as i32,
        &[pm as u64, lo.col, first_rel as u64, kexpr],
        &[],
        &mut [],
    )?;
    Ok(true)
}

fn order_by_seen(items: &[u64], seen: &[u64]) -> Vec<u64> {
    if items.len() < 2 {
        return items.to_vec();
    }
    let mut out = Vec::with_capacity(items.len());
    for &ri in seen {
        if items.contains(&ri) {
            out.push(ri);
        }
    }
    out
}

pub(crate) fn make_periods<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    seen_list: u64,
) -> Result<bool, H::Error> {
    let nd = h.shape_hdr(sh)?.nd;
    let mut reordered = false;
    for i in 0..nd {
        let d = h.shape_dim(sh, i)?;
        let b0 = d.bound0_ri;
        let b1 = h.shape_dim_key(sh, i, 0)?.bound1_ri;
        let b0_not_pushed =
            b0 != 0 && ((h.pg(AggJoinOp::RinfoInfo as u32, b0, 0, 0)?[1] >> 2) & 1) == 0;
        let b1_not_pushed =
            b1 != 0 && ((h.pg(AggJoinOp::RinfoInfo as u32, b1, 0, 0)?[1] >> 2) & 1) == 0;
        let has_on = d.on_list != 0 || b0_not_pushed || b1_not_pushed;

        let mut range = 0u64;
        let mut on_items: Vec<u64> = Vec::new();
        if d.range_ri != 0 && has_on {
            range = d.range_ri;
            on_items = h.list_ptrs(d.on_list)?;
            let em = equi_mode(d.mode);
            let _ = h.ext(PER_EXT_UNPERIOD, sh, em as u64, i as i32, &[], &[], &mut [])?;
        }
        let mut lo = b0;
        let mut hi = b1;
        if d.on_list == 0 && range == 0 && try_pair_bounds(h, root, sh, i, b0, b1)? {
            lo = 0;
            hi = 0;
        }
        let _ = h.ext(
            PER_EXT_CLEAR_DIM_PERIOD_REFS,
            sh,
            0,
            i as i32,
            &[],
            &[],
            &mut [],
        )?;
        for ri in on_items {
            if h.ext(PER_EXT_CALL_PLACE, root, sh, 0, &[ri], &[], &mut [])?[0] == 0 {
                return Ok(false);
            }
        }
        for ri in [range, lo, hi] {
            if ri != 0 && h.ext(PER_EXT_CALL_PLACE, root, sh, 0, &[ri], &[], &mut [])?[0] == 0 {
                return Ok(false);
            }
        }
        reordered |= range != 0 || lo != 0 || hi != 0;
    }
    if reordered && seen_list != 0 {
        let seen = h.list_ptrs(seen_list)?;
        let resid = h.list_ptrs(h.shape_hdr(sh)?.resid_list)?;
        if resid.len() >= 2 {
            let ord = order_by_seen(&resid, &seen);
            let _ = h.ext(PER_EXT_SET_REORDERED_LIST, sh, 0, -1, &ord, &[], &mut [])?;
        }
        for i in 0..nd {
            let on = h.list_ptrs(h.shape_dim(sh, i)?.on_list)?;
            if on.len() >= 2 {
                let ord = order_by_seen(&on, &seen);
                let _ = h.ext(
                    PER_EXT_SET_REORDERED_LIST,
                    sh,
                    0,
                    i as i32,
                    &ord,
                    &[],
                    &mut [],
                )?;
            }
        }
    }
    Ok(true)
}
