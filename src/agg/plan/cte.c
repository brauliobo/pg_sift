/*
 * agg/plan/cte.c - a CTE that several readers share, or that the statement writes MATERIALIZED, planned inline when that puts the readers in the aggregate scan: PostgreSQL keeps such a
 * CTE as one shared copy (a CTE Scan), which no scan of the index reads. The statement is planned both ways and the inline plan stays when it runs the scan and costs less. An IN
 * sub-select of the inlined body that aggregates and reads nothing of the query around it would run once per copy: it becomes a MATERIALIZED CTE of the same WITH, computed once;
 * one that restates the condition the CTE it reads keeps its rows by drops it (agg/plan/lineage.h).
 */
#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/planner.h"
#include "rewrite/rewriteManip.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rls.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/hybrid/hybrid.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/distinct_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/pk_strip.h"
#include "agg/plan/union_partial.h"
#include "agg/order/order.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists_lookup.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

static planner_hook_type prev_planner_hook;

/*
 * the most copies of the body of a shared CTE that inlining the shared CTEs over it makes, as the product of their readers: a chain of them grows by that product a level.
 * Single-level fanout allows up to SIFT_AGG_FUSE_MAX_ARMS (32) sibling readers; nested chains remain capped at CTE_MAX_NESTED_COPIES (8) to prevent exponential expansion.
 */
#define CTE_MAX_COPIES			32
#define CTE_MAX_NESTED_COPIES	8

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): its planner takes plans this close as costing the same */
#define CTE_COST_FUZZ	1.01

typedef struct CteKey
{
	const Query *owner;
	const CommonTableExpr *cte;
} CteKey;

typedef struct CteName
{
	const Query *owner;
	char		name[NAMEDATALEN];
} CteName;

typedef struct NamedCte
{
	CteName		key;
	const CommonTableExpr *cte;
} NamedCte;

typedef struct CteRead
{
	CteKey		key;
	bool		scannable;
	int			copies;			/* the copies of the shared CTEs below that inlining them makes of one copy of this body (1: none) */
	bool		raises_below;	/* a CTE the body reads, or one below it, may raise */
	bool		raises;			/* the body itself may raise */
	List	   *deps;			/* CommonTableExpr * referenced directly or transitively */
} CteRead;

typedef struct RelRead
{
	Oid			oid;
	bool		scannable;
} RelRead;

typedef struct ScanMemo
{
	HTAB	   *ctes;
	HTAB	   *rels;
	HTAB	   *names;
	List	   *with_queries;
	bool		collect_with;
} ScanMemo;

typedef struct ScanWalk
{
	ScanMemo   *memo;
	List	   *outer;
	bool		scannable;
	int			copies;
	bool		raises;
	List	   *deps;
	const List *hoist_quals;
	bool		skip_copies;
} ScanWalk;

static bool reads_scannable_walker(Node *n, ScanWalk *w);

