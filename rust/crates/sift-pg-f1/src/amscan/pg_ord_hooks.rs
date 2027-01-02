use crate::abi::consts::{RELOPT_BASEREL, SIFT_FORMAT_MAJOR};
use crate::abi::consts_shared::SIFT_FORMAT2_MAJOR;
use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::F1A_ANYELEMENTOID as ANYELEMENTOID;
use crate::abi::pg_req::F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR;
use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
use crate::abi::pg_req::F1A_TAG_INDEX_PATH as TAG_INDEX_PATH;
use crate::abi::pg_req::F1A_TAG_LIST as TAG_LIST;
use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{RootCatalog, RootFormat};
use crate::amscan::cost_ranges::sift_rs_col_amcostestimate;
use crate::amscan::ordered::sift_col_ordered_type;
use crate::amscan::pg_cost_paths::{CostEnv, cost_env, is_scope_journal_rel, node_inspect, scope_journal_managed};
use crate::amscan::plan_view::{Attnos, PlanIndex, PlanRel, hook_rel, plan_index, plan_rel};
use crate::consts::{BT_EQUAL, BT_GREATER, BT_LESS};
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::keycols::list_has_str;
use crate::leaf::pg;
use crate::root::pg_callbacks::{list_pair, opt_cstr};
use crate::root::rel_cache::leaf_cache_entry;
use core::ffi::c_char;
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
fn column_not_null(relid: u32, attno: i32) -> Result<bool, SiftError> {
    let r = pg_leaf!(RootCatalog; i32s_0: attno, u32s_0: relid, b3: true).try_run()?;
    Ok(r.b1 && r.b2)
}
fn ordered_pair_mode(indexoid: u32, tuples: f64) -> Result<bool, SiftError> {
    unsafe {
        let irel = OpenRel::<IndexRel>::open(indexoid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let (ls, _, _, _) = leaf_cache_entry(&irel, None)?;
        let scan = crate::amscan::pg::col_rel_scan_info(&irel)?;
        let (f1, f2) = (scan.first_leaf(1), scan.first_leaf(2));
        let ok = if !ls.is_null() && f1 >= 0 && f2 >= 0 {
            let s2 = &crate::guard::opt_slice(ls, f2 as usize + 1)[f2 as usize];
            s2.gord_gcol == f1 && s2.gord_grp_rows >= tuples.max(1.0) * 0.95 && s2.gord_compact_blocks <= 0.0
        } else {
            false
        };
        Ok(ok)
    }
}
/// The restriction `gvar = value` of a relation, which fixes the group of a pair scan.
fn group_equality<'a>(
    rel: &PlanRel<'a>,
    gvar: PgRef<'_, Node>,
    gvtype: u32,
    gfam: u32,
) -> Result<Option<PgRef<'a, Node>>, SiftError> {
    let eq_op = pg::get_opfamily_member(gfam, gvtype, BT_EQUAL)?;
    unsafe {
        for ri in rel.restrictions.iter().flatten() {
            let (clause, required, pseudo) = pg::pseudoconstant(&*ri.as_ptr().cast());
            let clause = PgRef::from_raw(clause.map_or(ptr::null_mut(), |n| n.as_ptr()).cast::<Node>());
            let ci = node_inspect(clause);
            if ci.0 != TAG_OPER_EXPR
                || pseudo
                || !pg::bms_equal(
                    required.as_ptr().cast::<sift_abi::PgBitmapset>().as_ref(),
                    rel.relids.as_ptr().cast::<sift_abi::PgBitmapset>().as_ref(),
                )
                || ci.args().len() != 2
                || ci.1 != eq_op
            {
                continue;
            }
            let (a0, a1) = list_pair(ci.args());
            if !sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::equal(a0.as_ptr().cast(), gvar.as_ptr().cast())
            })? {
                continue;
            }
            if sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::exprType(a1.as_ptr().cast()))? == gvtype
                && !sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_base::pg::externs::contain_vars_of_level(a1.as_ptr().cast(), 0)
                })?
                && !sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_base::pg::server::contain_volatile_functions(a1.as_ptr().cast())
                })?
            {
                return Ok(Some(ri));
            }
        }
    }
    Ok(None)
}
/// What the ordered paths of one relation are added to.
struct Paths<'p> {
    root: &'p HostPlannerInfo,
    rel: &'p HostRel,
    plan: PlanRel<'p>,
    added: Vec<*mut sift_pg_sys::pg::IndexPath>,
}
impl Paths<'_> {
    /// An index path of `index` in the order of `keys`, in direction `dir`.
    fn push_ordered(
        &mut self,
        index: PgRef<'_, Node>,
        clauses: Option<PgRef<'_, Node>>,
        keys: PgListRef<'_, Node>,
        dir: i32,
    ) -> Result<(), SiftError> {
        let path = unsafe {
            pg::index_path(
                self.root,
                &*index.as_ptr().cast(),
                clauses.map(|n| &*n.as_ptr().cast()),
                None,
                None,
                keys.as_ptr().cast::<sift_abi::PgList>().as_ref(),
                dir,
                true,
                None,
                1.0,
            )
        }?;
        self.added.push(path.cast());
        Ok(())
    }
    fn add_pairs(
        &mut self,
        index: &PlanIndex<'_>,
        gvar: PgRef<'_, Node>,
        gvtype: u32,
        used: Attnos,
    ) -> Result<(), SiftError> {
        unsafe {
            if index.nkeys < 2 {
                return Ok(());
            }
            let (k0, k1) = (index.keys[0], index.keys[1]);
            if k1 <= 0 || !index.canreturn[1] || k1 == k0 {
                return Ok(());
            }
            let Some((kvar, kvtype)) = ordered_var(index, 1) else { return Ok(()) };
            if !used.without(k0)?.without(k1)?.is_empty() {
                return Ok(());
            }
            let gcls = pg::scan_default_btree_opclass(gvtype)?;
            let kcls = pg::scan_default_btree_opclass(kvtype)?;
            if gcls == 0 || kcls == 0 {
                return Ok(());
            }
            let (gfam, kfam) = (pg::get_opclass_family(gcls)?, pg::get_opclass_family(kcls)?);
            let eq = group_equality(&self.plan, gvar, gvtype, gfam)?;
            let clauses = match eq {
                Some(eq) => PgRef::from_raw(pg::create_path(&*eq.as_ptr().cast())?.cast::<Node>()),
                None => None,
            };
            let mut pair_index = None;
            for (dir, strategy) in [(1, BT_LESS), (-1, BT_GREATER)] {
                let gop = pg::get_opfamily_member(gfam, gvtype, strategy)?;
                let kop = pg::get_opfamily_member(kfam, kvtype, strategy)?;
                if gop == 0 || kop == 0 {
                    continue;
                }
                let relids = self.plan.relids.as_ptr().cast::<sift_abi::PgBitmapset>().as_ref();
                let keys = if eq.is_some() {
                    pg::build_expression_pathkey(self.root, &*kvar.as_ptr().cast(), kop, relids)?
                } else {
                    let first = pg::build_expression_pathkey(self.root, &*gvar.as_ptr().cast(), gop, relids)?;
                    if first.is_null() {
                        first
                    } else {
                        let second = pg::build_expression_pathkey(self.root, &*kvar.as_ptr().cast(), kop, relids)?;
                        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::list_concat(first, second))?
                    }
                };
                let keys = pg::truncate_pathkeys(self.root, self.rel, keys.cast::<sift_abi::PgList>().as_ref())?;
                if keys.is_null() {
                    continue;
                }
                if pair_index.is_none() {
                    let rte = pg::planner_rt_fetch(self.plan.relid, self.root);
                    if !column_not_null(rte.0, k0)? || !ordered_pair_mode(index.oid, self.plan.tuples)? {
                        return Ok(());
                    }
                    let name = c"sift_ordered_pair_scan".as_ptr().cast();
                    pair_index = PgRef::from_raw(pg::copy_index(index.node.as_ptr().cast(), name)?.cast::<Node>());
                }
                if let Some(pair_index) = pair_index {
                    self.push_ordered(pair_index, clauses, PgListRef::from_raw(keys.cast()), dir)?;
                }
            }
            Ok(())
        }
    }
    fn add_ordered(&mut self, index: &PlanIndex<'_>) -> Result<(), SiftError> {
        unsafe {
            let env = cost_env();
            let k0 = index.keys[0];
            if index.am != env.col_am_oid
                || index.partial
                || index.hypothetical
                || k0 <= 0
                || !index.canreturn[0]
                || pg::col_index_oid_engine(index.oid)? != u32::from(SIFT_FORMAT_MAJOR)
                || scope_journal_managed(index.oid)?
            {
                return Ok(());
            }
            let Some((var, vtype)) = ordered_var(index, 0) else { return Ok(()) };
            let used = Attnos::read_by(&self.plan, self.plan.relid)?;
            if !used.without(k0)?.is_empty() {
                return self.add_pairs(index, var, vtype, used);
            }
            let opclass = pg::scan_default_btree_opclass(vtype)?;
            if opclass == 0 {
                return Ok(());
            }
            let opfamily = pg::get_opclass_family(opclass)?;
            let name = c"sift_ordered_scan".as_ptr().cast();
            let ordered = PgRef::from_raw(pg::copy_index(index.node.as_ptr().cast(), name)?.cast::<Node>());
            let ordered = ordered.ok_or_else(|| SiftError::invariant("an index was not copied"))?;
            for (dir, strategy) in [(1, BT_LESS), (-1, BT_GREATER)] {
                let opno = pg::get_opfamily_member(opfamily, vtype, strategy)?;
                if opno == 0 {
                    continue;
                }
                let relids = self.plan.relids.as_ptr().cast::<sift_abi::PgBitmapset>().as_ref();
                let keys = pg::build_expression_pathkey(self.root, &*var.as_ptr().cast(), opno, relids)?;
                let keys = pg::truncate_pathkeys(self.root, self.rel, keys.cast::<sift_abi::PgList>().as_ref())?;
                if !keys.is_null() {
                    self.push_ordered(ordered, None, PgListRef::from_raw(keys.cast()), dir)?;
                }
            }
            Ok(())
        }
    }
}
/// The variable an index returns as its `at`-th column and its type, when an ordered scan can order it.
fn ordered_var<'a>(index: &PlanIndex<'a>, at: usize) -> Option<(PgRef<'a, Node>, u32)> {
    let te = index.targets.get(at)?;
    let var = unsafe {
        let (expr, _) = pg::resname(&*te.as_ptr().cast());
        expr.and_then(|n| PgRef::from_raw(n.as_ptr().cast::<Node>()))?
    };
    let info = node_inspect(Some(var));
    (info.0 == TAG_VAR && sift_col_ordered_type(info.1)).then_some((var, info.1))
}
fn add_ordered_paths_pg_try(root: &HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let plan = hook_rel(rel);
        if pg::planner_rt_fetch(plan.relid, root).1 || !pg::has_useful_pathkeys(root, &*rel.as_ptr().cast())? {
            return Ok(());
        }
        let mut paths = Paths { root, rel, plan, added: Vec::new() };
        for node in plan.indexes.iter().flatten() {
            let index = plan_index(node)?;
            paths.add_ordered(&index)?;
        }
        for path in paths.added {
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::add_path(rel.as_ptr().cast(), path.cast()))?;
        }
        Ok(())
    }
}
fn probe_loops(root: &HostPlannerInfo, outer: PgSet<'_>) -> f64 {
    let mut loops = 0.0f64;
    unsafe {
        let rels = sift_pg_base::sys::pg_planner_rels(ptr::from_ref(root).cast()).cast::<*mut Node>();
        for x in outer.iter() {
            if let Some(rel) = PgRef::from_raw(crate::guard::opt_slice(rels, x as usize + 1)[x as usize]) {
                let rel = plan_rel(rel);
                if rel.kind == RELOPT_BASEREL as i32 {
                    loops = if loops == 0.0 { rel.rows } else { loops.min(rel.rows) };
                }
            }
        }
    }
    loops.max(1.0)
}
fn add_address_paths(root: &HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    let env = cost_env();
    let plan = hook_rel(rel);
    let mut added = Vec::new();
    unsafe {
        for p in plan.paths.iter().flatten() {
            if node_inspect(Some(p)).0 != TAG_INDEX_PATH {
                continue;
            }
            let path = pg::path_info(&*p.as_ptr().cast());
            if !path.only
                || path.clauses.is_empty()
                || !path.order.is_empty()
                || pg::index_info(path.index, false, false).8 != env.col_am_oid
            {
                continue;
            }
            let loops = probe_loops(root, path.outer);
            let bitmap = pg::index_path(
                root,
                path.index,
                path.clauses.as_ptr().cast::<sift_abi::PgList>().as_ref(),
                path.order.as_ptr().cast::<sift_abi::PgList>().as_ref(),
                path.columns.as_ptr().cast::<sift_abi::PgList>().as_ref(),
                path.keys.as_ptr().cast::<sift_abi::PgList>().as_ref(),
                path.direction,
                false,
                path.outer.as_ptr().cast::<sift_abi::PgBitmapset>().as_ref(),
                loops,
            )?;
            let bitmapped = pg::path_info(&*bitmap);
            if bitmapped.total >= path.total {
                continue;
            }
            added.push(bitmap.cast::<sift_pg_sys::pg::Path>());
            let outer = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::externs::bms_union(plan.lateral.as_ptr().cast(), bitmapped.outer.as_ptr().cast())
            })?;
            let heap =
                pg::bitmap_heap_path(root, rel, &*bitmap.cast(), outer.cast::<sift_abi::PgBitmapset>().as_ref())?;
            added.push(heap.cast());
        }
        for path in added {
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::add_path(rel.as_ptr().cast(), path.cast()))?;
        }
    }
    Ok(())
}
fn index_holds_columns_read(
    query: &pg::F1PlannerInfo<'_>,
    index: &PlanIndex<'_>,
    relid: u32,
) -> Result<bool, SiftError> {
    let mut used = Attnos::default();
    // SAFETY: a list is a node.
    used.pull(unsafe { PgRef::<Node>::from_raw(query.targets.as_ptr().cast()) }, relid)?;
    used.pull(query.join, relid)?;
    used.pull(query.having, relid)?;
    Ok(used.iter().all(|attno| index.keys.contains(&attno)))
}
fn point_lookup_qual(
    qual: PgRef<'_, Node>,
    index: &PlanIndex<'_>,
    rel: &PlanRel<'_>,
    heapid: u32,
    columns: [&str; 2],
) -> Result<bool, SiftError> {
    let qi = node_inspect(Some(qual));
    let tag = qi.0;
    if !(tag == TAG_OPER_EXPR && qi.args().len() == 2 || tag == TAG_SAO_EXPR && qi.4) {
        return Ok(false);
    }
    let opno = qi.1;
    unsafe {
        let name = sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::get_opname(opno))?;
        if name.is_null() || sift_pg_base::guard::cstr_or_empty(name.cast()) != "=" {
            return Ok(false);
        }
        let (mut l, mut r) = list_pair(qi.args());
        let kind = |n| node_inspect(n).0;
        if tag == TAG_OPER_EXPR && kind(r) == TAG_VAR && kind(l) == TAG_CONST {
            core::mem::swap(&mut l, &mut r);
        }
        l = PgRef::from_raw(sift_pg_base::pg::ast::strip_relabel(l.as_ptr().cast()).cast());
        let (li, ri) = (node_inspect(l), node_inspect(r));
        if li.0 != TAG_VAR || ri.0 != TAG_CONST {
            return Ok(false);
        }
        let (varno, varattno, varlevelsup) = (li.7 as u32, li.8 as i16, li.9);
        if varno != rel.relid || varlevelsup != 0 || ri.4 {
            return Ok(false);
        }
        let mut keys = 1.0f64;
        if tag == TAG_SAO_EXPR {
            keys = f64::from(pg::datum_get_array_type_p(ri.6, false)?.3);
            if keys > 512.0 {
                return Ok(false);
            }
        }
        let mut column = pg_leaf!(RootFormat; i32s_0: 1, u32s_0: heapid, i32s_2: i32::from(varattno), b0: true);
        column.try_call()?;
        let colname = column.p1.cast::<c_char>();
        if colname.is_null() || !index.keys[..index.nkeys].contains(&i32::from(varattno)) {
            return Ok(false);
        }
        let name = sift_pg_base::guard::cstr_or_empty(colname);
        if !columns.iter().any(|list| list_has_str(list, name)) {
            return Ok(false);
        }
        let stats = pg_leaf!(RootCatalog; i32s_0: i32::from(varattno), u32s_0: heapid).try_run()?;
        if !stats.b1 {
            return Ok(false);
        }
        let distinct = stats.f64s_0;
        let per_key = if distinct < 0.0 { 1.0 / -distinct } else { rel.tuples / distinct.max(1.0) };
        Ok(per_key <= 16.0 && keys * per_key <= 1024.0)
    }
}
fn point_lookup_only(
    root: &HostPlannerInfo,
    query: &pg::F1PlannerInfo<'_>,
    index: &PlanIndex<'_>,
    rel: &PlanRel<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        if query.join.is_none() || query.quals.is_none() || query.from.len() != 1 || !query.simple_order {
            return Ok(false);
        }
        let idx = OpenRel::<IndexRel>::open(index.oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let tid_cols = sift_pg_base::pg::pstrdup_bytes_in_checked(
            core::ptr::null_mut(),
            (opt_cstr(&idx, 1).unwrap_or_default()).to_bytes(),
        )?;
        let ord_cols = sift_pg_base::pg::pstrdup_bytes_in_checked(
            core::ptr::null_mut(),
            (opt_cstr(&idx, 11).unwrap_or_default()).to_bytes(),
        )?;
        pg::invalidate(&idx)?;
        let columns = [tid_cols, ord_cols].map(|p| sift_pg_base::guard::cstr_or_empty(p));
        let whole = query.quals.map_or(ptr::null_mut(), |n| n.as_ptr());
        let info = node_inspect(query.quals);
        let quals = if info.0 == TAG_BOOL_EXPR && info.4 {
            info.args()
        } else if info.0 == TAG_LIST {
            PgListRef::from_raw(whole.cast())
        } else {
            let list =
                sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(ptr::null_mut(), whole.cast()))?;
            PgListRef::from_raw(list.cast())
        };
        let heapid = pg::planner_rt_fetch(rel.relid, root).0;
        for qual in quals.iter().flatten() {
            if !point_lookup_qual(qual, index, rel, heapid, columns)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn plain_index_for_rows_only(
    root: &HostPlannerInfo,
    query: &pg::F1PlannerInfo<'_>,
    index: &PlanIndex<'_>,
    rel: &PlanRel<'_>,
    env: &CostEnv,
) -> Result<(), SiftError> {
    if index.am != env.col_am_oid {
        return Ok(());
    }
    let engine = pg::col_index_oid_engine(index.oid)?;
    let agg_query = query.aggregates;
    let node = index.node.as_ptr().cast();
    unsafe {
        if engine == u32::from(SIFT_FORMAT_MAJOR) {
            if (!agg_query && !query.topn) || index.types.iter().any(|&t| t != ANYELEMENTOID) {
                return Ok(());
            }
            if !index_holds_columns_read(query, index, rel.relid)? || point_lookup_only(root, query, index, rel)? {
                return Ok(());
            }
            pg::index_info(&*node, true, true);
            return Ok(());
        }
        if engine != SIFT_FORMAT2_MAJOR as u32 || !env.enable_agg || !agg_query || query.subquery_or_rls {
            return Ok(());
        }
        let quals = query.quals.map_or(ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>();
        let join = query.join.map_or(ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>();
        let raises = |n: *mut sift_abi::PgNode| pg::agg_unplanned_node_may_raise(n.as_ref());
        if pg::agg_rel_security_ok(root, &*index.rel.as_ptr())?
            && !sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::contain_volatile_functions(quals))?
            && !raises(join.cast())?
            && !raises(query.targets.as_ptr().cast())?
            && index_holds_columns_read(query, index, rel.relid)?
        {
            pg::index_info(&*node, true, false);
        }
    }
    Ok(())
}
pub(crate) fn adjust_indexes_impl(root: &HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    let env = cost_env();
    let query = pg::query_info(root);
    let mut plan = hook_rel(rel);
    let mut list = plan.indexes;
    let mut i = 0;
    unsafe {
        while let Some(node) = list.get(i) {
            let index = plan_index(node)?;
            if index.am == env.col_am_oid {
                if !index.partial {
                    let idx = OpenRel::<IndexRel>::open(index.oid, LockMode::NO_LOCK)?;
                    let journal = is_scope_journal_rel(&idx);
                    drop(idx);
                    if journal? {
                        let shorter = sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_base::pg::externs::list_delete_nth_cell(list.as_ptr().cast(), i as i32)
                        })?;
                        let _ = pg::scan_relation_info(
                            &*rel.as_ptr().cast(),
                            true,
                            shorter.cast::<sift_abi::PgList>().as_ref(),
                        );
                        list = PgListRef::from_raw(shorter.cast());
                        plan.indexes = list;
                        continue;
                    }
                }
                plain_index_for_rows_only(root, &query, &index, &plan, &env)?;
                if !env.enable_col_scan {
                    pg::index_info(&*node.as_ptr().cast(), true, true);
                }
            }
            i += 1;
        }
    }
    Ok(())
}
pub(crate) fn set_rel_pathlist_impl(root: &HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    {
        add_address_paths(root, rel)?;
        add_ordered_paths_pg_try(root, rel)
    }
}
pub(crate) fn scan_init_pg() {
    {
        let _ = pg::col_scan_install();
    };
}
pub unsafe extern "C" fn sift_col_amcostestimate(
    root: *mut HostPlannerInfo,
    path: *mut sift_pg_base::sys::pg::IndexPath,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    sel: *mut f64,
    corr: *mut f64,
    pages: *mut f64,
) {
    unsafe {
        let rp = pg::path_info(&*path.cast());
        let rii = pg::index_info(rp.index, false, false);
        let mut ctx: CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_errctx_push(&mut ctx, rii.7);
        pg_global::result(|| {
            let path = PgRef::from_raw(path.cast()).ok_or_else(|| SiftError::invariant("no index path"))?;
            let cost = sift_rs_col_amcostestimate(&*root, path, loop_count)?;
            (*startup, *total, *sel) = (cost.startup, cost.total, cost.selectivity);
            (*corr, *pages) = (cost.correlation, cost.pages);
            Ok(())
        });
        sift_errctx_pop(&mut ctx);
    }
}
