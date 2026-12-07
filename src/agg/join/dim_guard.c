/*
 * agg/join/dim_guard.c - guarded-first raising dimension analysis (agg/join/pairs.h): proves when every retained PG path of out executes a raising singleton dimension in full once its quiet emptying guard dimensions are non-empty.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/join/pairs.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "core/compat.h"
#include "miscadmin.h"

static Path *
whole_input(Path *p)
{
	return sift_agg_join_whole_input(p);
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
	return sift_agg_join_rels_of(p);
}

static bool
keeps_side(JoinType jt, bool outer)
{
	return sift_agg_join_keeps_side(jt, outer);
}

static bool
hash_outer_first(const HashPath *h)
{
	return sift_agg_join_hash_outer_first(h);
}

static bool
merge_sorts_outer(const MergePath *m)
{
	return sift_agg_join_merge_sorts_outer(m);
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
		if (!sift_agg_join_has_custom_path(p))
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
		if (!sift_agg_join_has_custom_path(p) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

static bool
const_non_null(Node *n)
{
	Node	   *folded;

	if (n == NULL)
		return false;
	if (IsA(n, Const))
		return !((const Const *) n)->constisnull;
	if (contain_var_clause(n) || contain_volatile_functions(n) || !sift_cte_fold_consts(n, &folded))
		return false;
	return IsA(folded, Const) && !((const Const *) folded)->constisnull;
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
			if (!const_non_null(cell))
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
query_non_empty_values_depth(const Query *q, bool need_any_row, int depth)
{
	const RangeTblEntry *vrte;

	if (depth >= 8 || q == NULL || q->commandType != CMD_SELECT || q->setOperations != NULL || q->limitCount != NULL ||
		q->limitOffset != NULL || q->havingQual != NULL || q->hasAggs || q->hasTargetSRFs || q->groupClause != NIL ||
		q->distinctClause != NIL || q->hasSubLinks || q->rowMarks != NIL || q->hasModifyingCTE ||
		q->jointree == NULL || q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	vrte = rt_fetch(linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex, q->rtable);
	if (vrte->securityQuals != NIL || vrte->lateral)
		return false;
	if (vrte->rtekind == RTE_SUBQUERY)
	{
		if (!query_non_empty_values_depth(vrte->subquery, need_any_row, depth + 1))
			return false;
	}
	else if (vrte->rtekind != RTE_VALUES || !values_non_empty(vrte->values_lists, need_any_row))
		return false;
	if (!need_any_row)
		foreach_node(TargetEntry, te, q->targetList)
			if (!IsA(te->expr, Var) && !const_non_null((Node *) te->expr))
				return false;
	return true;
}

static bool
query_non_empty_values(const Query *q, bool need_any_row)
{
	return query_non_empty_values_depth(q, need_any_row, 0);
}

/* True if rels is an unfiltered VALUES list (or CTE/subquery over one) guaranteed to produce >= 1 row (with non-NULL join keys when !need_any_row). */
bool
sift_agg_dim_provably_non_empty(PlannerInfo *root, Relids rels, bool need_any_row)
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
			*non_empty_out = sift_agg_dim_provably_non_empty(root, dims[g].rels, need_any_row);
			bms_free(rels);
			return true;
		}
	}
	bms_free(rels);
	return false;
}

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
strict_clauses_cover_dim(PlannerInfo *root, const SiftAggGuardDim *gd, const List *clauses, bool hash)
{
	uint32		required = 0;
	uint32		covered = 0;

	if (sift_star_period(gd->mode) || gd->nkeys <= 0 || clauses == NIL)
		return false;
	for (int k = 0; k < gd->nkeys; k++)
		if (!((gd->null_safe >> k) & 1))
			required |= UINT32_C(1) << k;
	if (required == 0)
		return false;
	foreach_node(RestrictInfo, ri, clauses)
	{
		const OpExpr *op;
		Relids		lv;
		Relids		rv;
		const Node *dim_arg;
		bool		matched = false;

		if (!IsA(ri->clause, OpExpr))
			return false;
		op = (const OpExpr *) ri->clause;
		if (list_length(op->args) != 2)
			return false;
		if (hash ? (!OidIsValid(ri->hashjoinoperator) || !op_strict(ri->hashjoinoperator))
			: (ri->mergeopfamilies == NIL || !op_strict(op->opno)))
			return false;
		lv = pull_varnos(root, linitial(op->args));
		rv = pull_varnos(root, lsecond(op->args));
		if (!bms_is_empty(lv) && bms_is_subset(lv, gd->rels) && !bms_overlap(rv, gd->rels))
			dim_arg = (const Node *) linitial(op->args);
		else if (!bms_is_empty(rv) && bms_is_subset(rv, gd->rels) && !bms_overlap(lv, gd->rels))
			dim_arg = (const Node *) lsecond(op->args);
		else
		{
			bms_free(lv);
			bms_free(rv);
			return false;
		}
		bms_free(lv);
		bms_free(rv);
		dim_arg = strip_relabel(dim_arg);
		for (int k = 0; k < gd->nkeys; k++)
			if (!((gd->null_safe >> k) & 1) && gd->keys[k] != NULL && equal(dim_arg, strip_relabel(gd->keys[k])))
			{
				covered |= UINT32_C(1) << k;
				matched = true;
			}
		if (!matched)
			return false;
	}
	return (covered & required) == required;
}

