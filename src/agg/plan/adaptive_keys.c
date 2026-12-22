/*
 * agg/plan/adaptive_keys.c - adaptive runtime key-cardinality selection for
 * materialized-key joins under multi-arm aggregates (agg/plan/adaptive_keys.h).
 *
 * When PostgreSQL collapses a multi-hop membership estimate to a handful of rows
 * (or reuses a generic prepared plan across dense, point, and empty key sets),
 * its planner favors nested-loop index probes over a one-pass columnar aggregate.
 * We evaluate the reusable key CTE once, test whether its actual cardinality
 * exceeds the probe-vs-scan break-even threshold, and route execution cleanly to
 * either the original probe plan (keeping 1-key lookups cheap and 0-key inputs
 * free of fact work) or the one-pass collapsed aggregate plan.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/agg.h"
#include "agg/hybrid/hybrid.h"
#include "agg/plan_id.h"
#include "agg/plan/adaptive_keys.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_scan.h"
#include "agg/refuse.h"
#include "agg/settings.h"
#include "core/steps.h"

#define ADAPTIVE_MAX_THRESHOLD	4096
#define ADAPTIVE_ROUTE_CTE_BASE	"_sift_key_route"
#define ADAPTIVE_SMALL_ALIAS	"_sift_small"
#define ADAPTIVE_LARGE_ALIAS	"_sift_large"

static bool adaptive_routing_active = false;

SiftAdaptiveBranch
sift_agg_adaptive_branch(const PlannerInfo *root)
{
	if (!adaptive_routing_active || root == NULL)
		return SIFT_ADAPTIVE_NONE;
	SIFT_LINEAR_WALK(root_w, root->query_level);
	for (const PlannerInfo *p = root; p != NULL; p = p->parent_root)
	{
		SIFT_WALK_STEP(root_w);
		if (p->parse != NULL && list_length(p->parse->rtable) == 1)
		{
			const RangeTblEntry *rte = linitial_node(RangeTblEntry, p->parse->rtable);

			if (rte->rtekind == RTE_SUBQUERY && rte->alias != NULL && rte->alias->aliasname != NULL)
			{
				if (strcmp(rte->alias->aliasname, ADAPTIVE_SMALL_ALIAS) == 0)
					return SIFT_ADAPTIVE_SMALL;
				if (strcmp(rte->alias->aliasname, ADAPTIVE_LARGE_ALIAS) == 0)
					return SIFT_ADAPTIVE_LARGE;
			}
		}
	}
	return SIFT_ADAPTIVE_NONE;
}

typedef bool (*PlanVisitFn) (const Plan *p, void *ctx);

static bool
walk_plan_tree(const Plan *p, PlanVisitFn visit, void *ctx, bool postorder)
{
	if (p == NULL)
		return false;
	check_stack_depth();
	if (!postorder && visit(p, ctx))
		return true;
	if (walk_plan_tree(p->lefttree, visit, ctx, postorder) ||
		walk_plan_tree(p->righttree, visit, ctx, postorder))
		return true;
	switch (nodeTag(p))
	{
		case T_Append:
			foreach_ptr(const Plan, sub, ((const Append *) p)->appendplans)
				if (walk_plan_tree(sub, visit, ctx, postorder))
					return true;
			break;
		case T_MergeAppend:
			foreach_ptr(const Plan, sub, ((const MergeAppend *) p)->mergeplans)
				if (walk_plan_tree(sub, visit, ctx, postorder))
					return true;
			break;
		case T_SubqueryScan:
			if (walk_plan_tree(((const SubqueryScan *) p)->subplan, visit, ctx, postorder))
				return true;
			break;
		case T_CustomScan:
			foreach_ptr(const Plan, sub, ((const CustomScan *) p)->custom_plans)
				if (walk_plan_tree(sub, visit, ctx, postorder))
					return true;
			break;
		default:
			break;
	}
	return postorder && visit(p, ctx);
}

typedef struct CteSubplanSearch
{
	const PlannedStmt *stmt;
	const char *plan_name;
	Plan	   *found;
	int			plan_id;
} CteSubplanSearch;

static bool
visit_cte_subplan(const Plan *p, void *ctx)
{
	CteSubplanSearch *s = (CteSubplanSearch *) ctx;

	foreach_node(SubPlan, sp, p->initPlan)
	{
		if (sp->subLinkType == CTE_SUBLINK && sp->plan_name != NULL &&
			strcmp(sp->plan_name, s->plan_name) == 0 &&
			sp->plan_id >= 1 && sp->plan_id <= list_length(s->stmt->subplans))
		{
			s->found = (Plan *) list_nth(s->stmt->subplans, sp->plan_id - 1);
			s->plan_id = sp->plan_id;
			return true;
		}
	}
	return false;
}

static Plan *
find_cte_subplan_in(const PlannedStmt *stmt, const Plan *root, const char *ctename, int *plan_id_out)
{
	char	   *plan_name = psprintf("CTE %s", ctename);
	CteSubplanSearch s = {.stmt = stmt, .plan_name = plan_name};

	walk_plan_tree(root, visit_cte_subplan, &s, false);
	pfree(plan_name);
	if (plan_id_out != NULL)
		*plan_id_out = s.plan_id;
	return s.found;
}

static Plan *
find_cte_subplan(const PlannedStmt *stmt, const char *ctename, int *plan_id_out)
{
	return find_cte_subplan_in(stmt, stmt->planTree, ctename, plan_id_out);
}

static bool
visit_agg_scan(const Plan *p, void *ctx)
{
	const Plan **hit = (const Plan **) ctx;

	if (IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p))
	{
		*hit = p;
		return true;
	}
	return false;
}

static const Plan *
find_agg_scan_node(const Plan *p)
{
	const Plan *hit = NULL;

	/* Post-order so a CustomScan wrapper (e.g. Sift Distinct On) yields its inner agg scan. */
	walk_plan_tree(p, visit_agg_scan, &hit, true);
	return hit;
}

