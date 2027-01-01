#![cfg(feature = "host-pg")]
use crate::hooks::{sift_agg_part_prune_at_start, sift_agg_part_prune_plan};
use crate::ile::host_spec::sift_agg_spec_renames;
use crate::ile::keys_src::{plan_bind_impl, rel_sources_vec};
use crate::ile::safety;
use crate::plan::abi::rewrite::{CAggPlan, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, agg_kind_distinct};
use crate::plan::bridge::ast_helpers::coll_det;
use crate::plan::bridge::pg::{
    copy_object, expr_replace_kids, expr_type_mod_coll, lappend, list_make2, palloc, run_pg,
};
use crate::plan::fuse::api::{fuse_plan_ok_impl, fuse_plan_paths};
use crate::plan::host::inspect;
use crate::plan::host::rewrite::set;
use crate::plan::ir::emit_cost::partition_rows_cost;
use crate::plan::rewrites::partition_sig::build_source_sig_rs;
use crate::plan::rewrites::plan::{add_group_path_impl, compile_on_impl, index_usable_impl};
use crate::plan::tail::topn_cost::rows_add_impl;
use crate::plan::tail::topn_rows::rows_compile_impl;
use core::{ffi::CStr, ptr};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource;
use sift_pg_base::abi::agg_types::CSiftAggPart;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, pg_try_call, planner};
use sift_pg_sys::pg as sys;
use sift_planner::plan_rewrites::part::{self, PartTemplate, PartTree, Partition, Scan, Slot};

type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
type Index<'a> = PgRef<'a, sys::IndexOptInfo>;
type Nodes<'a> = PgListRef<'a, sys::Node>;

/// One way to turn a plan over a fact table into a path; called once per source of the fact table.
pub(crate) trait FactPaths {
    fn compile(&self, p: &mut CAggPlan) -> Result<bool, SiftError>;
    fn add(&self, p: &mut CAggPlan) -> Result<(), SiftError>;
}
struct PartitionStmt<'a> {
    extra: Option<PgRef<'a, sift_abi::PgGroupPathExtra>>,
    group_exprs: PgListRef<'a, sys::Node>,
    topk: u32,
}
impl FactPaths for PartitionStmt<'_> {
    fn compile(&self, p: &mut CAggPlan) -> Result<bool, SiftError> {
        if self.topk > 0 {
            rows_compile_impl(p, self.topk)
        } else {
            let (extra, gexprs) =
                unsafe { (self.extra.and_then(|e| PgRef::from_raw(e.as_ptr().cast())), self.group_exprs) };
            compile_on_impl(p, extra, gexprs)
        }
    }
    fn add(&self, _: &mut CAggPlan) -> Result<(), SiftError> {
        Err(SiftError::invalid("partition paths are added after every partition compiled"))
    }
}
/// The partitioned relations of one query level.
struct QueryPartitions<'a> {
    root: Root<'a>,
}

impl<'a> QueryPartitions<'a> {
    fn append_info(&self, rel: Rel<'a>) -> Result<PgRef<'a, sys::AppendRelInfo>, SiftError> {
        self.root.append_info(rel.relid()).ok_or_else(|| SiftError::invalid("the relation is no partition"))
    }

    fn entry(&self, relid: u32) -> Result<PgRef<'a, sys::RangeTblEntry>, SiftError> {
        self.root.rte(relid).ok_or_else(|| SiftError::invalid("the relation has no range table entry"))
    }

    fn partition_kind(&self, parent: Rel<'a>, rel: Rel<'a>) -> Result<Partition<Rel<'a>>, SiftError> {
        let rte = self.entry(rel.relid())?;
        let rls = safety::root_rte_has_rls_impl(crate::pg::planner_node(&self.root.as_ptr().cast()), Some(rte))?;
        if rls || self.append_info(rel)?.parent_relid() != parent.relid() {
            return Ok(Partition::Unsupported);
        }
        Ok(match (rte.relkind() as u8, rte.inh()) {
            (RELKIND_PARTITIONED_TABLE, true) => Partition::Partitioned(rel),
            (RELKIND_RELATION, false) => Partition::Leaf(rel),
            _ => Partition::Unsupported,
        })
    }
}