static HTAB *
scan_memo_table(const char *name, Size key, Size entry)
{
	HASHCTL ctl = {.keysize = key, .entrysize = entry, .hcxt = CurrentMemoryContext};

	return hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static CteRead *
cte_read(ScanMemo *memo, List *outer, const CteKey *key)
{
	bool		exists;
	CteRead    *read = hash_search(memo->ctes, key, HASH_ENTER, &exists);

	if (!exists)
	{
		ScanWalk	w = {.memo = memo, .outer = list_copy(outer), .copies = 0};
		List	   *hoist_quals = NIL;

		if (IsA(key->cte->ctequery, Query))
		{
			const Query *body = (const Query *) key->cte->ctequery;

			if (body->jointree != NULL &&
				((key->cte->ctematerialized != CTEMaterializeNever &&
				  (key->cte->cterefcount > 1 || key->cte->ctematerialized == CTEMaterializeAlways)) ||
				 body->cteList == NIL))
				foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
					if (IsA(qual, SubLink) && sift_cte_hoistable((const SubLink *) qual, false, key->owner, key->cte))
						hoist_quals = lappend(hoist_quals, qual);
		}
		w.hoist_quals = hoist_quals;
		read->scannable = false;
		read->copies = 1;
		read->raises_below = false;
		read->raises = false;
		read->deps = NIL;
		reads_scannable_walker(key->cte->ctequery, &w);
		list_free(hoist_quals);
		list_free(w.outer);
		read->scannable = w.scannable;
		read->copies = Max(w.copies, 1);
		read->raises_below = w.raises;
		read->deps = w.deps;
		if (IsA(key->cte->ctequery, Query))
		{
			List	   *parents = NIL;
			Query	   *chk;

			for (int i = list_length(outer) - 1; i >= 0; i--)
				parents = lappend(parents, list_nth(outer, i));
			chk = sift_cte_resolve_values_rtes(castNode(Query, key->cte->ctequery), parents);
			read->raises = sift_cte_body_may_raise(chk);
			list_free(parents);
		}
		else
			read->raises = agg_cte_query_may_raise(key->cte->ctequery);
	}
	return read;
}

static void
register_ctes(ScanWalk *w, Query *q)
{
	if (q->cteList == NIL)
		return;
	if (w->memo->ctes == NULL)
	{
		w->memo->ctes = scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
		w->memo->names = scan_memo_table("sift CTE names", sizeof(CteName), sizeof(NamedCte));
	}
	if (w->memo->collect_with)
		w->memo->with_queries = lappend(w->memo->with_queries, q);
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		CteName key = {.owner = q};
		NamedCte *entry;

		strlcpy(key.name, cte->ctename, sizeof(key.name));
		entry = hash_search(w->memo->names, &key, HASH_ENTER, NULL);
		entry->cte = cte;
	}
}

static void
cte_reference(ScanWalk *w, const RangeTblEntry *rte)
{
	const int	at = list_length(w->outer) - 1 - (int) rte->ctelevelsup;
	CteName		name;
	const NamedCte *entry;
	const CteRead *read;

	if (at < 0 || rte->self_reference)
		return;
	memset(&name, 0, sizeof(name));
	name.owner = list_nth(w->outer, at);
	strlcpy(name.name, rte->ctename, sizeof(name.name));
	entry = hash_search(w->memo->names, &name, HASH_FIND, NULL);
	if (entry == NULL || entry->cte->cterecursive)
		return;
	const CteKey key = {name.owner, entry->cte};

	read = hash_search(w->memo->ctes, &key, HASH_FIND, NULL);
	if (read == NULL)
	{
		List *with = list_copy_head(w->outer, at + 1);

		read = cte_read(w->memo, with, &key);
		list_free(with);
	}
	w->scannable |= read->scannable;
	w->raises |= read->raises_below || read->raises;
	w->deps = list_append_unique_ptr(w->deps, unconstify(CommonTableExpr *, entry->cte));
	w->deps = list_concat_unique_ptr(w->deps, read->deps);
	if (read->scannable && !w->skip_copies)
		w->copies = Min(w->copies + read->copies, CTE_MAX_COPIES + 1);
}

static void
collect_inner_join_quals(const Node *n, List **quals)
{
	if (n == NULL)
		return;
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		foreach_ptr(Node, item, fe->fromlist)
			collect_inner_join_quals(item, quals);
		if (fe->quals != NULL)
			*quals = list_concat(*quals, make_ands_implicit((Expr *) fe->quals));
	}
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *je = (const JoinExpr *) n;

		if (je->jointype == JOIN_INNER)
		{
			collect_inner_join_quals(je->larg, quals);
			collect_inner_join_quals(je->rarg, quals);
			if (je->quals != NULL)
				*quals = list_concat(*quals, make_ands_implicit((Expr *) je->quals));
		}
		else if (je->jointype == JOIN_LEFT)
			collect_inner_join_quals(je->larg, quals);
		else if (je->jointype == JOIN_RIGHT)
			collect_inner_join_quals(je->rarg, quals);
	}
}

typedef struct ValuesRowSub
{
	const List *row;
	bool		ok;
} ValuesRowSub;

static Node *
subst_values_row(Node *n, ValuesRowSub *s)
{
	if (n == NULL || !s->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || v->varno != 1 || v->varattno < 1 || v->varattno > list_length(s->row))
		{
			s->ok = false;
			return NULL;
		}
		return copyObject((Node *) list_nth(s->row, v->varattno - 1));
	}
	return expression_tree_mutator(n, subst_values_row, s);
}

