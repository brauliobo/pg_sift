/*
 * agg/plan/cte_scope.c - inline scope-key CTEs and identify quiet dimension CTEs for the priced rewrite.
 */
#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_scope.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/sort_raises.h"
#include "core/compat.h"

static bool quiet_dimension_readers(Query *top, const Query *owner, const CommonTableExpr *cte, const List *safe_queries, struct HTAB *folded_cache);

static bool
scope_body_shape(const Query *body)
{
	return body->commandType == CMD_SELECT && !body->hasModifyingCTE && body->rowMarks == NIL && !body->hasRowSecurity &&
		body->limitCount == NULL && body->limitOffset == NULL && !body->hasTargetSRFs && !body->hasWindowFuncs &&
		!body->hasDistinctOn && !body->hasAggs && body->groupClause == NIL && body->groupingSets == NIL &&
		body->havingQual == NULL && body->cteList == NIL &&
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
sift_cte_scope_key(const CommonTableExpr *cte, const Query *owner, Query *top, const List *safe_queries, struct HTAB *folded_cache)
{
	const Query *body = castNode(Query, cte->ctequery);
	ScopeCteWalk rw = {.owner = owner, .name = cte->ctename};

	if (cte->cterecursive || cte->ctematerialized != CTEMaterializeDefault || cte->cterefcount <= 1 || cte->cterefcount > CTE_MAX_COPIES)
		return false;
	if (body->hasSubLinks || body->setOperations != NULL || !scope_body_shape(body))
		return false;
	if (agg_query_has_outer_refs(body) || contain_volatile_functions((Node *) body) ||
		agg_query_expr_may_raise(unconstify(Query *, owner), (Node *) body))
		return false;
	foreach_node(RangeTblEntry, rte, body->rtable)
		if (rte->rtekind != RTE_RELATION || !plain_scope_rel(rte))
			return false;
	scope_cte_refs_walker((Node *) top, &rw);
	return !rw.twice && quiet_dimension_readers(top, owner, cte, safe_queries, folded_cache);
}

static bool
leader_only_call(Oid funcid, void *context)
{ return func_parallel(funcid) != PROPARALLEL_SAFE; }

typedef struct ScopeBody
{
	List	   *relids;
	bool		has_union;
} ScopeBody;

static bool unsafe_scope_node(Node *n, ScopeBody *body);

static bool
unsafe_scope_query(Query *q, ScopeBody *body, bool scope_filter)
{
	check_stack_depth();
	return !scope_body_shape(q) || agg_query_has_outer_refs(q) ||
		(q->setOperations != NULL && !scope_filter) ||
		query_tree_walker(q, unsafe_scope_node, body, QTW_EXAMINE_RTES_BEFORE);
}

static bool
unsafe_scope_node(Node *n, ScopeBody *body)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
		return unsafe_scope_query(castNode(Query, n), body, false);
	if (IsA(n, SetOperationStmt))
	{
		if (castNode(SetOperationStmt, n)->op != SETOP_UNION)
			return true;
		body->has_union = true;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, n);

		if (rte->rtekind == RTE_RELATION)
		{
			body->relids = list_append_unique_oid(body->relids, rte->relid);
			return !plain_scope_rel(rte);
		}
		return rte->lateral || (rte->rtekind != RTE_JOIN && rte->rtekind != RTE_SUBQUERY);
	}
	if (IsA(n, SubLink))
	{
		const SubLink *sub = castNode(SubLink, n);

		return (sub->subLinkType != ANY_SUBLINK && sub->subLinkType != EXISTS_SUBLINK) ||
			unsafe_scope_query(castNode(Query, sub->subselect), body, true) || unsafe_scope_node(sub->testexpr, body);
	}
	return check_functions_in_node(n, leader_only_call, NULL) || expression_tree_walker(n, unsafe_scope_node, body);
}

typedef struct ScopeUse
{
	int			copies;
	bool		dimension;		/* a dimension reference visible at the query boundary */
	bool		fact;			/* a fact scan visible at the query boundary */
	bool		has_fact;		/* a fact scan anywhere below the boundary */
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
	List	   *dimension_relids;
	HTAB	   *memo;
} ScopeReaders;