/// `n`, an expression over `leaf`, over the columns of its partitioned parent `top`.
fn var_to_top<'a>(
    tree: &QueryPartitions<'a>,
    n: Option<PgRef<'_, sys::Node>>,
    leaf: Rel<'a>,
    top: u32,
    ok: &mut bool,
) -> Result<u64, SiftError> {
    let Some(node) = n else { return Ok(0) };
    let n = node.as_ptr().cast::<PgNode>();
    if let Some(var) = node.cast::<sys::Var>()
        && var.varno() as u32 == leaf.relid()
        && var.varlevelsup() == 0
    {
        let v = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) })?;
        let att = part::top_attno_of(tree, leaf, top, var.varattno())?;
        set::var_source(v, u64::from(top), i64::from(att) as u64);
        set::var_syntax(v, u64::from(top), i64::from(att) as u64);
        *ok &= att != 0;
        return Ok(v);
    }
    let kids = super::children(node, true, None)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(var_to_top(tree, k, leaf, top, ok)?);
    }
    expr_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) }, &mut nkids)
}

impl<'a> PartTree for QueryPartitions<'a> {
    type Error = SiftError;
    type Rel = Rel<'a>;
    type Index = Index<'a>;
    type Source = CSiftAggRelSource;

    fn parent(&self, rel: Rel<'a>) -> Result<(Rel<'a>, u32), SiftError> {
        let relid = self.append_info(rel)?.parent_relid();
        let parent = self.root.rel(relid).ok_or_else(|| SiftError::invalid("the partitioned parent is missing"))?;
        Ok((parent, relid))
    }

    fn columns(&self, rel: Rel<'a>) -> (u32, i16) {
        (rel.relid(), rel.max_attr())
    }

    fn translated(&self, rel: Rel<'a>) -> Result<impl Iterator<Item = Option<i16>>, SiftError> {
        let vars = self.append_info(rel)?.translated_vars();
        Ok(vars.iter().map(|var| var.and_then(PgRef::cast::<sys::Var>).map(|var| var.varattno())))
    }

    fn partitions(
        &self,
        rel: Rel<'a>,
    ) -> Result<Option<impl Iterator<Item = Result<Partition<Rel<'a>>, SiftError>>>, SiftError> {
        if rel.part_rels().is_null() {
            return Ok(None);
        }
        let live = rel.live_parts().iter().filter_map(move |i| rel.partition(i as u32));
        Ok(Some(live.filter_map(move |leaf| match planner::is_dummy(leaf) {
            Ok(true) => None,
            Ok(false) => Some(self.partition_kind(rel, leaf)),
            Err(error) => Some(Err(error.into())),
        })))
    }

    fn sources(&self, leaf: Rel<'a>) -> Result<Vec<CSiftAggRelSource>, SiftError> {
        rel_sources_vec(self.root, leaf)
    }

    fn scan(&self, source: &CSiftAggRelSource) -> Result<Scan<Index<'a>>, SiftError> {
        if source.is_table {
            return Ok(Scan::Table);
        }
        match source_index(source) {
            Some(index) if index_usable_impl(index.node())? => Ok(Scan::Index(index)),
            _ => Ok(Scan::Unusable),
        }
    }

    fn index_keys(&self, index: Index<'a>) -> impl Iterator<Item = i16> {
        index.key_columns().iter().map(|key| key as i16)
    }

    fn parent_index(
        &self,
        leaf: Rel<'a>,
        top: u32,
        index: Index<'a>,
        keys: &[i16],
    ) -> Result<Option<Index<'a>>, SiftError> {
        let copy = crate::plan::host::pg::make_or_copy(25, index.as_ptr().cast())?;
        let mut ok = true;
        // SAFETY: the lists of an index hold expression nodes.
        let list = |list: Nodes<'_>| unsafe { PgRef::from_raw(list.as_ptr().cast::<sys::Node>()) };
        let indpred = var_to_top(self, list(index.indpred()), leaf, top, &mut ok)?;
        let indexprs = match list(index.indexprs()) {
            Some(exprs) if ok => var_to_top(self, Some(exprs), leaf, top, &mut ok)?,
            exprs => exprs.map_or(0, |e| e.as_ptr() as u64),
        };
        if !ok {
            return Ok(None);
        }
        let columns: Vec<i32> = keys.iter().map(|&key| i32::from(key)).collect();
        let dst = crate::pg::node_raw(palloc(columns.len() * 4)?).cast::<i32>();
        // SAFETY: `dst` has room for the columns, and the copy is a new index in the planner context.
        unsafe {
            sift_pg_base::guard::write_slice(dst, &columns);
            set::index_expressions(PgRef::from_raw(copy), indpred, indexprs);
            set::index_keys(PgRef::from_raw(copy), PgRef::from_raw(dst.cast()));
            Ok(PgRef::from_raw(copy.cast()))
        }
    }

    fn with_attnos(&self, source: CSiftAggRelSource, attnos: Option<&[i16]>) -> Result<CSiftAggRelSource, SiftError> {
        let part_att = match attnos {
            Some(attnos) => with_current(|cx| cx.alloc_slice(attnos).map(|a| a.as_ptr()))?,
            None => ptr::null(),
        };
        Ok(CSiftAggRelSource { part_att, ..source })
    }

    fn with_index(&self, source: CSiftAggRelSource, index: Index<'a>) -> CSiftAggRelSource {
        CSiftAggRelSource { ix: index.as_ptr().cast(), ..source }
    }
}

