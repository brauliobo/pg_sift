use super::*;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::host::invoke;
use crate::plan::host::pg::RelationPaths;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::format::{SummaryKeys, key_rows};
use crate::plan::scope::pg::{cat, nodes, store};
use crate::plan::scope::pg_leaf::PG_LOCK_ACCESS_SHARE;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::planning::planning;
use sift_pg_base::pg::tree::any_child;
use sift_pg_base::pg::{IndexRel, OpenRel};
use sift_pg_base::pg::{McxtOps, McxtRef, exprs};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    EquivalenceClass, EquivalenceMember, IndexOptInfo, Param, ParamKind, PlannerInfo, RTEKind, RelOptInfo, RelOptKind,
    Var,
};

/* ---- Route plan (`agg_plan_scope_route_plan.c`) ---- */
pub fn rescan_param(node: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    if node.cast::<Param>().is_some_and(|p| p.paramkind() != ParamKind::PARAM_EXTERN) {
        return Ok(true);
    }
    any_child(node, |child| rescan_param(Some(child)))
}

pub fn card_route_share_pg(relid: u32, is_table: bool, member_col: i32, row_share: f64) -> Result<f64, SiftError> {
    let vr =
        crate::plan::scope::pg::cat_ops::rel_card_view(u64::from(relid), is_table, member_col.max(0) as u64, false)?;
    let has_cs = vr[0] != 0 && (vr[0] & 1) != 0;
    let total_granules = vr[1] as u32;
    let total_live_rows = vr[2];
    let zov = f64::from_bits(vr[3]);
    let (est, wc) = card_route_share(has_cs, total_granules, total_live_rows, zov, row_share);
    if wc != RouteWhyCode::None {
        ROUTE_WHY.with(|c| c.set(wc as u8));
    }
    Ok(est)
}

pub fn route_exact_share_memo(
    ops: Option<&CSiftStoreOps>,
    relid: u32,
    is_table: bool,
    summary_oid: u32,
    ord: i32,
    k: &[i64],
) -> Result<f64, SiftError> {
    let cat_info = cat::tail::catalog_state()?;
    let inval = cat_info.2;
    let cid = cat_info.3 as u32;
    let memo = cat::tail::plan_memo_state()?;
    let (mut use_cache, mut cache_epoch, mut max_entries) = (false, 0u64, 0usize);
    if memo.0 != 0 {
        cache_epoch = memo.2;
        max_entries = guc_snapshot()?.3;
        use_cache = true;
        if let Some(ex) = route_exact_cache_get_rs(cache_epoch, max_entries, inval, cid, relid, summary_oid, ord, k) {
            return Ok(ex);
        }
    }
    let rel: *mut PgNode =
        invoke::caught!(crate::ile::keys_src::sift_agg_source_open, relid, is_table, 1, ptr::null_mut())?.cast();
    let summary = OpenRel::<IndexRel>::open(summary_oid, PG_LOCK_ACCESS_SHARE)?;
    let exact = sift_pg_base::pg::mcxt::with_current(|parent| -> Result<f64, SiftError> {
        let rcx = sift_pg_base::pg::PgMemCtx::growing(parent, c"sift route share")?;
        let Some(snapshot) = cat::tail::watched_snapshot()? else { return Ok(1.0) };
        let (index, snap_ref) = unsafe { (rel.cast::<sift_abi::HostRel>().as_ref(), &*snapshot.as_ptr()) };
        let Some(router) = store::build_router(ops, false, index, &summary, ord, Some(snap_ref), k, rcx.mcxt())? else {
            return Ok(1.0);
        };
        let store::RouterCounts { kept, total, .. } = store::router_counts(ops, unsafe { &*router.as_ptr() })?;
        Ok(if total > 0 && kept < total { kept as f64 / total as f64 } else { 1.0 })
    })?;
    drop(summary);
    invoke::caught!(crate::ile::keys_src::sift_agg_source_close, rel.cast(), is_table, 0)?;
    if use_cache {
        route_exact_cache_put_rs(cache_epoch, max_entries, inval, cid, relid, summary_oid, ord, k, exact);
    }
    Ok(exact)
}