Query *
sift_cte_resolve_values_rtes(Query *q, const List *outer_queries)
{
	Query	   *copy = NULL;
	List	   *jquals = NIL;
	ListCell   *lc;

	if (q == NULL)
		return q;
	if (q->jointree != NULL)
	{
		bool		has_join = false;

		foreach_ptr(Node, item, q->jointree->fromlist)
			if (IsA(item, JoinExpr))
				has_join = true;
		if (has_join)
		{
			collect_inner_join_quals((const Node *) q->jointree, &jquals);
			if (jquals != NIL)
			{
				copy = copyObject(q);
				copy->jointree->quals = (Node *) make_ands_explicit(jquals);
			}
		}
	}
	if (outer_queries == NIL)
		return copy != NULL ? copy : q;
	foreach(lc, q->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);
		const Query *parent;
		const CommonTableExpr *cte = NULL;
		const Query *cq;
		const RangeTblEntry *vrte;
		List	   *vlists = NIL;
		bool		ok = true;

		if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup < 1 ||
			rte->ctelevelsup > (Index) list_length(outer_queries))
			continue;
		parent = list_nth_node(Query, outer_queries, rte->ctelevelsup - 1);
		foreach_node(CommonTableExpr, c, parent->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0)
				cte = c;
		if (cte == NULL || cte->cterecursive || !IsA(cte->ctequery, Query))
			continue;
		cq = (const Query *) cte->ctequery;
		if (cq->commandType != CMD_SELECT || cq->setOperations != NULL || cq->jointree == NULL ||
			list_length(cq->jointree->fromlist) != 1 || cq->jointree->quals != NULL ||
			list_length(cq->rtable) != 1 || cq->limitCount != NULL || cq->limitOffset != NULL ||
			cq->hasAggs || cq->hasWindowFuncs || cq->hasSubLinks)
			continue;
		vrte = linitial_node(RangeTblEntry, cq->rtable);
		if (vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL)
			continue;
		foreach_node(List, row, vrte->values_lists)
		{
			List	   *mrow = NIL;

			foreach_node(TargetEntry, te, cq->targetList)
			{
				ValuesRowSub s = {row, true};
				Node	   *sub;

				if (te->resjunk)
					continue;
				sub = subst_values_row((Node *) te->expr, &s);
				if (!s.ok || contain_volatile_functions(sub) ||
					agg_query_expr_may_raise(unconstify(Query *, cq), sub))
				{
					ok = false;
					break;
				}
				mrow = lappend(mrow, eval_const_expressions(NULL, sub));
			}
			if (!ok)
				break;
			vlists = lappend(vlists, mrow);
		}
		if (!ok)
			continue;
		if (copy == NULL)
			copy = copyObject(q);
		{
			const int	idx = foreach_current_index(lc);
			RangeTblEntry *nrte = copyObject(unconstify(RangeTblEntry *, vrte));

			nrte->values_lists = vlists;
			lfirst(list_nth_cell(copy->rtable, idx)) = nrte;
		}
	}
	return copy != NULL ? copy : q;
}

static bool
reads_scannable_walker(Node *n, ScanWalk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		w->outer = lappend(w->outer, n);
		register_ctes(w, (Query *) n);
		foreach_node(CommonTableExpr, cte, ((Query *) n)->cteList)
		{
			const CteKey key = {(Query *) n, cte};
			const CteRead *read = cte_read(w->memo, w->outer, &key);

			w->scannable |= read->scannable;
		}
		query_tree_walker((Query *) n, reads_scannable_walker, w, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_CTE_SUBQUERIES);
		w->outer = list_delete_last(w->outer);
		return false;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE)
			cte_reference(w, rte);
		else if (rte->rtekind == RTE_RELATION)
		{
			bool		exists;
			RelRead    *read = hash_search(w->memo->rels, &rte->relid, HASH_ENTER, &exists);

			if (!exists)
				read->scannable = sift_agg_rel_scannable(rte->relid);
			w->scannable |= read->scannable;
		}
		return false;
	}
	if (IsA(n, SubLink) && w->hoist_quals != NIL && list_member_ptr(w->hoist_quals, n))
	{
		const SubLink *sl = (const SubLink *) n;
		const bool	prev_skip = w->skip_copies;
		bool		r;

		if (reads_scannable_walker(sl->testexpr, w))
			return true;
		w->skip_copies = true;
		r = reads_scannable_walker(sl->subselect, w);
		w->skip_copies = prev_skip;
		return r;
	}
	return expression_tree_walker(n, reads_scannable_walker, w);
}