fn source_index<'a>(source: &CSiftAggRelSource) -> Option<Index<'a>> {
    // SAFETY: a source names no index or one that the planner owns.
    unsafe { PgRef::from_raw(source.ix.cast()) }
}

/// Binds `source` into `plan` and hands its open relation to `bound`.
fn with_bound<R>(
    plan: &mut CAggPlan,
    source: &CSiftAggRelSource,
    body: impl FnOnce(&mut CAggPlan, bool, crate::pg::NodeOpt<'_>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    let rel = crate::plan::host::pg::open_scan_source(source.reloid, source.is_table)?;
    let relation = unsafe { PgRef::from_raw(rel) };
    // SAFETY: the plan and the open relation live until the relation is closed below; binding copies the source.
    let bound = unsafe { plan_bind_impl(PgRef::from_raw(ptr::from_mut(plan).cast()), source, relation) };
    let result = bound.and_then(|bound| body(plan, bound, relation));
    crate::plan::host::pg::close_scan_source(rel, source.is_table)?;
    result
}

struct Template<'a, 'p, 'cx> {
    memory: McxtRef<'cx>,
    root: Root<'a>,
    parent: Rel<'a>,
    out: Rel<'a>,
    stmt: &'p dyn FactPaths,
    first: &'p mut CAggPlan,
    scratch: Box<CAggPlan>,
}

impl Template<'_, '_, '_> {
    fn plan(&mut self, slot: Slot) -> &mut CAggPlan {
        match slot {
            Slot::First => &mut *self.first,
            Slot::Scratch => &mut self.scratch,
        }
    }
}