static bool
path_dim_guards(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block,
				const SiftAggGuardDim *dims, int nd, int nmain, uint32 *guards, uint32 *any_row_guards)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL)
		return false;
	if ((in = whole_input(p)) != NULL)
		return path_dim_guards(root, in, dim_rels, sift_agg_join_whole_input_block(root, p, need_block),
							   dims, nd, nmain, guards, any_row_guards);
	if (scan_path(p))
	{
		Relids		rels = rels_of(p);
		const bool	ok = bms_equal(rels, dim_rels) && (!need_block || sift_agg_join_subquery_blocking(root, p));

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

		if (path_dim_guards(root, jp->outerjoinpath, dim_rels,
							need_block || sift_agg_join_path_raises(root, jp->innerjoinpath, jp->joinrestrictinfo),
							dims, nd, nmain, guards, any_row_guards))
			return true;
		if (!keeps_side(jp->jointype, false) &&
			quiet_guard_dim(root, dims, nd, nmain, dim_rels, jp->outerjoinpath, true, &g, &non_empty))
		{
			const bool	inner_block = need_block || jp->jointype == JOIN_SEMI || jp->jointype == JOIN_ANTI ||
				jp->inner_unique || agg_planned_rinfos_may_raise(root, jp->joinrestrictinfo);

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
			if (!keeps_side(jt, true) &&
				quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.innerjoinpath, false, &g, &non_empty) &&
				strict_clauses_cover_dim(root, &dims[g], hp->path_hashclauses, true) &&
				path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels,
								need_block || agg_planned_rinfos_may_raise(root, hp->jpath.joinrestrictinfo),
								dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
					*guards |= UINT32_C(1) << g;
				return true;
			}
			return false;
		}
		if (path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels,
							!keeps_side(jt, true) || need_block ||
							sift_agg_join_path_raises(root, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo),
							dims, nd, nmain, guards, any_row_guards))
			return true;
		if (quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.outerjoinpath, true, &g, &non_empty) &&
			path_dim_guards(root, hp->jpath.innerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
		{
			if (!non_empty)
			{
				*guards |= UINT32_C(1) << g;
				*any_row_guards |= UINT32_C(1) << g;
			}
			return true;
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
			strict_clauses_cover_dim(root, &dims[g], mp->path_mergeclauses, false) &&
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
	const bool	need_block = sift_agg_join_need_block(root);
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
	{
		const SiftAggJoinDim *jd = &sh->dim[i];

		dims[i] = (SiftAggGuardDim) {
			.rels = jd->rels,
			.mode = jd->mode,
			.has_on = jd->on != NIL || jd->lateral,
			.nkeys = sift_star_period(jd->mode) ? 0 : jd->nkeys
		};
		for (int k = 0; k < dims[i].nkeys; k++)
		{
			dims[i].keys[k] = jd->kexpr[k] != NULL ? jd->kexpr[k] : (const Node *) jd->key[k];
			if (jd->null_safe[k])
				dims[i].null_safe |= UINT32_C(1) << k;
		}
	}
	return sift_agg_join_dim_guards(root, out, sh->dim[d].rels, dims, sh->nd, nmain, guards, any_row_guards);
}