static bool
plan_reads_cte(const Plan *p, int cte_plan_id)
{
	if (p == NULL)
		return false;
	check_stack_depth();
	switch (nodeTag(p))
	{
		case T_CteScan:
			return ((const CteScan *) p)->ctePlanId == cte_plan_id;
		case T_SubqueryScan:
			return plan_reads_cte(((const SubqueryScan *) p)->subplan, cte_plan_id);
		case T_Result:
		case T_Sort:
		case T_Unique:
		case T_Agg:
		case T_Hash:
		case T_Material:
		case T_Limit:
		case T_Memoize:
			return plan_reads_cte(p->lefttree, cte_plan_id);
		default:
			return false;
	}
}

typedef struct ProbeWorkCtx
{
	int			cte_plan_id;
	int			probe_arms;
	double		per_key_cost;
} ProbeWorkCtx;

static bool
visit_cte_probe_work(const Plan *p, void *ctx)
{
	ProbeWorkCtx *w = (ProbeWorkCtx *) ctx;

	if (IsA(p, NestLoop))
	{
		const NestLoop *nl = (const NestLoop *) p;
		const Plan *outer = p->lefttree;
		const Plan *inner = p->righttree;

		if (outer != NULL && inner != NULL &&
			plan_reads_cte(outer, w->cte_plan_id) &&
			!IsA(inner, Material) && !IsA(inner, Memoize) &&
			(nl->nestParams != NIL || !bms_is_empty(inner->extParam)))
		{
			w->probe_arms++;
			w->per_key_cost += inner->total_cost;
		}
	}
	return false;
}

static void
sum_cte_probe_work(const Plan *p, int cte_plan_id, int *probe_arms, double *per_key_cost)
{
	ProbeWorkCtx w = {.cte_plan_id = cte_plan_id};

	walk_plan_tree(p, visit_cte_probe_work, &w, false);
	*probe_arms = w.probe_arms;
	*per_key_cost = w.per_key_cost;
}