impl<'a, 'cx> PartTemplate for Template<'a, '_, 'cx> {
    type Error = SiftError;
    type Source = CSiftAggRelSource;
    type Keys = [Nodes<'a>; 2];
    type Layout = PgRef<'a, sys::Node>;
    type Context = PgMemCtx<'cx>;

    fn context(&mut self, name: &'static CStr) -> Result<PgMemCtx<'cx>, SiftError> {
        Ok(PgMemCtx::growing(self.memory, name)?)
    }

    fn in_context<R>(&mut self, cx: &PgMemCtx<'cx>, body: impl FnOnce(&mut Self) -> R) -> R {
        cx.mcxt().switch(|| body(self))
    }

    fn reset(&mut self, cx: &mut PgMemCtx<'cx>) -> Result<(), SiftError> {
        cx.reset()
    }

    fn signature(
        &mut self,
        source: &CSiftAggRelSource,
        slot: Slot,
        pg_derive: bool,
    ) -> Result<Option<(Vec<u8>, [Nodes<'a>; 2])>, SiftError> {
        let (root, parent, out) = (self.root, self.parent, self.out);
        let plan = self.plan(slot);
        *plan = CAggPlan::for_relation(root, parent, out);
        plan.pg_derive = pg_derive;
        with_bound(plan, source, |plan, bound, rel| {
            if !bound {
                return Ok(None);
            }
            // SAFETY: the relation stays open while its signature is built.
            let sig = match unsafe { PgRef::from_raw(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(rel).cast()) } {
                Some(rel) => build_source_sig_rs(plan, rel)?,
                None => Vec::new(),
            };
            let keys = plan.inputs().source_index.map_or([PgListRef::NIL; 2], |ix| {
                // SAFETY: the planner owns the lists of the index that the plan reads.
                unsafe { [ix.indexprs(), ix.indpred()].map(|list| PgListRef::from_raw(list.as_ptr())) }
            });
            Ok(Some((sig, keys)))
        })
    }

    fn copy_keys(&mut self, keys: [Nodes<'a>; 2]) -> Result<[Nodes<'a>; 2], SiftError> {
        let copy = |list: Nodes<'a>| -> Result<Nodes<'a>, SiftError> {
            let copied = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(list.as_ptr().cast()) })?;
            // SAFETY: the copy of a list is a list in the current context of the planner.
            Ok(unsafe { PgListRef::from_raw(crate::pg::node_ptr(copied).cast()) })
        };
        Ok([copy(keys[0])?, copy(keys[1])?])
    }

    fn same_keys(&self, a: [Nodes<'a>; 2], b: [Nodes<'a>; 2]) -> Result<bool, SiftError> {
        let same = |i: usize| {
            crate::ile::pg::nodes_equal(
                crate::pg::planner_node(&a[i].as_ptr().cast()),
                crate::pg::planner_node(&b[i].as_ptr().cast()),
            )
        };
        Ok(same(0)? && same(1)?)
    }

    fn compile(&mut self, source: &CSiftAggRelSource, slot: Slot) -> Result<Option<Self::Layout>, SiftError> {
        let stmt = self.stmt;
        let plan = self.plan(slot);
        // SAFETY: the specification was filled by the compile above it.
        let compiled =
            stmt.compile(plan)? && (source.part_att.is_null() || unsafe { sift_agg_spec_renames(&plan.spec)? });
        plan.spec.date_range_raises = false;
        plan.spec.fuse_paths_flags = 0;
        plan.spec.may_raise = false;
        if !compiled {
            return Ok(None);
        }
        let (quiet, range_raises) = fuse_plan_ok_impl(plan.inputs().planner, &plan.spec)?;
        plan.spec.may_raise = !quiet;
        plan.spec.date_range_raises = range_raises;
        if quiet {
            fuse_plan_paths(&mut plan.spec)?;
        }
        let mut spec = plan.spec;
        spec.relid = 0;
        spec.is_table = false;
        let packed = crate::ile::host_spec::pack_spec(&spec)?.as_ptr().cast::<sift_abi::PgNode>();
        let layout = list_make2(packed as u64, plan.scan_targets().as_ptr() as u64)?;
        // SAFETY: the new list is in the memory of the planner.
        Ok(unsafe { PgRef::from_raw(layout.as_ptr().cast()) })
    }

    fn same_layout(&self, a: Self::Layout, b: Self::Layout) -> Result<bool, SiftError> {
        crate::ile::pg::nodes_equal(
            crate::pg::planner_node(&a.as_ptr().cast()),
            crate::pg::planner_node(&b.as_ptr().cast()),
        )
    }

    fn same_definition(&self, a: &CSiftAggRelSource, b: &CSiftAggRelSource) -> Result<bool, SiftError> {
        if a.is_table != b.is_table || a.is_table {
            return Ok(a.is_table == b.is_table);
        }
        Ok(match (source_index(a), source_index(b)) {
            (Some(x), Some(y)) => {
                x.ncolumns() == y.ncolumns()
                    && x.nkeycolumns() == y.nkeycolumns()
                    && x.key_columns().iter().eq(y.key_columns().iter())
                    && x.key_opfamilies().iter().eq(y.key_opfamilies().iter())
            }
            _ => false,
        })
    }

    fn set_parts(
        &mut self,
        template: &CSiftAggRelSource,
        sources: &[CSiftAggRelSource],
        attnos: &[i16],
        cx: PgMemCtx<'cx>,
    ) -> Result<(), SiftError> {
        let plan = &mut *self.first;
        cx.mcxt().switch(|| {
            let mut parts = Vec::with_capacity(sources.len());
            for source in sources {
                parts.push(CSiftAggPart { relid: source.reloid, is_table: source.is_table });
                plan.intersect_store(u64::from(source.reloid), u64::from(source.is_table))?;
            }
            plan.spec.relid = template.reloid;
            plan.spec.is_table = false;
            // SAFETY: both arrays are in `cx`, which lives as long as the plan.
            unsafe {
                plan.spec.parts = CountedArray::copy_in(cx.mcxt(), &parts)?;
                plan.spec.part_atts = CountedArray::copy_in(cx.mcxt(), attnos)?;
            }
            Ok::<_, SiftError>(())
        })?;
        let _ = cx.into_raw();
        Ok(())
    }
}

/// Compiles `first` over every live leaf of `parent`.
fn compile_leaves<'a>(
    tree: &QueryPartitions<'a>,
    parent: Rel<'a>,
    out: Rel<'a>,
    stmt: &dyn FactPaths,
    first: &mut CAggPlan,
) -> Result<bool, SiftError> {
    let leaves = part::live_leaves(tree, parent)?;
    let list: Nodes<'_> = rel_list(&leaves)?;
    with_current(|memory| {
        let scratch = Box::new(CAggPlan::zero());
        let mut template = Template { memory, root: tree.root, parent, out, stmt, first: &mut *first, scratch };
        let Some(sources) = part::compile_partitions(tree, &mut template, parent, &leaves)? else { return Ok(false) };
        first.retain_source(parent)?;
        drop(sources);
        // SAFETY: a list of nodes is a list of pointers.
        let pruned = unsafe { PgListRef::from_raw(list.as_ptr()) };
        sift_agg_part_prune_plan(tree.root, parent, pruned, &mut first.spec)?;
        first.set_leaves(list);
        Ok(true)
    })
}

