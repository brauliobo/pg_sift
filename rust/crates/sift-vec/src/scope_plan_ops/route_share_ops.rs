//! Additional safe-Rust planner and runtime engines for `route_plan.c`,
//! `cover.c`, `host.c`, and `path.c` to keep all C files ultra-thin.

use crate::cte_plan_ops::pg_host::PgAstHost;

use super::route_engine::ROUTE_SHARE_MAX;
use super::{SE_CONTAIN_VARS_LVL1, SE_CONTAIN_VOLATILE, ST_CONST, ScopeHostExt, is_int_type};

/// Extension opcodes for `route_plan.c` share summary (`run_route_share_summary`).
pub const RS_CHECK_OPS: u32 = 210;
pub const RS_EXTRACT_KEYS: u32 = 211;
pub const RS_CACHE_GET: u32 = 212;
pub const RS_CARD_STATS: u32 = 213;
pub const RS_CARD_ROUTE: u32 = 214;
pub const RS_EXACT_SHARE: u32 = 215;
pub const RS_CACHE_PUT: u32 = 216;
pub const RS_SET_WHY: u32 = 217;

/// Matches `sift_agg_scope_route_share_summary` in `src/agg/scope/route_plan.c`.
pub fn run_route_share_summary<H: PgAstHost>(
    h: &H,
    keys_expr: u64,
    ord: i32,
    join_share: f64,
) -> Result<f64, H::Error> {
    let _ = h.ext0(RS_SET_WHY, 0, 0, 0)?;
    let ops = h.ext0(RS_CHECK_OPS, 0, 0, 0)?;
    if ops[0] == 0 {
        let _ = h.ext0(RS_SET_WHY, 1, 0, 1)?;
        return Ok(1.0);
    }
    let has_summary = ops[1] != 0;
    let active_snap = ops[2] != 0;
    let jsbp = if join_share > 0.0 {
        (join_share.min(1.0) * 10_000.0 + 0.5) as i32
    } else {
        -1
    };
    let (_, ek) = h.strip_relabel(keys_expr)?;
    let n = if ek != 0 && h.stag(ek)? == ST_CONST && h.sconst(ek)?[0] == 0 {
        h.ext0(RS_EXTRACT_KEYS, ek, 0, 0)?[0] as i32
    } else {
        -1
    };
    let mut use_cache = false;
    if n >= 0 {
        let cg = h.ext0(RS_CACHE_GET, 0, 0, jsbp)?;
        use_cache = (cg[0] & 1) != 0;
        if (cg[0] & 2) != 0 {
            let _ = h.ext0(RS_SET_WHY, cg[2], cg[3], 2)?;
            return Ok(f64::from_bits(cg[1]));
        }
    }
    if n < 0 {
        let _ = h.ext0(RS_SET_WHY, 0, 1, 2)?;
        if join_share > 0.0 {
            let cr = h.ext0(RS_CARD_ROUTE, join_share.to_bits(), 0, 0)?;
            return Ok(f64::from_bits(cr[0]));
        }
        return Ok(1.0);
    }
    let mut share = 1.0f64;
    let mut key_share = -1.0f64;
    let mut used_join = false;
    let mut why_code: u64;
    let st = h.ext0(RS_CARD_STATS, 0, 0, ord)?;
    // st[0]: 1 = scope_rows, 2 = key_rows, 0 = none; st[1]: key_share bits
    if st[0] != 0 {
        key_share = f64::from_bits(st[1]);
        let cr = h.ext0(RS_CARD_ROUTE, key_share.to_bits(), 0, 0)?;
        share = f64::from_bits(cr[0]);
        why_code = cr[1];
    } else if n > 0 && join_share > 0.0 {
        used_join = true;
        let cr = h.ext0(RS_CARD_ROUTE, join_share.to_bits(), 0, 0)?;
        share = f64::from_bits(cr[0]);
        why_code = cr[1];
    } else {
        used_join = true;
        why_code = if n == 0 {
            5
        } else if ord != 0 {
            6
        } else {
            2
        };
        let _ = h.ext0(RS_SET_WHY, why_code, 0, 1)?;
    }
    if share >= 1.0 && key_share <= ROUTE_SHARE_MAX && n > 0 && has_summary && active_snap {
        let exact = f64::from_bits(h.ext0(RS_EXACT_SHARE, 0, 0, 0)?[0]);
        if exact <= ROUTE_SHARE_MAX {
            share = exact;
            why_code = 0;
            let _ = h.ext0(RS_SET_WHY, 0, 0, 1)?;
        }
    }
    if use_cache {
        let _ = h.ext(
            RS_CACHE_PUT,
            share.to_bits(),
            why_code,
            jsbp,
            &[],
            &[i32::from(used_join)],
            &mut [],
        )?;
    }
    let _ = h.ext0(RS_SET_WHY, why_code, u64::from(used_join), 3)?;
    Ok(share)
}

/// Extension opcodes for `cover.c` (`run_attach_cover_semi` + `run_cover_semi_rel_ok`).
pub const CV_REL_OK_INFO: u32 = 123;
pub const CV_ATTACH_INFO: u32 = 124;