pub fn route_share_summary(
    ops: Option<&CSiftStoreOps>,
    relid: u32,
    is_table: bool,
    summary_oid: u32,
    ord: i32,
    keys: NodeOpt<'_>,
    member_col: i32,
    join_share: f64,
) -> Result<f64, SiftError> {
    ROUTE_WHY.with(|c| c.set(0));
    ROUTE_USED_JOIN_SHARE.with(|c| c.set(false));
    let fl = store::capabilities(ops);
    if (fl & (1 | 2 | 8)) != (1 | 2 | 8) || relid == 0 {
        ROUTE_WHY.with(|c| c.set(1));
        return Ok(1.0);
    }
    let (ek_t, ek) = strip_relabel(crate::pg::p2u(keys.as_ptr()))?;
    let keys = if ek_t == 2
        && let [0, typid, datum, ..] = scope_pg::constant(ek, 0)?
    {
        route_keys_eval(typid as u32, datum)?
    } else {
        None
    };
    let cat_info = cat::tail::catalog_state()?;
    let inval = cat_info.2;
    let cid = cat_info.3 as u32;
    let active_snap = ((cat_info.3 >> 32) & 1) != 0;
    let jsbp = if join_share > 0.0 { (join_share.min(1.0) * 10000.0 + 0.5) as i32 } else { -1 };
    let (mut use_cache, mut cache_epoch, mut max_entries) = (false, 0u64, 0usize);
    if let Some(k_slice) = keys.as_deref() {
        let memo = cat::tail::plan_memo_state()?;
        if memo.0 != 0 {
            cache_epoch = memo.2;
            max_entries = guc_snapshot()?.3;
            use_cache = true;
            if let Some((cs, cw, cj)) = route_share_cache_get_rs(
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                member_col,
                k_slice,
                jsbp,
            ) {
                ROUTE_WHY.with(|c| c.set(cw));
                ROUTE_USED_JOIN_SHARE.with(|c| c.set(cj));
                return Ok(cs);
            }
        }
    }
    if let Some(k_slice) = keys.as_deref() {
        let n = k_slice.len();
        let vr = crate::plan::scope::pg::cat_ops::rel_card_view(u64::from(relid), is_table, 0, false)?;
        let has_v = vr[0] != 0;
        let n_scope = (vr[1] >> 32) as u32;
        let live_rows = vr[2];
        let (mut share, mut key_share, mut used_join) = (1.0f64, -1.0f64, false);
        if n > 0 && ord == 0 && has_v && n_scope > 0 && live_rows > 0 {
            let sr = unsafe { cat::tail::card_scope_rows(PgRef::from_raw(crate::pg::node_ptr(vr[0])), k_slice) };
            key_share = (sr / live_rows as f64).clamp(0.0, 1.0);
            share = card_route_share_pg(relid, is_table, member_col, key_share)?;
        } else if n > 0 && summary_oid != 0 && has_v && live_rows > 0 {
            let format = store::scope_ops(ops)?;
            if let Some(stats) = key_rows(format, SummaryKeys { relid, summary_oid, ord, keys: k_slice })? {
                key_share = (stats.rows as f64 / live_rows as f64).clamp(0.0, 1.0);
                share = card_route_share_pg(relid, is_table, member_col, key_share)?;
            } else if join_share > 0.0 {
                used_join = true;
                share = card_route_share_pg(relid, is_table, member_col, join_share)?;
            } else {
                used_join = true;
                ROUTE_WHY.with(|c| c.set(if ord != 0 { 6 } else { 2 }));
            }
        } else if n > 0 && join_share > 0.0 {
            used_join = true;
            share = card_route_share_pg(relid, is_table, member_col, join_share)?;
        } else {
            used_join = true;
            ROUTE_WHY.with(|c| {
                c.set(if n == 0 {
                    5
                } else if ord != 0 {
                    6
                } else {
                    2
                })
            });
        }
        if share >= 1.0 && key_share <= ROUTE_SHARE_MAX && n > 0 && summary_oid != 0 && active_snap {
            let exact = match store::share_estimate(ops, summary_oid, ord, k_slice)? {
                Some(estimate) => estimate,
                None => route_exact_share_memo(ops, relid, is_table, summary_oid, ord, k_slice)?,
            };
            if exact <= ROUTE_SHARE_MAX {
                share = exact;
                ROUTE_WHY.with(|c| c.set(0));
            }
        }
        if use_cache {
            let wc = ROUTE_WHY.with(Cell::get);
            route_share_cache_put_rs(
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                member_col,
                k_slice,
                jsbp,
                share,
                wc,
                used_join,
            );
        }
        ROUTE_USED_JOIN_SHARE.with(|c| c.set(used_join));
        return Ok(share);
    }
    ROUTE_USED_JOIN_SHARE.with(|c| c.set(true));
    if join_share > 0.0 { card_route_share_pg(relid, is_table, member_col, join_share) } else { Ok(1.0) }
}