fn rel_list<'a, T>(rels: &[Rel<'a>]) -> Result<PgListRef<'a, T>, SiftError> {
    let list = rels.iter().try_fold(ptr::null_mut::<sift_abi::PgNode>(), |list, rel| {
        Ok::<_, SiftError>(crate::pg::node_raw(lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(list.cast()) },
            rel.as_ptr() as u64,
        )?))
    })?;
    // SAFETY: the new list is in the memory of the planner.
    Ok(unsafe { PgListRef::from_raw(list.cast()) })
}

/// Whether every partition key of `parent` is among the group clauses of the query.
fn groups_by_partition_key<'a>(root: Root<'a>, parent: Rel<'a>) -> Result<bool, SiftError> {
    let groups = root.processed_group_clause();
    let targets = root.processed_tlist().as_ptr().cast();
    for i in 0..inspect::part_count(parent) as usize {
        let key = inspect::part_key(parent, i as i64);
        // SAFETY: a partition key is a list of expressions.
        let exprs: Nodes<'a> = unsafe { PgListRef::from_raw(crate::pg::node_ptr(key.exprs).cast()) };
        let Some(expr) = exprs.get(0).filter(|e| exprs.len() == 1 && e.cast::<sys::Var>().is_some()) else {
            return Ok(false);
        };
        let mut grouped = false;
        for clause in groups.iter().flatten().filter_map(PgRef::cast::<sys::SortGroupClause>) {
            let group = crate::plan::host::pg::sort_expression(clause.as_ptr().cast(), targets)?;
            if crate::ile::pg::nodes_equal(
                crate::pg::planner_node(&group.cast()),
                crate::pg::planner_node(&expr.as_ptr().cast()),
            )? && crate::plan::host::pg::in_family(u64::from(clause.eqop()), key.family)? != 0
            {
                let collation =
                    expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(group.cast()) })?.2;
                grouped = u64::from(collation) == key.collation || coll_det(collation)?;
                if grouped {
                    break;
                }
            }
        }
        if !grouped {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether each partition can finish its own groups: none are shared and the counted values are apart.
fn groups_end_with_partition<'a>(root: Root<'a>, parent: Rel<'a>, spec: &CSiftAggSpec) -> Result<bool, SiftError> {
    let distinct = (0..spec.calls.len()).any(|i| agg_kind_distinct(spec.calls[i].kind));
    if !distinct || spec.sets.count() != 0 || spec.topk != 0 || !spec.ext.is_null() {
        return Ok(false);
    }
    let tree = QueryPartitions { root };
    for app in root.append_rel_list().iter().flatten().filter_map(PgRef::cast::<sys::AppendRelInfo>) {
        if app.parent_relid() == parent.relid()
            && tree.entry(app.child_relid())?.relkind() as u8 == RELKIND_PARTITIONED_TABLE
        {
            return Ok(false);
        }
    }
    groups_by_partition_key(root, parent)
}

