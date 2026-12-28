use super::backend;
use super::backend::query;
use super::card::{CardQueryBuf, build_card_query, leaf_of, may_leak, strip_relabel};
use super::cost::{card_leaf_value_rs, card_mixed_groups_rs, card_ndistinct_stats_rs, leaf_stats};
use super::cost_share::stat_int_span_rs;
use super::qual_fuse::calendar_values_rs;
use super::{
    bms_is_member, list_len, list_nth, node_tag, pg_copy_object, pg_equal, pg_expr_mut, pg_lappend,
    pg_list_free, pg_list_make1,
};
use crate::plan::consts::{
    SCP_EQ, SCP_IN, SCP_RANGE, SIFT_CSTAT_HAS_MSTATS, SIFT_CSTAT_HAS_NDV, SIFT_CSTAT_HAS_RANGE,
    TAG_CONST, TAG_OPEXPR, TAG_VAR,
};
use crate::plan::cost::model::{SiftCardStatsView, SiftColCardStats};
use crate::plan::host::pg;
use core::ptr;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_cost::card_stats::{CARD_MAX_PREDS, card_ndv, card_ndv_multi};
use sift_cost::{card_modulo_groups, card_mstats_pg_fresh};
use sift_host::SiftError;
const F_INT2MOD: u64 = 155;
const F_INT4MOD: u64 = 156;
const F_INT8MOD: u64 = 945;
fn own_quals_sel(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    v_attno: i16,
) -> Result<f64, SiftError> {
    let rli = query::rel_lists(rel.cast());
    let baserestrict = rli.restrictions;
    let mut own: *mut sift_abi::PgNode = ptr::null_mut();
    for i in 0..list_len(baserestrict.cast()) {
        let ri = list_nth(baserestrict.cast(), i);
        let rii = query::restrict_info(ri.cast());
        let ex = backend::run::expression_vars(rii.clause.cast())?;
        let vars = ex;
        if list_len(vars.cast()) == 1 {
            let vi = query::var_info(list_nth(vars.cast(), 0).cast());
            if vi.attno as i16 == v_attno {
                own = pg_lappend(own, ri)?;
            }
        }
        let _ = pg_list_free(vars.cast());
    }
    let res = pg::clauselist_selectivity(root.cast(), own, 0, 0, core::ptr::null_mut());
    let _ = pg_list_free(own.cast());
    let sa = res?;
    Ok(sa)
}
fn leaf_values(cq: &CardQueryBuf, cs: &SiftColCardStats, leaf: i32) -> f64 {
    let (span, mut nd) = ((cs.max_i64 as f64) - (cs.min_i64 as f64) + 1.0, cs.ndv_est);
    for i in 0..cq.npreds {
        let p = &cq.preds[i];
        if p.col != leaf as u16 {
            continue;
        }
        if (p.kind == SCP_EQ || p.kind == SCP_IN) && !p.unknown_len {
            nd = nd.min(cq.val_offsets[i][1] as f64);
        } else if p.kind == SCP_RANGE && (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 {
            let lo = if p.has_lo {
                (p.lo as f64).max(cs.min_i64 as f64)
            } else {
                cs.min_i64 as f64
            };
            let hi = if p.has_hi {
                (p.hi as f64).min(cs.max_i64 as f64)
            } else {
                cs.max_i64 as f64
            };
            nd *= (hi - lo + 1.0).max(0.0) / span;
        }
    }
    nd
}
struct SpanGroupsArgs {
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    v_type: u32,
    v_attno: i16,
    e: *const sift_abi::PgNode,
    lo: i64,
    hi: i64,
    ndv: f64,
}
fn span_groups(
    SpanGroupsArgs {
        root,
        rel,
        v_type,
        v_attno,
        e,
        lo,
        hi,
        ndv,
    }: SpanGroupsArgs,
) -> Result<f64, SiftError> {
    let inf = if v_type == DATEOID {
        lo == i32::MIN as i64
            || lo == i32::MAX as i64
            || hi == i32::MIN as i64
            || hi == i32::MAX as i64
    } else {
        lo == i64::MIN || lo == i64::MAX || hi == i64::MIN || hi == i64::MAX
    };
    if inf {
        return Ok(-1.0);
    }
    let span = (hi as f64) - (lo as f64);
    let base_us = if v_type == DATEOID {
        (span + 1.0) * (USECS_PER_DAY as f64)
    } else {
        span
    };
    let n = calendar_values_rs(e, base_us * own_quals_sel(root, rel, v_attno)?)?;
    if n <= 0.0 {
        return Ok(-1.0);
    }
    Ok(if ndv >= 0.0 { n.min(ndv.max(1.0)) } else { n })
}
fn strip_other_vars(
    node: *mut sift_abi::PgNode,
    relid: u32,
    ok: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() || !*ok {
        return Ok(node.cast());
    }
    if node_tag(node.cast()) == TAG_VAR {
        let vi = query::var_info(node.cast());
        if vi.levelsup != 0 {
            *ok = false;
            return Ok(node.cast());
        }
        if vi.varno as u32 == relid {
            return pg_copy_object(node.cast_const().cast());
        }
        return Ok(crate::plan::host::pg::null_const(
            vi.typid,
            vi.typmod,
            vi.collation,
        )?);
    }
    pg_expr_mut(node.cast(), &mut |child| {
        strip_other_vars(child.cast(), relid, ok)
    })
}
fn calendar_groups(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    e: *const sift_abi::PgNode,
    dim_key_rels: *const sift_abi::PgBitmapset,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.cast());
    let relid = ri.relid as u32;
    let ex = backend::run::expression_vars(e.cast_mut().cast())?;
    let vars = ex;
    let mut v: *const sift_abi::PgNode = ptr::null();
    let mut other_rels: Vec<i32> = Vec::new();
    let mut ok = true;
    for i in 0..list_len(vars.cast()) {
        let x = list_nth(vars.cast(), i);
        let vi = query::var_info(x.cast());
        if vi.levelsup != 0 {
            ok = false;
            break;
        }
        if vi.varno as u32 == relid {
            if !v.is_null() && !pg_equal(v, x)? {
                ok = false;
                break;
            }
            v = x;
        } else {
            let r = vi.varno as i32;
            if !other_rels.contains(&r) {
                other_rels.push(r);
            }
        }
    }
    let _ = pg_list_free(vars.cast());
    if !ok || v.is_null() {
        return Ok(-1.0);
    }
    let vi = query::var_info(v.cast_mut().cast());
    let vtype = vi.typid as u32;
    let vattno = vi.attno as i16;
    if vtype != DATEOID && vtype != TIMESTAMPOID && vtype != TIMESTAMPTZOID {
        return Ok(-1.0);
    }
    let mut scale = 1.0f64;
    let mut cal_e = e;
    if !other_rels.is_empty() {
        let pi = query::planner_info(root);
        let simple_size = pi.array_size as i32;
        for &r in &other_rels {
            if r >= simple_size {
                return Ok(-1.0);
            }
            let pr = query::planner_rel(root, r as i64);
            if pr.is_null() {
                return Ok(-1.0);
            }
            if !bms_is_member(r, dim_key_rels) {
                let ori = query::rel_info(pr.cast());
                scale *= ori.rows.max(1.0);
            }
        }
        let mut strip_ok = true;
        cal_e = strip_other_vars(e.cast_mut().cast(), relid, &mut strip_ok)?.cast();
        if !strip_ok {
            return Ok(-1.0);
        }
    }
    let cs_opt = if !view.is_null() {
        let leaf = leaf_of(ix, relid, v.cast())?;
        let sv = unsafe { &*view };
        leaf_stats(sv, leaf)?
    } else {
        None
    };
    let g = match cs_opt {
        Some(cs) if (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 => span_groups(SpanGroupsArgs {
            root: root,
            rel: rel,
            v_type: vtype,
            v_attno: vattno,
            e: cal_e.cast(),
            lo: cs.min_i64,
            hi: cs.max_i64,
            ndv: if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                cs.ndv_est
            } else {
                -1.0
            },
        })?,
        _ => {
            if let Some((lo, hi, ndv, isdef)) = stat_int_span_rs(root, v, false)? {
                span_groups(SpanGroupsArgs {
                    root: root,
                    rel: rel,
                    v_type: vtype,
                    v_attno: vattno,
                    e: cal_e.cast(),
                    lo: lo,
                    hi: hi,
                    ndv: if isdef { -1.0 } else { ndv },
                })?
            } else {
                -1.0
            }
        }
    };
    Ok(if g > 0.0 { g * scale } else { -1.0 })
}
fn modulo_groups(
    rel: *const sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    e: *const sift_abi::PgNode,
    rows: f64,
) -> Result<f64, SiftError> {
    if node_tag(e.cast()) != TAG_OPEXPR {
        return Ok(-1.0);
    }
    let oi = query::tail::op_func_info(e.cast_mut().cast());
    if list_len(oi.args) != 2 || !matches!(oi.function, F_INT2MOD | F_INT4MOD | F_INT8MOD) {
        return Ok(-1.0);
    }
    let c = list_nth(oi.args, 1);
    if node_tag(c.cast()) != TAG_CONST {
        return Ok(-1.0);
    }
    let ci = query::const_info(c.cast());
    if ci.is_null != 0 {
        return Ok(-1.0);
    }
    let Some(m) = card_leaf_value_rs(ci.typid as u32, ci.integer) else {
        return Ok(-1.0);
    };
    if m == 0 {
        return Ok(-1.0);
    }
    let ri = query::rel_info(rel.cast_mut().cast());
    let leaf = leaf_of(ix, ri.relid as u32, list_nth(oi.args, 0).cast())?;
    let sv = unsafe { &*view };
    let Some(cs) = leaf_stats(sv, leaf)? else {
        return Ok(-1.0);
    };
    let values = if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
        card_ndv(cs.ndv_est, (sv.total_live_rows as f64).max(1.0), rows)
    } else {
        -1.0
    };
    Ok(card_modulo_groups(
        values,
        rows,
        (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0,
        cs.min_i64,
        m,
    ))
}
struct KeyGroupsArgs<'a0> {
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    cq: &'a0 CardQueryBuf,
    e: *const sift_abi::PgNode,
    rows: f64,
    dim_key_rels: *const sift_abi::PgBitmapset,
}
fn key_groups(
    KeyGroupsArgs {
        root,
        rel,
        ix,
        view,
        cq,
        e,
        rows,
        dim_key_rels,
    }: KeyGroupsArgs<'_>,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.cast());
    let relid = ri.relid as u32;
    let leaf = if !view.is_null() {
        leaf_of(ix, relid, e)?
    } else {
        -1
    };
    if leaf >= 0 {
        let sv = unsafe { &*view };
        if let Some(cs) = leaf_stats(sv, leaf)?
            && (cs.flags & SIFT_CSTAT_HAS_NDV) != 0
        {
            let vi = query::var_info(e.cast_mut().cast());
            let sel = own_quals_sel(root, rel, vi.attno as i16)?;
            return Ok(card_ndv(
                leaf_values(cq, cs, leaf),
                ((sv.total_live_rows as f64) * sel).max(1.0),
                rows,
            ));
        }
        return Ok(-1.0);
    }
    let g = calendar_groups(root, rel, ix, view, e, dim_key_rels)?;
    if g > 0.0 {
        return Ok(g.min(rows));
    }
    if !view.is_null() {
        modulo_groups(rel, ix, view, e.cast(), rows)
    } else {
        Ok(-1.0)
    }
}
fn mstats_pg_fresh(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    group_exprs: *const sift_abi::PgList,
    d: &[f64],
    rows: f64,
) -> Result<bool, SiftError> {
    if d.is_empty() || view.is_null() {
        return Ok(false);
    }
    let sv = unsafe { &*view };
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid as u32;
    let mut pg_est = Vec::with_capacity(d.len());
    for i in 0..d.len() {
        let expr = list_nth(group_exprs.cast(), i as i32);
        let stripped = strip_relabel(expr.cast())?;
        let leaf = leaf_of(ix, relid, stripped)?;
        let Some(cs) = leaf_stats(sv, leaf)? else {
            return Ok(false);
        };
        if (cs.flags & SIFT_CSTAT_HAS_MSTATS) == 0 {
            return Ok(false);
        }
        let one = pg_list_make1(expr)?;
        let res = pg::estimate_groups(root.cast(), one, rows);
        let _ = pg_list_free(one.cast());
        let eg = res?;
        pg_est.push(eg);
    }
    Ok(card_mstats_pg_fresh(
        ri.tuples,
        sv.total_live_rows,
        d,
        &pg_est,
    ))
}
pub fn card_groups_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    group_exprs: *const sift_abi::PgList,
    rows: f64,
) -> Result<f64, SiftError> {
    let nge = list_len(group_exprs.cast()) as usize;
    if may_leak(root, rel)? || nge > CARD_MAX_PREDS {
        return Ok(-1.0);
    }
    let ri = query::rel_info(rel.cast());
    let relid = ri.relid as u32;
    let mut dim_key_rels: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for i in 0..nge {
        let ex = backend::run::expression_vars((list_nth(group_exprs.cast(), i as i32)).cast())?;
        let vars = ex;
        let mut dim_only = !vars.is_null();
        for j in 0..list_len(vars.cast()) {
            let vi = query::var_info(list_nth(vars.cast(), j).cast());
            if vi.levelsup != 0 || vi.varno as u32 == relid {
                dim_only = false;
                break;
            }
        }
        if dim_only {
            for j in 0..list_len(vars.cast()) {
                let vi = query::var_info(list_nth(vars.cast(), j).cast());
                let ba = pg::bms_add_member(dim_key_rels.cast(), vi.varno as i64)?;
                dim_key_rels = ba.cast();
            }
        }
        let _ = pg_list_free(vars.cast());
    }
    let rli = query::rel_lists(rel.cast());
    let cq = if !view.is_null() {
        build_card_query(rli.restrictions, relid, ix)?
    } else {
        CardQueryBuf::new(1)
    };
    let mut d = vec![-1.0f64; nge];
    let mut known = 0usize;
    let res = (|| -> Result<(), SiftError> {
        for i in 0..nge {
            let stripped = strip_relabel((list_nth(group_exprs.cast(), i as i32)).cast())?;
            d[i] = key_groups(KeyGroupsArgs {
                root,
                rel,
                ix,
                view,
                cq: &cq,
                e: stripped,
                rows,
                dim_key_rels,
            })?;
            if d[i] >= 0.0 {
                known += 1;
            }
        }
        Ok(())
    })();
    if !dim_key_rels.is_null() {
        let _ = pg::bms_free(dim_key_rels.cast());
    }
    let _ = pg_list_free(cq.rest.cast());
    res?;
    if nge > 0 && known == 0 {
        return Ok(-1.0);
    }
    if known < nge {
        return card_mixed_groups_rs(root, group_exprs, &mut d, rows);
    }
    if mstats_pg_fresh(root, rel, ix, view, group_exprs, &d, rows)? {
        return Ok(-1.0);
    }
    if nge > 1 && card_ndistinct_stats_rs(rel) {
        let eg = pg::estimate_groups(root.cast(), group_exprs.cast_mut().cast(), rows)?;
        return Ok(card_ndv_multi(&d, rows, 0.0).min(eg));
    }
    Ok(if nge == 0 {
        1.0
    } else {
        card_ndv_multi(&d, rows, 0.0)
    })
}
