/*
 * agg/plan/cte_scope.c - inline scope-key CTEs and identify quiet dimension CTEs for the priced rewrite.
 */
#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_scope.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "core/compat.h"

static bool
scope_body_shape(const Query *body)
{
	return body->commandType == CMD_SELECT && !body->hasModifyingCTE && body->rowMarks == NIL && !body->hasRowSecurity &&
		body->limitCount == NULL && body->limitOffset == NULL && !body->hasTargetSRFs && !body->hasWindowFuncs &&
		!body->hasDistinctOn && !body->hasAggs && body->groupClause == NIL && body->groupingSets == NIL &&
		body->havingQual == NULL && body->setOperations == NULL && body->cteList == NIL &&
		body->jointree != NULL && body->rtable != NIL;
}

static bool
plain_scope_rel(const RangeTblEntry *rte)
{
	return rte->relkind == RELKIND_RELATION && !(rte->inh && has_subclass(rte->relid)) &&
		rte->tablesample == NULL && rte->securityQuals == NIL && !rte->lateral && !agg_relid_has_rls(rte->relid);
}

typedef struct ScopeCteWalk
{
	const Query *owner;
	const char *name;
	List	   *stack;
	int			cur_refs;
	bool		twice;
} ScopeCteWalk;

static bool
scope_cte_refs_walker(Node *n, ScopeCteWalk *w)
{
	Query	   *q;
	int			saved_refs;

	if (n == NULL || w->twice)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;
		const Query *sub = IsA(sl->subselect, Query) ? (const Query *) sl->subselect : NULL;
		bool		own_scan = false;

		if (sub != NULL)
			foreach_node(RangeTblEntry, rte, sub->rtable)
				if (rte->rtekind == RTE_RELATION && sift_agg_rel_scannable(rte->relid))
					own_scan = true;
		/* A non-scannable IN/EXISTS SubLink (e.g. `IN (SELECT id FROM cte)`) acts as a filter on the enclosing query. */
		if (sub != NULL && !own_scan && (sl->subLinkType == ANY_SUBLINK || sl->subLinkType == EXISTS_SUBLINK))
		{
			w->stack = lcons(n, w->stack);
			foreach_node(RangeTblEntry, rte, sub->rtable)
			{
				if (rte->rtekind == RTE_CTE && !rte->self_reference &&
					strcmp(rte->ctename, w->name) == 0 && rte->ctelevelsup < (Index) list_length(w->stack) &&
					list_nth(w->stack, rte->ctelevelsup) == w->owner)
					w->cur_refs++;
			}
			if (w->cur_refs > 1)
				w->twice = true;
			w->stack = list_delete_first(w->stack);
			return w->twice;
		}
		return expression_tree_walker(n, scope_cte_refs_walker, w);
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, scope_cte_refs_walker, w);
	q = (Query *) n;
	saved_refs = w->cur_refs;
	w->cur_refs = 0;
	w->stack = lcons(q, w->stack);
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->rtekind == RTE_CTE && !rte->self_reference &&
			strcmp(rte->ctename, w->name) == 0 && rte->ctelevelsup < (Index) list_length(w->stack) &&
			list_nth(w->stack, rte->ctelevelsup) == w->owner)
			w->cur_refs++;
		else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			scope_cte_refs_walker((Node *) rte->subquery, w);
	}
	if (w->cur_refs > 1)
		w->twice = true;
	foreach_node(CommonTableExpr, cte, q->cteList)
		scope_cte_refs_walker(cte->ctequery, w);
	query_tree_walker(q, scope_cte_refs_walker, w, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	if (w->cur_refs > 1)
		w->twice = true;
	w->stack = list_delete_first(w->stack);
	w->cur_refs = saved_refs;
	return w->twice;
}

/*
 * Non-recursive, side-effect-free CTE producing a non-scannable scope-key / entity-group filter set (explicit MATERIALIZED is preserved).
 * Inlined across separate queries/UNION ALL arms so the downstream scope planner sees the base relation directly; scannable fact CTEs are
 * governed solely by shared_cte() and CTE_MAX_COPIES.
 */
bool
sift_cte_scope_key(const CommonTableExpr *cte, const Query *owner, Query *top)
{
	const Query *body = castNode(Query, cte->ctequery);
	ScopeCteWalk rw = {.owner = owner, .name = cte->ctename};

	if (cte->cterecursive || cte->ctematerialized != CTEMaterializeDefault || cte->cterefcount <= 1 || cte->cterefcount > CTE_MAX_COPIES)
		return false;
	if (body->hasSubLinks || !scope_body_shape(body))
		return false;
	if (contain_volatile_functions((Node *) body) || agg_query_expr_may_raise(unconstify(Query *, owner), (Node *) body) || contain_vars_of_level((Node *) body, 1))
		return false;
	foreach_node(RangeTblEntry, rte, body->rtable)
		if (rte->rtekind != RTE_RELATION || !plain_scope_rel(rte))
			return false;
	scope_cte_refs_walker((Node *) top, &rw);
	return !rw.twice;
}

static bool
leader_only_call(Oid funcid, void *context)
{ return func_parallel(funcid) != PROPARALLEL_SAFE; }

static bool
unsafe_scope_node(Node *n, void *context)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		return !scope_body_shape(q) || contain_vars_of_level(n, 1) ||
			query_tree_walker(q, unsafe_scope_node, context, QTW_EXAMINE_RTES_BEFORE);
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, n);

		if (rte->rtekind == RTE_RELATION)
			return !plain_scope_rel(rte) || sift_agg_rel_scannable(rte->relid);
		return rte->lateral || (rte->rtekind != RTE_JOIN && rte->rtekind != RTE_SUBQUERY);
	}
	if (IsA(n, SubLink))
	{
		const SubLink *sub = castNode(SubLink, n);

		if (sub->subLinkType != ANY_SUBLINK && sub->subLinkType != EXISTS_SUBLINK)
			return true;
	}
	return check_functions_in_node(n, leader_only_call, NULL) || expression_tree_walker(n, unsafe_scope_node, context);
}