pub fn partition_paths_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    input_rel: Option<PgRef<'_, sys::RelOptInfo>>,
    output_rel: Option<PgRef<'_, sys::RelOptInfo>>,
    extra: Option<PgRef<'_, sift_abi::PgGroupPathExtra>>,
    group_exprs_r: PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), SiftError> {
    let (Some(root), Some(input), Some(out)) = (root, input_rel, output_rel) else { return Ok(()) };
    let mut first = CAggPlan::zero();
    let stmt = PartitionStmt { extra, group_exprs: group_exprs_r, topk: 0 };
    if !compile_leaves(&QueryPartitions { root }, input, out, &stmt, &mut first)? {
        return Ok(());
    }
    first.spec.part_finish = groups_end_with_partition(root, input, &first.spec)?;
    let having = crate::pg::opt_abi(extra).and_then(crate::plan::host::rewrite::group_having);
    add_group_path_impl(&mut first, out, group_exprs_r, having)
}

pub fn add_rows_partition_paths_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    input_rel: Option<PgRef<'_, sys::RelOptInfo>>,
    output_rel: Option<PgRef<'_, sys::RelOptInfo>>,
    k: u32,
) -> Result<(), SiftError> {
    let (Some(root), Some(input), Some(out)) = (root, input_rel, output_rel) else { return Ok(()) };
    let mut first = CAggPlan::zero();
    let stmt = PartitionStmt { extra: None, group_exprs: PgListRef::NIL, topk: k };
    if !compile_leaves(&QueryPartitions { root }, input, out, &stmt, &mut first)? {
        return Ok(());
    }
    let (fed, scan) = partition_rows_cost(&first)?;
    let prune_start =
        unsafe { pg_try_call(|| sift_agg_part_prune_at_start((&raw const first.spec).cast_mut().cast())) }?;
    let div = if prune_start { f64::from(first.spec.parts.count()) } else { 1.0 };
    rows_add_impl((root, out), &mut first, k, input.rows() / div, fed, scan, PgListRef::NIL, 0.0, 0.0)
}

pub unsafe extern "C" fn sift_agg_top_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const PgNode,
    top: u32,
    attno: i16,
) -> i16 {
    unsafe {
        run_pg(0, || {
            top_attno_of_impl(PgRef::from_raw(root.cast()), PgRef::from_raw(leaf.cast_mut().cast()), top, attno)
        })
    }
}

