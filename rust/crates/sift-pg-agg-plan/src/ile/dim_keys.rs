use super::key_rels::{Expr, Rel, Root};
use super::native;
use super::safety::{index_complete_impl, rel_security_ok_impl};
use crate::abi::consts::{
    BMS_SINGLETON, BTREE_AM_OID, JOIN_SEMI, RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION,
    SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR,
};
use crate::hooks::{
    pg_fields, pg_special_vars, sift_rs_dim_key_path_cost, sift_rs_dim_sample_cutoff, sift_rs_dim_sample_params,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_ALT_SUBPLAN, TAG_CONST, TAG_INDEX_ONLY_SCAN, TAG_INDEX_PATH, TAG_INDEX_SCAN, TAG_PARAM, TAG_PLACEHOLDER_VAR,
    TAG_SEQ_SCAN, TAG_SUBPLAN, TAG_VAR, expr_type, list_append, list_first, list_nth, node_tag, nodes_equal,
    opexpr_binary, pg_globals, u64_ptr,
};
use crate::pg::{planner_list, planner_node};
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::star::SAGG_J_ANTI_EQUI;
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::consts::JOIN_INNER;
use crate::plan::host::client::bitmap;
use crate::plan::host::pg as host_pg;
use crate::plan::host::pg::RelationPaths;
use crate::plan::pb::read_plan::enabled_dim_price;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::abi::consts::SAGG_J_SEMI_EQUI;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, PgBox, RelFields, planner};
use sift_pg_bm25::planner_maintenance::plan::bm25_scans_only;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
const DIM_TAG_BITMAP_HEAP_SCAN: i32 = 80;
const DIM_TAG_SUBQUERY_SCAN: i32 = 81;
const DIM_TAG_AGG: i32 = 82;
const DIM_TAG_UNIQUE: i32 = 83;
const DIM_TAG_SORT: i32 = 84;
const DIM_TAG_MATERIAL: i32 = 85;
const DIM_TAG_LIMIT: i32 = 86;
const DIM_TAG_HASH: i32 = 87;
const DIM_TAG_APPEND: i32 = 88;
const TAG_HASH_JOIN: i32 = 89;
const TAG_MERGE_JOIN: i32 = 90;
const TAG_NEST_LOOP: i32 = 91;
fn fact_key_list(fact: Rel<'_>, attno: i16) -> Result<Expr<'_>, SiftError> {
    for cl in fact.baserestrictinfo().of::<sys::RestrictInfo>().filter_map(PgRef::clause) {
        let Some(sa) = cl.cast::<sys::ScalarArrayOpExpr>() else {
            continue;
        };
        let args = sa.args();
        if !sa.use_or() || args.len() != 2 {
            continue;
        }
        let Some(v) = args.get(0).and_then(PgRef::cast::<sys::Var>) else {
            continue;
        };
        let Some(arr) = args.get(1) else {
            continue;
        };
        if (arr.cast::<sys::Const>().is_some_and(|c| !c.constisnull())
            || arr.cast::<sys::Param>().is_some_and(|p| p.paramkind() == sys::ParamKind::PARAM_EXTERN))
            && v.varno() as u32 == fact.relid()
            && v.varattno() == attno
            && v.varlevelsup() == 0
            && sa.inputcollid() == v.varcollid()
            && sa.opno() == native::type_cache_raw(u64::from(v.vartype()))?[5] as u32
        {
            return Ok(Some(cl));
        }
    }
    Ok(None)
}
fn serial_plan(p: PgRef<'_, sys::Path>) -> Result<bool, SiftError> {
    let pw = native::path_facts_raw(p.as_ptr())?;
    Ok((pw[0] & 3) == 0)
}
fn cheapest_index_path<'a>(
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'a, sys::RelOptInfo>,
    best: PgRef<'a, sys::Path>,
    extra: f64,
    choose: impl FnOnce(PgRef<'_, sys::Path>),
) -> Result<(), SiftError> {
    let bw = native::path_facts_raw(best.as_ptr())?;
    let mut cost = f64::from_bits(bw[4]);
    let g = pg_globals()?;
    let pg17_all_dis = (bw[0] & 4) != 0 && !g.enable_indexscan && !g.enable_bitmapscan && !g.enable_indexonlyscan;
    let used_pg17_dis = planner::add_index_paths(root, rel, pg17_all_dis)?;
    if used_pg17_dis {
        cost = f64::from_bits(bw[2]);
    }
    RelationPaths::inspect(rel, |lists| {
        let mut found = best;
        for p in lists.paths().of::<sys::Path>() {
            let pw = native::path_facts_raw(p.as_ptr())?;
            let p_cost = f64::from_bits(pw[4]);
            if (pw[0] & 3) == 0 && (!serial_plan(found)? || p_cost + extra < cost) {
                found = p;
                cost = p_cost + extra;
            }
        }
        if found.as_ptr() != best.as_ptr() {
            let fw = native::path_facts_raw(found.as_ptr())?;
            let mut sc = f64::from_bits(fw[1]);
            let mut tc = f64::from_bits(fw[4]);
            if used_pg17_dis {
                let dc = f64::from_bits(fw[3]);
                sc += dc;
                tc += dc;
            }
            sc += extra;
            tc += extra;
            planner::set_costs(found, sc, tc);
        }
        choose(found);
        Ok(())
    })
}
fn indexed_tbl(root: Root<'_>, rel: Rel<'_>) -> bool {
    rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL
        && !rel.indexlist().is_empty()
        && root.rte(rel.relid()).is_some_and(|rte| rte.rtekind() == sys::RTEKind::RTE_RELATION && !rte.inh())
}
pub fn sift_agg_dim_path<'a>(
    root_ref: Root<'_>,
    fact: Rel<'_>,
    dim_ref: Rel<'a>,
    mode: u32,
    keys: &[(i16, Expr<'_>)],
    choose: impl FnOnce(PgRef<'_, sys::Path>),
) -> Result<(), SiftError> {
    let root = root_ref.as_ptr().cast::<sift_abi::HostPlannerInfo>();
    let dim: *mut sift_abi::HostRelOptInfo = dim_ref.as_ptr().cast();
    unsafe {
        let d2 = native::rel_facts_raw(dim)?;
        let cheapest = dim_ref.cheapest_total_path().ok_or_else(|| SiftError::invariant("dimension has no path"))?;
        let dw = native::rel_info_raw(dim as *mut _)?;
        let rte = native::rte_ptr(root as *mut _, dw[0])?;
        let rfl = native_ast::rte_flags(rte.cast())?;
        RelationPaths::inspect(dim_ref, |lists| -> Result<_, SiftError> {
            let mut cheapest = cheapest;
            for p in lists.paths().of::<sys::Path>() {
                if serial_plan(p)? && (!serial_plan(cheapest)? || p.total_cost() < cheapest.total_cost()) {
                    cheapest = p;
                }
            }
            let mut best = cheapest;

            if node_tag(Some(best.node())) == TAG_INDEX_PATH
                && (dw[3] & 1) != 0
                && (rfl & 0xff) as u32 == RTE_RELATION
                && ((rfl >> 16) & 1) == 0
                && ((rfl >> 18) & 1) == 0
                && d2[5] == 0
                && matches!(((rfl >> 8) & 0xff) as u32, RELKIND_RELATION | RELKIND_MATVIEW)
            {
                let seq = planner::seqscan_path(root_ref, dim_ref)?;
                if planner::costs_less(planner::live(seq)?, cheapest)? {
                    best = planner::live(seq)?;
                }
            }

            if bm25_scans_only(best.node())?
                || !indexed_tbl(root_ref, dim_ref)
                || !matches!(mode, SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI)
            {
                choose(best);
                return Ok(());
            }
            let g = pg_globals()?;
            let mut conds = PgListRef::NIL;
            for &(pa, key) in keys {
                if pa == 0 {
                    continue;
                }
                let Some(var) = key.and_then(PgRef::cast::<sys::Var>) else {
                    continue;
                };
                let kk = var.node().as_ptr().cast::<sift_abi::PgNode>().cast_const();
                let sa = fact_key_list(fact, pa)?.as_ptr().cast::<sift_abi::PgNode>().cast_const();
                if sa.is_null() {
                    continue;
                }
                let sa_args = u64_ptr::<PgNode>(native_ast::scalar_args(sa.cast()));
                let col = list_first(planner_list(&sa_args.cast())).as_ptr().cast::<sift_abi::PgNode>();
                let arr_node = list_nth(planner_list(&sa_args.cast()), 1).as_ptr().cast::<sift_abi::PgNode>();
                if pg_fields::var_type(planner_node(&kk.cast_mut().cast()))
                    != pg_fields::var_type(planner_node(&col.cast()))
                    || pg_fields::var_collation(planner_node(&kk.cast_mut().cast()))
                        != pg_fields::var_collation(planner_node(&col.cast()))
                {
                    continue;
                }
                let pair =
                    native::expression_ptr(sift_pg_base::pg::exprs::copy(var.node())?.as_ptr().cast(), 13, arr_node)?;
                let c = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
                let cond = native::change_ptr(root, 8, c, 0)?;
                if node_tag(planner_node(&arr_node)) == TAG_PARAM {
                    conds = list_append(conds, PgRef::from_raw(cond.cast()))?;
                    continue;
                }
                let arr_d = leaf::constant_value(arr_node)?;
                let keys = super::inset::array(arr_d)?;
                let count = planner::array_len(keys)?;
                let nd = planner::known_distinct_values(root_ref, var.node(), true)?;
                if nd > 0.0 && f64::from(count) <= nd * 0.5 {
                    conds = list_append(conds, PgRef::from_raw(cond.cast()))?;
                } else if nd == 0.0
                    && g.enable_indexscan
                    && d2[5] == 0
                    && rel_security_ok_impl(crate::pg::required_node(&root.cast())?, planner_node(&dim.cast()))?
                {
                    let relid = pg_fields::relid(planner_node(&rte.cast())) as u32;
                    let cutoff = sift_rs_dim_sample_cutoff(f64::from_bits(dw[4]));
                    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(dim as *mut _)?[0]);
                    let kk_att = ((pg_fields::var_info(planner_node(&kk.cast_mut().cast())) >> 16) & 0xffff) as i16;
                    let kk_coll = pg_fields::var_collation(planner_node(&kk.cast_mut().cast())) as u32;
                    let sa_opno = native_ast::scalar_op(sa.cast()) as u32;
                    let sa_coll = native_ast::scalar_collation(sa.cast()) as u32;
                    for ix in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>((ixs).cast()) {
                        let ix3 = native::index_info_raw(ix as *mut _)?;
                        let ix5 = native::index_facts_raw(ix)?;
                        if ix3[0] != u64::from(BTREE_AM_OID) || !index_complete_impl(planner_node(&ix))? {
                            continue;
                        }
                        let (ic0, opf0) = (*u64_ptr::<u32>(ix5[5]), *u64_ptr::<u32>(ix5[4]));
                        if (ix3[3] as i64 as i16) != kk_att
                            || ic0 != kk_coll
                            || native_ast::strategy(u32::from(sa_opno), u32::from(opf0))? as i32
                                != BTEQUAL_STRATEGY_NUMBER
                        {
                            continue;
                        }
                        let is_uniq_1 = (ix5[0] & 1) != 0 && ix5[1] == 1;
                        let entries = if count > 0 && !is_uniq_1 {
                            let (mut samples, mut lim) = (0i32, 0.0f64);
                            sift_rs_dim_sample_params(count, cutoff, &mut samples, &mut lim);
                            planner::sampled_entries(
                                relid,
                                ix3[1] as u32,
                                keys,
                                sa_opno,
                                sa_coll,
                                cutoff,
                                samples,
                                lim,
                            )?
                        } else {
                            f64::from(count)
                        };
                        if entries < cutoff {
                            let ipw = native::copy_index_raw(ix, 4, cond, root.cast(), entries.to_bits())?;
                            let ip = u64_ptr::<c_void>(ipw[0]);
                            let per_tup = f64::from_bits(ipw[1]);
                            let pinfo = native::path_facts_raw(ip)?;
                            let ix_rel_pages = native::rel_info_raw((ix5[6]) as *mut _)?[1] as u32;
                            let cold =
                                crate::plan::pb::core::sift_agg_cold_share(f64::from(ix_rel_pages + (ix3[2] as u32)));
                            let new_tot = sift_rs_dim_key_path_cost(
                                f64::from_bits(pinfo[1]),
                                f64::from_bits(pinfo[4]),
                                entries,
                                g.cpu_tuple_cost,
                                per_tup,
                                cold,
                            );
                            planner::set_costs(planner::live(ip)?, f64::from_bits(pinfo[1]), new_tot);
                            let path = Some(best);
                            if new_tot < enabled_dim_price(Some(root_ref), path, false, 0, None)? {
                                best = planner::live(ip)?;
                            }
                        }
                    }
                }
            }
            if conds.is_empty() {
                choose(best);
                return Ok(());
            }
            let rr = native::copy_index_ptr(dim, 3, conds.as_ptr(), root.cast(), 0)?;
            cheapest_index_path(root_ref, planner::live(rr)?, best, 0.0, choose)
        })
    }
}
fn foreign_walk(n: PgRef<'_, sift_pg_sys::Node>) -> Result<bool, SiftError> {
    match node_tag(planner_node(&n.as_ptr().cast())) {
        TAG_PARAM => return Ok(n.cast::<sys::Param>().is_some_and(|p| p.paramkind() != sys::ParamKind::PARAM_EXTERN)),
        TAG_SUBPLAN | TAG_ALT_SUBPLAN | TAG_PLACEHOLDER_VAR => return Ok(true),
        _ => {}
    }
    sift_pg_base::pg::tree::any_child(n, foreign_walk)
}
fn keyed_attribute(sh: &CSiftAggJoinShape, jd: &CSiftAggJoinDim) -> Result<Option<i16>, SiftError> {
    if jd.nkeys != 1 || jd.null_safe[0] || !jd.kexpr[0].is_null() || jd.lateral {
        return Ok(None);
    }
    if bitmap(jd.rels).membership() != BMS_SINGLETON {
        return Ok(None);
    }
    if (native::rel_info_raw(jd.rel as *mut _)?[3] & 1) == 0 {
        return Ok(None);
    }
    let Some(var) = crate::plan::join::pg::opt_ref_cast(crate::plan::join::pg::dim_probe(&jd, 0))
        .and_then(crate::plan::bridge::ast_helpers::plain_var)
    else {
        return Ok(None);
    };
    let fact_id = native::rel_info_raw(sh.fact as *mut _)?[0] as u32;
    Ok((var.varno() as u32 == fact_id).then(|| var.varattno()))
}
pub(crate) fn dimension_paths<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    lists: &'a RelationPaths<'_>,
    sources: &'a [Option<RelationPaths<'_>>; 2],
    left: PgRef<'a, sys::Path>,
    right: PgRef<'a, sys::Path>,
    inner: bool,
) -> Result<(Vec<PgRef<'a, sys::Path>>, usize), SiftError> {
    let joined = lists.relation();
    let mut candidates: Vec<_> = lists.paths().of::<sys::Path>().filter(|p| p.param_info().is_none()).collect();
    let native = candidates.len();
    if inner && planner::nestloop_allowed(joined) {
        for ((outer, inner), source) in [(left, right), (right, left)].into_iter().zip(sources) {
            candidates.push(planner::nestloop_path(root, joined, outer, inner)?);
            let (Some(outer_rel), Some(source)) = (outer.parent(), source) else { continue };
            for path in source.paths().of::<sys::Path>() {
                if let Some(param) = path.param_info()
                    && (path.cast::<sys::IndexPath>().is_some() || path.cast::<sys::BitmapHeapPath>().is_some())
                    && param.ppi_req_outer().is_subset(outer_rel.relids())
                {
                    candidates.push(planner::nestloop_path(root, joined, outer, path)?);
                }
            }
        }
    }
    Ok((candidates, native))
}
pub fn sift_agg_dim_keys_join(live_root: Root<'_>, s: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    unsafe {
        let root = live_root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
        if !s.elem.is_null() {
            return Ok(());
        }
        let nd = s.nd.clamp(0, 16) as usize;
        for d in 0..nd {
            if !matches!(s.dim[d].mode, SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI) {
                return Ok(());
            }
        }
        for d in 0..nd {
            let jd = s.dim[d];
            let Some(probe_att) = keyed_attribute(s, &jd)? else { continue };
            let (jd_path, jd_rel) = (planner::live::<sys::Path, _>(jd.path)?, planner::live(jd.rel)?);
            if crate::pg::node_ptr(native::path_facts_raw(jd.path)?[7]) != jd.rel.cast()
                || bm25_scans_only(jd_path.node())?
                || !indexed_tbl(live_root, jd_rel)
            {
                continue;
            }

            let mut best_e: Option<usize> = None;
            let mut best_rows = 0.0f64;
            for e in 0..nd {
                if e == d {
                    continue;
                }
                let je = &s.dim[e];
                if (je.mode == SAGG_J_INNER_EQUI || je.mode == SAGG_J_SEMI_EQUI)
                    && let Some(e_att) = keyed_attribute(s, je)?
                {
                    let erows = f64::from_bits(native::rel_info_raw(je.rel as *mut _)?[5]);
                    if e_att == probe_att && (best_e.is_none() || erows < best_rows) {
                        best_e = Some(e);
                        best_rows = erows;
                    }
                }
            }
            let Some(be) = best_e else { continue };
            let from = s.dim[be].rel;
            let fk = s.dim[be].key[0];
            let dk = jd.key[0];
            let dk_t = pg_fields::var_type(planner_node(&dk.cast_mut().cast())) as u32;
            let dk_c = pg_fields::var_collation(planner_node(&dk.cast_mut().cast())) as u32;
            let fk_t = pg_fields::var_type(planner_node(&fk.cast_mut().cast())) as u32;
            let fk_c = pg_fields::var_collation(planner_node(&fk.cast_mut().cast())) as u32;
            let arr = native_ast::array_type(u32::from(dk_t))? as u32;
            // SAFETY: the planner state and the key are live.
            let key = planner::live(dk)?;
            let ndist = planner::known_distinct_values(live_root, key, false)?;
            if arr == 0 || fk_t != dk_t || fk_c != dk_c || best_rows > ndist * 0.5 {
                continue;
            }
            let fw = native::rel_info_raw(from as *mut _)?;
            let f2 = native::rel_facts_raw(from)?;
            let entry = live_root.rte(fw[0] as u32);
            let mut own = PgBox::copy_of(entry.ok_or_else(|| SiftError::invariant("the planner has no such entry"))?)?;
            let rte = ptr::from_mut(&mut *own).cast::<PgNode>();
            let rfl = native_ast::rte_flags(rte.cast())?;
            if (rfl & 0xff) as u32 != RTE_RELATION || ((rfl >> 16) & 1) != 0 || ((rfl >> 17) & 1) != 0 || f2[5] != 0 {
                continue;
            }
            let fbr = u64_ptr::<c_void>(fw[6]);
            let mut quals = PgListRef::NIL;
            let mut ok = true;
            for item in crate::plan::host::client::list_ptrs(fbr.cast()) {
                let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
                let c = host_pg::ast_copy(cl.cast())?;
                let c_ref = planner::live(c)?;
                if foreign_walk(c_ref)? || native_ast::volatile(c.cast())? != 0 {
                    ok = false;
                    break;
                }
                leaf::change_vars(c, fw[0], 1)?;
                quals = list_append(quals, Some(c_ref))?;
            }
            if !ok {
                continue;
            }
            let fk_att = ((pg_fields::var_info(planner_node(&fk.cast_mut().cast())) >> 16) & 0xffff) as i16;
            let fk_tm = native_ast::typmod(fk.cast())?;
            let mv = native::var_ptr(1, i64::from(fk_att) as u64, u64::from(fk_t), fk_tm, u64::from(fk_c), 0)?;
            let te = native::state_target(mv, 8, 1, c"key", 0)?;
            let qn = if quals.is_empty() { 0 } else { native_ast::explicit(quals.as_ptr().cast())? };
            let tl = list_append(PgListRef::NIL, Some(te.node()))?;
            let perms = planner::copied_permissions(live_root, own.view())?;
            if !perms.is_null() {
                own.perminfoindex = 1;
            }
            let rte = own.into_raw().cast::<PgNode>();
            let (rte_ref, perms_ref) = (PgRef::from_raw(rte), PgRef::from_raw(perms.cast()));
            let q = single_rel_query_impl(rte_ref, perms_ref, qn, tl)?;
            let sub = planner::plan_subquery(live_root, q, c"keys")?;
            let kp = planner::final_path(sub, false)?.map_or(ptr::null_mut(), |path| path.as_ptr());
            let kpw = native::path_facts_raw(kp)?;
            let kp_tot = f64::from_bits(kpw[4]);
            let kp_rows = f64::from_bits(kpw[5]);
            let eq_opr = crate::pg::node_ptr(native::type_cache_raw(u64::from(dk_t))?[5]);
            let prm = planner::output_param(live_root, arr, dk_c)?;
            let sa_args = native::expression_ptr(host_pg::ast_copy(dk.cast_mut().cast())?, 13, prm)?;
            let sa = native::copy_index_ptr(eq_opr, 2, u64::from(dk_c), sa_args, 0)?;
            let cond = list_append(PgListRef::NIL, PgRef::from_raw(native::change_ptr(root, 8, sa, 0)?.cast()))?;
            let rr = native::copy_index_ptr(jd.rel, 3, cond.as_ptr(), root.cast(), 0)?;
            let jd_rows = f64::from_bits(native::rel_info_raw(jd.rel as *mut _)?[5]);
            let est = native::clamp_rows(jd_rows.min(kp_rows * jd_rows / ndist));
            // SAFETY: the planner state and relation copy are live.
            let keyed = planner::live(rr)?;
            planner::set_rows(keyed, est);
            cheapest_index_path(live_root, keyed, jd_path, kp_tot, |p| {
                if p.as_ptr() != jd.path.cast() {
                    planner::set_subroot(keyed, sub);
                    s.dim[d].path = p.as_ptr().cast();
                }
            })?;
        }
        Ok(())
    }
}
pub fn sift_agg_dim_keys_plan(root: Root<'_>, dim_paths: PgListRef<'_, sys::Path>) -> Result<(), SiftError> {
    for path in dim_paths.iter().flatten() {
        let Some(rel) = path.parent() else {
            continue;
        };
        if rel.rtekind() != sys::RTEKind::RTE_RELATION {
            continue;
        }
        let Some(subroot) = rel.subroot() else {
            continue;
        };
        let restrictions = rel.baserestrictinfo();
        let param = restrictions
            .get(restrictions.len().saturating_sub(1))
            .and_then(PgRef::cast::<sys::RestrictInfo>)
            .and_then(PgRef::clause)
            .and_then(PgRef::cast::<sys::ScalarArrayOpExpr>)
            .and_then(|op| op.args().get(1))
            .and_then(PgRef::cast::<sys::Param>)
            .ok_or_else(|| SiftError::invariant("dimension key has no array parameter"))?;
        planner::add_array_init_plan(root, subroot, param)?;
    }
    Ok(())
}
fn find_tlist_expr(plan: PgRef<'_, sys::Plan>, e: Expr<'_>) -> Result<Option<i32>, SiftError> {
    for (i, te) in plan.targetlist().iter().enumerate() {
        let Some(te) = te.and_then(PgRef::cast::<sys::TargetEntry>) else {
            continue;
        };
        if nodes_equal(te.expr(), e)? {
            return Ok(Some(i as i32 + 1));
        }
    }
    Ok(None)
}
fn push_key_to_leaves(
    input: Option<PgRef<'_, sys::Plan>>,
    col_idx: i32,
    fact: Rel<'_>,
    fatt: i16,
) -> Result<bool, SiftError> {
    let Some(p) = input else {
        return Ok(false);
    };
    if col_idx <= 0 {
        return Ok(false);
    }
    let Some(tle) = p.targetlist().get((col_idx - 1) as usize).and_then(PgRef::cast::<sys::TargetEntry>) else {
        return Ok(false);
    };
    let expr = tle.expr();
    let tle_ex = expr.as_ptr().cast::<sift_abi::PgNode>();
    let plan = p.as_ptr().cast();
    let (lt, rt) = (p.lefttree(), p.righttree());
    match node_tag(planner_node(&plan)) {
        DIM_TAG_SUBQUERY_SCAN => {
            let sub = p.cast::<sys::SubqueryScan>().and_then(|sq| sq.subplan());
            push_key_to_leaves(sub, col_idx, fact, fatt)
        }
        DIM_TAG_AGG | DIM_TAG_UNIQUE | DIM_TAG_SORT | DIM_TAG_MATERIAL | DIM_TAG_LIMIT | DIM_TAG_HASH => {
            push_key_to_leaves(lt, col_idx, fact, fatt)
        }
        DIM_TAG_APPEND => {
            let Some(ap) = p.cast::<sys::Append>() else {
                return Ok(false);
            };
            let mut any = false;
            // SAFETY: Append stores only Plan children, including subclasses without a binding.
            let children = crate::plan::join::pg::list_cast::<_, sys::Plan>(ap.appendplans());
            for item in children.iter() {
                any |= push_key_to_leaves(item, col_idx, fact, fatt)?;
            }
            Ok(any)
        }
        TAG_HASH_JOIN | TAG_MERGE_JOIN | TAG_NEST_LOOP => {
            let jt = native::state(plan, 1, 0, ptr::null_mut(), 0)?;
            if jt != JOIN_INNER && jt != JOIN_SEMI {
                return Ok(false);
            }
            if node_tag(planner_node(&tle_ex.cast())) == TAG_VAR {
                let vv = pg_fields::var_info(planner_node(&tle_ex.cast()));
                let vno = (vv & 0xffff) as u32;
                let vatt = ((vv >> 16) & 0xffff) as i16;
                let (inner_var, outer_var, _) = pg_special_vars();
                if vno == (outer_var & 0xffff) {
                    return push_key_to_leaves(lt, i32::from(vatt), fact, fatt);
                }
                if vno == (inner_var & 0xffff) {
                    return push_key_to_leaves(rt, i32::from(vatt), fact, fatt);
                }
            }
            for child in [lt, rt].into_iter().flatten() {
                if let Some(sp) = find_tlist_expr(child, expr)? {
                    return push_key_to_leaves(Some(child), sp, fact, fatt);
                }
            }
            Ok(false)
        }
        TAG_SEQ_SCAN | TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN | DIM_TAG_BITMAP_HEAP_SCAN => {
            let dt = expr_type(planner_node(&tle_ex.cast()))?;
            let dc = native_ast::collation(tle_ex.cast())? as u32;
            let mut ex: *mut PgNode = ptr::null_mut();
            let sa = fact_key_list(fact, fatt)?.as_ptr().cast::<sift_abi::PgNode>().cast_const();
            if !sa.is_null() {
                let sa_args = u64_ptr::<PgNode>(native_ast::scalar_args(sa.cast()));
                let a0 = list_first(planner_list(&sa_args.cast())).as_ptr().cast::<sift_abi::PgNode>();
                if dt == pg_fields::var_type(planner_node(&a0.cast())) as u32
                    && dc == pg_fields::var_collation(planner_node(&a0.cast())) as u32
                {
                    let pair = native::expression_ptr(
                        crate::plan::pb::pg_copy_ref(expr)?.as_ptr().cast(),
                        13,
                        host_pg::ast_copy(
                            list_nth(planner_list(&sa_args.cast()), 1).as_ptr().cast::<sift_abi::PgNode>(),
                        )?,
                    )?;
                    ex = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
                }
            }
            if ex.is_null() {
                let fid = fact.relid();
                for item in fact.baserestrictinfo().of::<sys::RestrictInfo>() {
                    let Some((l, r, opno, ic)) = opexpr_binary(item.clause()) else {
                        continue;
                    };
                    let (l, r) = (l.as_ptr().cast(), r.as_ptr().cast());
                    let cl = item.clause().as_ptr().cast::<sift_abi::PgNode>();
                    let (v, k) = if node_tag(planner_node(&l)) == TAG_VAR && node_tag(planner_node(&r)) == TAG_CONST {
                        (l, r)
                    } else if node_tag(planner_node(&r)) == TAG_VAR && node_tag(planner_node(&l)) == TAG_CONST {
                        (r, l)
                    } else {
                        continue;
                    };
                    let vv = pg_fields::var_info(planner_node(&v.cast()));
                    let vt = pg_fields::var_type(planner_node(&v.cast())) as u32;
                    let vc = pg_fields::var_collation(planner_node(&v.cast())) as u32;
                    if (pg_fields::const_info(planner_node(&k.cast())) >> 32) != 0
                        || (vv & 0xffff) as u32 != fid
                        || ((vv >> 16) & 0xffff) as i16 != fatt
                        || ((vv >> 32) & 0xffff) != 0
                        || ic != vc
                        || dt != vt
                        || dc != vc
                        || opno != native::type_cache_raw(u64::from(vt))?[5] as u32
                    {
                        continue;
                    }
                    let pair = native::expression_ptr(
                        crate::plan::pb::pg_copy_ref(expr)?.as_ptr().cast(),
                        13,
                        host_pg::ast_copy(k)?,
                    )?;
                    ex = native::copy_index_ptr(cl, 1, pair, ptr::null_mut(), 0)?;
                    break;
                }
            }
            if ex.is_null() {
                return Ok(false);
            }
            leaf::append_qual(plan, ex)?;
            Ok(true)
        }
        _ => {
            if let Some(child) = lt
                && let Some(sp) = find_tlist_expr(child, expr)?
            {
                return push_key_to_leaves(lt, sp, fact, fatt);
            }
            Ok(false)
        }
    }
}
pub(crate) fn dim_keys_filter_impl(
    root: Root<'_>,
    fact_oid: u32,
    ex: &CSiftAggExt,
    custom_plans: PgListRef<'_, sys::Plan>,
) -> Result<(), SiftError> {
    let mut toid = if fact_oid != 0 { leaf::index_relation(fact_oid)? as u32 } else { 0 };
    if toid == 0 {
        toid = fact_oid;
    }
    let mut fact = None;
    if toid != 0 {
        let stored = |rti: &u32| {
            root.rel(*rti).is_some_and(|rel| {
                rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL && rel.rtekind() == sys::RTEKind::RTE_RELATION
            }) && root.rte(*rti).is_some_and(|entry| entry.relid() == toid)
        };
        fact = (1..root.simple_rel_array_size().max(1) as u32).find(stored).and_then(|rti| root.rel(rti));
    }
    let Some(fact) = fact else {
        return Ok(());
    };
    let nd = ex.ndims.clamp(0, 16) as usize;
    for (d, plan) in custom_plans.iter().take(nd).enumerate() {
        let xd = &ex.dim[d];
        if (xd.mode != SAGG_J_SEMI_EQUI && xd.mode != SAGG_J_INNER_EQUI) || xd.probed {
            continue;
        }
        for k in 0..(xd.nkeys.clamp(0, 8) as usize) {
            if xd.fsrc[k] != SAGG_SRC_ATTR
                || xd.kx[k] != 0
                || (xd.null_safe & (1u32 << k)) != 0
                || xd.fatt[k] <= 0
                || fact_oid == 0
            {
                continue;
            }
            let mut fatt = xd.fatt[k] as i16;
            if leaf::relation_kind(u64::from(fact_oid))? == u64::from(RELKIND_INDEX) {
                let idx = OpenRel::<IndexRel>::open(fact_oid, LockMode::NO_LOCK)?;
                fatt = idx.index_attno((xd.fatt[k] - 1) as usize).unwrap_or(0);
            }
            if fatt > 0 {
                let _ = push_key_to_leaves(plan, i32::from(xd.kcol[k]), fact, fatt)?;
            }
        }
    }
    Ok(())
}