pub extern "C" fn sift_agg_scope_plan_route_share(p: NodeOpt<'_>, join_share: f64) -> f64 {
    let Some(p) = p else { return 1.0 };
    let p = p.as_ptr().cast_const();
    unsafe {
        scope_pg_call(1.0, || {
            let plan = &*p.cast::<CAggPlan>();
            let r = plan.spec.route.cast::<CSiftAggScopeRoute>();
            if r.is_null() {
                return Ok(1.0);
            }
            let r_mut = &mut *r;
            if r_mut.share < 0.0 {
                let mut shares = [1.0f64; SIFT_AGG_SCOPE_ROUTES_MAX + 1];
                let mut ns = 1usize;
                shares[0] = route_share_summary(
                    plan.ops.cast::<CSiftStoreOps>().as_ref(),
                    plan.relid,
                    plan.is_table,
                    r_mut.summary_oid,
                    r_mut.ord,
                    PgRef::from_raw(r_mut.keys.cast()),
                    r_mut.member_col,
                    join_share,
                )?;
                let wc = ROUTE_WHY.with(Cell::get);
                let mut cur = r_mut.next;
                while !cur.is_null() && ns <= SIFT_AGG_SCOPE_ROUTES_MAX {
                    let nr = &*cur;
                    shares[ns] = if nr.share >= 0.0 {
                        nr.share
                    } else {
                        route_share_summary(
                            plan.ops.cast::<CSiftStoreOps>().as_ref(),
                            plan.relid,
                            plan.is_table,
                            nr.summary_oid,
                            nr.ord,
                            PgRef::from_raw(nr.keys.cast()),
                            nr.member_col,
                            -1.0,
                        )?
                    };
                    ns += 1;
                    cur = nr.next;
                }
                let (comb, out_wc) = combine_route_chain_shares(shares[0], wc, &shares[1..ns]);
                r_mut.share = comb;
                r_mut.why = route_why_text(out_wc).map_or(ptr::null(), CStr::as_ptr);
            }
            Ok(r_mut.share)
        })
    }
}

#[derive(Copy, Clone, Debug)]
struct RouteCand {
    route: CSiftAggScopeRoute,
    needs_join_share: bool,
}

use sift_pg_base::zero::FromZeros;

fn route_chain(
    cx: McxtRef<'_>,
    routes: impl DoubleEndedIterator<Item = CSiftAggScopeRoute>,
) -> Result<Option<&mut CSiftAggScopeRoute>, SiftError> {
    let mut head = None;
    for mut route in routes.rev() {
        route.next = head.map_or(ptr::null_mut(), ptr::from_mut);
        head = Some(cx.alloc(route)?);
    }
    Ok(head)
}