/*
 * a CTE that PostgreSQL keeps as a shared copy, over a table an aggregate scan reads, that locks no row and whose inline plan raises what the copy raises (agg/plan/cte_read.h);
 * inlined with the shared CTEs below it, its readers make at most CTE_MAX_COPIES copies of a body (c1 read twice, by c2 read twice, by c3 read twice, inline; a fourth level does not). PostgreSQL itself refuses to inline the volatile, writing and self-referencing ones.
 * The readers of a CTE below that may raise are proven with this one kept as a copy that computes all of them: one over such a CTE stays a copy
 */
static bool
shared_cte(const CommonTableExpr *cte, const Query *owner, Query *top, ScanMemo *memo, const List *safe_queries, const List *hoisted_ctes, const List *keep_materialized, bool *serial_append_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	const Query *body = castNode(Query, cte->ctequery);
	const CteKey key = {owner, cte};
	const CteRead *read = hash_search(memo->ctes, &key, HASH_FIND, NULL);
	const int	cap = read != NULL && read->copies > 1 ? CTE_MAX_NESTED_COPIES : CTE_MAX_COPIES;
	List	   *eval_safe = NIL;
	bool		force_where_raises = false;
	bool		ok,
				need_serial = false;

	if (list_member_ptr(keep_materialized, cte) ||
		cte->cterecursive || cte->ctematerialized == CTEMaterializeNever || (cte->cterefcount <= 1 && cte->ctematerialized != CTEMaterializeAlways) ||
		body->commandType != CMD_SELECT || body->rowMarks != NIL || read == NULL || !read->scannable ||
		(cte->cterefcount > 1 && cte->cterefcount * read->copies > cap))
		return false;
	if (!sift_cte_prepare_safe_queries(top, owner, body, read->deps, read->raises_below, safe_queries, hoisted_ctes, &eval_safe, &force_where_raises))
		return false;
	ok = sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_TAKE, eval_safe, force_where_raises, &need_serial, mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out) ||
		sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_EVALUATE, eval_safe, force_where_raises, &need_serial, mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out);
	if (ok && serial_append_needed != NULL)
		*serial_append_needed |= need_serial;
	list_free(eval_safe);
	return ok;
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
static bool
scope_key_cte(const CommonTableExpr *cte, const Query *owner, Query *top, ScanMemo *memo)
{
	const Query *body = castNode(Query, cte->ctequery);
	const CteKey key = {owner, cte};
	const CteRead *read = memo != NULL && memo->ctes != NULL ? hash_search(memo->ctes, &key, HASH_FIND, NULL) : NULL;
	ScopeCteWalk rw = {.owner = owner, .name = cte->ctename};

	if (cte->cterecursive || cte->ctematerialized != CTEMaterializeDefault || cte->cterefcount <= 1 || cte->cterefcount > CTE_MAX_COPIES)
		return false;
	if (read != NULL && read->scannable)
		return false;
	if (body->commandType != CMD_SELECT || body->hasModifyingCTE || body->hasSubLinks || body->rowMarks != NIL || body->hasRowSecurity ||
		body->limitCount != NULL || body->limitOffset != NULL || body->hasTargetSRFs || body->hasWindowFuncs ||
		body->hasDistinctOn || body->hasAggs || body->groupClause != NIL ||
		body->groupingSets != NIL || body->havingQual != NULL || body->setOperations != NULL || body->cteList != NIL ||
		body->jointree == NULL || body->rtable == NIL)
		return false;
	if (contain_volatile_functions((Node *) body) || agg_query_expr_may_raise(unconstify(Query *, owner), (Node *) body) || contain_vars_of_level((Node *) body, 1))
		return false;
	foreach_node(RangeTblEntry, rte, body->rtable)
	{
		if (rte->rtekind != RTE_RELATION || rte->relkind != RELKIND_RELATION ||
			(rte->inh && has_subclass(rte->relid)) || rte->tablesample != NULL ||
			rte->securityQuals != NIL || rte->lateral || agg_relid_has_rls(rte->relid))
			return false;
	}
	scope_cte_refs_walker((Node *) top, &rw);
	return !rw.twice;
}

