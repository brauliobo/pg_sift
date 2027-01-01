use super::keys_src::{self, CSiftAggRelSource};
use super::native;
use super::util::rel_par_ok_impl;
use crate::abi::consts::{
    BMS_SINGLETON, NO_LOCK, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION, SIFT_SIP_PRIV_DIM_QUALS,
    SIFT_SIP_PRIV_FACT_QUALS,
};
use crate::hooks::{pg_fields, sift_rs_sip_kept_share, sift_rs_sip_par_div, sift_rs_sip_same_domain};
use crate::ile::keys_src::base_rel_ok_impl;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, copy_object, get_base_type, list_append, list_append_int, nodes_equal, pg_alloc_in, pg_globals,
    tree_mutate, u64_ptr,
};
use crate::ile::safety::{rinfos_may_raise_impl, root_rte_has_rls_impl};
use crate::ile_pg_entry;
use crate::plan::bridge::ast_helpers::plain_var;
use crate::plan::host::client::bitmap;
use crate::plan::host::pg::RelationPaths;
use crate::plan::join::search::exports::join_std_ec_ops;
use crate::plan::pb::{host_ref, read};
use crate::plan::rewrites::path_build::{collect_params_impl, make_path_impl};
use core::ffi::{c_int, c_void};
use core::sync::atomic::Ordering;
use core::{mem, ptr};
use sift_abi::agg::{SVEC_DATUM, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::{FIRST_NORMAL_OID, JSONBOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_abi::{HostPlannerInfo, PgList, PgNode};
use sift_cost::model::SIFT_TABLE_VET_OPS;
use sift_host::SiftError;
use sift_pg_agg_abi::core_misc::sift_enable_agg;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::planner;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg as sys;
const SIFT_AGG_SIP_DIM_ROWS: f64 = (1u32 << 20) as f64;
const SIFT_AGG_SIP_DIM_KEEP: f64 = 0.5;
const SIFT_HEAP_VISIT_OPS: f64 = 7.0;
const SIFT_INDEX_DESCENT_OPS: f64 = 27.0;
unsafe extern "C" {
    static sift_agg_sip_path_methods: sys::CustomPathMethods;
    static sift_agg_sip_plan_methods: sys::CustomScanMethods;
}
/* ---- SIP planner path generation ---- */
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
struct SipJoin<'a> {
    fact_key: PgRef<'a, sys::Var>,
    dim_key: PgRef<'a, sys::Var>,
    dim: Rel<'a>,
    kept: f64,
}
fn raw<T, U>(object: PgRef<'_, T>) -> *mut U {
    object.as_ptr().cast()
}
fn raw_list(list: PgListRef<'_, Node>) -> *mut PgList {
    list.as_ptr().cast()
}
fn raises(node: PgRef<'_, Node>) -> Result<bool, SiftError> {
    Ok(native_ast::raises(node.as_ptr().cast())? != 0)
}
fn has_subplans(node: PgRef<'_, Node>) -> Result<bool, SiftError> {
    Ok(native_ast::subplans(node.as_ptr().cast())? != 0)
}
fn is_single(set: PgSet<'_>) -> bool {
    set.iter().take(2).count() == 1
}
fn sip_scan_expr(n: PgRef<'_, Node>) -> Result<*mut PgNode, SiftError> {
    tree_mutate(raw(n), false, 0, |cur| {
        if let Some(holder) = cur.and_then(PgRef::cast::<sys::PlaceHolderVar>) {
            let Some(inner) = holder.phexpr() else { return Ok(MutAction::Remove) };
            return Ok(MutAction::replace(sip_scan_expr(inner)?));
        }
        Ok(MutAction::Recurse)
    })
}
fn sip_to_fact(n: PgRef<'_, Node>, j: &SipJoin<'_>) -> Result<*mut PgNode, SiftError> {
    tree_mutate(raw(n), false, 0, |cur| {
        if nodes_equal(crate::pg::planner_node(&super::key_rels::raw(cur)), crate::pg::planner_node(&raw(j.dim_key)))? {
            return Ok(MutAction::replace(copy_object(raw::<_, PgNode>(j.fact_key))?));
        }
        Ok(MutAction::Recurse)
    })
}
fn sip_path(planner: Root<'_>, fact: Rel<'_>, source: &CSiftAggRelSource, j: &SipJoin<'_>) -> Result<bool, SiftError> {
    let (root, rel) = (raw::<_, HostPlannerInfo>(planner), raw::<_, PgNode>(fact));
    let CSiftAggRelSource { reloid, heapoid, is_table, ix, .. } = *source;
    // SAFETY: the source names a live index of the fact relation, or none.
    let index = unsafe { PgRef::from_raw(ix.cast()) };
    let lead_att = crate::plan::pb::price::lead_heap_att_rs(index)?;
    let mut inp = source.input;
    let slot = sip_add_key_col_impl(&mut inp, j.fact_key)?;
    if slot < 0 {
        return Ok(false);
    }
    let col = inp.col[slot as usize];
    let ct = col.r#type as u32;
    if !(ct == SVEC_I32 || ct == SVEC_I64 || ct == SVEC_STRVIEW || (ct == SVEC_DATUM && col.typid == UUIDOID)) {
        return Ok(false);
    }
    let (rel_relid, rel_pages, rel_rows) = (fact.relid(), fact.pages(), fact.rows());
    let clauses = fact.baserestrictinfo();
    let rows = native::clamp_rows(rel_rows * j.kept);
    let mut sys: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for clause in clauses.of::<sys::RestrictInfo>().filter_map(PgRef::clause) {
        sys = (native::attributes_ptr(raw(clause), u64::from(rel_relid), sys as *mut _)?).cast();
    }
    let rtw = native::rel_paths_raw(rel as *mut _)?;
    let rt_exprs = u64_ptr::<c_void>(rtw[1]);
    let rt_ptr = u64_ptr::<c_void>(rtw[2]);
    sys = (native::attributes_ptr(rt_exprs as *mut _, u64::from(rel_relid), sys as *mut _)?).cast();
    let first = bitmap(sys).next(-1);
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    if first >= 0 && first < -fl_low {
        return Ok(false);
    }
    let heap = native::close_ptr(0, u64::from(heapoid), NO_LOCK as u64)?;
    let actual_br = native::clauses_ptr(raw_list(clauses).cast())?;
    let mut read_l = list_append(ptr::null_mut(), rt_exprs.cast())?;
    read_l = list_append(read_l, actual_br)?;
    // SAFETY: the table remains open while we read the freshly built list.
    let atts = unsafe { sip_read_attrs_vec(planner::live(heap)?, PgListRef::from_raw(read_l.cast()), rel_relid)? };
    leaf::close_table(heap, NO_LOCK as u64)?;
    let mut cslots = vec![0i32; atts.len()];
    let mut cin = source.input;
    let mut cover = sip_covered_slice(&mut cin, rel_relid, heapoid, &atts, &mut cslots)?;
    let fk_att = j.fact_key.varattno();
    let price = |filter_only| keys_src::source_price(planner, fact, source, fk_att, filter_only);
    let (cover_open, mut cover_scan) = if cover { price(false)? } else { (0.0, 0.0) };
    let (mut open, mut scan) = if !cover || is_table { price(true)? } else { (0.0, 0.0) };
    let g = pg_globals()?;
    if !is_table && lead_att != fk_att {
        let ix_pages = native::index_info_raw(ix as *mut _)?[2] as u32;
        let prune = if clauses.is_empty() {
            1.0
        } else {
            crate::plan::pb::price::index_prune_rs(host_ref(Some(planner)), host_ref(Some(fact)), index, clauses)?
        };
        let cs = crate::plan::pb::core::sift_agg_cold_share(f64::from(ix_pages));
        let floor = (if cover { cover_open } else { open }).max(
            prune
                * (cs * f64::from(ix_pages).max(1.0) * g.seq_page_cost
                    + SIFT_TABLE_VET_OPS * g.cpu_operator_cost * fact.tuples().max(1.0)),
        );
        if cover {
            cover_scan = cover_scan.max(floor);
        } else {
            scan = scan.max(floor);
        }
    }
    if !cover || is_table {
        if is_table {
            scan += read::sift_agg_fetch_cost(true) * rows;
        } else {
            let spc_r = crate::plan::host::pg::page_costs(u64::from(fact.reltablespace()))?.random;
            let cs_rel = crate::plan::pb::core::sift_agg_cold_share(f64::from(rel_pages));
            let mut nto = 0i32;
            let mut io = 0.0f64;
            if !cover && !rt_ptr.is_null() && heapoid != 0 {
                let vars = native::vars_ptr(rt_exprs as *mut _)?;
                for v in crate::plan::host::client::list_ptrs(vars.cast()) {
                    let vv = pg_fields::var_info(v.cast());
                    let vno = (vv & 0xffff) as u32;
                    let vatt = ((vv >> 16) & 0xffff) as i16;
                    if vno == rel_relid && vatt > 0 {
                        let vt = pg_fields::var_type(v.cast()) as u32;
                        let w = leaf::average_width(heapoid, i64::from(vatt) as u64)? as i64 as i32;
                        let typlen = native_ast::typlen(u32::from(vt))? as i64 as i32;
                        if vt == JSONBOID || (typlen == -1 && w > 128) {
                            nto += 1;
                            if w > 200 {
                                io += cs_rel * spc_r * 0.25;
                            }
                        }
                    }
                }
            }
            let fetch_c = read::sift_agg_fetch_cost(false);
            scan += rows * (fetch_c + SIFT_HEAP_VISIT_OPS * g.cpu_operator_cost)
                + cs_rel * rows.min(f64::from(rel_pages).max(1.0)) * spc_r
                + if nto != 0 {
                    rows * (f64::from(nto) * SIFT_INDEX_DESCENT_OPS * g.cpu_operator_cost + io)
                } else {
                    0.0
                };
        }
    }
    if cover && (!is_table || cover_scan < scan) {
        open = cover_open;
        scan = cover_scan;
    } else {
        cover = false;
    }
    let (dim_rti, dim_rows) = (j.dim.relid(), j.dim.rows());
    let dim_rte = native::rte_ptr(root as *mut _, u64::from(dim_rti))?;
    let dim_relid = pg_fields::relid(dim_rte.cast()) as u32;
    let dk_att = j.dim_key.varattno();
    let mut ints: *mut PgNode = ptr::null_mut();
    for v in [
        reloid as i32,
        rel_relid as i32,
        dim_relid as i32,
        dim_rti as i32,
        i32::from(fk_att),
        i32::from(dk_att),
        dim_rows.min(f64::from(i32::MAX)) as i32,
        i32::from(is_table),
        i32::from(cover),
    ] {
        ints = list_append_int(ints.cast(), v)?.cast();
    }
    let mut pushed: *mut PgList = ptr::null_mut();
    let mut pr_buf = [0u64; 5202];
    let filters = clauses.of::<sys::RestrictInfo>().filter(|item| !item.pseudoconstant());
    for clause in filters.filter_map(PgRef::clause) {
        let mut pin = source.input;
        let one = list_append(ptr::null_mut(), raw(clause))?;
        if native::bind_bool(
            4,
            leaf::current_context()?,
            one,
            u64::from(rel_relid),
            0,
            (&raw mut pin).cast(),
            pr_buf.as_mut_ptr().cast(),
        )? {
            pushed = list_append(pushed, raw(clause))?;
        }
    }
    let mut dcl: *mut PgList = ptr::null_mut();
    for clause in j.dim.baserestrictinfo().of::<sys::RestrictInfo>().filter_map(PgRef::clause) {
        dcl = list_append(dcl, sip_scan_expr(clause)?)?;
    }
    let dim_cost = read::rel_read_cost_rs(j.dim)?;
    let total = scan + dim_cost + g.cpu_operator_cost * rel_rows;
    let mut priv_l = list_append(ptr::null_mut(), ints)?;
    priv_l = list_append(priv_l, pushed.cast())?;
    priv_l = list_append(priv_l, dcl.cast())?;
    let (methods, private) =
        unsafe { (PgRef::from_raw((&raw const sift_agg_sip_path_methods).cast()), PgListRef::from_raw(priv_l.cast())) };
    let sip_path = |total, rows| {
        make_path_impl(Some(fact), methods, open + dim_cost, total, rows, PgListRef::NIL, private, PgListRef::NIL)
    };
    let serial = sip_path(total, rows)?;
    let mut partial = None;
    if fact.consider_parallel()
        && j.dim.consider_parallel()
        && planner.glob().is_some_and(PgRef::parallel_mode_ok)
        && g.max_parallel_workers_per_gather > 0
        && rel_par_ok_impl(reloid, is_table)?
    {
        let nw = planner::workers(fact, rel_pages)?;
        if nw > 0 {
            let div = sift_rs_sip_par_div(nw, g.parallel_leader_participation);
            let par_tot = open + dim_cost + (total - dim_cost - open) / div;
            partial = Some(sip_path(par_tot, rows / div)?.parallelism(true, true, nw));
        }
    }
    let mut lists = RelationPaths::new(fact);
    serial.publish(&mut lists)?;
    if let Some(path) = partial {
        path.publish(&mut lists)?;
    }
    Ok(true)
}
/// Whether the planner may see the rows of the filtered dimension in the place of all its rows.
fn joins_allow(root: Root<'_>, fact: u32, dim: u32, pushed: bool) -> bool {
    let mut semi = false;
    for join in root.join_info_list().of::<sys::SpecialJoinInfo>() {
        let (left, right, kind) = (join.syn_lefthand(), join.syn_righthand(), join.jointype());
        if kind == sys::JoinType::JOIN_SEMI && right.contains(dim) && left.contains(fact) {
            semi = true;
        } else if right.contains(fact)
            || right.contains(dim)
            || (kind == sys::JoinType::JOIN_FULL && (left.contains(fact) || left.contains(dim)))
        {
            return false;
        }
    }
    pushed || semi
}
fn sip_try_join(
    planner: Root<'_>,
    fact: Rel<'_>,
    l: PgRef<'_, Node>,
    r: PgRef<'_, Node>,
    collid: u32,
    pushed: bool,
) -> Result<bool, SiftError> {
    let (Some(lv), Some(rv)) = (plain_var(l), plain_var(r)) else {
        return Ok(false);
    };
    let bytes_eq = native_ast::byte_equal(u32::from(collid))? != 0;
    if lv.varno() as u32 != fact.relid()
        || rv.varno() == lv.varno()
        || !lv.varnullingrels().is_empty()
        || !rv.varnullingrels().is_empty()
        || !sift_rs_sip_same_domain(lv.vartype(), rv.vartype(), bytes_eq)
    {
        return Ok(false);
    }
    let Some(dim) = planner.rel(rv.varno() as u32) else {
        return Ok(false);
    };
    let dim_relid = dim.relid();
    if dim.reloptkind() != sys::RelOptKind::RELOPT_BASEREL || !joins_allow(planner, fact.relid(), dim_relid, pushed) {
        return Ok(false);
    }
    let root = raw::<_, HostPlannerInfo>(planner);
    let rte = native::rte_ptr(root as *mut _, u64::from(dim_relid))?;
    let rfl = native_ast::rte_flags(rte.cast())?;
    let rtekind = (rfl & 0xff) as u32;
    let relkind = ((rfl >> 8) & 0xff) as u32;
    let inh = ((rfl >> 16) & 1) != 0;
    let has_ts = ((rfl >> 18) & 1) != 0;
    let stored = rtekind == RTE_RELATION && (relkind == RELKIND_RELATION || relkind == RELKIND_MATVIEW);
    if !stored
        || inh
        || has_ts
        || root_rte_has_rls_impl(crate::pg::planner_node(&root.cast()), crate::pg::planner_node(&rte.cast()))?
        || dim.rows() > SIFT_AGG_SIP_DIM_ROWS
    {
        return Ok(false);
    }
    for item in dim.baserestrictinfo().of::<sys::RestrictInfo>() {
        let Some(clause) = item.clause() else { continue };
        if item.pseudoconstant() || native_ast::volatile(clause.as_ptr().cast())? != 0 || has_subplans(clause)? {
            return Ok(false);
        }
    }
    let mut j = SipJoin { fact_key: lv, dim_key: rv, dim, kept: 0.0 };
    let keys = planner::expected_distinct_values(planner, rv.node())?.max(1.0);
    let same_t = lv.vartype() == rv.vartype() && lv.varcollid() == rv.varcollid();
    let (dk_att, fk_att) = (rv.varattno(), lv.varattno());
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let mut on_key: *mut PgList = ptr::null_mut();
    let mut others: *mut PgList = ptr::null_mut();
    for item in dim.baserestrictinfo().of::<sys::RestrictInfo>() {
        let Some(clause) = item.clause() else { continue };
        let a = native::attributes_ptr(raw(clause), u64::from(dim_relid), ptr::null_mut())?;
        if bitmap(a.cast()).membership() == BMS_SINGLETON
            && native::bitmap_bool(a, 1, (i32::from(dk_att) - fl_low) as i64 as u64)?
        {
            let on = if same_t { sip_to_fact(clause, &j)? } else { raw(item) };
            on_key = list_append(on_key, on)?;
        } else {
            others = list_append(others, raw(item))?;
        }
    }
    // SAFETY: both lists are new, with clauses of the planner.
    let (on_key, others) = unsafe { (PgListRef::from_raw(on_key.cast()), PgListRef::from_raw(others.cast())) };
    let kept = planner::selectivity(planner, on_key, if same_t { fact.relid() } else { 0 })?;
    let osel = planner::selectivity(planner, others, dim_relid)?;
    let share = sift_rs_sip_kept_share(dim.tuples(), keys, osel, !others.is_empty());
    let excess = Some((keys * share, share));
    let exc =
        crate::plan::pb::price::key_skew_or_excess(host_ref(Some(planner)), host_ref(Some(fact)), fk_att, excess)?;
    j.kept = kept * (share + exc).min(1.0);
    if j.kept > SIFT_AGG_SIP_DIM_KEEP {
        return Ok(false);
    }
    for source in &keys_src::rel_sources_vec(planner, fact)? {
        if keys_src::source_usable(source)? && sip_path(planner, fact, source, &j)? {
            return Ok(true);
        }
    }
    Ok(false)
}
/// The arguments of a merge join clause that only uses what PostgreSQL ships, and its collation.
fn sip_std_merge<'a>(
    item: PgRef<'a, sys::RestrictInfo>,
) -> Option<(PgRef<'a, Node>, PgRef<'a, Node>, PgRef<'a, sys::OpExpr>)> {
    let call = item.clause()?.cast::<sys::OpExpr>()?;
    let args = call.args();
    let families = item.mergeopfamilies();
    let shipped = call.opno() < FIRST_NORMAL_OID
        && !families.is_empty()
        && families.iter().all(|family| family < FIRST_NORMAL_OID);
    (shipped && args.len() == 2).then_some((args.get(0)?, args.get(1)?, call))
}
pub(crate) fn sip_rel_paths_impl<'p>(
    planner: Root<'p>,
    fact: Rel<'p>,
    rte: PgRef<'p, sys::RangeTblEntry>,
) -> Result<(), SiftError> {
    if !sift_enable_agg.load(Ordering::Relaxed) || rte.rtekind() != sys::RTEKind::RTE_RELATION {
        return Ok(());
    }
    if planner.all_baserels().iter().take(2).count() != 2 {
        return Ok(());
    }
    if pg_globals()?.planning_without_sift_agg
        || fact.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
        || !base_rel_ok_impl(planner, fact)?
        || rinfos_may_raise_impl(crate::pg::planner_list(&raw_list(fact.baserestrictinfo()).cast()))?
    {
        return Ok(());
    }
    sip_rel_paths_body(planner, fact)
}

