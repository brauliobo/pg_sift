/* agg/plan/path_build.c - shared builders for aggregate custom paths and scans. */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "utils/lsyscache.h"

#include "agg/cost/cost.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/join/pairs.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/int.h"
#include "agg/scope/route.h"
#include "agg/vexpr.h"
#include "core/explain.h"

void
sift_agg_explain_index(ExplainState *es, Oid relid, bool is_table)
{
	ExplainPropertyText(is_table ? "Table" : "Index", get_rel_name(relid), es);
	if (!is_table)
		sift_explain_index(es, relid);
}

void
sift_agg_explain_count(ExplainState *es, const char *label, int64 value)
{
	ExplainPropertyInteger(label, NULL, value, es);
}

void
sift_agg_add_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths)
{
	add_path(output_rel, sift_agg_make_path(output_rel, methods, startup, total, rows, pathkeys, custom_private, custom_paths));
}

Path *
sift_agg_make_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths)
{
	CustomPath *cp = makeNode(CustomPath);

	cp->path.pathtype = T_CustomScan;
	cp->path.parent = output_rel;
	cp->path.pathtarget = output_rel->reltarget;
	cp->path.rows = clamp_row_est(rows);
	cp->path.startup_cost = startup;
	cp->path.total_cost = total;
	cp->path.pathkeys = pathkeys;
	cp->methods = methods;
	cp->custom_private = custom_private;
	cp->custom_paths = custom_paths;
	return &cp->path;
}

static bool subpath_has_gather(const Path *p);
static bool list_has_gather(const List *paths);

Path *
sift_agg_make_parallel_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, int nworkers, List *pathkeys, List *custom_private, List *custom_paths)
{
	Path	   *p = sift_agg_make_path(output_rel, methods, startup, total, rows, pathkeys, custom_private, custom_paths);

	Assert(!list_has_gather(custom_paths));
	p->parallel_aware = true;
	p->parallel_safe = true;
	p->parallel_workers = nworkers;
	return p;
}

void
sift_agg_stage_target(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *output_rel)
{
	output_rel->reltarget = root->upper_targets[stage];
}

bool
sift_agg_collect_params(Node *n, List **out)
{
	if (n == NULL || IsA(n, SubPlan))
		return false;
	if (IsA(n, Param))
	{
		*out = lappend(*out, n);
		return false;
	}
	return expression_tree_walker(n, sift_agg_collect_params, out);
}

void
sift_agg_spec_collect_params(const SiftAggSpec *spec, List **out)
{
	sift_agg_collect_params((Node *) list_make4(spec->indexqual, spec->vqual, spec->filter, spec->topk_count), out);
	sift_agg_collect_params((Node *) list_make2(spec->prune_array, spec->skip), out);
	for (const SiftAggScopeRoute *r = spec->route; r != NULL; r = r->next)
		sift_agg_collect_params((Node *) r->keys, out);
	foreach_ptr(List, item, spec->pgexpr)
		sift_agg_collect_params(linitial(item), out);
	if (spec->ext == NULL)
		return;
	sift_agg_collect_params((Node *) list_make3(spec->ext->where, spec->ext->heap_where, spec->ext->jexpr), out);
	foreach_ptr(List, tq, spec->ext->test_quals)
		sift_agg_collect_params((Node *) list_make4(linitial(tq), lsecond(tq), lthird(tq), list_length(tq) > 3 ? list_nth(tq, 3) : NIL), out);
}

Plan *
sift_agg_plan_scan(PlannerInfo *root, CustomPath *best, List *tlist, const CustomScanMethods *methods, Oid indexoid, const Node *exprs)
{
	CustomScan *cs = makeNode(CustomScan);

	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->custom_private = best->custom_private;
	sift_agg_collect_params((Node *) exprs, &cs->custom_exprs);
	cs->methods = methods;
	root->glob->relationOids = lappend_oid(root->glob->relationOids, indexoid);
	return &cs->scan.plan;
}