static ScopeUse scope_query_use(Query *q, ScopeReaders *w);

static void
add_scope_use(ScopeUse *use, ScopeUse child)
{
	use->copies = Min(use->copies + child.copies, CTE_MAX_COPIES + 1);
	use->dimension |= child.dimension;
	use->fact |= child.fact;
	use->has_fact |= child.has_fact;
	use->paired |= child.paired;
}

static ScopeUse
scope_rte_use(const RangeTblEntry *rte, ScopeReaders *w)
{
	if (rte->rtekind == RTE_RELATION)
	{
		const bool	fact = !list_member_oid(w->dimension_relids, rte->relid) && sift_agg_rel_scannable(rte->relid);

		return (ScopeUse) {.fact = fact, .has_fact = fact};
	}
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
	{
		use.dimension &= !use.has_fact && sift_cte_union_all(q->setOperations);
		use.fact = false;
	}
	use.paired |= use.dimension && use.fact;
	return use;
}

typedef struct ReaderScope
{
	List	   *queries;
	const CommonTableExpr *dimension;
	List	   *independent;
} ReaderScope;

static bool reader_dimension_input(Node *n, ReaderScope *scope);

static bool
reader_dimension_var(const Var *v, const ReaderScope *scope)
{
	const Query *q;
	const RangeTblEntry *rte;
	Query	   *sub = NULL;
	int			level = v->varlevelsup;
	Node	   *input = NULL;

	if (level >= list_length(scope->queries) || v->varno == 0 || IS_SPECIAL_VARNO(v->varno))
		return true;
	q = list_nth_node(Query, scope->queries, level);
	rte = rt_fetch(v->varno, q->rtable);
	if (rte->rtekind == RTE_RELATION)
		return false;
	if (v->varattno <= 0)
		return true;
	if (rte->rtekind == RTE_CTE && !rte->self_reference)
	{
		level += rte->ctelevelsup;
		if (level >= list_length(scope->queries))
			return true;
		q = list_nth_node(Query, scope->queries, level);
		foreach_node(CommonTableExpr, cte, q->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0)
			{
				if (cte == scope->dimension || cte->cterecursive)
					return true;
				sub = castNode(Query, cte->ctequery);
				break;
			}
	}
	else if (rte->rtekind == RTE_SUBQUERY)
		sub = rte->subquery;
	else if (rte->rtekind == RTE_JOIN)
	{
		if (v->varattno > list_length(rte->joinaliasvars))
			return true;
		input = list_nth(rte->joinaliasvars, v->varattno - 1);
	}
	else if (rte->rtekind == RTE_FUNCTION)
		input = (Node *) rte->functions;

	if (sub != NULL && sub->setOperations == NULL)
	{
		const TargetEntry *te = get_tle_by_resno(sub->targetList, v->varattno);

		if (te != NULL)
			input = (Node *) te->expr;
	}
	if (input == NULL)
		return true;

	ReaderScope source = {.queries = list_copy_tail(scope->queries, level), .dimension = scope->dimension};
	bool		depends;

	if (sub != NULL)
		source.queries = lcons(sub, source.queries);
	depends = reader_dimension_input(input, &source);
	list_free(source.queries);
	return depends;
}

static bool
reader_dimension_input(Node *n, ReaderScope *scope)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	check_stack_depth();
	if (IsA(n, Var))
		return reader_dimension_var(castNode(Var, n), scope);
	if (IsA(n, Query) || IsA(n, Param) || IsA(n, CaseTestExpr) || IsA(n, PlaceHolderVar))
		return true;
	return expression_tree_walker(n, reader_dimension_input, scope);
}

static bool reader_dimension_raises(Node *n, ReaderScope *scope);

static bool
reader_query_dimension_raises(Query *q, ReaderScope *scope)
{
	const bool	raises = agg_query_sorts_raise(q) || agg_query_derives_raising(q) ||
		(agg_limit_raises(q->limitCount) && reader_dimension_input(q->limitCount, scope)) ||
		(agg_limit_raises(q->limitOffset) && reader_dimension_input(q->limitOffset, scope)) ||
		query_tree_walker(q, reader_dimension_raises, scope, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);

	if (!raises)
		scope->independent = lappend(scope->independent, q);
	return raises;
}