static bool
cte_outputs_match(const CommonTableExpr *a, const CommonTableExpr *b)
{
	const Query *qa;
	const Query *qb;
	ListCell   *la,
			   *lb;

	if (a->cterecursive || b->cterecursive ||
		strcmp(a->ctename, b->ctename) != 0 ||
		!IsA(a->ctequery, Query) || !IsA(b->ctequery, Query))
		return false;
	qa = (const Query *) a->ctequery;
	qb = (const Query *) b->ctequery;
	if (qa->commandType != CMD_SELECT || qb->commandType != CMD_SELECT ||
		qa->rowMarks != NIL || qb->rowMarks != NIL ||
		contain_volatile_functions((Node *) qa))
		return false;
	la = list_head(qa->targetList);
	lb = list_head(qb->targetList);
	SIFT_LINEAR_WALK(pair_w, list_length(qa->targetList) + list_length(qb->targetList) + 1);
	while (la != NULL || lb != NULL)
	{
		SIFT_WALK_STEP(pair_w);
		SIFT_LINEAR_WALK(la_w, list_length(qa->targetList));
		while (la != NULL && lfirst_node(TargetEntry, la)->resjunk)
		{
			SIFT_WALK_STEP(la_w);
			la = lnext(qa->targetList, la);
		}
		SIFT_LINEAR_WALK(lb_w, list_length(qb->targetList));
		while (lb != NULL && lfirst_node(TargetEntry, lb)->resjunk)
		{
			SIFT_WALK_STEP(lb_w);
			lb = lnext(qb->targetList, lb);
		}
		if (la == NULL || lb == NULL)
			return la == lb;
		if (exprType((Node *) lfirst_node(TargetEntry, la)->expr) !=
			exprType((Node *) lfirst_node(TargetEntry, lb)->expr))
			return false;
		la = lnext(qa->targetList, la);
		lb = lnext(qb->targetList, lb);
	}
	return true;
}

static bool
clauses_non_junk(const Query *q, const List *clauses)
{
	foreach_node(SortGroupClause, sgc, clauses)
	{
		bool		found = false;

		foreach_node(TargetEntry, tle, q->targetList)
		{
			if (!tle->resjunk && tle->ressortgroupref == sgc->tleSortGroupRef)
			{
				found = true;
				break;
			}
		}
		if (!found)
			return false;
	}
	return true;
}

static bool
cte_name_used(const List *ctes, const char *name)
{
	foreach_node(CommonTableExpr, cte, ctes)
		if (strcmp(cte->ctename, name) == 0)
			return true;
	return false;
}

static char *
unique_route_cte_name(const Query *plain_q, const Query *alt_q)
{
	if (!cte_name_used(plain_q->cteList, ADAPTIVE_ROUTE_CTE_BASE) &&
		!cte_name_used(alt_q->cteList, ADAPTIVE_ROUTE_CTE_BASE))
		return pstrdup(ADAPTIVE_ROUTE_CTE_BASE);
	SIFT_FIXED_WALK(name_w, 64);
	for (int i = 1; i < 64; i++)
	{
		char	   *cand = psprintf("%s_%d", ADAPTIVE_ROUTE_CTE_BASE, i);

		SIFT_WALK_STEP(name_w);
		if (!cte_name_used(plain_q->cteList, cand) && !cte_name_used(alt_q->cteList, cand))
			return cand;
		pfree(cand);
	}
	return NULL;
}

typedef struct ShiftCteLevelCtx
{
	const List *lifted_names;
	int			depth;
} ShiftCteLevelCtx;