pub unsafe extern "C" fn sift_agg_sip_rel_paths(
    root: *mut HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    _rti: u32,
    rte: *mut PgNode,
) {
    ile_pg_entry!((), {
        // SAFETY: PostgreSQL owns these inputs throughout the relation hook.
        unsafe {
            sift_pg_base::pg::planning::planning(root.cast(), |query| {
                sip_rel_paths_impl(query.root(), query.required(rel.cast())?, query.required(rte.cast())?)
            })
        }
    })
}

/// Whether the outer join that `item` belongs to keeps the rows of the relation `fact`.
fn is_lookup_clause(root: Root<'_>, item: PgRef<'_, sys::RestrictInfo>, fact: u32) -> bool {
    root.join_info_list().of::<sys::SpecialJoinInfo>().any(|join| {
        join.jointype() == sys::JoinType::JOIN_LEFT
            && join.syn_lefthand().contains(fact)
            && item.clause_relids().overlaps(join.syn_righthand())
    })
}
fn sip_rel_paths_body(root: Root<'_>, fact: Rel<'_>) -> Result<(), SiftError> {
    let relid = fact.relid();
    for item in fact.joininfo().of::<sys::RestrictInfo>() {
        let Some(clause) = item.clause().filter(|_| item.can_join()) else { continue };
        let lookup = !item.outer_relids().is_empty() && has_subplans(clause)? && is_lookup_clause(root, item, relid);
        if !lookup && raises(clause)? {
            return Ok(());
        }
    }
    let live =
        |class: &PgRef<'_, sys::EquivalenceClass>| class.ec_merged().is_none() && class.ec_relids().contains(relid);
    for class in root.eq_classes().of::<sys::EquivalenceClass>().filter(live) {
        if class.ec_relids().iter().take(2).count() < 2 {
            continue;
        }
        if !join_std_ec_ops(class)
            || rinfos_may_raise_impl(crate::pg::planner_list(&raw_list(class.ec_sources()).cast()))?
        {
            return Ok(());
        }
        for member in class.ec_members().of::<sys::EquivalenceMember>().filter(|member| !member.em_is_child()) {
            if let Some(expr) = member.em_expr()
                && raises(expr)?
            {
                return Ok(());
            }
        }
    }
    for item in fact.joininfo().of::<sys::RestrictInfo>() {
        if let Some((left, right, call)) = sip_std_merge(item)
            && is_single(item.left_relids())
            && is_single(item.right_relids())
        {
            let (l, r) = if item.left_relids().contains(relid) { (left, right) } else { (right, left) };
            if sip_try_join(root, fact, l, r, call.inputcollid(), item.is_pushed_down())? {
                return Ok(());
            }
        }
    }
    for class in root.eq_classes().of::<sys::EquivalenceClass>().filter(live) {
        if class.ec_has_const() || class.ec_has_volatile() || !join_std_ec_ops(class) {
            continue;
        }
        let members = || {
            let own = class.ec_members().of::<sys::EquivalenceMember>().filter(|member| !member.em_is_child());
            own.filter_map(PgRef::em_expr)
        };
        for l in members() {
            for r in members() {
                if sip_try_join(root, fact, l, r, class.ec_collation(), true)? {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}
/// The scan of `best`, with the parameters of the clause lists that its private list has at `quals`.
fn sip_scan(
    rel: Rel<'_>,
    best: PgRef<'_, sys::CustomPath>,
    targets: PgListRef<'_, Node>,
    clauses: PgListRef<'_, Node>,
    methods: PgRef<'_, sys::CustomScanMethods>,
    quals: [usize; 2],
) -> Result<*mut c_void, SiftError> {
    let scan = planner::custom_scan(rel, best, targets, clauses, methods)?;
    // SAFETY: the planner just created the scan with the path's private list.
    unsafe {
        let private = PgListRef::<Node>::from_raw((*scan).custom_private);
        if private.len() > quals[0].max(quals[1]) {
            let mut params = ptr::null_mut::<PgNode>();
            for item in quals {
                collect_params_impl(private.get(item), &mut |v| {
                    params = crate::plan::bridge::pg::lappend(params, v.as_ptr() as u64)?;
                    Ok(())
                })?;
            }
            (*scan).custom_exprs = params.cast();
        }
        Ok(scan.cast())
    }
}
pub unsafe extern "C" fn sift_agg_sip_plan_init(
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    clauses: *mut PgList,
    methods: *const c_void,
    priv_a: c_int,
    priv_b: c_int,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        unsafe {
            sip_scan(
                planner::live(rel)?,
                planner::live(best)?,
                PgListRef::from_raw(tlist.cast()),
                PgListRef::from_raw(clauses.cast()),
                planner::live(methods)?,
                [priv_a, priv_b].map(|item| item as usize),
            )
        }
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_plan_path(
    root: *mut HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    clauses: *mut PgList,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: PostgreSQL passes its planner state and the path that `sip_path` made.
        unsafe {
            let path = planner::live(best)?;
            planner::add_plan_relations(planner::live(root)?, path)?;
            let quals = [SIFT_SIP_PRIV_FACT_QUALS as usize, SIFT_SIP_PRIV_DIM_QUALS as usize];
            sip_scan(
                planner::live(rel)?,
                path,
                PgListRef::from_raw(tlist.cast()),
                PgListRef::from_raw(clauses.cast()),
                planner::live(&raw const sift_agg_sip_plan_methods)?,
                quals,
            )
        }
    })
}
fn sip_read_attrs_vec(
    heap: PgRef<'_, sift_abi::HostRel>,
    exprs: PgListRef<'_, Node>,
    relid: u32,
) -> Result<Vec<i16>, SiftError> {
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let attrs = native::attributes_ptr(exprs.as_ptr().cast(), u64::from(relid), ptr::null_mut())?;
    let rw = native::close_raw(4, heap.as_ptr(), 0)?;
    let natts = rw[1] as i32;
    let desc = rw[2];
    let whole_row = native::bitmap_bool(attrs, 1, (-fl_low) as i64 as u64)?;
    let mut out = Vec::with_capacity(natts.max(0) as usize);
    for a in 1..=natts {
        let aw = native::close_raw(5, desc, a as u64)?;
        if aw[1] == 0 && (whole_row || native::bitmap_bool(attrs, 1, (a - fl_low) as i64 as u64)?) {
            out.push(a as i16);
        }
    }
    Ok(out)
}
pub(super) fn sip_begin_attrs_vec(
    rel: PgRef<'_, sift_abi::HostRel>,
    cs: PgRef<'_, sys::CustomScan>,
) -> Result<Vec<i16>, SiftError> {
    let csw = native::custom_state_raw(raw(cs), 2, ptr::null_mut())?;
    let mut exprs = list_append(ptr::null_mut(), u64_ptr(csw[0]))?;
    exprs = list_append(exprs, u64_ptr(csw[1]))?;
    // SAFETY: exprs is the list of the scan targets and quals built above.
    sip_read_attrs_vec(rel, unsafe { PgListRef::from_raw(exprs.cast()) }, csw[2] as u32)
}
pub unsafe extern "C" fn sift_agg_sip_read_attrs(
    heap: *mut sift_abi::HostRel,
    exprs: *const PgList,
    relid: u32,
    atts: *mut i16,
) -> c_int {
    ile_pg_entry!(0, {
        // SAFETY: C supplies the open heap, expression list and room for all attributes.
        unsafe {
            let out = sip_read_attrs_vec(planner::live(heap)?, PgListRef::from_raw(exprs.cast()), relid)?;
            guard::opt_slice_mut(atts, out.len()).copy_from_slice(&out);
            Ok(out.len() as c_int)
        }
    })
}
pub unsafe extern "C" fn sift_agg_sip_begin_attrs(
    rel: *mut c_void,
    cs: *const c_void,
    attnos: *mut *mut i16,
    nattrs: *mut c_int,
    fvals: *mut *mut usize,
    fnull: *mut *mut bool,
) {
    ile_pg_entry!((), {
        // SAFETY: C supplies the current relation, scan and writable output slots.
        unsafe {
            let out = sip_begin_attrs_vec(planner::live(rel)?, planner::live(cs)?)?;
            let na = out.len();
            let a_ptr = pg_alloc_in(None, na.max(1) * mem::size_of::<i16>(), false)?.cast::<i16>();
            let fv = pg_alloc_in(None, na.max(1) * mem::size_of::<usize>(), false)?.cast::<usize>();
            let fn_p = pg_alloc_in(None, na.max(1) * mem::size_of::<bool>(), false)?.cast::<bool>();

            guard::opt_slice_mut(a_ptr, na).copy_from_slice(&out);
            *attnos = a_ptr;
            *nattrs = na as c_int;
            *fvals = fv;
            *fnull = fn_p;
        }
        Ok(())
    })
}
pub(super) fn sip_add_key_col_impl(inp: &mut SiftAggInputC, v: PgRef<'_, sys::Var>) -> Result<c_int, SiftError> {
    let t = get_base_type(v.vartype())?;
    let sub = if t == TEXTOID || t == VARCHAROID {
        1
    } else if t == UUIDOID {
        2
    } else {
        0
    };
    Ok(
        native::bind(sub, ptr::from_mut(inp).cast(), raw::<_, PgNode>(v), 0, 0, ptr::null_mut(), ptr::null_mut())?
            as i64 as i32,
    )
}
pub(super) fn sip_covered_slice(
    inp: &mut SiftAggInputC,
    relid: u32,
    heapoid: u32,
    atts: &[i16],
    slots: &mut [c_int],
) -> Result<bool, SiftError> {
    let mut with = *inp;
    for (slot, &att) in slots.iter_mut().zip(atts.iter()) {
        let aw = native::atttype_raw(u64::from(heapoid), i64::from(att) as u64)?;
        let mv = native::var_ptr(u64::from(relid), i64::from(att) as u64, aw[0], aw[1], aw[2], 0)?;
        // SAFETY: makeVar returned the attribute just requested.
        let s = sip_add_key_col_impl(&mut with, unsafe { planner::live(mv)? })?;
        *slot = s;
        if s < 0 {
            return Ok(false);
        }
    }
    *inp = with;
    Ok(true)
}
