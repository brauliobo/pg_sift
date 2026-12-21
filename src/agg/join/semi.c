/*
 * agg/join/semi.c - the distinct right side of a semi join as a group-by of Sift Aggregate. PostgreSQL may plan a semi join as the inner join of the distinct join keys of its right side
 * (JOIN_UNIQUE_INNER and JOIN_UNIQUE_OUTER); it makes them distinct inside join planning, where the grouping hook never runs, so the join hook plans that group-by over the index of the relation
 * and offers PostgreSQL's own hash join of it to the other side, both ways round.
 */
#include "postgres.h"

#include "access/transam.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/pathnode.h"
#include "optimizer/tlist.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/join/join.h"
#include "agg/plan/int.h"
#include "agg/settings.h"

/* the keys the group-by makes distinct mean what the equality of the semi join means: the default equality of their type (the one PostgreSQL's own distinct step compares by), under a collation that
 * tells equal strings by their bytes */
static bool
keys_ok(const SpecialJoinInfo *sj)
{
	const ListCell *op;
	const ListCell *e;

	forboth(op, sj->semi_operators, e, sj->semi_rhs_exprs)
	{
		const Oid	opno = lfirst_oid(op);
		const Oid	type = exprType(lfirst(e));
		const Oid	coll = exprCollation(lfirst(e));
		Oid			eq;

		if (opno >= FirstNormalObjectId || !get_compatible_hash_operators(opno, NULL, &eq) || eq >= FirstNormalObjectId ||
			eq != lookup_type_cache(type, TYPECACHE_EQ_OPR)->eq_opr || (OidIsValid(coll) && !get_collation_isdeterministic(coll)))
			return false;
	}
	return sj->semi_rhs_exprs != NIL;
}

/* the right side of the semi join: one base relation whose columns no level above the join reads but through the keys */
static RelOptInfo *
right_rel(PlannerInfo *root, const SpecialJoinInfo *sj)
{
	int			relid;
	RelOptInfo *rel;

	if (!bms_get_singleton_member(sj->syn_righthand, &relid) || relid >= root->simple_rel_array_size || (rel = root->simple_rel_array[relid]) == NULL ||
		!sift_agg_plan_fact_ok(root, rel))
		return NULL;
	foreach_ptr(Expr, v, rel->reltarget->exprs)
		if (!list_member(sj->semi_rhs_exprs, v))
			return NULL;
	return rel;
}

/* the distinct keys of the right side, a relation of their own outside the statement's */
static RelOptInfo *
distinct_rel(PlannerInfo *root, const RelOptInfo *rel, const SpecialJoinInfo *sj)
{
	RelOptInfo *out = makeNode(RelOptInfo);

	out->reloptkind = RELOPT_UPPER_REL;
	out->relids = bms_copy(rel->relids);
	out->reltarget = create_empty_pathtarget();
	foreach_ptr(Expr, e, sj->semi_rhs_exprs)
		add_column_to_pathtarget(out->reltarget, e, 0);
	set_pathtarget_cost_width(root, out->reltarget);
	return out;
}

/* the planner of the statement as the one of SELECT DISTINCT keys FROM the right side: no grouping, order, limit, aggregate or window of the statement reaches the group-by of the keys */
static PlannerInfo *
keys_root(PlannerInfo *root)
{
	PlannerInfo *sub = makeNode(PlannerInfo);
	Query	   *q = makeNode(Query);

	*sub = *root;
	*q = *root->parse;
	q->groupClause = q->groupingSets = q->sortClause = q->distinctClause = q->windowClause = NIL;
	q->limitCount = q->limitOffset = q->havingQual = NULL;
	q->hasAggs = q->hasWindowFuncs = q->hasDistinctOn = q->hasTargetSRFs = false;
	sub->parse = q;
	sub->processed_groupClause = sub->processed_distinctClause = NIL;
	return sub;
}

/* the clauses of the join that hash the outer side against the inner one, each told which of its sides is the outer */
static List *
hash_clauses(const List *restrictlist, Relids outer, Relids inner)
{
	List	   *out = NIL;

	foreach_node(RestrictInfo, ri, restrictlist)
	{
		if (!ri->can_join || !OidIsValid(ri->hashjoinoperator) || ri->hashjoinoperator >= FirstNormalObjectId)
			continue;
		if (bms_is_subset(ri->left_relids, outer) && bms_is_subset(ri->right_relids, inner))
			ri->outer_is_left = true;
		else if (bms_is_subset(ri->left_relids, inner) && bms_is_subset(ri->right_relids, outer))
			ri->outer_is_left = false;
		else
			continue;
		out = lappend(out, ri);
	}
	return out;
}

static void
add_hash_join(PlannerInfo *root, RelOptInfo *joinrel, Path *outer, Path *inner, JoinPathExtraData *extra)
{
	List	   *clauses = hash_clauses(extra->restrictlist, outer->parent->relids, inner->parent->relids);
	JoinCostWorkspace ws;

	if (clauses == NIL)
		return;
	initial_cost_hashjoin(root, &ws, JOIN_INNER, clauses, outer, inner, extra, false);
	add_path(joinrel, (Path *) create_hashjoin_path(root, joinrel, JOIN_INNER, &ws, extra, outer, inner, false, extra->restrictlist, NULL, clauses));
}

void
sift_agg_semi_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	const SpecialJoinInfo *sj = extra->sjinfo;
	RelOptInfo *other = jointype == JOIN_UNIQUE_INNER ? outerrel : innerrel;
	RelOptInfo *rel;
	RelOptInfo *keys;

	if ((jointype != JOIN_UNIQUE_INNER && jointype != JOIN_UNIQUE_OUTER) || !sift_enable_agg || sift_planning_without_sift_agg || root->parse->commandType != CMD_SELECT || root->rowMarks != NIL || other->cheapest_total_path == NULL ||
		other->cheapest_total_path->param_info != NULL || !keys_ok(sj) || (rel = right_rel(root, sj)) == NULL ||
		!sift_agg_rels_have_index(root, rel->relids) ||
		(!sift_agg_force && rel->pages <= 2 && rel->tuples <= 200))
		return;
	keys = distinct_rel(root, rel, sj);
	sift_agg_scan_paths(keys_root(root), rel, keys, NULL, sj->semi_rhs_exprs);
	if (keys->pathlist == NIL)
		return;
	set_cheapest(keys);
	if (jointype == JOIN_UNIQUE_INNER)
		add_hash_join(root, joinrel, other->cheapest_total_path, keys->cheapest_total_path, extra);
	else
		add_hash_join(root, joinrel, keys->cheapest_total_path, other->cheapest_total_path, extra);
}
