#include "postgres.h"

#include "catalog/catalog.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "agg/agg.h"
#include "agg/jsonb_check.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_join_int.h"
#include "agg/plan/cte_join_order.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

#define ORIGIN_PREFIX "pg_sift full join input origin (planner metadata, never an SQL identifier) "
#define ORIGIN_PREFIX_LEN (sizeof(ORIGIN_PREFIX) - 1)
StaticAssertDecl(ORIGIN_PREFIX_LEN >= NAMEDATALEN, "input origin exceeds the identifier length");

static Bitmapset *pin_full_outer_only,
		   *pin_full_inner_only;

static bool
has_full_join(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
		return query_tree_walker(castNode(Query, n), has_full_join, ctx, 0);
	if (IsA(n, JoinExpr) && castNode(JoinExpr, n)->jointype == JOIN_FULL)
		return true;
	return expression_tree_walker(n, has_full_join, ctx);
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

static int
cte_origin(SiftJoinOrigins *origins, const CommonTableExpr *cte, int owner_index)
{
	int			id;
	ListCell   *lc;
	Query	   *body = castNode(Query, cte->ctequery);
	List	   *outer = NIL;

	foreach(lc, origins->ctes)
		if (lfirst(lc) == cte)
			return foreach_current_index(lc) + 1;

	origins->ctes = lappend(origins->ctes, unconstify(CommonTableExpr *, cte));
	id = list_length(origins->ctes);
	for (int i = 0; i <= owner_index; i++)
		outer = lcons(list_nth(origins->stack, i), outer);
	if (cte_body_raises(body, outer))
	{
		const Query *top = origins->stack != NIL ? linitial_node(Query, origins->stack) : NULL;
		List	   *parents_top = NIL;

		for (int i = 0; i < owner_index; i++)
			parents_top = lappend(parents_top, list_nth(origins->stack, i));
		if (top == NULL || !sift_agg_cte_body_exact_bounded(top, parents_top, cte))
			origins->raising_ctes = bms_add_member(origins->raising_ctes, id);
		list_free(parents_top);
	}
	else if (sift_cte_target_series_nonempty(body, outer) || sift_cte_series_nonempty(body, outer))
		origins->nonempty_quiet_ctes = bms_add_member(origins->nonempty_quiet_ctes, id);
	list_free(outer);
	return id;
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
				origin->cte = cte;
				origin->cte_owner = owner;
				for (int i = 0; i <= at; i++)
					origin->cte_ancestors = lcons(list_nth(origins->stack, i), origin->cte_ancestors);
				origin->cte_id = cte_origin(origins, cte, at);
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
	if (IsA(n, SubLink))
	{
		const SubLink *sl = castNode(SubLink, n);
		int			id;

		describe_queries(sl->testexpr, origins);
		id = list_length(origins->queries);
		describe_queries(sl->subselect, origins);
		if (sl->subLinkType == ANY_SUBLINK && !sift_agg_has_outer_vars(sl->subselect, 0) &&
			!contain_volatile_functions(n) && !agg_cte_body_expr_may_raise_stack(origins->stack, NULL, n, NIL, false))
			foreach_ptr(ScanOrigin, origin, (List *) list_nth(origins->queries, id))
				origins->quiet_lookups = bms_add_member(origins->quiet_lookups, origin->id);
		return false;
	}
	return expression_tree_walker(n, describe_queries, origins);
}

SiftJoinOrigins *
sift_cte_mark_join_origins(Query *query)
{
	SiftJoinOrigins *origins;

	if (!has_full_join((Node *) query, NULL))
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

int
sift_cte_scan_origin_id(const RangeTblEntry *rte)
{
	return scan_origin(rte);
}

static bool
collect_rel_origins(Node *n, Bitmapset **out)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;
		const int	id = scan_origin(rte);

		if (id >= 0)
			*out = bms_add_member(*out, id);
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			return query_tree_walker(rte->subquery, collect_rel_origins, out, QTW_EXAMINE_RTES_BEFORE);
		return false;
	}
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, collect_rel_origins, out, QTW_EXAMINE_RTES_BEFORE);
	return false;
}

static Bitmapset *
rel_origins(const PlannerInfo *root, const RelOptInfo *rel)
{
	Bitmapset  *out = NULL;
	int			r = -1;

	while ((r = bms_next_member(rel->relids, r)) >= 0)
		if (r >= 1 && r <= list_length(root->parse->rtable))
			(void) collect_rel_origins((Node *) rt_fetch(r, root->parse->rtable), &out);
	return out;
}

void
sift_cte_pin_full_join_push(const PlannedStmt *plain, const SiftJoinOrigins *origins)
{
	sift_cte_pin_full_join_pop();
	(void) sift_cte_inspect_two_inputs(plain, origins, &pin_full_outer_only, &pin_full_inner_only);
}

void
sift_cte_pin_full_join_pop(void)
{
	bms_free(pin_full_outer_only);
	bms_free(pin_full_inner_only);
	pin_full_outer_only = pin_full_inner_only = NULL;
}

bool
sift_cte_full_join_swapped_side(const PlannerInfo *root, const RelOptInfo *outerrel, const RelOptInfo *innerrel)
{
	Bitmapset  *lo,
			   *ro;
	bool		swapped;

	if (bms_is_empty(pin_full_outer_only) || bms_is_empty(pin_full_inner_only))
		return false;
	lo = rel_origins(root, outerrel);
	ro = rel_origins(root, innerrel);
	swapped = bms_overlap(lo, pin_full_inner_only) && !bms_overlap(lo, pin_full_outer_only) &&
		bms_overlap(ro, pin_full_outer_only) && !bms_overlap(ro, pin_full_inner_only);
	bms_free(lo);
	bms_free(ro);
	return swapped;
}