typedef struct ScopeUse
{
	int			copies;
	bool		dimension;		/* a dimension reference visible at the query boundary */
	bool		fact;			/* a fact scan visible at the query boundary */
	bool		paired;			/* a query reads both */
} ScopeUse;

typedef struct ScopeReader
{
	const CommonTableExpr *cte;
	ScopeUse	use;
} ScopeReader;

typedef struct ScopeReaders
{
	const CommonTableExpr *target;
	List	   *stack;
	HTAB	   *memo;
} ScopeReaders;

static ScopeUse scope_query_use(Query *q, ScopeReaders *w);

static void
add_scope_use(ScopeUse *use, ScopeUse child)
{
	use->copies = Min(use->copies + child.copies, CTE_MAX_COPIES + 1);
	use->dimension |= child.dimension;
	use->fact |= child.fact;
	use->paired |= child.paired;
}

static ScopeUse
scope_rte_use(const RangeTblEntry *rte, ScopeReaders *w)
{
	if (rte->rtekind == RTE_RELATION)
		return (ScopeUse) {.fact = sift_agg_rel_scannable(rte->relid)};
	if (rte->rtekind == RTE_SUBQUERY)
		return scope_query_use(rte->subquery, w);
	if (rte->rtekind != RTE_CTE || rte->self_reference)
		return (ScopeUse) {0};
	const Query *owner = list_nth_node(Query, w->stack, rte->ctelevelsup);

	foreach_node(CommonTableExpr, cte, owner->cteList)
	{
		ScopeReader *entry;
		bool		exists;

		if (strcmp(cte->ctename, rte->ctename) != 0)
			continue;
		if (cte == w->target)
			return (ScopeUse) {.copies = 1, .dimension = true};
		entry = hash_search(w->memo, &cte, HASH_ENTER, &exists);
		if (!exists)
		{
			List	   *stack = w->stack;

			w->stack = list_copy_tail(stack, rte->ctelevelsup);
			entry->use = scope_query_use(castNode(Query, cte->ctequery), w);
			list_free(w->stack);
			w->stack = stack;
			if (!sift_cte_inlined(cte))
				entry->use.dimension = entry->use.fact = false;
			if (cte->cterecursive && entry->use.copies > 0)
				entry->use.copies = CTE_MAX_COPIES + 1;
		}
		return entry->use;
	}
	return (ScopeUse) {0};
}

typedef struct ScopeExprUse
{
	ScopeReaders *readers;
	ScopeUse   *use;
} ScopeExprUse;

static bool
scope_expr_use(Node *n, ScopeExprUse *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sub = castNode(SubLink, n);
		ScopeUse	use = scope_query_use(castNode(Query, sub->subselect), w->readers);

		use.dimension &= sub->subLinkType == ANY_SUBLINK || sub->subLinkType == EXISTS_SUBLINK;
		use.fact = false;
		add_scope_use(w->use, use);
		return scope_expr_use(sub->testexpr, w);
	}
	return expression_tree_walker(n, scope_expr_use, w);
}

/* Count each reference through the live consumer tree, including copies of shared readers. A WITH declaration alone does not read a dimension. */
static ScopeUse
scope_query_use(Query *q, ScopeReaders *w)
{
	ScopeUse	use = {0};
	ScopeExprUse expr = {w, &use};

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	w->stack = lcons(q, w->stack);
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		add_scope_use(&use, scope_rte_use(rte, w));
		range_table_entry_walker(rte, scope_expr_use, &expr, QTW_IGNORE_RT_SUBQUERIES);
	}
	query_tree_walker(q, scope_expr_use, &expr, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	w->stack = list_delete_first(w->stack);
	if (q->setOperations != NULL)
		use.dimension = use.fact = false;
	use.paired |= use.dimension && use.fact;
	return use;
}

/* A reader that needs an evaluation fence keeps its MATERIALIZED barrier. */
static bool
quiet_dimension_readers(Query *top, const Query *owner, const CommonTableExpr *cte, const List *safe_queries)
{
	List	   *fences = NIL,
			   *deferred = NIL;
	const bool	ok = sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_TAKE, safe_queries, false,
												NULL, NULL, &fences, &deferred) && fences == NIL && deferred == NIL;

	list_free(fences);
	list_free(deferred);
	return ok;
}

bool
sift_cte_priced_dimension(const CommonTableExpr *cte, Query *top, const Query *owner, const List *safe_queries)
{
	Query	   *body = castNode(Query, cte->ctequery);
	HASHCTL		ctl = {.keysize = sizeof(cte), .entrysize = sizeof(ScopeReader)};
	ScopeReaders w = {.target = cte};
	ScopeUse	use;

	if (cte->cterecursive || cte->cterefcount < 1 || cte->cterefcount > CTE_MAX_COPIES ||
		(cte->ctematerialized != CTEMaterializeAlways &&
		 !(cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount > 1 && body->hasSubLinks)) ||
		unsafe_scope_node((Node *) body, NULL) || contain_volatile_functions((Node *) body) ||
		agg_cte_query_may_raise((Node *) body))
		return false;
	w.memo = hash_create("sift scope dimension readers", 16, &ctl, HASH_ELEM | HASH_BLOBS);
	use = scope_query_use(top, &w);
	hash_destroy(w.memo);
	return use.paired && use.copies <= CTE_MAX_COPIES &&
		quiet_dimension_readers(top, owner, cte, safe_queries);
}