static bool
shift_lifted_cte_levels(Node *node, ShiftCteLevelCtx *ctx)
{
	if (node == NULL)
		return false;
	check_stack_depth();
	if (IsA(node, Query))
	{
		Query	   *q = (Query *) node;

		ctx->depth++;
		query_tree_walker(q, shift_lifted_cte_levels, ctx,
						  QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		ctx->depth--;
		return false;
	}
	if (IsA(node, RangeTblEntry))
	{
		RangeTblEntry *rte = (RangeTblEntry *) node;

		if (rte->rtekind == RTE_CTE && !rte->self_reference)
		{
			if ((int) rte->ctelevelsup > ctx->depth)
				rte->ctelevelsup += 2;
			else if ((int) rte->ctelevelsup == ctx->depth)
			{
				foreach_ptr(const char, name, ctx->lifted_names)
				{
					if (strcmp(rte->ctename, name) == 0)
					{
						rte->ctelevelsup += 2;
						break;
					}
				}
			}
		}
		return false;
	}
	return expression_tree_walker(node, shift_lifted_cte_levels, ctx);
}

static RangeTblEntry *
make_cte_rte_from_query(const char *ctename, const Query *cte_q, Index ctelevelsup)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *colnames = NIL;

	rte->rtekind = RTE_CTE;
	rte->ctename = pstrdup(ctename);
	rte->ctelevelsup = ctelevelsup;
	rte->self_reference = false;
	rte->inFromCl = true;
	foreach_node(TargetEntry, tle, cte_q->targetList)
	{
		if (tle->resjunk)
			continue;
		colnames = lappend(colnames, makeString(pstrdup(tle->resname != NULL ? tle->resname : "c")));
		rte->coltypes = lappend_oid(rte->coltypes, exprType((Node *) tle->expr));
		rte->coltypmods = lappend_int(rte->coltypmods, exprTypmod((Node *) tle->expr));
		rte->colcollations = lappend_oid(rte->colcollations, exprCollation((Node *) tle->expr));
	}
	rte->eref = makeAlias(pstrdup(ctename), colnames);
	return rte;
}

static CommonTableExpr *
make_route_cte(const char *route_name, const CommonTableExpr *key_cte, int64 threshold)
{
	const Query *key_q = castNode(Query, key_cte->ctequery);
	Query	   *probe_q = makeNode(Query);
	Query	   *route_q = makeNode(Query);
	SubLink    *exists_sl = makeNode(SubLink);
	CommonTableExpr *route_cte = makeNode(CommonTableExpr);

	probe_q->commandType = CMD_SELECT;
	probe_q->rtable = list_make1(make_cte_rte_from_query(key_cte->ctename, key_q, 2));
	probe_q->jointree = makeFromExpr(list_make1(sift_agg_rtr(1)), NULL);
	probe_q->targetList = list_make1(makeTargetEntry(
		(Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true),
		1, NULL, false));
	probe_q->limitOffset = (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64),
											  Int64GetDatum(threshold), false, true);
	probe_q->limitOption = LIMIT_OPTION_COUNT;

	exists_sl->subLinkType = EXISTS_SUBLINK;
	exists_sl->subLinkId = 0;
	exists_sl->subselect = (Node *) probe_q;
	exists_sl->location = -1;

	route_q->commandType = CMD_SELECT;
	route_q->hasSubLinks = true;
	route_q->jointree = makeFromExpr(NIL, NULL);
	route_q->targetList = list_make1(makeTargetEntry((Expr *) exists_sl, 1, pstrdup("use_scan"), false));

	route_cte->ctename = pstrdup(route_name);
	route_cte->ctematerialized = CTEMaterializeAlways;
	route_cte->ctequery = (Node *) route_q;
	route_cte->cterefcount = 2;
	route_cte->location = -1;
	return route_cte;
}

static Expr *
make_route_sublink(const char *route_name)
{
	Query	   *sub = makeNode(Query);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	SubLink    *sl = makeNode(SubLink);

	rte->rtekind = RTE_CTE;
	rte->ctename = pstrdup(route_name);
	rte->ctelevelsup = 2;
	rte->self_reference = false;
	rte->inFromCl = true;
	rte->eref = makeAlias(pstrdup(route_name), list_make1(makeString(pstrdup("use_scan"))));
	rte->coltypes = list_make1_oid(BOOLOID);
	rte->coltypmods = list_make1_int(-1);
	rte->colcollations = list_make1_oid(InvalidOid);

	sub->commandType = CMD_SELECT;
	sub->rtable = list_make1(rte);
	sub->jointree = makeFromExpr(list_make1(sift_agg_rtr(1)), NULL);
	sub->targetList = list_make1(makeTargetEntry(
		(Expr *) makeVar(1, 1, BOOLOID, -1, InvalidOid, 0),
		1, pstrdup("use_scan"), false));

	sl->subLinkType = EXPR_SUBLINK;
	sl->subLinkId = 0;
	sl->subselect = (Node *) sub;
	sl->location = -1;
	return (Expr *) sl;
}