fn equal_att(root: PgRef<'_, PlannerInfo>, fact_rti: u32, att: i16, target_r: u32) -> Result<i16, SiftError> {
    for ec in root.eq_classes().of::<EquivalenceClass>() {
        if ec.ec_has_const() || ec.ec_has_volatile() {
            continue;
        }
        let (mut found_var, mut has_fact) = (None, false);
        for em in ec.ec_members().of::<EquivalenceMember>() {
            let Some(var) = em.em_expr().and_then(exprs::unrelabeled).and_then(PgRef::cast::<Var>) else {
                continue;
            };
            if !var.varnullingrels().is_empty() {
                continue;
            }
            if var.varno() as u32 == fact_rti && var.varattno() == att {
                has_fact = true;
            }
            if var.varno() as u32 == target_r {
                found_var = Some(var);
            }
        }
        if has_fact
            && let Some(var) = found_var
            && member_equality(p2u(ec.as_ptr()), var.vartype())?
        {
            return Ok(var.varattno());
        }
    }
    Ok(0)
}

fn dim_is_joined(root: PgRef<'_, PlannerInfo>, dim: PgRef<'_, RelOptInfo>) -> bool {
    dim.reloptkind() != RelOptKind::RELOPT_BASEREL
        || root.rte(dim.relid()).is_none_or(|rte| rte.rtekind() != RTEKind::RTE_RELATION)
}

fn fact_att_of(is_table: bool, index: Option<PgRef<'_, IndexOptInfo>>, fatt: i16) -> Option<i16> {
    if is_table {
        return Some(fatt);
    }
    let idx = index?;
    if i32::from(fatt) > idx.ncolumns() || fatt <= 0 {
        return None;
    }
    idx.key_columns().get((fatt - 1) as usize).map(|att| att as i16)
}