static bool
reader_dimension_raises(Node *n, ReaderScope *scope)
{
	Query	   *q = linitial_node(Query, scope->queries);

	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, Query))
	{
		bool		raises;

		q = castNode(Query, n);
		scope->queries = lcons(q, scope->queries);
		raises = reader_query_dimension_raises(q, scope);
		scope->queries = list_delete_first(scope->queries);
		return raises;
	}
	if (IsA(n, RangeTblEntry))
		return agg_rte_raises_itself(castNode(RangeTblEntry, n));
	/* Check individual expressions without assuming a reader's quals run before them. */
	if (IsA(n, FromExpr) || IsA(n, JoinExpr) || IsA(n, List) || IsA(n, BoolExpr) ||
		IsA(n, TargetEntry) || IsA(n, CommonTableExpr) || IsA(n, RangeTblFunction))
		return expression_tree_walker(n, reader_dimension_raises, scope);
	return reader_dimension_input(n, scope) && agg_query_qual_may_raise(q, n);
}

/* A reader that needs an evaluation fence keeps its MATERIALIZED barrier. */
static bool
quiet_dimension_readers(Query *top, const Query *owner, const CommonTableExpr *cte, const List *safe_queries, struct HTAB *folded_cache)
{
	List	   *fences = NIL,
			   *deferred = NIL;
	List	   *independent = NIL;
	bool		ok;

	foreach_ptr(Query, q, safe_queries)
	{
		ReaderScope scope = {.queries = sift_cte_ancestors(top, q), .dimension = cte};

		if (!reader_query_dimension_raises(q, &scope))
			independent = list_concat_unique_ptr(independent, scope.independent);
		list_free(scope.independent);
		list_free(scope.queries);
	}
	ok = sift_cte_readers_raise_alike(top, owner, cte, folded_cache, SIFT_CTE_READERS_DIMENSION, 0, NULL, independent, false,
												NULL, NULL, NULL, &fences, &deferred) && fences == NIL && deferred == NIL;

	list_free(independent);
	list_free(fences);
	list_free(deferred);
	return ok;
}

CteDimension
sift_cte_dimension_candidate(const CommonTableExpr *cte, Query *top)
{
	Query	   *body = castNode(Query, cte->ctequery);
	HASHCTL		ctl = {.keysize = sizeof(cte), .entrysize = sizeof(ScopeReader), .hcxt = CurrentMemoryContext};
	ScopeBody shape = {0};
	ScopeReaders w = {.target = cte};
	ScopeUse	use;

	if (cte->cterecursive || cte->cterefcount < 1 || cte->cterefcount > CTE_MAX_COPIES ||
		(cte->ctematerialized != CTEMaterializeAlways &&
		 !(cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount > 1 && body->hasSubLinks)))
		return CTE_DIMENSION_NONE;
	if (unsafe_scope_node((Node *) body, &shape) || contain_volatile_functions((Node *) body) ||
		agg_cte_query_may_raise((Node *) body))
	{
		list_free(shape.relids);
		return CTE_DIMENSION_NONE;
	}
	w.dimension_relids = shape.relids;
	w.memo = hash_create("sift scope dimension readers", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	use = scope_query_use(top, &w);
	hash_destroy(w.memo);
	list_free(shape.relids);
	if (!use.paired || use.copies > CTE_MAX_COPIES)
		return CTE_DIMENSION_NONE;
	return shape.has_union ? CTE_DIMENSION_UNION : CTE_DIMENSION_PLAIN;
}

CteDimension
sift_cte_quiet_dimension(const CommonTableExpr *cte, Query *top, const Query *owner, const List *safe_queries, struct HTAB *folded_cache)
{
	const CteDimension kind = sift_cte_dimension_candidate(cte, top);

	return kind != CTE_DIMENSION_NONE && quiet_dimension_readers(top, owner, cte, safe_queries, folded_cache) ? kind : CTE_DIMENSION_NONE;
}