static Query *
wrap_arm_query(Query *inner, const char *alias_name, Expr *gate_qual)
{
	Query	   *arm = makeNode(Query);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *colnames = NIL;
	AttrNumber	attno = 0;

	foreach_node(TargetEntry, tle, inner->targetList)
	{
		if (tle->resjunk)
			continue;
		attno++;
		colnames = lappend(colnames, makeString(pstrdup(tle->resname != NULL ? tle->resname : "c")));
		arm->targetList = lappend(arm->targetList, makeTargetEntry(
			(Expr *) makeVar(1, attno,
							 exprType((Node *) tle->expr),
							 exprTypmod((Node *) tle->expr),
							 exprCollation((Node *) tle->expr), 0),
			attno, tle->resname != NULL ? pstrdup(tle->resname) : NULL, false));
	}
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = inner;
	rte->alias = makeAlias(pstrdup(alias_name), NIL);
	rte->eref = makeAlias(pstrdup(alias_name), colnames);
	rte->inFromCl = true;

	arm->commandType = CMD_SELECT;
	arm->hasSubLinks = true;
	arm->rtable = list_make1(rte);
	arm->jointree = makeFromExpr(list_make1(sift_agg_rtr(1)), (Node *) gate_qual);
	return arm;
}

static RangeTblEntry *
make_setop_arm_rte(Query *arm, const char *alias_name)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *colnames = NIL;

	foreach_node(TargetEntry, tle, arm->targetList)
		if (!tle->resjunk)
			colnames = lappend(colnames, makeString(pstrdup(tle->resname != NULL ? tle->resname : "c")));
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = arm;
	rte->eref = makeAlias(pstrdup(alias_name), colnames);
	rte->inFromCl = false;
	return rte;
}

typedef struct ProbeCteCand
{
	int			cte_idx;
	const char *ctename;
	double		cte_cost;
	double		est_keys;
	double		per_key_cost;
	int			probe_arms;
} ProbeCteCand;

static bool
find_probe_cte_candidate(const Query *plain_q, const Query *alt_q,
						 const PlannedStmt *plain, ProbeCteCand *out)
{
	int			idx = 0;
	bool		found = false;
	bool		has_agg;

	*out = (ProbeCteCand) {0};
	if (plain_q == NULL || alt_q == NULL || plain == NULL ||
		plain_q->commandType != CMD_SELECT || alt_q->commandType != CMD_SELECT ||
		plain_q->cteList == NIL || alt_q->cteList == NIL ||
		plain_q->setOperations != NULL || alt_q->setOperations != NULL ||
		plain_q->rowMarks != NIL || plain_q->hasModifyingCTE || plain_q->hasRowSecurity ||
		plain_q->hasWindowFuncs || plain_q->hasTargetSRFs ||
		plain_q->targetList == NIL)
		return false;
	has_agg = plain_q->hasAggs || plain_q->groupClause != NIL || plain_q->groupingSets != NIL;
	if (!clauses_non_junk(plain_q, plain_q->sortClause) ||
		!clauses_non_junk(plain_q, plain_q->distinctClause) ||
		contain_volatile_functions(plain_q->limitCount) ||
		contain_volatile_functions(plain_q->limitOffset))
		return false;
	SIFT_LINEAR_WALK(rtable_w, list_length(plain_q->rtable));
	foreach_node(RangeTblEntry, rte, plain_q->rtable)
	{
		SIFT_WALK_STEP(rtable_w);
		if (rte->rtekind == RTE_FUNCTION && rte->lateral)
			return false;
		if (!has_agg && rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL &&
			(rte->subquery->hasAggs || rte->subquery->groupClause != NIL || rte->subquery->groupingSets != NIL))
			has_agg = true;
	}
	if (!has_agg)
		return false;

	foreach_node(CommonTableExpr, cte, plain_q->cteList)
	{
		const CommonTableExpr *alt_cte;

		if (idx >= list_length(alt_q->cteList))
			break;
		alt_cte = list_nth_node(CommonTableExpr, alt_q->cteList, idx);
		if (!cte_outputs_match(cte, alt_cte))
			break;
		if (alt_cte->ctematerialized != CTEMaterializeNever &&
			(cte->ctematerialized == CTEMaterializeAlways ||
			 (cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount >= 2)))
		{
			int			plain_cte_id = 0;
			Plan	   *plain_cte_plan = find_cte_subplan(plain, cte->ctename, &plain_cte_id);

			if (plain_cte_plan != NULL)
			{
				int			probe_arms = 0;
				double		per_key_cost = 0.0;

				sum_cte_probe_work(plain->planTree, plain_cte_id, &probe_arms, &per_key_cost);
				if (probe_arms >= 2 && per_key_cost > 0.0 && probe_arms > out->probe_arms)
				{
					*out = (ProbeCteCand) {
						.cte_idx = idx,
						.ctename = cte->ctename,
						.cte_cost = plain_cte_plan->total_cost,
						.est_keys = Max(1.0, plain_cte_plan->plan_rows),
						.per_key_cost = per_key_cost,
						.probe_arms = probe_arms,
					};
					found = true;
				}
			}
		}
		idx++;
	}
	return found;
}