pub(crate) fn route_attach_impl(p: NodeOpt<'_>) -> Result<(), SiftError> {
    // SAFETY: `p` is a live `CAggPlan` built during planning.
    let (plan, fl) = unsafe {
        let plan = &mut *p.as_ptr().cast::<CAggPlan>();
        let fl = store::capabilities(plan.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref());
        (plan, fl)
    };
    if (guc_snapshot()?.0 & 1) == 0
        || !plan.spec.route.is_null()
        || plan.spec.ext.is_null()
        || !plan.spec.parts.is_empty()
        || (!plan.is_table && plan.index.is_null())
        || (fl & 64) == 0
    {
        return Ok(());
    }
    // SAFETY: `plan.spec.ext` is non-null and live for the query.
    let ext = unsafe { &mut *plan.spec.ext };
    if ext.quals_first {
        return Ok(());
    }
    // SAFETY: `plan.root`, `plan.rel`, `plan.index`, and `plan.dim_rels` are live planner nodes.
    unsafe {
        planning(plan.root.cast(), |query| {
            let root = query.root();
            let Some(fact_rel) = query.given::<RelOptInfo>(plan.rel.cast()) else {
                return Ok(());
            };
            let index = query.given::<IndexOptInfo>(plan.index.cast());
            let dim_rels = sift_pg_base::pg::borrow::PgListRef::<Node>::from_raw(plan.dim_rels.cast());
            let ndims = ext.ndims.max(0) as usize;
            let fact_rti = fact_rel.relid();
            let mut cands: Vec<RouteCand> = Vec::with_capacity(SIFT_AGG_SCOPE_ROUTES_MAX);
            let mut advice: Option<(PgRef<'_, RelOptInfo>, i16, i16)> = None;

            for d in 0..ndims {
                let Some(dim) = dim_rels.get(d).and_then(PgRef::cast::<RelOptInfo>) else { continue };
                let dim_is_base = dim.reloptkind() == RelOptKind::RELOPT_BASEREL;
                let nkeys = ext.dim[d].nkeys.max(0) as usize;
                for k in 0..nkeys {
                    let xd = ext.dim[d];
                    let fatt = xd.fatt[k] as i16;
                    if !routing_key_ok(
                        xd.mode == 1 || xd.mode == 3,
                        xd.fsrc[k] == 0,
                        xd.kx[k],
                        xd.kres[k],
                        xd.first_row,
                        xd.probed,
                    ) {
                        continue;
                    }
                    let Some(fa) = fact_att_of(plan.is_table, index, fatt) else { continue };
                    let kcol = xd.kcol[k];
                    let mut consider_one = |rel: PgRef<'_, RelOptInfo>, att: i16| -> Result<(), SiftError> {
                        let Some((ord, keys, summary)) = store::route_key(
                            plan.ops.cast::<CSiftStoreOps>().as_ref(),
                            root,
                            fact_rel,
                            rel,
                            index,
                            fa,
                            att,
                        )?
                        else {
                            return Ok(());
                        };
                        let has_rp = rescan_param(crate::pg::tagged(crate::pg::opt_abi(keys)))?;
                        let keys = crate::pg::opt_abi(keys);
                        plan.route_why = if has_rp { c"rescan_param".as_ptr() } else { ptr::null() };
                        if has_rp {
                            return Ok(());
                        }
                        let share = route_share_summary(
                            plan.ops.cast::<CSiftStoreOps>().as_ref(),
                            plan.relid,
                            plan.is_table,
                            summary,
                            ord,
                            keys,
                            i32::from(fatt),
                            -1.0,
                        )?;
                        let cand = RouteCand {
                            route: CSiftAggScopeRoute {
                                summary_oid: summary,
                                ord,
                                keys: keys.as_ptr().cast(),
                                dim: d as i32,
                                joined: dim_is_joined(root, dim),
                                once: xd.mode == 3,
                                _pad0: [0; 2],
                                member_col: i32::from(fatt),
                                _pad1: 0,
                                share,
                                why: route_why_text(ROUTE_WHY.with(Cell::get)).map_or(ptr::null(), CStr::as_ptr),
                                router: ptr::null(),
                                active_summary_oid: 0,
                                active_ord: 0,
                                kept: 0,
                                total: 0,
                                next: ptr::null_mut(),
                            },
                            needs_join_share: ROUTE_USED_JOIN_SHARE.with(Cell::get),
                        };
                        if xd.nkeys == 1 && xd.npay == 0 && ext.on[d].is_null() && xd.scope_summary_oid == 0 {
                            ext.dim[d].scope_summary_oid = summary;
                            ext.dim[d].scope_ord = ord;
                            ext.dim[d].scope_keys = keys.as_ptr().cast();
                        }
                        let mut sh = [0.0f64; SIFT_AGG_SCOPE_ROUTES_MAX];
                        let mut on = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                        let mut dup_idx = -1i32;
                        for (i, item) in cands.iter().enumerate() {
                            sh[i] = item.route.share;
                            on[i] = item.route.once;
                            if dup_idx < 0
                                && item.route.summary_oid == summary
                                && item.route.ord == ord
                                && expr_eq(PgRef::from_raw(item.route.keys.cast()), crate::pg::tagged(keys))?
                            {
                                dup_idx = i as i32;
                            }
                        }
                        let cur_len = cands.len();
                        let (ins, slot, new_len) = route_cand_insert_slot(
                            &sh[..cur_len],
                            &on[..cur_len],
                            dup_idx,
                            cand.route.share,
                            cand.route.once,
                        );
                        if ins != 0 {
                            if slot < cur_len {
                                cands[slot] = cand;
                            } else {
                                cands.push(cand);
                            }
                            cands.truncate(new_len);
                        }
                        Ok(())
                    };
                    if dim_is_base {
                        consider_one(dim, kcol)?;
                    } else {
                        for rti in dim.relids().iter() {
                            let Some(rel) = root.rel(rti as u32) else { continue };
                            let att = equal_att(root, fact_rti, fa, rti as u32)?;
                            if att != 0 {
                                consider_one(rel, att)?;
                            }
                        }
                    }
                    if cands.is_empty() && advice.is_none() && dim_is_base && nkeys == 1 {
                        advice = Some((dim, fa, kcol));
                    }
                }
            }

            if !cands.is_empty() {
                let n = cands.len();
                let mut sh = [0.0f64; SIFT_AGG_SCOPE_ROUTES_MAX];
                let mut on = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                let mut nj = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                let mut order = [0i32; SIFT_AGG_SCOPE_ROUTES_MAX];
                for i in 0..n {
                    sh[i] = cands[i].route.share;
                    on[i] = cands[i].route.once;
                    nj[i] = cands[i].needs_join_share;
                }
                let (comb, clear_why) = rank_and_combine_routes(&sh[..n], &on[..n], &nj[..n], &mut order[..n]);
                plan.route_why = ptr::null();
                let cx = McxtRef::from_raw(ptr::null_mut());
                let routes = order[..n].iter().map(|&idx| cands[idx as usize].route);
                if let Some(head) = route_chain(cx, routes)? {
                    head.share = comb;
                    if clear_why {
                        head.why = ptr::null();
                    }
                    plan.spec.route = ptr::from_mut(head).cast();
                }
                return Ok(());
            }

            if (fl & (128 | 4)) == (128 | 4) {
                for d in 0..ndims {
                    let Some(dim) = dim_rels.get(d).and_then(PgRef::cast::<RelOptInfo>) else { continue };
                    let xd = ext.dim[d];
                    if xd.nkeys <= 0 {
                        continue;
                    }
                    let fatt = xd.fatt[0] as i16;
                    if !routing_key_ok(
                        xd.mode == 1 || xd.mode == 3,
                        xd.fsrc[0] == 0,
                        xd.kx[0],
                        xd.kres[0],
                        xd.first_row,
                        xd.probed,
                    ) || !is_int_type(xd.ftype[0])
                    {
                        continue;
                    }
                    let Some(fa) = fact_att_of(plan.is_table, index, fatt) else { continue };
                    let format = store::scope_ops(plan.ops.cast::<CSiftStoreOps>().as_ref())?;
                    let mut fact = ScopePlan::new(format, root, fact_rel);
                    fact.index = index;
                    let routes = route_members(&fact, Some(dim), fa, SIFT_AGG_SCOPE_ROUTES_MAX)?;
                    if !routes.is_empty() {
                        let joined = dim_is_joined(root, dim);
                        let cx = McxtRef::from_raw(ptr::null_mut());
                        let nodes = routes.iter().map(|&(ord, summary_oid)| CSiftAggScopeRoute {
                            summary_oid,
                            ord,
                            dim: d as i32,
                            joined,
                            once: xd.mode == 3,
                            member_col: i32::from(fatt),
                            share: -1.0,
                            ..FromZeros::new_zeroed()
                        });
                        plan.spec.route = route_chain(cx, nodes)?.map_or(ptr::null_mut(), |h| ptr::from_mut(h).cast());
                        return Ok(());
                    }
                }
            }

            if let Some((dim, fa, kcol)) = advice {
                let _ = crate::plan::host::scope::summary::scope_index_advice(
                    p,
                    PgRef::from_raw(dim.as_ptr().cast()),
                    fa as u64,
                    kcol as u64,
                )?;
            }
            Ok(())
        })
    }
}

