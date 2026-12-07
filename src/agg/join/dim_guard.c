/*
 * agg/join/dim_guard.c - guarded-first raising dimension analysis (agg/join/pairs.h): proves when every retained PG path of out executes a raising singleton dimension in full once its quiet emptying guard dimensions are non-empty.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/join/pairs.h"
#include "agg/plan/join.h"
#include "agg/star/star.h"
#include "core/compat.h"
#include "miscadmin.h"

static Path *
whole_input(Path *p)
{
	if (sift_is_sorted_unique_path(p))
		return ((SiftSortedUniquePath *) p)->subpath;
	switch (nodeTag(p))
	{
		case T_AggPath:
			return ((AggPath *) p)->subpath;
		case T_GroupPath:
			return ((GroupPath *) p)->subpath;
		case T_GroupingSetsPath:
			return ((GroupingSetsPath *) p)->subpath;
		case T_WindowAggPath:
			return ((WindowAggPath *) p)->subpath;
		case T_SortPath:
			return ((SortPath *) p)->subpath;
		case T_IncrementalSortPath:
			return ((IncrementalSortPath *) p)->spath.subpath;
		case T_ProjectionPath:
			return ((ProjectionPath *) p)->subpath;
		case T_ProjectSetPath:
			return ((ProjectSetPath *) p)->subpath;
		case T_MaterialPath:
			return ((MaterialPath *) p)->subpath;
		case T_UniquePath:
			return ((UniquePath *) p)->subpath;
		case T_GatherPath:
			return ((GatherPath *) p)->subpath;
		case T_GatherMergePath:
			return ((GatherMergePath *) p)->subpath;
		default:
			return NULL;
	}
}

static bool
scan_path(const Path *p)
{
	return IsA(p, Path) || IsA(p, IndexPath) || IsA(p, BitmapHeapPath) || IsA(p, TidPath) || IsA(p, TidRangePath) || IsA(p, SubqueryScanPath) || IsA(p, ForeignPath) ||
		IsA(p, GroupResultPath) || IsA(p, MinMaxAggPath) || (IsA(p, CustomPath) && ((const CustomPath *) p)->custom_paths == NIL);
}

static Relids
rels_of(const Path *p)
{
	return bms_copy(IS_OTHER_REL(p->parent) ? p->parent->top_parent_relids : p->parent->relids);
}

static bool
keeps_side(JoinType jt, bool outer)
{
	return outer ? jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI : jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI;
}

static bool
hash_outer_first(const HashPath *h)
{
	const JoinType jt = h->jpath.jointype;

	return !keeps_side(jt, false) && !h->jpath.path.parallel_aware &&
		(keeps_side(jt, true) || h->jpath.outerjoinpath->startup_cost < h->jpath.innerjoinpath->total_cost);
}

static bool
merge_sorts_outer(const MergePath *m)
{
	return m->outersortkeys != NIL && sift_merge_outer_presorted(m) == 0;
}

static bool
strict_hash_clauses(List *clauses)
{
	if (clauses == NIL)
		return false;
	foreach_node(RestrictInfo, ri, clauses)
		if (!OidIsValid(ri->hashjoinoperator) || !op_strict(ri->hashjoinoperator))
			return false;
	return true;
}

static List *
own_paths(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *total = NULL,
			   *startup = NULL,
			   *part = NULL;
	List	   *sorted = NIL;
	double		fraction = root->tuple_fraction;

	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath))
		{
			if (total == NULL || compare_path_costs(p, total, TOTAL_COST) < 0)
				total = p;
			if (startup == NULL || compare_path_costs(p, startup, STARTUP_COST) < 0)
				startup = p;
			if (p->pathkeys != NIL)
				sorted = lappend(sorted, p);
		}
	if (total == NULL)
		return NIL;
	if (root->parse->limitCount == NULL && fraction <= 0.0)
	{
		if (enable_sort && sorted != NIL)
		{
			Path		sort;
			List	   *keep = NIL;

			sift_cost_internal_sort(&sort, root, total->total_cost, total->rows,
									total->pathtarget != NULL ? total->pathtarget->width : 0,
									0.0, work_mem, -1.0);
			foreach_ptr(Path, p, sorted)
			{
				const bool	more_disabled =
#if PG_VERSION_NUM >= 180000
					p->disabled_nodes > total->disabled_nodes;
#else
					sift_path_disabled(p) && !sift_path_disabled(total);
#endif
				const bool	less_disabled =
#if PG_VERSION_NUM >= 180000
					p->disabled_nodes < total->disabled_nodes;
#else
					!sift_path_disabled(p) && sift_path_disabled(total);
#endif

				if (!more_disabled && (less_disabled || p->total_cost <= sort.total_cost))
					keep = lappend(keep, p);
			}
			list_free(sorted);
			sorted = keep;
		}
		return lcons(total, sorted);
	}
	if (fraction >= 1.0 && total->rows > 0)
		fraction = Min(fraction / total->rows, 1.0);
	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

static bool
values_non_empty(const List *values_lists, bool need_any_row)
{
	if (values_lists == NIL)
		return false;
	if (need_any_row)
		return true;
	foreach_ptr(List, row, values_lists)
	{
		bool		all_nonnull = row != NIL;

		foreach_ptr(Node, cell, row)
			if (!IsA(cell, Const) || ((const Const *) cell)->constisnull)
			{
				all_nonnull = false;
				break;
			}
		if (all_nonnull)
			return true;
	}
	return false;
}

static bool
query_non_empty_values(const Query *q, bool need_any_row)
{
	const RangeTblEntry *vrte;

	if (q == NULL || q->commandType != CMD_SELECT || q->setOperations != NULL || q->limitCount != NULL ||
		q->limitOffset != NULL || q->havingQual != NULL || q->hasAggs || q->groupClause != NIL ||
		q->jointree == NULL || q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	vrte = rt_fetch(linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex, q->rtable);
	if (vrte->rtekind != RTE_VALUES || !values_non_empty(vrte->values_lists, need_any_row))
		return false;
	if (!need_any_row)
		foreach_node(TargetEntry, te, q->targetList)
			if (!IsA(te->expr, Var) && (!IsA(te->expr, Const) || ((const Const *) te->expr)->constisnull))
				return false;
	return true;
}

/* True if rels is an unfiltered VALUES list (or CTE/subquery over one) guaranteed to produce >= 1 row (with non-NULL join keys when !need_any_row). */
static bool
provably_non_empty_dim(PlannerInfo *root, Relids rels, bool need_any_row)
{
	Index		rti;
	const RelOptInfo *rel;
	const RangeTblEntry *rte;

	if (bms_membership(rels) != BMS_SINGLETON)
		return false;
	rti = bms_singleton_member(rels);
	rel = rti < root->simple_rel_array_size ? root->simple_rel_array[rti] : NULL;
	if (rel == NULL || rel->baserestrictinfo != NIL)
		return false;
	rte = planner_rt_fetch(rti, root);
	if (rte->rtekind == RTE_VALUES)
		return values_non_empty(rte->values_lists, need_any_row);
	if (rte->rtekind == RTE_SUBQUERY)
		return query_non_empty_values(rel->subroot != NULL ? rel->subroot->parse : rte->subquery, need_any_row);
	if (rte->rtekind == RTE_CTE && !rte->self_reference)
	{
		PlannerInfo *cr = root;

		for (uint32 up = 0; up < rte->ctelevelsup && cr != NULL; up++)
			cr = cr->parent_root;
		if (cr == NULL)
			return false;
		foreach_node(CommonTableExpr, cte, cr->parse->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0)
				return IsA(cte->ctequery, Query) && query_non_empty_values((const Query *) cte->ctequery, need_any_row);
	}
	return false;
}