static Query *
build_adaptive_query(const Query *plain_q, const Query *alt_q, int key_idx, int64 threshold)
{
	char	   *route_name = unique_route_cte_name(plain_q, alt_q);
	List	   *lifted_ctes = NIL;
	List	   *lifted_names = NIL;
	Query	   *small_q;
	Query	   *large_q;
	Query	   *arm1;
	Query	   *arm2;
	Query	   *adaptive;
	SetOperationStmt *setop;
	ShiftCteLevelCtx shift_ctx;
	AttrNumber	attno = 0;

	if (route_name == NULL)
		return NULL;
	SIFT_LINEAR_WALK(lift_w, key_idx + 1);
	for (int i = 0; i <= key_idx; i++)
	{
		CommonTableExpr *cte = copyObject(list_nth_node(CommonTableExpr, plain_q->cteList, i));

		SIFT_WALK_STEP(lift_w);

		if (i == key_idx)
		{
			cte->ctematerialized = CTEMaterializeAlways;
			cte->cterefcount = Max(cte->cterefcount, 3);
		}
		else
			cte->cterefcount = Max(cte->cterefcount * 2, 2);
		lifted_ctes = lappend(lifted_ctes, cte);
		lifted_names = lappend(lifted_names, cte->ctename);
	}
	lifted_ctes = lappend(lifted_ctes,
						  make_route_cte(route_name,
										 list_nth_node(CommonTableExpr, lifted_ctes, key_idx),
										 threshold));

	small_q = copyObject(unconstify(Query *, plain_q));
	large_q = copyObject(unconstify(Query *, alt_q));
	small_q->cteList = list_copy_tail(small_q->cteList, key_idx + 1);
	large_q->cteList = list_copy_tail(large_q->cteList, key_idx + 1);
	small_q->sortClause = NIL;
	small_q->distinctClause = NIL;
	small_q->hasDistinctOn = false;
	small_q->limitCount = NULL;
	small_q->limitOffset = NULL;
	small_q->limitOption = LIMIT_OPTION_COUNT;
	large_q->sortClause = NIL;
	large_q->distinctClause = NIL;
	large_q->hasDistinctOn = false;
	large_q->limitCount = NULL;
	large_q->limitOffset = NULL;
	large_q->limitOption = LIMIT_OPTION_COUNT;

	shift_ctx.lifted_names = lifted_names;
	shift_ctx.depth = -1;
	shift_lifted_cte_levels((Node *) small_q, &shift_ctx);
	shift_ctx.depth = -1;
	shift_lifted_cte_levels((Node *) large_q, &shift_ctx);

	sift_cte_move_readers(small_q);
	sift_cte_move_readers(large_q);
	arm1 = wrap_arm_query(small_q, ADAPTIVE_SMALL_ALIAS,
						  makeBoolExpr(NOT_EXPR, list_make1(make_route_sublink(route_name)), -1));
	arm2 = wrap_arm_query(large_q, ADAPTIVE_LARGE_ALIAS, make_route_sublink(route_name));

	setop = makeNode(SetOperationStmt);
	setop->op = SETOP_UNION;
	setop->all = true;
	setop->larg = (Node *) sift_agg_rtr(1);
	setop->rarg = (Node *) sift_agg_rtr(2);

	adaptive = makeNode(Query);
	adaptive->commandType = CMD_SELECT;
	adaptive->queryId = plain_q->queryId;
	adaptive->cteList = lifted_ctes;
	adaptive->rtable = list_make2(make_setop_arm_rte(arm1, "*SELECT* 1"),
								  make_setop_arm_rte(arm2, "*SELECT* 2"));
	adaptive->jointree = makeFromExpr(NIL, NULL);
	adaptive->setOperations = (Node *) setop;

	foreach_node(TargetEntry, tle, plain_q->targetList)
	{
		TargetEntry *out_tle;
		Oid			typid;
		int32		typmod;
		Oid			collid;

		if (tle->resjunk)
			continue;
		attno++;
		typid = exprType((Node *) tle->expr);
		typmod = exprTypmod((Node *) tle->expr);
		collid = exprCollation((Node *) tle->expr);
		setop->colTypes = lappend_oid(setop->colTypes, typid);
		setop->colTypmods = lappend_int(setop->colTypmods, typmod);
		setop->colCollations = lappend_oid(setop->colCollations, collid);
		out_tle = makeTargetEntry((Expr *) makeVar(1, attno, typid, typmod, collid, 0),
								  attno, tle->resname != NULL ? pstrdup(tle->resname) : NULL, false);
		out_tle->ressortgroupref = tle->ressortgroupref;
		adaptive->targetList = lappend(adaptive->targetList, out_tle);
	}
	adaptive->sortClause = copyObject(plain_q->sortClause);
	adaptive->distinctClause = copyObject(plain_q->distinctClause);
	adaptive->hasDistinctOn = plain_q->hasDistinctOn;
	adaptive->limitCount = copyObject(plain_q->limitCount);
	adaptive->limitOffset = copyObject(plain_q->limitOffset);
	adaptive->limitOption = plain_q->limitOption;

	list_free(lifted_names);
	pfree(route_name);
	return adaptive;
}

