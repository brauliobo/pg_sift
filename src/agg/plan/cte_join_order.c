#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"

#include "agg/agg.h"
#include "agg/plan/cte_join_order.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

#define ORIGIN_PREFIX "pg_sift full join input origin (planner metadata, never an SQL identifier) "
#define ORIGIN_PREFIX_LEN (sizeof(ORIGIN_PREFIX) - 1)
StaticAssertDecl(ORIGIN_PREFIX_LEN >= NAMEDATALEN, "input origin exceeds the identifier length");

typedef struct ScanOrigin
{
	const RangeTblEntry *rte;
	const CommonTableExpr *cte;
	const Query *cte_owner;
	List	   *cte_ancestors;
	int			id, cte_id;
} ScanOrigin;

struct SiftJoinOrigins
{
	List	   *scans;
	List	   *ctes;
	List	   *queries;
	List	   *stack;
};

typedef struct JoinInput
{
	Bitmapset  *scans;
	Bitmapset  *subplans;
	Bitmapset  *raising_ctes;
} JoinInput;

typedef struct JoinOrder
{
	const PlannedStmt *stmt;
	const SiftJoinOrigins *origins;
	const Join *join;
	JoinInput	inputs[2], outside;
} JoinOrder;

static bool
count_joins(Node *n, int *count)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
		return query_tree_walker(castNode(Query, n), count_joins, count, 0);
	if (IsA(n, JoinExpr) && castNode(JoinExpr, n)->jointype == JOIN_FULL)
		return ++*count > 1;
	return expression_tree_walker(n, count_joins, count);
}

static ScanOrigin *
scan_description(const RangeTblEntry *rte, SiftJoinOrigins *origins)
{
	ScanOrigin *origin = palloc0(sizeof(*origin));

	origin->rte = rte;
	origin->id = list_length(origins->scans);
	origins->scans = lappend(origins->scans, origin);
	if (rte->rtekind == RTE_CTE && !rte->self_reference)
	{
		const int	at = list_length(origins->stack) - 1 - (int) rte->ctelevelsup;
		const Query *owner = list_nth_node(Query, origins->stack, at);

		foreach_node(CommonTableExpr, cte, owner->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0)
			{
				ListCell   *lc;

				origins->ctes = list_append_unique_ptr(origins->ctes, cte);
				origin->cte = cte;
				origin->cte_owner = owner;
				for (int i = 0; i <= at; i++)
					origin->cte_ancestors = lcons(list_nth(origins->stack, i), origin->cte_ancestors);
				foreach(lc, origins->ctes)
					if (lfirst(lc) == cte)
					{
						origin->cte_id = foreach_current_index(lc) + 1;
						break;
					}
				break;
			}
	}
	return origin;
}

static bool
describe_queries(Node *n, SiftJoinOrigins *origins)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);
		const int	id = list_length(origins->queries);
		List	   *scans = NIL;

		if (origins->stack != NIL)
			q->queryId = -(id + 1);
		origins->queries = lappend(origins->queries, NIL);
		origins->stack = lappend(origins->stack, n);
		query_tree_walker(q, describe_queries, origins, 0);
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (!rte->lateral && (rte->rtekind == RTE_CTE || rte->rtekind == RTE_SUBQUERY || rte->rtekind == RTE_RELATION))
				scans = lappend(scans, scan_description(rte, origins));
		origins->stack = list_delete_last(origins->stack);
		lfirst(list_nth_cell(origins->queries, id)) = scans;
		return false;
	}
	return expression_tree_walker(n, describe_queries, origins);
}

SiftJoinOrigins *
sift_cte_mark_join_origins(Query *query)
{
	SiftJoinOrigins *origins;
	int			count = 0;

	if (count_joins((Node *) query, &count) || count == 0)
		return NULL;
	origins = palloc0(sizeof(*origins));
	describe_queries((Node *) query, origins);
	return origins;
}

static bool
same_rte(const RangeTblEntry *a, const ScanOrigin *origin, const List *stack)
{
	const RangeTblEntry *b = origin->rte;

	if (a->rtekind != b->rtekind || a->relid != b->relid || a->lateral != b->lateral ||
		strcmp(a->eref->aliasname, b->eref->aliasname) != 0 || !equal(a->alias, b->alias))
		return false;
	if (a->rtekind == RTE_CTE)
	{
		const int	level = list_length(stack) - 1 - (int) a->ctelevelsup;

		return origin->cte_owner != NULL && level >= 0 && strcmp(a->ctename, b->ctename) == 0 &&
			(list_length(origin->cte_ancestors) == 1 ? level == 0 :
			 list_nth_node(Query, stack, level)->queryId == origin->cte_owner->queryId);
	}
	if (a->rtekind == RTE_SUBQUERY)
		return a->subquery->queryId == b->subquery->queryId;
	return true;
}