pub unsafe extern "C" fn sift_agg_leaf_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const PgNode,
    top: u32,
    attno: i16,
) -> i16 {
    unsafe {
        run_pg(0, || {
            let (Some(root), Some(leaf)) = (PgRef::from_raw(root.cast()), PgRef::from_raw(leaf.cast_mut().cast()))
            else {
                return Ok(0);
            };
            part::leaf_attno_of(&QueryPartitions { root }, leaf, top, attno)
        })
    }
}

/// `index` of a partition with the columns of its parent `top`, or `None` when a column is missing there.
pub fn index_as_parent<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    leaf: PgRef<'p, sys::RelOptInfo>,
    top: u32,
    index: PgRef<'p, sys::IndexOptInfo>,
) -> Result<Option<PgRef<'p, sys::IndexOptInfo>>, SiftError> {
    part::index_as_parent(&QueryPartitions { root }, leaf, top, index)
}

/// The columns of a partition by those of its parent `top`, or `None` when they are the same.
pub fn table_attnos<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    leaf: PgRef<'a, sys::RelOptInfo>,
    top: PgRef<'a, sys::RelOptInfo>,
) -> Result<Option<Vec<i16>>, SiftError> {
    part::table_attnos(&QueryPartitions { root }, leaf, top)
}

pub(crate) fn fact_paths(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    fact: Option<PgRef<'_, sys::RelOptInfo>>,
    out: Option<PgRef<'_, sys::RelOptInfo>>,
    stmt: &dyn FactPaths,
) -> Result<(), SiftError> {
    let (Some(root), Some(fact), Some(out)) = (root, fact, out) else { return Ok(()) };
    let tree = QueryPartitions { root };
    if partitioned_rel_ok_impl(Some(root), Some(fact))? {
        let mut first = CAggPlan::zero();
        if compile_leaves(&tree, fact, out, stmt, &mut first)? {
            stmt.add(&mut first)?;
        }
        return Ok(());
    }
    for source in tree.sources(fact)? {
        let mut plan = CAggPlan::for_relation(root, fact, out);
        with_bound(&mut plan, &source, |plan, bound, _| {
            if bound && stmt.compile(plan)? {
                stmt.add(plan)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub fn top_attno_of_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    leaf: Option<PgRef<'_, sys::RelOptInfo>>,
    top: u32,
    attno: i16,
) -> Result<i16, SiftError> {
    let (Some(root), Some(leaf)) = (root, leaf) else { return Ok(0) };
    part::top_attno_of(&QueryPartitions { root }, leaf, top, attno)
}

pub fn partitioned_rel_ok_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
) -> Result<bool, SiftError> {
    let (Some(root), Some(rel)) = (root, rel) else { return Ok(false) };
    let simple = matches!(rel.reloptkind(), sys::RelOptKind::RELOPT_BASEREL | sys::RelOptKind::RELOPT_OTHER_MEMBER_REL);
    let parent = |rte: PgRef<'_, sys::RangeTblEntry>| {
        rte.inh() && rte.relkind() as u8 == RELKIND_PARTITIONED_TABLE && rte.tablesample().is_none()
    };
    Ok(simple
        && !rel.part_scheme().is_null()
        && root.rte(rel.relid()).is_some_and(parent)
        && rel.lateral_relids().iter().next().is_none()
        && !safety::query_has_rls_root_impl(crate::pg::planner_node(&root.as_ptr().cast()))?
        && safety::rel_security_ok_impl(root, Some(rel))?
        && !crate::plan::pb::gsets::reads_other_score_rs(Some(root), rel.relid())?)
}

/// The live leaf partitions of `parent` as a planner list.
pub fn live_leaf_list<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    parent: PgRef<'a, sys::RelOptInfo>,
) -> Result<PgListRef<'a, sys::RelOptInfo>, SiftError> {
    rel_list(&part::live_leaves(&QueryPartitions { root }, parent)?)
}