static PlannedStmt *
plan_forced_agg(SIFT_PLANNER_PARAMS)
{
	const bool	save_force = sift_agg_force;
	PlannedStmt *stmt;

	sift_agg_force = true;
	PG_TRY();
	{
		stmt = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		sift_agg_force = save_force;
	}
	PG_END_TRY();
	return stmt;
}

static PlannedStmt *
plan_adaptive_routed(SIFT_PLANNER_PARAMS, bool force_large)
{
	const bool	save_active = adaptive_routing_active;
	PlannedStmt *stmt;

	adaptive_routing_active = force_large;
	PG_TRY();
	{
		stmt = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		adaptive_routing_active = save_active;
	}
	PG_END_TRY();
	return stmt;
}

static bool
routed_arms_valid(const PlannedStmt *routed)
{
	const Plan *p = routed->planTree;
	const List *arms;

	SIFT_FIXED_WALK(top_w, 64);
	for (int depth = 0; depth < 64 && p != NULL && !IsA(p, Append) && !IsA(p, MergeAppend); depth++)
	{
		SIFT_WALK_STEP(top_w);
		if (IsA(p, CustomScan))
		{
			const CustomScan *cs = (const CustomScan *) p;

			if (list_length(cs->custom_plans) != 1)
				return false;
			p = (const Plan *) linitial(cs->custom_plans);
		}
		else if (IsA(p, SubqueryScan))
			p = ((const SubqueryScan *) p)->subplan;
		else
			p = p->lefttree;
	}
	if (p == NULL)
		return false;
	if (IsA(p, Append))
		arms = ((const Append *) p)->appendplans;
	else if (IsA(p, MergeAppend))
		arms = ((const MergeAppend *) p)->mergeplans;
	else
		return false;
	if (list_length(arms) != 2)
		return false;
	return find_agg_scan_node((const Plan *) linitial(arms)) == NULL &&
		find_agg_scan_node((const Plan *) lsecond(arms)) != NULL;
}