List *
sift_agg_scan_tlist(const List *exprs, Index relid, NodeTag extra)
{
	List	   *tlist = NIL;
	Bitmapset  *seen_vars = NULL;

	foreach_ptr(Node, n, pull_var_clause((Node *) exprs, PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS))
	{
		const bool	var = IsA(n, Var) && ((Var *) n)->varno == relid && ((Var *) n)->varlevelsup == 0 && bms_is_empty(((Var *) n)->varnullingrels);
		const int	bit = var ? ((Var *) n)->varattno - FirstLowInvalidHeapAttributeNumber : 0;

		if (nodeTag(n) != extra && (!IsA(n, Var) || ((Var *) n)->varno != relid || ((Var *) n)->varlevelsup != 0))
			return NIL;
		if (var ? bms_is_member(bit, seen_vars) : tlist_member((Expr *) n, tlist) != NULL)
			continue;
		seen_vars = var ? bms_add_member(seen_vars, bit) : seen_vars;
		sift_agg_tlist_add(&tlist, (Expr *) copyObject(n), NULL, false);
	}
	return tlist;
}

static bool
renumber_aggs_walker(Node *n, List **seen)
{
	if (n == NULL)
		return false;
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;

		if (a->agglevelsup == 0)
		{
			Aggref		key = *a;
			int			idx = -1;

			key.aggno = key.aggtransno = -1;
			foreach_ptr(Aggref, s, *seen)
			{
				if (equal(&key, s))
				{
					idx = foreach_current_index(s);
					break;
				}
			}
			if (idx < 0)
			{
				Aggref	   *stored = palloc(sizeof(Aggref));

				*stored = key;
				idx = list_length(*seen);
				*seen = lappend(*seen, stored);
			}
			a->aggno = a->aggtransno = idx;
		}
		return false;
	}
	return expression_tree_walker(n, renumber_aggs_walker, seen);
}

static bool
serial_fallback_path_ok(const Path *p)
{
	return p->param_info == NULL && !p->parallel_aware && p->parallel_safe && !subpath_has_gather(p);
}

static Path *
serial_input_path(const RelOptInfo *input_rel)
{
	Path	   *best = NULL;

	if (input_rel->cheapest_total_path != NULL && serial_fallback_path_ok(input_rel->cheapest_total_path))
		return input_rel->cheapest_total_path;
	foreach_ptr(Path, p, input_rel->pathlist)
		if (serial_fallback_path_ok(p) && (best == NULL || compare_path_costs(p, best, TOTAL_COST) < 0))
			best = p;
	return best;
}

static Path *
find_groupingsets_path(const List *paths, bool serial_only, ProjectionPath **pp_out)
{
	foreach_ptr(Path, path, paths)
	{
		if (IsA(path, GroupingSetsPath))
		{
			if (!serial_only || serial_fallback_path_ok(((const GroupingSetsPath *) path)->subpath))
			{
				*pp_out = NULL;
				return path;
			}
		}
		if (IsA(path, ProjectionPath) && IsA(((ProjectionPath *) path)->subpath, GroupingSetsPath))
		{
			Path	   *sub = ((ProjectionPath *) path)->subpath;

			if (!serial_only || serial_fallback_path_ok(((const GroupingSetsPath *) sub)->subpath))
			{
				*pp_out = (ProjectionPath *) path;
				return sub;
			}
		}
	}
	return NULL;
}