pub(crate) fn route_price_impl(p: NodeOpt<'_>, input_rows: f64) -> Result<(), SiftError> {
    route_attach_impl(p)?;
    // SAFETY: `p` is a live `CAggPlan`.
    let plan = unsafe { &mut *p.as_ptr().cast::<CAggPlan>() };
    if plan.spec.route.is_null() {
        return Ok(());
    }
    let rel_rows = f64::from_bits(scope_pg::relation_size(planner_node(&plan.rel.cast()))[0]);
    let elem_tups = (!plan.elem_rel.is_null())
        .then(|| Ok::<f64, SiftError>(f64::from_bits(scope_pg::relation_paths(planner_node(&plan.elem_rel.cast())).3)))
        .transpose()?;
    let js = route_price_join_share(input_rows, rel_rows, elem_tups);
    let rshare = sift_agg_scope_plan_route_share(p, js);
    let out_ref = unsafe { PgRef::<sift_pg_sys::pg::RelOptInfo>::from_raw(plan.out.cast()) };
    let normal = crate::plan::pb::rules::normal_cost_rs(crate::plan::pb::host_ref(out_ref), -1.0);
    let has_scope = out_ref.is_some_and(|rel| {
        RelationPaths::new(rel)
            .paths()
            .of::<sift_pg_sys::pg::Path>()
            .any(|path| nodes::is_scope_path(path) && (normal < 0.0 || path.total_cost() < normal))
    });
    if plan.spec.key_runs == 0.0 && !has_scope && rshare < plan.spec.key_share {
        plan.spec.key_share = rshare;
        plan.spec.key_runs = 1.0;
    }
    Ok(())
}