typedef struct CteWalk
{
	Query	   *top;			/* the statement walked */
	ScanMemo   *memo;
	List	   *safe_queries;	/* bodies of CTEs already marked CTEMaterializeNever */
	List	   *hoisted_ctes;	/* CommonTableExpr *s created by sift_cte_hoist */
	List	   *keep_materialized;	/* materialized CTEs relied on as outer-WHERE barriers */
	List	   *fence_rtes;		/* RangeTblEntry *s to fence with OFFSET 0 */
	List	   *deferred_fence_rtes;
	bool		scope_only;		/* inline the scope-key CTEs alone */
	int			found;
	int			scope_keys;		/* of found, the scope-key CTEs: inline, they plan no worse */
	int			hoisted;
	bool		serial_append_needed;
} CteWalk;

/* the shared CTEs of one WITH, each after the CTEs hoisted out of its body (or its inlined dependencies) */
static void
mark_ctes(Query *q, CteWalk *w)
{
	List	   *ctes = NIL;

	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		Query	   *body = castNode(Query, cte->ctequery);
		List	   *barriers = NIL,
				   *fence = NIL,
				   *deferred = NIL;
		const bool	shared = !w->scope_only && shared_cte(cte, q, w->top, w->memo, w->safe_queries, w->hoisted_ctes,
														  w->keep_materialized, &w->serial_append_needed, &barriers,
														  &fence, &deferred);
		const bool	scope_key = !shared && scope_key_cte(cte, q, w->top, w->memo);

		if (shared || scope_key)
		{
			w->found++;
			w->scope_keys += scope_key;
			cte->ctematerialized = CTEMaterializeNever;
			if (shared)
			{
				const CteKey key = {q, cte};
				const CteRead *read = hash_search(w->memo->ctes, &key, HASH_FIND, NULL);

				w->safe_queries = lappend(w->safe_queries, body);
				w->keep_materialized = list_concat_unique_ptr(w->keep_materialized, barriers);
				w->fence_rtes = list_concat_unique_ptr(w->fence_rtes, fence);
				w->deferred_fence_rtes = list_concat_unique_ptr(w->deferred_fence_rtes, deferred);
				ctes = sift_cte_hoist_in_body_and_deps(w->top, q, cte, read != NULL ? read->deps : NIL,
													   ctes, &w->hoisted, &w->hoisted_ctes);
			}
		}
		list_free(barriers);
		list_free(fence);
		list_free(deferred);
		ctes = lappend(ctes, cte);
	}
	q->cteList = ctes;
}

static void
clear_cte_memo(ScanMemo *memo)
{
	if (memo->ctes == NULL)
		return;
	hash_destroy(memo->ctes);
	hash_destroy(memo->names);
	memo->ctes = memo->names = NULL;
}

/* mark the CTEs of every WITH of q that its plan inlines (scope_only: the scope-key ones alone) */
static void
inline_ctes(Query *q, CteWalk *w, bool scope_only)
{
	ScanWalk	scan = {.memo = w->memo, .copies = 1};

	w->top = q;
	w->scope_only = scope_only;
	w->memo->collect_with = true;
	reads_scannable_walker((Node *) q, &scan);
	foreach_ptr(Query, with, w->memo->with_queries)
		mark_ctes(with, w);
	w->memo->with_queries = NIL;
	list_free(w->keep_materialized);
	w->keep_materialized = NIL;
	if (!scope_only)
	{
		foreach_ptr(RangeTblEntry, rte, w->fence_rtes)
			sift_cte_wrap_rte_offset_zero(rte);
		list_free(w->fence_rtes);
		w->fence_rtes = NIL;
	}
	clear_cte_memo(w->memo);
}