static Path *
postgres_groupingsets_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, bool serial_only)
{
	ProjectionPath *pp = NULL;
	const GroupingSetsPath *gsp = (const GroupingSetsPath *) find_groupingsets_path(out->pathlist, serial_only, &pp);
	AggClauseCosts costs = {0};
	GroupingSetsPath *fresh;
	Path	   *subpath;

	if (gsp == NULL)
		foreach_ptr(Path, path, out->pathlist)
			if (IsA(path, CustomPath) &&
				(gsp = (const GroupingSetsPath *) find_groupingsets_path(((const CustomPath *) path)->custom_paths, serial_only, &pp)) != NULL)
				break;
	if (gsp == NULL && serial_only)
	{
		gsp = (const GroupingSetsPath *) find_groupingsets_path(out->pathlist, false, &pp);
		if (gsp == NULL)
			foreach_ptr(Path, path, out->pathlist)
				if (IsA(path, CustomPath) &&
					(gsp = (const GroupingSetsPath *) find_groupingsets_path(((const CustomPath *) path)->custom_paths, false, &pp)) != NULL)
					break;
	}
	if (gsp == NULL)
		return NULL;
	subpath = gsp->subpath;
	if (serial_only && !serial_fallback_path_ok(subpath))
	{
		subpath = serial_input_path(input_rel);
		if (subpath == NULL)
			return NULL;
		if (gsp->subpath->pathkeys != NIL && !pathkeys_contained_in(gsp->subpath->pathkeys, subpath->pathkeys))
			subpath = (Path *) create_sort_path(root, input_rel, subpath, gsp->subpath->pathkeys, -1.0);
	}
	get_agg_clause_costs(root, AGGSPLIT_SIMPLE, &costs);
	fresh = create_groupingsets_path(root, out, subpath, copyObject(having), gsp->aggstrategy, gsp->rollups, &costs);
	if (pp != NULL)
	{
		fresh->path.pathtarget = gsp->path.pathtarget;
		return (Path *) create_projection_path(root, out, (Path *) fresh, target);
	}
	if (target != out->reltarget && !equal(target->exprs, out->reltarget->exprs))
		return (Path *) create_projection_path(root, out, (Path *) fresh, target);
	return (Path *) fresh;
}

static Path *
postgres_path_for(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups, bool serial_only)
{
	AggClauseCosts costs = {0};
	const bool	hashed = root->processed_groupClause != NIL && root->numOrderedAggs == 0 && grouping_is_hashable(root->processed_groupClause);
	AggStrategy strategy = hashed ? AGG_HASHED : root->parse->groupClause != NIL ? AGG_SORTED : AGG_PLAIN;
	Path	   *in = serial_only ? serial_input_path(input_rel) : input_rel->cheapest_total_path;
	PathTarget *agg_target;
	List	   *agg_having;
	List	   *seen = NIL;

	if (root->parse->groupingSets != NIL)
		return postgres_groupingsets_path(root, input_rel, out, target, having, serial_only);
	if (in == NULL)
		return NULL;
	agg_target = copy_pathtarget(target);
	agg_having = copyObject(having);

	agg_target->exprs = copyObject(target->exprs);
	renumber_aggs_walker((Node *) agg_target->exprs, &seen);
	renumber_aggs_walker((Node *) agg_having, &seen);
	if (!hashed && !pathkeys_contained_in(root->group_pathkeys, in->pathkeys))
		in = (Path *) create_sort_path(root, input_rel, in, root->group_pathkeys, -1.0);
	get_agg_clause_costs(root, AGGSPLIT_SIMPLE, &costs);
	set_pathtarget_cost_width(root, agg_target);
	return (Path *) create_agg_path(root, out, in, agg_target, strategy, AGGSPLIT_SIMPLE, root->processed_groupClause, agg_having, &costs, groups);
}

Path *
sift_agg_postgres_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups)
{
	return postgres_path_for(root, input_rel, out, target, having, groups, false);
}

Path *
sift_agg_postgres_serial_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups)
{
	return postgres_path_for(root, input_rel, out, target, having, groups, true);
}

/* add_path can free a dominated path's top node, but its inputs remain in the planner context. */
static Path *
retain_group_path(const Path *path)
{
	Size		size;
	Path	   *copy;

	switch (nodeTag(path))
	{
		case T_AggPath: size = sizeof(AggPath); break;
		case T_GroupPath: size = sizeof(GroupPath); break;
		case T_GroupingSetsPath: size = sizeof(GroupingSetsPath); break;
		case T_ProjectionPath: size = sizeof(ProjectionPath); break;
		default: return NULL;
	}
	copy = palloc(size);
	return memcpy(copy, path, size);
}