/// Matches `cover_semi_rel_ok` in `src/agg/scope/cover.c`.
pub fn run_cover_semi_rel_ok<H: PgAstHost>(h: &H, root: u64, rel: u64) -> Result<bool, H::Error> {
    let r = h.ext0(CV_REL_OK_INFO, root, rel, 0)?;
    // r[0]: 1 = plain_rel && sec_ok, 2 = plain_rel && !sec_ok, 3 = subquery candidate, 0 = fail
    if r[0] == 1 {
        return Ok(true);
    }
    if r[0] != 3 {
        return Ok(false);
    }
    let sub = r[1];
    let br = r[2];
    if sub == 0
        || h.ext0(CV_REL_OK_INFO, sub, 0, 1)?[0] != 0
        || h.sexpr_bool(SE_CONTAIN_VOLATILE, sub, 0)?
        || h.sexpr_bool(SE_CONTAIN_VARS_LVL1, sub, 0)?
    {
        return Ok(false);
    }
    Ok(!h.sexpr_bool(SE_CONTAIN_VOLATILE, br, 0)?)
}

/// Matches `sift_agg_scope_attach_cover_semi` in `src/agg/scope/cover.c`.
pub fn run_attach_cover_semi<H: PgAstHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let r = h.ext0(CV_ATTACH_INFO, p, 0, 0)?;
    // r[0]: 0 = no folded/att (return true), 1 = invalid (return false), 2 = subquery, 3 = plain rel
    if r[0] == 0 {
        return Ok(true);
    }
    if r[0] == 1 {
        return Ok(false);
    }
    if r[0] == 2 {
        let sub = r[1];
        let br = r[2];
        let att = r[3] as i32;
        let te = h.ext0(CV_ATTACH_INFO, sub, 0, att)?;
        if te[0] == 0 {
            return Ok(false);
        }
        if br == 0 && att == 1 && h.ext0(CV_ATTACH_INFO, p, sub, -1)?[0] != 0 {
            return Ok(true);
        }
        let te_expr = h.snode(te[0], 11)?[0];
        let (ty, tm, co) = h.sexpr_type(te_expr)?;
        let _ = h.ext(
            CV_ATTACH_INFO,
            p,
            0,
            -2,
            &[],
            &[ty as i32, tm, co as i32],
            &mut [],
        )?;
        return Ok(true);
    }
    let _ = h.ext0(CV_ATTACH_INFO, p, 0, -3)?;
    Ok(true)
}

/// Extension opcodes for `host.c` (`run_route_same` + `run_scope_unread`).
pub const HO_ROUTE_NODE: u32 = 306;
pub const HO_UNREAD_RTABLE: u32 = 307;

/// Matches `sift_agg_scope_route_same` in `src/agg/scope/host.c`.
pub fn run_route_same<H: PgAstHost>(h: &H, mut a: u64, mut b: u64) -> Result<bool, H::Error> {
    while a != 0 && b != 0 {
        let na = h.ext0(HO_ROUTE_NODE, a, 0, 0)?;
        let nb = h.ext0(HO_ROUTE_NODE, b, 0, 0)?;
        if na[0] != nb[0] || (na[1] == 0) != (nb[1] == 0) {
            return Ok(false);
        }
        if na[1] != 0 && !h.sexpr_eq(na[1], nb[1])? {
            return Ok(false);
        }
        a = na[2];
        b = nb[2];
    }
    Ok(a == 0 && b == 0)
}

/// Matches `sift_agg_scope_unread` outer RTE + index scan loop.
pub fn run_scope_unread<H: PgAstHost>(h: &H, ps: u64) -> Result<u64, H::Error> {
    if h.ext0(HO_UNREAD_RTABLE, ps, 0, 0)?[0] == 0 {
        return Ok(0);
    }
    if super::rewrite_keyrels_host::run_stmt_has(h, ps, 0)? {
        return Ok(0);
    }
    let rtable = h.ext0(HO_UNREAD_RTABLE, ps, 0, 1)?[0];
    let nr = h.slist_len(rtable)?;
    for i in 0..nr {
        let rte = h.slist_nth(rtable, i)?;
        let ri = h.srte(rte, 0)?;
        let ri1 = h.srte(rte, 1)?;
        // RTE_RELATION == 5, RELKIND_RELATION == 'r' (114)
        if (ri[0] & 0xF) != 5 || ri1[1] != u64::from(b'r') {
            continue;
        }
        let relid = ri1[0];
        let has_scan = super::rewrite_keyrels_host::run_stmt_has(h, ps, 2)?;
        let res = h.ext(
            HO_UNREAD_RTABLE,
            ps,
            relid,
            2,
            &[],
            &[i32::from(has_scan)],
            &mut [],
        )?;
        if res[0] != 0 {
            return Ok(res[0]);
        }
    }
    Ok(0)
}

/// Matches `sift_agg_scope_alike` in `src/agg/scope/path.c`.
pub const PA_ALIKE_IO: u32 = 114;

pub fn run_scope_alike<H: PgAstHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    let r0 = h.ext0(PA_ALIKE_IO, a, b, 0)?;
    if r0[0] == 0 {
        return Ok(false);
    }
    // r0[1]: is_scan, r0[2]: list_a, r0[3]: list_b
    if r0[1] != 0 {
        let r1 = h.ext0(PA_ALIKE_IO, a, b, 1)?;
        return Ok(h.sexpr_eq(r0[2], r0[3])? && h.sexpr_eq(r1[0], r1[1])?);
    }
    h.sexpr_eq(r0[2], r0[3])
}

/// Pure integer type check re-exported for `route_plan.c` member routing.
pub const fn is_route_int_oid(t: u32) -> bool {
    is_int_type(t)
}