static bool is_agg_scan_node(const Plan *p) { return IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p); }
static bool is_agg_family_node(const Plan *p) { return IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p); }
static bool is_par_append_node(const Plan *p) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static bool
plan_has_node(const Plan *p, bool (*pred) (const Plan *))
{
	if (p == NULL)
		return false;
	if (pred(p))
		return true;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (plan_has_node(c, pred))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (plan_has_node(c, pred))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (plan_has_node(c, pred))
				return true;
	if (IsA(p, SubqueryScan) && plan_has_node(((const SubqueryScan *) p)->subplan, pred))
		return true;
	return plan_has_node(p->lefttree, pred) || plan_has_node(p->righttree, pred);
}

static bool
stmt_has_node(const PlannedStmt *stmt, bool (*pred) (const Plan *))
{
	if (plan_has_node(stmt->planTree, pred))
		return true;
	foreach_ptr(Plan, sp, stmt->subplans)
		if (plan_has_node(sp, pred))
			return true;
	return false;
}

static bool has_parallel_append_stmt(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_par_append_node); }
static bool runs_agg_scan(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_agg_scan_node); }
static bool runs_agg_family(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_agg_family_node); }

/* a ranks with or before b as PostgreSQL ranks paths: fewer nodes an enable_ setting disabled, then a cost no higher within CTE_COST_FUZZ */
static bool
no_costlier(const Plan *a, const Plan *b)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(a, &ca),
				db = sift_plan_disabled(b, &cb);

	return da != db ? da < db : ca <= cb * CTE_COST_FUZZ;
}

static PlannedStmt *
plan_query(SIFT_PLANNER_PARAMS)
{
	return prev_planner_hook ? prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
}

/*
 * The plan a priced rewrite has to beat: the statement with its scope-key CTEs inline when that plan runs the aggregate scan (they plan no worse), else the statement
 */
static PlannedStmt *
plan_scope_keys_inline(SIFT_PLANNER_PARAMS, CteWalk *w)
{
	Query	   *keys;
	PlannedStmt *stmt;
	CteWalk		kw = {.memo = w->memo};

	if (w->scope_keys == 0 || agg_query_reads_rls(parse))
		return plan_query(SIFT_PLANNER_ARGS(parse));
	keys = copyObject(parse);
	inline_ctes(keys, &kw, true);
	stmt = plan_query(SIFT_PLANNER_ARGS(keys));
	return runs_agg_scan(stmt) ? stmt : plan_query(SIFT_PLANNER_ARGS(parse));
}

/*
 * Rewrites that plan no worse (scope-key CTEs inline, HAVING to WHERE, inlined laterals, stripped key tables) plan once: the rewritten statement when it runs the aggregate scan, else the original.
 * The statement with its unread laterals dropped and its json_build_object calls on sift.json_build_object planned, or, when it has shared CTEs or the rewrites of flat_rewrite.c, factor.c, lateral_union.c, union_partial.c or
 * of agg/scope/rewrite.c apply, the plan with the CTEs inline and the rewrites made if that one runs the aggregate scan (a scope read, for the rewrites of a scope alone), and costs no more
 * (within CTE_COST_FUZZ) unless it only moved HAVING conditions to WHERE; grouped sub-selects with pushed keys can use
 * the cheaper plan with or without the scan. The losing plan is freed with its context.
 */