static bool
quiet_guard_dim(PlannerInfo *root, const SiftAggGuardDim *dims, int nd, int nmain, Relids dim_rels,
				Path *p, bool need_any_row, int *guard_out, bool *non_empty_out)
{
	Path	   *cur = p;
	Path	   *in;
	Relids		rels;

	if (p == NULL)
		return false;
	while ((in = whole_input(cur)) != NULL)
	{
		if (cur->param_info != NULL)
			return false;
		cur = in;
	}
	if (cur->param_info != NULL || !scan_path(cur))
		return false;
	rels = rels_of(p);
	for (int g = 0; g < nmain && g < nd; g++)
	{
		if (bms_equal(rels, dims[g].rels) && !bms_equal(rels, dim_rels) &&
			sift_star_emptied_by_dim(dims[g].mode) && !dims[g].has_on &&
			!sift_agg_join_dim_quals_raise(root, dims[g].rels))
		{
			*guard_out = g;
			*non_empty_out = provably_non_empty_dim(root, dims[g].rels, need_any_row);
			bms_free(rels);
			return true;
		}
	}
	bms_free(rels);
	return false;
}

static bool
path_dim_guards(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block,
				const SiftAggGuardDim *dims, int nd, int nmain, uint32 *guards, uint32 *any_row_guards)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL)
		return false;
	if ((IsA(p, AggPath) && (((AggPath *) p)->aggstrategy == AGG_HASHED || ((AggPath *) p)->aggstrategy == AGG_PLAIN)) ||
		IsA(p, SortPath)
#if PG_VERSION_NUM < 190000
		|| (IsA(p, UniquePath) && ((UniquePath *) p)->umethod == UNIQUE_PATH_HASH)
#endif
		)
		return path_dim_guards(root, whole_input(p), dim_rels, false, dims, nd, nmain, guards, any_row_guards);
	if ((in = whole_input(p)) != NULL)
		return path_dim_guards(root, in, dim_rels, need_block, dims, nd, nmain, guards, any_row_guards);
	if (scan_path(p))
	{
		Relids		rels = rels_of(p);
		const bool	ok = !need_block && bms_equal(rels, dim_rels);

		bms_free(rels);
		*guards = 0;
		*any_row_guards = 0;
		return ok;
	}
	if (IsA(p, NestPath))
	{
		const JoinPath *jp = (const JoinPath *) p;
		int			g;
		bool		non_empty;

		if (path_dim_guards(root, jp->outerjoinpath, dim_rels, need_block, dims, nd, nmain, guards, any_row_guards))
			return true;
		if (!keeps_side(jp->jointype, false) &&
			quiet_guard_dim(root, dims, nd, nmain, dim_rels, jp->outerjoinpath, true, &g, &non_empty))
		{
			const bool	inner_block = need_block || jp->jointype == JOIN_SEMI || jp->jointype == JOIN_ANTI || jp->inner_unique;

			if (path_dim_guards(root, jp->innerjoinpath, dim_rels, inner_block, dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
				{
					*guards |= UINT32_C(1) << g;
					*any_row_guards |= UINT32_C(1) << g;
				}
				return true;
			}
		}
		return false;
	}
	if (IsA(p, HashPath))
	{
		const HashPath *hp = (const HashPath *) p;
		const JoinType jt = hp->jpath.jointype;
		int			g;
		bool		non_empty;

		if (!hash_outer_first(hp))
		{
			if (path_dim_guards(root, hp->jpath.innerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
				return true;
			if (!keeps_side(jt, true) && strict_hash_clauses(hp->path_hashclauses) &&
				quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.innerjoinpath, false, &g, &non_empty) &&
				path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels, need_block, dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
					*guards |= UINT32_C(1) << g;
				return true;
			}
			return false;
		}
		if (path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels, keeps_side(jt, true) ? need_block : true, dims, nd, nmain, guards, any_row_guards))
			return true;
		{
			const bool	any_row = keeps_side(jt, true) || !strict_hash_clauses(hp->path_hashclauses);

			if (quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.outerjoinpath, any_row, &g, &non_empty) &&
				path_dim_guards(root, hp->jpath.innerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
				{
					*guards |= UINT32_C(1) << g;
					if (any_row)
						*any_row_guards |= UINT32_C(1) << g;
				}
				return true;
			}
		}
		return false;
	}
	if (IsA(p, MergePath))
	{
		const MergePath *mp = (const MergePath *) p;
		const JoinType jt = mp->jpath.jointype;
		int			g;
		bool		non_empty;

		if (merge_sorts_outer(mp) &&
			path_dim_guards(root, mp->jpath.outerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
			return true;
		if (!keeps_side(jt, false) && mp->path_mergeclauses != NIL &&
			quiet_guard_dim(root, dims, nd, nmain, dim_rels, mp->jpath.outerjoinpath, false, &g, &non_empty) &&
			path_dim_guards(root, mp->jpath.innerjoinpath, dim_rels, mp->innersortkeys == NIL, dims, nd, nmain, guards, any_row_guards))
		{
			if (!non_empty)
				*guards |= UINT32_C(1) << g;
			return true;
		}
		return false;
	}
	return false;
}

bool
sift_agg_join_dim_guards(PlannerInfo *root, RelOptInfo *out, Relids dim_rels, const SiftAggGuardDim *dims, int nd, int nmain,
						 uint32 *guards, uint32 *any_row_guards)
{
	List	   *paths = own_paths(root, out);
	const bool	need_block = root->parse->limitCount != NULL || root->tuple_fraction > 0.0;
	bool		first = true;
	uint32		g0 = 0,
				a0 = 0;

	*guards = 0;
	*any_row_guards = 0;
	if (paths == NIL || bms_membership(dim_rels) != BMS_SINGLETON)
		return false;
	foreach_ptr(Path, p, paths)
	{
		uint32		g = 0,
					a = 0;

		if (!path_dim_guards(root, p, dim_rels, need_block, dims, nd, nmain, &g, &a))
			return false;
		if (first)
		{
			g0 = g;
			a0 = a;
			first = false;
		}
		else if (g != g0 || a != a0)
			return false;
	}
	if (g0 != 0)
		for (int j = 0; j < nd; j++)
			if (sift_star_preserves_dim(dims[j].mode))
				return false;
	*guards = g0;
	*any_row_guards = a0;
	return true;
}

bool
sift_agg_join_shape_dim_guards(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh, int d, uint32 *guards, uint32 *any_row_guards)
{
	SiftAggGuardDim dims[SIFT_STAR_MAX_DIMS];
	const int	nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;

	for (int i = 0; i < sh->nd; i++)
		dims[i] = (SiftAggGuardDim) {.rels = sh->dim[i].rels,.mode = sh->dim[i].mode,.has_on = sh->dim[i].on != NIL || sh->dim[i].lateral};
	return sift_agg_join_dim_guards(root, out, sh->dim[d].rels, dims, sh->nd, nmain, guards, any_row_guards);
}