fn route_pack_inner(rt: &CSiftAggScopeRoute) -> Result<u64, SiftError> {
    let mut l = list_make1(cat::make_integer(rt.ord as i64 as u64)?)?;
    l = lappend(l, (rt.keys) as usize as u64)?;
    l = lappend(l, cat::boolean_node(u64::from(rt.once))? as usize as u64)?;
    l = lappend(l, cat::make_integer(rt.dim as i64 as u64)?)?;
    l = lappend(l, cat::boolean_node(u64::from(rt.joined))? as usize as u64)?;
    l = lappend(l, cat::make_integer(u64::from(rt.summary_oid))?)?;
    let sh_c = cat::make_const(u64::from(OID_FLOAT8), 0, 8, rt.share.to_bits(), 1, u64::MAX)?;
    l = lappend(l, crate::pg::p2u(sh_c.as_ptr()))?;
    if let Some(next) = unsafe { rt.next.as_ref() } {
        l = lappend(l, route_pack_inner(next)?)?;
    }
    Ok(l)
}

pub extern "C" fn sift_agg_scope_route_pack(r: Option<PgRef<'_, CSiftAggScopeRoute>>) -> NodeOpt<'static> {
    let r = r?;
    unsafe {
        let route = &*r.as_ptr();
        PgRef::from_raw(scope_pg_call(ptr::null_mut(), || Ok(u2p(route_pack_inner(route)?))))
    }
}

fn route_unpack_inner(l: u64, cx: McxtRef<'_>) -> Result<Option<&mut CSiftAggScopeRoute>, SiftError> {
    if l == 0 {
        return Ok(None);
    }
    let n = list_len(l)?;
    let route = cx.alloc(CSiftAggScopeRoute::new_zeroed())?;
    route.ord = nodes::integer_value(list_first(l)?)? as i32;
    route.keys = crate::pg::node_ptr(list_nth(l, 1)?).cast();
    route.once = nodes::boolean_value(list_nth(l, 2)?)? != 0;
    route.dim = nodes::integer_value(list_nth(l, 3)?)? as i32;
    route.joined = nodes::boolean_value(list_nth(l, 4)?)? != 0;
    route.summary_oid = if n > 5 { nodes::integer_value(list_nth(l, 5)?)? as u32 } else { 0 };
    route.share = if n > 6 { f64::from_bits(scope_pg::constant(list_nth(l, 6)?, 0)?[2]) } else { -1.0 };
    if n > 7 {
        route.next = route_unpack_inner(list_nth(l, 7)?, cx)?.map_or(ptr::null_mut(), ptr::from_mut);
    }
    Ok(Some(route))
}

pub extern "C" fn sift_agg_scope_route_unpack(l: NodeOpt<'_>) -> Option<PgRef<'static, CSiftAggScopeRoute>> {
    unsafe {
        PgRef::from_raw(scope_pg_call(ptr::null(), || {
            let r = route_unpack_inner(l.as_ptr() as u64, McxtRef::from_raw(ptr::null_mut()))?;
            Ok(r.map_or(ptr::null(), |r| ptr::from_mut(r).cast_const()))
        }))
    }
}