static void
run_rewrite_passes(Query *alt, const CteWalk *w, bool *priced_io, bool *rows_io, bool *scoped_io, bool *keyed_io, bool *left_partials_io)
{
	bool		priced = w->found > w->scope_keys,
				rows = w->scope_keys > 0,
				scoped = false,
				keyed = false,
				left_partials = false;
	static const struct
	{
		bool	  (*fn) (Query *q);
		uint8		role;		/* 0: rows, 1: priced, 2: keyed, 3: scoped */
	}			passes[] = {
		{sift_agg_all_sublink_rewrite, 1},
		{sift_agg_having_to_where, 0},
		{sift_agg_inline_laterals, 0},
		{sift_agg_inline_mappings, 1},
		{sift_agg_place_dimension_unnests, 1},
		{sift_agg_flat_decorrelate, 1},
		{sift_agg_exists_lookup_rewrite, 1},
		{sift_agg_invert_parents, 1},
		{sift_agg_left_join_partials, 1},
		{sift_agg_factor_constants, 1},
		{sift_agg_lateral_union, 1},
		{sift_agg_union_partials, 1},
		{sift_agg_window_cut, 1},
		{sift_agg_first_value_distinct, 1},
		{sift_agg_key_push, 2},
		{sift_agg_pk_strip, 0},
		{sift_agg_scope_rewrite, 3},
		{sift_agg_distinct_semi_scope, 1},
	};

	for (int i = 0; i < lengthof(passes); i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (passes[i].role == 3 && !sift_agg_scope)
			continue;
		{
			const bool	hit = passes[i].fn(alt);

			if (passes[i].fn == sift_agg_left_join_partials)
				left_partials |= hit;
			if (passes[i].role == 0)
				rows |= hit;
			else if (passes[i].role == 1)
				priced |= hit;
			else if (passes[i].role == 2)
				keyed = hit;
			else
				scoped = hit && !priced && w->scope_keys == 0;
		}
	}
	*priced_io = priced | scoped | keyed;
	*rows_io = rows;
	*scoped_io = scoped;
	*keyed_io = keyed;
	if (left_partials_io != NULL)
		*left_partials_io = left_partials;
}

static PlannedStmt *
plan_with_fences(SIFT_PLANNER_PARAMS, Query *alt_orig, const List *fences, CteWalk *w,
				 bool *priced_io, bool *rows_io, bool *scoped_io, bool *keyed_io, bool *left_partials_io,
				 void **saved_io, double plain_cost)
{
	PlannedStmt *rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	const int	n = list_length(fences);
	Bitmapset  *hits;

	for (int pass = 0; pass < 2 && fences != NIL && (hits = sift_cte_hit_deferred_fences(rewritten, n)) != NULL; pass++)
	{
		const bool	partial = pass == 0 && bms_num_members(hits) < n;
		Query	   *plan_q = alt_orig;

		if (saved_io != NULL)
		{
			sift_agg_arms_restore(*saved_io, NULL, 0, rewritten->planTree->total_cost, plain_cost);
			*saved_io = sift_agg_arms_save();
		}
		sift_cte_wrap_deferred_fences(fences, hits);
		if (partial)
		{
			sift_cte_tag_deferred_fences(fences, hits);
			plan_q = copyObject(alt_orig);
			sift_cte_restore_deferred_fences(fences);
		}
		bms_free(hits);
		run_rewrite_passes(plan_q, w, priced_io, rows_io, scoped_io, keyed_io, left_partials_io);
		rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(plan_q));
		if (!partial)
			break;
	}
	return rewritten;
}