Path *
sift_agg_postgres_join_path(AggPlan *p)
{
	PlannerInfo *root = p->root;
	RelOptInfo	native = *p->out;
	Path	   *best;

	/* A native recordset scan would reopen the evaluation-order proof for an inlined CTE. */
	if (root->tuple_fraction != 0.0 || root->parse->limitCount != NULL || root->parse->limitOffset != NULL ||
		sift_cte_join_needs_deferred_fence(root))
		return NULL;
	native.pathlist = NIL;
	foreach_ptr(Path, path, p->out->pathlist)
		if (!sift_agg_join_has_custom_path(path))
			native.pathlist = lappend(native.pathlist, path);
	if (native.pathlist == NIL)
		return NULL;
	set_cheapest(&native);
	best = native.cheapest_total_path;
	return pathkeys_contained_in(root->sort_pathkeys, best->pathkeys) &&
		pathkeys_contained_in(root->distinct_pathkeys, best->pathkeys) && pathkeys_contained_in(root->window_pathkeys, best->pathkeys) ? retain_group_path(best) : NULL;
}

static int
total_cost_order(const ListCell *a, const ListCell *b)
{
	return compare_path_costs(lfirst(a), lfirst(b), TOTAL_COST);
}

static bool
list_has_gather(const List *paths)
{
	foreach_ptr(Path, child, paths)
		if (subpath_has_gather(child))
			return true;
	return false;
}

static bool
subpath_has_gather(const Path *p)
{
	while (p != NULL)
	{
		if (IsA(p, GatherPath) || IsA(p, GatherMergePath))
			return true;
		if (IsA(p, SortPath))
			p = ((const SortPath *) p)->subpath;
		else if (IsA(p, IncrementalSortPath))
			p = ((const IncrementalSortPath *) p)->spath.subpath;
		else if (IsA(p, ProjectionPath))
			p = ((const ProjectionPath *) p)->subpath;
		else if (IsA(p, MaterialPath))
			p = ((const MaterialPath *) p)->subpath;
		else if (IsA(p, MemoizePath))
			p = ((const MemoizePath *) p)->subpath;
		else if (IsA(p, UniquePath))
			p = ((const UniquePath *) p)->subpath;
		else if (IsA(p, SubqueryScanPath))
			p = ((const SubqueryScanPath *) p)->subpath;
		else if (IsA(p, LimitPath))
			p = ((const LimitPath *) p)->subpath;
		else if (IsA(p, LockRowsPath))
			p = ((const LockRowsPath *) p)->subpath;
		else if (IsA(p, AggPath))
			p = ((const AggPath *) p)->subpath;
		else if (IsA(p, GroupPath))
			p = ((const GroupPath *) p)->subpath;
		else if (IsA(p, GroupingSetsPath))
			p = ((const GroupingSetsPath *) p)->subpath;
		else if (IsA(p, WindowAggPath))
			p = ((const WindowAggPath *) p)->subpath;
		else if (IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath))
		{
			const JoinPath *j = (const JoinPath *) p;

			if (subpath_has_gather(j->outerjoinpath))
				return true;
			p = j->innerjoinpath;
		}
		else if (IsA(p, AppendPath))
			return list_has_gather(((const AppendPath *) p)->subpaths);
		else if (IsA(p, MergeAppendPath))
			return list_has_gather(((const MergeAppendPath *) p)->subpaths);
		else if (IsA(p, CustomPath))
			return list_has_gather(((const CustomPath *) p)->custom_paths);
		else
			return false;
	}
	return false;
}

void
sift_agg_price_distinct_sorts(PlannerInfo *root, RelOptInfo *out)
{
	bool		priced = false;

	foreach_ptr(Path, path, out->pathlist)
		if (IsA(path, AggPath))
		{
			const AggPath *agg = (const AggPath *) path;
			const double groups = Max(agg->numGroups, 1.0);
			Cost		cost;

			if (subpath_has_gather(agg->subpath))
				continue;
			cost = sift_agg_distinct_sort_cost(root, agg->subpath->rows / groups);
			path->startup_cost += cost;
			path->total_cost += groups * cost;
			priced |= cost > 0;
		}
	if (priced)
		list_sort(out->pathlist, total_cost_order);
}