typedef struct TagWalk
{
	const SiftJoinOrigins *origins;
	List	   *stack;
} TagWalk;

static bool
tag_inputs(Node *n, TagWalk *walk)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);
		const int64 id = walk->stack == NIL ? 0 : q->queryId < 0 ? -(q->queryId + 1) : -1;
		const List *scans = id >= 0 && id < list_length(walk->origins->queries) ? list_nth(walk->origins->queries, id) : NIL;

		walk->stack = lappend(walk->stack, q);
		foreach_node(RangeTblEntry, rte, q->rtable)
		{
			const ScanOrigin *match = NULL;

			foreach_ptr(ScanOrigin, origin, scans)
				if (same_rte(rte, origin, walk->stack))
				{
					if (match != NULL)
					{
						match = NULL;
						break;
					}
					match = origin;
				}
			if (match != NULL)
				rte->alias = makeAlias(psprintf(ORIGIN_PREFIX "%d", match->id), rte->alias != NULL ? rte->alias->colnames : NIL);
		}
		query_tree_walker(q, tag_inputs, walk, 0);
		walk->stack = list_delete_last(walk->stack);
		return false;
	}
	return expression_tree_walker(n, tag_inputs, walk);
}

void
sift_cte_tag_join_inputs(Query *query, const SiftJoinOrigins *origins)
{
	TagWalk		walk = {.origins = origins};

	/* Install scan origins after query rewrites so they never affect parse-tree equality. */
	tag_inputs((Node *) query, &walk);
}

static int
scan_origin(const RangeTblEntry *rte)
{
	const char *name = rte->alias != NULL ? rte->alias->aliasname : "";

	return strncmp(name, ORIGIN_PREFIX, ORIGIN_PREFIX_LEN) == 0 ? atoi(name + ORIGIN_PREFIX_LEN) : -1;
}

void
sift_cte_restore_join_origins(PlannedStmt *stmt, const SiftJoinOrigins *origins)
{
	foreach_node(RangeTblEntry, rte, stmt->rtable)
	{
		const int	id = scan_origin(rte);

		if (id >= 0)
		{
			const ScanOrigin *origin = list_nth(origins->scans, id);

			rte->alias = copyObject(origin->rte->alias);
		}
	}
}

static Index
scan_relid(const Plan *p)
{
	switch (nodeTag(p))
	{
		case T_SeqScan:
		case T_IndexScan:
		case T_IndexOnlyScan:
		case T_BitmapHeapScan:
		case T_TidScan:
		case T_TidRangeScan:
		case T_SubqueryScan:
		case T_CteScan:
		case T_CustomScan:
			return ((const Scan *) p)->scanrelid;
		default:
			return 0;
	}
}

static int
record_scan(const JoinOrder *order, JoinInput *input, Index rti)
{
	const int	id = scan_origin(rt_fetch(rti, order->stmt->rtable));

	if (id >= 0)
		input->scans = bms_add_member(input->scans, id);
	return id;
}

/* A Merge Join pulls the outer input first. Only a full sort proves it consumed the entire input at that point. */
static bool
sort_drains_input(const Plan *p)
{
	if (IsA(p, SubqueryScan) && p->qual == NIL)
	{
		foreach_node(TargetEntry, te, p->targetlist)
			if (!IsA(te->expr, Var) && !IsA(te->expr, Const))
				return false;
		p = castNode(SubqueryScan, p)->subplan;
	}
	return IsA(p, Sort);
}

static bool
cte_body_raises(Query *q, const List *ancestors)
{
	check_stack_depth();
	if (q->setOperations == NULL || !sift_cte_union_all(q->setOperations))
		return sift_cte_body_may_raise(sift_cte_resolve_values_rtes(q, ancestors)) &&
			!sift_cte_values_query_quiet(q, ancestors) &&
			!sift_cte_series_query_safe(q, ancestors);

	Query		shell = *q;
	List	   *outer;
	bool		raises = false;

	shell.rtable = NIL;
	if (agg_cte_query_may_raise((Node *) &shell))
		return true;
	outer = lcons(q, list_copy(ancestors));
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind != RTE_SUBQUERY || rte->security_barrier || rte->securityQuals != NIL ||
			cte_body_raises(rte->subquery, outer))
		{
			raises = true;
			break;
		}
	list_free(outer);
	return raises;
}

static bool inspect_plan(const Plan *p, JoinOrder *order, JoinInput *input);