static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	ScanMemo	memo = {0};
	ScanWalk	scan;
	CteWalk		w = {.memo = &memo};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx;
	Query	   *alt,
			   *alt_orig = NULL;
	List	   *fences = NIL;
	PlannedStmt *plain,
			   *rewritten;
	bool		priced, rows, scoped, keyed, left_partials;

	if (!sift_enable_agg || parse->rowMarks != NIL || parse->hasModifyingCTE || parse->commandType == CMD_UTILITY)
		return plan_query(SIFT_PLANNER_ARGS(parse));
	memo.rels = scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead));
	scan = (ScanWalk) {.memo = &memo, .copies = 1};
	reads_scannable_walker((Node *) parse, &scan);
	if (!scan.scannable)
	{
		clear_cte_memo(&memo);
		hash_destroy(memo.rels);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	const bool	has_cte = memo.ctes != NULL;

	if (parse->commandType == CMD_SELECT)
	{
		sift_agg_drop_unused_laterals(parse);
		sift_agg_plain_grouping_sets(parse);
	}
	if (parse->commandType == CMD_SELECT && sift_json_build_object_calls(parse))
		sift_json_build_object_swap(parse);
	clear_cte_memo(&memo);
	if (agg_query_reads_rls(parse))
	{
		hash_destroy(memo.rels);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	cx = sift_mem_allocset_create(caller, "sift rewritten plan");
	MemoryContextSwitchTo(cx);
	alt = copyObject(parse);
	if (has_cte)
		inline_ctes(alt, &w, false);
	if (w.deferred_fence_rtes != NIL)
	{
		fences = sift_cte_collect_deferred_fences(alt, w.deferred_fence_rtes);
		list_free(w.deferred_fence_rtes);
		w.deferred_fence_rtes = NIL;
		if (fences != NIL)
		{
			alt_orig = alt;
			sift_cte_tag_deferred_fences(fences, NULL);
			alt = copyObject(alt_orig);
			sift_cte_restore_deferred_fences(fences);
		}
	}
	run_rewrite_passes(alt, &w, &priced, &rows, &scoped, &keyed, &left_partials);
	if (!priced && rows && !equal(alt, parse) && !agg_query_reads_rls(parse))
	{
		void	   *saved = fences != NIL ? sift_agg_arms_save() : NULL;

		hash_destroy(memo.rels);
		rewritten = plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, &w,
									 &priced, &rows, &scoped, &keyed, &left_partials,
									 saved != NULL ? &saved : NULL, 0);
		MemoryContextSwitchTo(caller);
		if (runs_agg_scan(rewritten))
			return rewritten;
		if (saved != NULL)
			sift_agg_arms_restore(saved, NULL, 0, rewritten->planTree->total_cost, 0);
		MemoryContextDelete(cx);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	MemoryContextSwitchTo(caller);
	plain = plan_scope_keys_inline(SIFT_PLANNER_ARGS(parse), &w);
	hash_destroy(memo.rels);
	if (!priced || equal(alt, parse) ||
		agg_query_reads_rls(parse) ||
		(scoped && !keyed && w.found == 0 && sift_agg_scope_planned(plain)))
	{
		MemoryContextDelete(cx);
		return plain;
	}
	{
		void	   *saved = sift_agg_arms_save();
		bool		agg_ok;

		MemoryContextSwitchTo(cx);
		rewritten = plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, &w,
									 &priced, &rows, &scoped, &keyed, &left_partials,
									 &saved, plain->planTree->total_cost);
		MemoryContextSwitchTo(caller);
		agg_ok = runs_agg_scan(rewritten) || (left_partials && runs_agg_family(rewritten) && !runs_agg_family(plain));
		if ((!w.serial_append_needed || !has_parallel_append_stmt(rewritten)) &&
			(agg_ok ? (!scoped || sift_agg_scope_planned(rewritten)) && (!priced || sift_agg_force || no_costlier(rewritten->planTree, plain->planTree)) :
			keyed && !sift_agg_force && !no_costlier(plain->planTree, rewritten->planTree)))
			return rewritten;
		{
			const bool	par_ok = !w.serial_append_needed || !has_parallel_append_stmt(rewritten);
			const char *cost_arm = par_ok ? (sift_agg_scope_planned(rewritten) && !sift_agg_scope_planned(plain) ? "scope" :
				 agg_ok && !runs_agg_scan(plain) && (!scoped || sift_agg_scope_planned(rewritten)) ? "single" : NULL) : NULL;
			sift_agg_arms_restore(saved, cost_arm, par_ok ? ((!runs_agg_scan(plain) ? 1U : 0U) | (!sift_agg_scope_planned(plain) ? 2U : 0U)) : 0U, rewritten->planTree->total_cost, plain->planTree->total_cost);
		}
	}
	MemoryContextDelete(cx);
	return plain;
}

/* a planning validates the statistics of each column index once, and reads its directory only when it changed (sift_col_plan_begin) */
static PlannedStmt *
agg_planner(SIFT_PLANNER_PARAMS)
{
	const bool	col_plan = sift_col_plan_begin();
	PlannedStmt *stmt;

	PG_TRY();
	{
		if (col_plan)
			agg_refusals_begin();
		stmt = plan_statement(SIFT_PLANNER_ARGS(parse));
		if (runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	}
	PG_FINALLY();
	{
		sift_col_plan_end(col_plan);
	}
	PG_END_TRY();
	return stmt;
}

void
sift_agg_cte_init(void)
{
	prev_planner_hook = planner_hook;
	planner_hook = agg_planner;
}