PlannedStmt *
sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt_snap,
							   MemoryContext cx, MemoryContext caller,
							   const PlannedStmt *plain, const PlannedStmt *rewritten,
							   bool (*runs_agg) (const PlannedStmt *))
{
	ProbeCteCand cand;
	double		scan_work;
	double		fixed_plain;
	double		raw_k;
	int64		threshold;
	bool		need_force = false;
	Query	   *adaptive;
	PlannedStmt *routed;

	if (alt_snap == NULL || !find_probe_cte_candidate(parse, alt_snap, plain, &cand))
		return NULL;

	if (runs_agg(rewritten))
	{
		Plan	   *rew_cte_plan = find_cte_subplan(rewritten, cand.ctename, NULL);

		if (rew_cte_plan == NULL)
			return NULL;
		scan_work = Max(0.0, rewritten->planTree->total_cost - rew_cte_plan->total_cost);
	}
	else
	{
		void	   *saved = sift_agg_arms_save();
		Query	   *probe_alt;
		PlannedStmt *forced_rew;
		Plan	   *rew_cte_plan;
		const Plan *agg_node;

		MemoryContextSwitchTo(cx);
		probe_alt = copyObject(unconstify(Query *, alt_snap));
		sift_cte_move_readers(probe_alt);
		forced_rew = plan_forced_agg(SIFT_PLANNER_ARGS(probe_alt));
		MemoryContextSwitchTo(caller);
		sift_agg_arms_restore(saved, NULL, 0, forced_rew->planTree->total_cost, plain->planTree->total_cost);
		if (!runs_agg(forced_rew))
			return NULL;
		rew_cte_plan = find_cte_subplan(forced_rew, cand.ctename, NULL);
		agg_node = find_agg_scan_node(forced_rew->planTree);
		if (rew_cte_plan == NULL || agg_node == NULL)
			return NULL;
		/*
		 * plan_forced_agg scaled the Sift Aggregate cost by 1e-6 while InitPlan CTE
		 * cost is unscaled. When a top-level wrapper (Limit/Sort/Unique/Distinct On)
		 * sits above agg_node, PostgreSQL attaches the CTE InitPlan to the wrapper
		 * rather than agg_node, so subtract rew_cte_plan->total_cost from agg_node
		 * only when the InitPlan lives inside agg_node's subtree and include any
		 * unscaled wrapper overhead symmetrically against fixed_plain.
		 */
		if (find_cte_subplan_in(forced_rew, agg_node, cand.ctename, NULL) != NULL)
			scan_work = Max(0.0, agg_node->total_cost - rew_cte_plan->total_cost) * 1e6 +
				Max(0.0, forced_rew->planTree->total_cost - agg_node->total_cost);
		else
			scan_work = agg_node->total_cost * 1e6 +
				Max(0.0, forced_rew->planTree->total_cost - agg_node->total_cost -
					rew_cte_plan->total_cost);
		need_force = true;
	}

	fixed_plain = Max(0.0, plain->planTree->total_cost - cand.cte_cost -
					  cand.est_keys * cand.per_key_cost);
	if (scan_work <= fixed_plain)
		return NULL;
	raw_k = (scan_work - fixed_plain) / cand.per_key_cost;
	if (raw_k > (double) ADAPTIVE_MAX_THRESHOLD)
		return NULL;
	threshold = raw_k < 1.0 ? 1 : (int64) ceil(raw_k);

	MemoryContextSwitchTo(cx);
	adaptive = build_adaptive_query(parse, alt_snap, cand.cte_idx, threshold);
	if (adaptive == NULL)
	{
		MemoryContextSwitchTo(caller);
		return NULL;
	}
	sift_cte_prune_materialized_outputs(adaptive);
	sift_cte_move_readers(adaptive);
	routed = plan_adaptive_routed(SIFT_PLANNER_ARGS(adaptive), need_force);
	MemoryContextSwitchTo(caller);
	return runs_agg(routed) && routed_arms_valid(routed) ? routed : NULL;
}
