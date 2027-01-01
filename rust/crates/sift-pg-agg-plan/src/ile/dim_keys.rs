use super::key_rels::{Expr, Rel, Root, raw};
use super::native;
use super::safety::{index_complete_impl, rel_security_ok_impl};
use crate::abi::consts::{
    BMS_SINGLETON, BTREE_AM_OID, JOIN_SEMI, PARAM_EXTERN, RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION,
    RTE_RELATION, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR,
};
use crate::hooks::{
    pg_fields, pg_special_vars, sift_rs_dim_key_path_cost, sift_rs_dim_sample_cutoff, sift_rs_dim_sample_params,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_ALT_SUBPLAN, TAG_BITMAP_HEAP_PATH, TAG_CONST, TAG_INDEX_ONLY_SCAN, TAG_INDEX_PATH, TAG_INDEX_SCAN, TAG_PARAM,
    TAG_PLACEHOLDER_VAR, TAG_SEQ_SCAN, TAG_SUBPLAN, TAG_VAR, children_of, copy_object, expr_type, list_append,
    list_concat, list_first, list_nth, node_tag, nodes_equal, opexpr_binary, pg_globals, u64_ptr,
};
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::star::SAGG_J_ANTI_EQUI;
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::consts::JOIN_INNER;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::FD_RANGETBLENTRY_PERMINFOINDEX;
use crate::plan::pb::read_plan::enabled_dim_price;
use crate::plan::pb::sys_ref;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::abi::consts::SAGG_J_SEMI_EQUI;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, RelFields, planner};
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
fn fact_key_list(fact: NodeOpt<'_>, attno: i16) -> Result<super::key_rels::Expr<'_>, SiftError> {
    // SAFETY: the planner keeps the relation.
    let fact: super::key_rels::Rel<'_> = unsafe { planner::live(fact.as_ptr())? };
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
fn serial_plan(p: *const PgNode) -> Result<bool, SiftError> {
    let pw = native::path_facts_raw(p.cast_mut())?;
    Ok((pw[0] & 3) == 0)
}
fn cheapest_index_path(
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    best: NodeOpt<'_>,
    extra: f64,
) -> Result<*mut PgNode, SiftError> {
    let mut found = best.as_ptr();
    let bw = native::path_facts_raw(best.as_ptr())?;
    let mut cost = f64::from_bits(bw[4]);
    let g = pg_globals()?;
    let pg17_all_dis = (bw[0] & 4) != 0 && !g.enable_indexscan && !g.enable_bitmapscan && !g.enable_indexonlyscan;
    let used_pg17_dis = planner::add_index_paths(root, rel, pg17_all_dis)?;
    if used_pg17_dis {
        cost = f64::from_bits(bw[2]);
    }
    let plist = u64_ptr::<c_void>(native::rel_facts_raw(rel.as_ptr())?[2]);
    for p in crate::plan::host::client::list_ptrs(plist.cast()) {
        let pw = native::path_facts_raw(p)?;
        let p_cost = f64::from_bits(pw[4]);
        if (pw[0] & 3) == 0 && (!serial_plan(found)? || p_cost + extra < cost) {
            found = p;
            cost = p_cost + extra;
        }
    }
    if found != best.as_ptr() {
        let fw = native::path_facts_raw(found)?;
        let mut sc = f64::from_bits(fw[1]);
        let mut tc = f64::from_bits(fw[4]);
        if used_pg17_dis {
            let dc = f64::from_bits(fw[3]);
            sc += dc;
            tc += dc;
        }
        sc += extra;
        tc += extra;
        // SAFETY: the path is new, and still has no other user.
        planner::set_costs(unsafe { planner::live(found)? }, sc, tc);
    }
    Ok(found)
}
fn indexed_tbl(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    let rw = native::rel_info_raw(rel.as_ptr() as *mut _)?;
    let ixs = native::rel_paths_raw(rel.as_ptr() as *mut _)?[0];
    if (rw[3] & 1) == 0 || ixs == 0 {
        return Ok(false);
    }
    let rte = native::rte_ptr(root.as_ptr() as *mut _, rw[0])?;
    let rfl = native_ast::rte_flags(rte.cast())?;
    Ok((rfl & 0xff) as u32 == RTE_RELATION && ((rfl >> 16) & 1) == 0)
}
pub unsafe fn sift_agg_dim_path(
    root: PlanRootOpt<'_>,
    fact: *const c_void,
    dim: PlanRelOpt<'_>,
    mode: u32,
    nkeys: c_int,
    probe_attno: *const i16,
    key: *const *const c_void,
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let d2 = native::rel_facts_raw(dim.as_ptr())?;
        let mut best = u64_ptr::<c_void>(d2[4]);
        let plist = u64_ptr::<c_void>(d2[2]);
        for p in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>((plist).cast()) {
            let pw = native::path_facts_raw(p)?;
            let b_cost = f64::from_bits(native::path_facts_raw(best)?[4]);
            if (pw[0] & 3) == 0 && (!serial_plan(best.cast_const().cast())? || f64::from_bits(pw[4]) < b_cost) {
                best = p.cast();
            }
        }
        let dw = native::rel_info_raw(dim.as_ptr() as *mut _)?;
        let rte = native::rte_ptr(root.as_ptr() as *mut _, dw[0])?;
        let rfl = native_ast::rte_flags(rte.cast())?;
        if node_tag(best.cast_const().cast()) == TAG_INDEX_PATH
            && (dw[3] & 1) != 0
            && (rfl & 0xff) as u32 == RTE_RELATION
            && ((rfl >> 16) & 1) == 0
            && ((rfl >> 18) & 1) == 0
            && d2[5] == 0
            && matches!(((rfl >> 8) & 0xff) as u32, RELKIND_RELATION | RELKIND_MATVIEW)
        {
            let seq = planner::seqscan_path(planner::live(root.as_ptr())?, planner::live(dim.as_ptr())?)?;
            if planner::costs_less(planner::live(seq)?, planner::live(best)?)? {
                best = seq.cast();
            }
        }
        if bm25_scans_only(best.cast())?
            || !indexed_tbl(root, dim)?
            || !matches!(mode, SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI)
        {
            return Ok(best);
        }
        let g = pg_globals()?;
        let mut conds: *mut PgList = ptr::null_mut();
        for k in 0..(nkeys.max(0) as usize) {
            let (pa, kk) = (*probe_attno.add(k), *key.add(k));
            if pa == 0 {
                continue;
            }
            let sa = super::key_rels::raw(fact_key_list(PgRef::from_raw(fact.cast()), pa)?).cast_const();
            if sa.is_null() {
                continue;
            }
            let sa_args = u64_ptr::<PgNode>(native_ast::scalar_args(sa.cast()));
            let col = list_first(sa_args.cast_const().cast());
            let arr_node = list_nth(sa_args.cast_const().cast(), 1);
            if pg_fields::var_type(kk.cast()) != pg_fields::var_type(col.cast())
                || pg_fields::var_collation(kk.cast()) != pg_fields::var_collation(col.cast())
            {
                continue;
            }
            let pair = native::expression_ptr(copy_object(kk.cast())?, 13, arr_node)?;
            let c = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
            let cond = native::change_ptr(root.as_ptr(), 8, c, 0)?;
            if node_tag(arr_node) == TAG_PARAM {
                conds = list_append(conds, cond)?;
                continue;
            }
            let arr_d = leaf::constant_value(arr_node)?;
            let keys = super::inset::array(arr_d)?;
            let count = planner::array_len(keys)?;
            let nd = planner::known_distinct_values(planner::live(root.as_ptr())?, planner::live(kk)?, true)?;
            if nd > 0.0 && f64::from(count) <= nd * 0.5 {
                conds = list_append(conds, cond)?;
            } else if nd == 0.0
                && g.enable_indexscan
                && d2[5] == 0
                && rel_security_ok_impl(root.as_ptr(), dim.as_ptr())?
            {
                let relid = pg_fields::relid(rte.cast()) as u32;
                let cutoff = sift_rs_dim_sample_cutoff(f64::from_bits(dw[4]));
                let ixs = u64_ptr::<c_void>(native::rel_paths_raw(dim.as_ptr() as *mut _)?[0]);
                let kk_att = ((pg_fields::var_info(kk.cast()) >> 16) & 0xffff) as i16;
                let kk_coll = pg_fields::var_collation(kk.cast()) as u32;
                let sa_opno = native_ast::scalar_op(sa.cast()) as u32;
                let sa_coll = native_ast::scalar_collation(sa.cast()) as u32;
                for ix in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>((ixs).cast()) {
                    let ix3 = native::index_info_raw(ix as *mut _)?;
                    let ix5 = native::index_facts_raw(ix)?;
                    if ix3[0] != u64::from(BTREE_AM_OID) || !index_complete_impl(ix)? {
                        continue;
                    }
                    let (ic0, opf0) = (*u64_ptr::<u32>(ix5[5]), *u64_ptr::<u32>(ix5[4]));
                    if (ix3[3] as i64 as i16) != kk_att
                        || ic0 != kk_coll
                        || native_ast::strategy(u32::from(sa_opno), u32::from(opf0))? as i32 != BTEQUAL_STRATEGY_NUMBER
                    {
                        continue;
                    }
                    let is_uniq_1 = (ix5[0] & 1) != 0 && ix5[1] == 1;
                    let entries = if count > 0 && !is_uniq_1 {
                        let (mut samples, mut lim) = (0i32, 0.0f64);
                        sift_rs_dim_sample_params(count, cutoff, &mut samples, &mut lim);
                        planner::sampled_entries(relid, ix3[1] as u32, keys, sa_opno, sa_coll, cutoff, samples, lim)?
                    } else {
                        f64::from(count)
                    };
                    if entries < cutoff {
                        let ipw = native::copy_index_raw(ix, 4, cond, root.as_ptr().cast(), entries.to_bits())?;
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
                        let path = PgRef::from_raw(best.cast());
                        if new_tot < enabled_dim_price(sys_ref(root), path, false, 0, None)? {
                            best = ip;
                        }
                    }
                }
            }
        }
        if conds.is_null() {
            return Ok(best);
        }
        let rr = native::copy_index_ptr(dim.as_ptr(), 3, conds, root.as_ptr().cast(), 0)?;
        // SAFETY: `root` and newly copied `rr` are live planner nodes.
        let (root_ref, rr_ref) = (planner::live(root.as_ptr())?, planner::live(rr)?);
        (cheapest_index_path(root_ref, rr_ref, PgRef::from_raw(best.cast()), 0.0)).map(|p| p.cast())
    }
}
fn foreign_walk(n: *const PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n) {
        TAG_PARAM => return Ok((native_ast::param(n.cast()) & 0xff) as u32 != PARAM_EXTERN),
        TAG_SUBPLAN | TAG_ALT_SUBPLAN | TAG_PLACEHOLDER_VAR => return Ok(true),
        _ => {}
    }
    for ch in children_of(n, 0, 0)? {
        if foreign_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn keyed_dim(sh: &CSiftAggJoinShape, jd: &CSiftAggJoinDim) -> Result<bool, SiftError> {
    if jd.nkeys != 1 || jd.null_safe[0] || !jd.kexpr[0].is_null() || jd.lateral {
        return Ok(false);
    }
    if bitmap(jd.rels).membership() != BMS_SINGLETON {
        return Ok(false);
    }
    if (native::rel_info_raw(jd.rel as *mut _)?[3] & 1) == 0 {
        return Ok(false);
    }
    let v = native::plain_var_ptr(jd.probe[0].cast())?;
    if v.is_null() {
        return Ok(false);
    }
    let fact_id = native::rel_info_raw(sh.fact as *mut _)?[0] as u32;
    Ok((pg_fields::var_info(v.cast()) & 0xffff) as u32 == fact_id)
}
fn nloops(
    root: PgRef<'_, sys::PlannerInfo>,
    jr: PgRef<'_, sys::RelOptInfo>,
    o: PgRef<'_, sys::Path>,
    i: PgRef<'_, sys::Path>,
) -> Result<*mut PgNode, SiftError> {
    let mut j = list_append(ptr::null_mut(), planner::nestloop_path(root, jr, o, i)?.cast())?;
    let o_par = native::path_facts_raw(o.as_ptr())?[7];
    let o_relids = native::rel_facts_raw(o_par)?[7];
    let i_par = native::path_facts_raw(i.as_ptr())?[7];
    let i_plist = u64_ptr::<c_void>(native::rel_facts_raw(i_par)?[2]);
    for p in crate::plan::host::client::list_ptrs(i_plist.cast()) {
        let pw = native::path_facts_raw(p)?;
        if (pw[0] & 1) != 0
            && matches!(node_tag(p), TAG_INDEX_PATH | TAG_BITMAP_HEAP_PATH)
            && native::expression_bool(crate::pg::node_ptr(pw[6]), 7, o_relids)?
        {
            let inner = unsafe { planner::live(p)? };
            j = list_append(j, planner::nestloop_path(root, jr, o, inner)?.cast())?;
        }
    }
    Ok(j.cast())
}
pub unsafe fn sift_agg_dim_join_paths(
    root: PlanRootOpt<'_>,
    jrel: PlanRelOpt<'_>,
    a: *mut c_void,
    b: *mut c_void,
    inner: bool,
) -> Result<*mut PgList, sift_host::SiftError> {
    let mut ps: *mut PgList = ptr::null_mut();
    let plist = u64_ptr::<c_void>(native::rel_facts_raw(jrel.as_ptr())?[2]);
    for p in crate::plan::host::client::list_ptrs(plist.cast()) {
        if (native::path_facts_raw(p)?[0] & 1) == 0 {
            ps = list_append(ps, p)?;
        }
    }
    // SAFETY: caller provides live `root`, `jrel`, `a`, and `b`.
    let (root_ref, jr_ref, a_ref, b_ref) =
        unsafe { (planner::live(root.as_ptr())?, planner::live(jrel.as_ptr())?, planner::live(a)?, planner::live(b)?) };
    if !inner || !planner::nestloop_allowed(jr_ref) {
        return Ok(ps);
    }
    let ab = nloops(root_ref, jr_ref, a_ref, b_ref)?;
    let ba = nloops(root_ref, jr_ref, b_ref, a_ref)?;
    list_concat(ps, list_concat(ab.cast(), ba.cast())?)
}
pub unsafe fn sift_agg_dim_keys_join(
    root: PlanRootOpt<'_>,
    sh: *mut CSiftAggJoinShape,
) -> Result<(), sift_host::SiftError> {
    let s = unsafe { &mut *sh };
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
        if !keyed_dim(s, &jd)?
            || crate::pg::node_ptr(native::path_facts_raw(jd.path)?[7]) != jd.rel.cast()
            || bm25_scans_only(jd.path.cast())?
            || !indexed_tbl(root, unsafe { PgRef::from_raw(jd.rel.cast()) })?
        {
            continue;
        }
        let probe = native::plain_var_ptr(jd.probe[0].cast())?;
        let probe_att = ((pg_fields::var_info(probe.cast()) >> 16) & 0xffff) as i16;
        let mut best_e: Option<usize> = None;
        let mut best_rows = 0.0f64;
        for e in 0..nd {
            if e == d {
                continue;
            }
            let je = &s.dim[e];
            if (je.mode == SAGG_J_INNER_EQUI || je.mode == SAGG_J_SEMI_EQUI) && keyed_dim(s, je)? {
                let ep = native::plain_var_ptr(je.probe[0].cast())?;
                let e_att = ((pg_fields::var_info(ep.cast()) >> 16) & 0xffff) as i16;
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
        let dk_t = pg_fields::var_type(dk.cast()) as u32;
        let dk_c = pg_fields::var_collation(dk.cast()) as u32;
        let fk_t = pg_fields::var_type(fk.cast()) as u32;
        let fk_c = pg_fields::var_collation(fk.cast()) as u32;
        let arr = native_ast::array_type(u32::from(dk_t))? as u32;
        // SAFETY: the planner state and the key are live.
        let (live_root, key) = unsafe { (planner::live(root.as_ptr())?, planner::live(dk)?) };
        let ndist = planner::known_distinct_values(live_root, key, false)?;
        if arr == 0 || fk_t != dk_t || fk_c != dk_c || best_rows > ndist * 0.5 {
            continue;
        }
        let fw = native::rel_info_raw(from as *mut _)?;
        let f2 = native::rel_facts_raw(from)?;
        let rte = copy_object(native::rte_ptr(root.as_ptr() as *mut _, fw[0])?)?;
        let rfl = native_ast::rte_flags(rte.cast())?;
        if (rfl & 0xff) as u32 != RTE_RELATION || ((rfl >> 16) & 1) != 0 || ((rfl >> 17) & 1) != 0 || f2[5] != 0 {
            continue;
        }
        let fbr = u64_ptr::<c_void>(fw[6]);
        let mut quals: *mut PgList = ptr::null_mut();
        let mut ok = true;
        for item in crate::plan::host::client::list_ptrs(fbr.cast()) {
            let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
            let c = copy_object(cl.cast_const().cast())?;
            if foreign_walk(c)? || native_ast::volatile(c.cast())? != 0 {
                ok = false;
                break;
            }
            leaf::change_vars(c, fw[0], 1)?;
            quals = list_append(quals, c)?;
        }
        if !ok {
            continue;
        }
        let fk_att = ((pg_fields::var_info(fk.cast()) >> 16) & 0xffff) as i16;
        let fk_tm = native_ast::typmod(fk.cast())?;
        let mv = native::var_ptr(1, i64::from(fk_att) as u64, u64::from(fk_t), fk_tm, u64::from(fk_c), 0)?;
        let te = native::state_ptr(mv, 8, 1, c"key".as_ptr() as *mut PgNode, 0)?;
        let qn = if quals.is_null() { 0 } else { native_ast::explicit(quals.cast())? };
        let tl = list_append(ptr::null_mut(), te)?;
        let perms = planner::copied_permissions(live_root, unsafe { planner::live(rte)? })?;
        if !perms.is_null() {
            fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, 1);
        }
        let q = single_rel_query_impl(rte, perms.cast(), qn, tl.cast())?;
        let sub = planner::plan_subquery(live_root, unsafe { planner::live(q)? }, c"keys")?;
        let kp = planner::final_path(sub, false)?.map_or(ptr::null_mut(), |path| path.as_ptr());
        let kpw = native::path_facts_raw(kp)?;
        let kp_tot = f64::from_bits(kpw[4]);
        let kp_rows = f64::from_bits(kpw[5]);
        let eq_opr = crate::pg::node_ptr(native::type_cache_raw(u64::from(dk_t))?[5]);
        let prm = planner::output_param(live_root, arr, dk_c)?;
        let sa_args = native::expression_ptr(copy_object(dk.cast())?, 13, prm)?;
        let sa = native::copy_index_ptr(eq_opr, 2, u64::from(dk_c), sa_args, 0)?;
        let cond = list_append(ptr::null_mut(), native::change_ptr(root.as_ptr(), 8, sa, 0)?)?;
        let rr = native::copy_index_ptr(jd.rel, 3, cond, root.as_ptr().cast(), 0)?;
        let jd_rows = f64::from_bits(native::rel_info_raw(jd.rel as *mut _)?[5]);
        let est = native::clamp_rows(jd_rows.min(kp_rows * jd_rows / ndist));
        // SAFETY: the planner state and relation copy are live.
        let (root_ref, keyed) = unsafe { (planner::live(root.as_ptr())?, planner::live(rr)?) };
        planner::set_rows(keyed, est);
        let p = cheapest_index_path(root_ref, keyed, unsafe { PgRef::from_raw(jd.path.cast()) }, kp_tot)?;
        if p != jd.path.cast() {
            planner::set_subroot(keyed, sub);
            s.dim[d].path = p.cast();
        }
    }
    Ok(())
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
        if nodes_equal(raw(te.expr()), raw(e))? {
            return Ok(Some(i as i32 + 1));
        }
    }
    Ok(None)
}
fn push_key_to_leaves(
    input: Option<PgRef<'_, sys::Plan>>,
    col_idx: i32,
    fact: NodeOpt<'_>,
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
    let tle_ex = raw(expr);
    let plan = p.as_ptr().cast();
    let (lt, rt) = (p.lefttree(), p.righttree());
    match node_tag(plan) {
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
            let children = unsafe { PgListRef::<sys::Plan>::from_raw(ap.appendplans().as_ptr()) };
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
            if node_tag(tle_ex.cast_const().cast()) == TAG_VAR {
                let vv = pg_fields::var_info(tle_ex.cast());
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
            let dt = expr_type(tle_ex.cast_const().cast())?;
            let dc = native_ast::collation(tle_ex.cast())? as u32;
            let mut ex: *mut PgNode = ptr::null_mut();
            let sa = raw(fact_key_list(fact, fatt)?).cast_const();
            if !sa.is_null() {
                let sa_args = u64_ptr::<PgNode>(native_ast::scalar_args(sa.cast()));
                let a0 = list_first(sa_args.cast_const().cast());
                if dt == pg_fields::var_type(a0.cast()) as u32 && dc == pg_fields::var_collation(a0.cast()) as u32 {
                    let pair = native::expression_ptr(
                        copy_object(tle_ex.cast_const().cast())?,
                        13,
                        copy_object(list_nth(sa_args.cast_const().cast(), 1))?,
                    )?;
                    ex = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
                }
            }
            if ex.is_null() {
                // SAFETY: the planner keeps the relation.
                let rel: super::key_rels::Rel<'_> = unsafe { planner::live(fact.as_ptr())? };
                let fid = rel.relid();
                for item in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
                    let Some((l, r, opno, ic)) = opexpr_binary(item.clause()) else {
                        continue;
                    };
                    let (l, r) = (l.as_ptr().cast(), r.as_ptr().cast());
                    let (v, k) = if node_tag(l) == TAG_VAR && node_tag(r) == TAG_CONST {
                        (l, r)
                    } else if node_tag(r) == TAG_VAR && node_tag(l) == TAG_CONST {
                        (r, l)
                    } else {
                        continue;
                    };
                    let vv = pg_fields::var_info(v.cast());
                    let vt = pg_fields::var_type(v.cast()) as u32;
                    let vc = pg_fields::var_collation(v.cast()) as u32;
                    if (pg_fields::const_info(k.cast()) >> 32) != 0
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
                    let pair = native::expression_ptr(copy_object(tle_ex.cast_const().cast())?, 13, copy_object(k)?)?;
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
                // SAFETY: the planner keeps the relation.
                let relation = unsafe { PgRef::from_raw(fact.as_ptr().cast()) };
                let _ = push_key_to_leaves(Some(plan), i32::from(xd.kcol[k]), relation, fatt)?;
            }
        }
    }
    Ok(())
}