static bool
inspect_join(const Join *join, JoinOrder *order)
{
	const Plan *outer = join->plan.lefttree;
	const Plan *inner = join->plan.righttree;

	if (order->join != NULL)
		return false;
	order->join = join;
	if (IsA(join, HashJoin) && IsA(inner, Hash))
		return inspect_plan(inner, order, &order->inputs[0]) && inspect_plan(outer, order, &order->inputs[1]);
	if (IsA(join, MergeJoin) && sort_drains_input(outer))
		return inspect_plan(outer, order, &order->inputs[0]) && inspect_plan(inner, order, &order->inputs[1]);
	return false;
}

static bool
inspect_plan(const Plan *p, JoinOrder *order, JoinInput *input)
{
	Index		rti;
	List	   *children = NIL;

	if (p == NULL)
		return true;
	check_stack_depth();
	if (p->parallel_aware || p->async_capable || IsA(p, Gather) || IsA(p, GatherMerge) ||
		IsA(p, WorkTableScan) || IsA(p, ForeignScan))
		return false;
	foreach_node(SubPlan, sp, p->initPlan)
		if (sp->subLinkType != CTE_SUBLINK)
			return false;
	if ((IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop)) && ((const Join *) p)->jointype == JOIN_FULL)
		return inspect_join((const Join *) p, order);
	rti = scan_relid(p);
	if (IsA(p, CteScan))
	{
		const int	id = record_scan(order, input, rti);
		const int	plan_id = castNode(CteScan, p)->ctePlanId;
		const ScanOrigin *origin = id >= 0 ? list_nth(order->origins->scans, id) : NULL;

		if (origin == NULL || origin->cte == NULL)
			return false;
		if (!bms_is_member(plan_id, input->subplans))
		{
			if (cte_body_raises(castNode(Query, origin->cte->ctequery), origin->cte_ancestors))
				input->raising_ctes = bms_add_member(input->raising_ctes, origin->cte_id);
			input->subplans = bms_add_member(input->subplans, plan_id);
			return inspect_plan(list_nth(order->stmt->subplans, plan_id - 1), order, input);
		}
		return true;
	}
	if (rti > 0)
		record_scan(order, input, rti);
	if (IsA(p, SubqueryScan))
		return inspect_plan(castNode(SubqueryScan, p)->subplan, order, input);
	if (IsA(p, CustomScan))
	{
		const CustomScan *cs = castNode(CustomScan, p);
		int			r = -1;

		while ((r = bms_next_member(cs->custom_relids, r)) >= 0)
			record_scan(order, input, (Index) r);
		children = cs->custom_plans;
	}
	else if (IsA(p, Append))
		children = castNode(Append, p)->appendplans;
	else if (IsA(p, MergeAppend))
		children = castNode(MergeAppend, p)->mergeplans;
	else if (IsA(p, BitmapAnd))
		children = castNode(BitmapAnd, p)->bitmapplans;
	else if (IsA(p, BitmapOr))
		children = castNode(BitmapOr, p)->bitmapplans;
	foreach_ptr(Plan, child, children)
		if (!inspect_plan(child, order, input))
			return false;
	return inspect_plan(p->lefttree, order, input) && inspect_plan(p->righttree, order, input);
}

static bool
inspect_order(JoinOrder *order)
{
	Bitmapset  *subplans;
	const JoinInput *first = &order->inputs[0], *second = &order->inputs[1], *outside = &order->outside;

	if (!inspect_plan(order->stmt->planTree, order, &order->outside) || order->join == NULL ||
		!bms_is_empty(outside->raising_ctes) ||
		bms_overlap(first->raising_ctes, second->raising_ctes))
		return false;
	/* All subplans must be lazy CTE producers reached through scans. */
	subplans = bms_union(first->subplans, second->subplans);
	subplans = bms_add_members(subplans, outside->subplans);
	return bms_num_members(subplans) == list_length(order->stmt->subplans);
}

bool
sift_cte_same_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins)
{
	JoinOrder	a = {.stmt = plain,.origins = origins}, b = {.stmt = rewritten,.origins = origins};


	if (origins == NULL || !inspect_order(&a) || !inspect_order(&b))
		return false;
	for (int i = 0; i < 2; i++)
	{
		const JoinInput *x = &a.inputs[i], *y = &b.inputs[i];
		Bitmapset  *plain_only = bms_difference(x->scans, a.inputs[1 - i].scans);
		Bitmapset  *rewritten_only = bms_difference(y->scans, b.inputs[1 - i].scans);

		if (!bms_overlap(plain_only, rewritten_only) || bms_overlap(plain_only, b.inputs[1 - i].scans) ||
			bms_overlap(x->raising_ctes, b.inputs[1 - i].raising_ctes))
			return false;
	}
	return true;
}
