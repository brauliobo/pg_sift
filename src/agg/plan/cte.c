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
#include "agg/plan/cte_read.h"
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
		ScanWalk w = {.memo = memo, .outer = list_copy(outer), .copies = 0};

		read->scannable = false;
		read->copies = 1;
		read->raises_below = false;
		read->raises = false;
		read->deps = NIL;
		reads_scannable_walker(key->cte->ctequery, &w);
		list_free(w.outer);
		read->scannable = w.scannable;
		read->copies = Max(w.copies, 1);
		read->raises_below = w.raises;
<<<<<<< HEAD
		read->raises = agg_cte_query_may_raise(key->cte->ctequery);
		read->deps = w.deps;
||||||| parent of 9eff71296f (agg, col: two, fuse, cte, lookup: support optional 1-row lateral, scoped keys, lookup sharing, and calendar CTE inlining)
		read->raises = agg_cte_query_may_raise(key->cte->ctequery);
=======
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
>>>>>>> 9eff71296f (agg, col: two, fuse, cte, lookup: support optional 1-row lateral, scoped keys, lookup sharing, and calendar CTE inlining)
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
	if (read->scannable)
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
	return expression_tree_walker(n, reads_scannable_walker, w);
}

/*
 * a CTE that PostgreSQL keeps as a shared copy, over a table an aggregate scan reads, that locks no row and whose inline plan raises what the copy raises (agg/plan/cte_read.h);
 * inlined with the shared CTEs below it, its readers make at most CTE_MAX_COPIES copies of a body (c1 read twice, by c2 read twice, by c3 read twice, inline; a fourth level does not). PostgreSQL itself refuses to inline the volatile, writing and self-referencing ones.
 * The readers of a CTE below that may raise are proven with this one kept as a copy that computes all of them: one over such a CTE stays a copy
 */
static bool
has_unsafe_raises_below(const CteRead *read, const List *safe_queries)
{
	if (!read->raises_below)
		return false;
	foreach_ptr(CommonTableExpr, dep, read->deps)
		if (!list_member_ptr(safe_queries, dep->ctequery) &&
			agg_cte_query_may_raise_except(dep->ctequery, safe_queries))
			return true;
	return false;
}

static bool
shared_cte(const CommonTableExpr *cte, const Query *owner, Query *top, ScanMemo *memo, const List *safe_queries)
{
	const Query *body = castNode(Query, cte->ctequery);
	const CteKey key = {owner, cte};
	const CteRead *read = hash_search(memo->ctes, &key, HASH_FIND, NULL);
	const int	cap = read != NULL && read->copies > 1 ? CTE_MAX_NESTED_COPIES : CTE_MAX_COPIES;

	return !cte->cterecursive && cte->ctematerialized != CTEMaterializeNever && (cte->cterefcount > 1 || cte->ctematerialized == CTEMaterializeAlways) &&
		body->commandType == CMD_SELECT && body->rowMarks == NIL && read != NULL && read->scannable && !has_unsafe_raises_below(read, safe_queries) &&
		(cte->cterefcount <= 1 || cte->cterefcount * read->copies <= cap) &&
		(sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_TAKE, safe_queries) || sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_EVALUATE, safe_queries));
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

/* does a node of the sub-select read a level above it (depth is how far the walk went below the sub-select) */
static bool
outer_ref_walker(Node *n, int *depth)
{
	bool		r;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) && ((Var *) n)->varlevelsup > *depth)
		return true;
	if (IsA(n, PlaceHolderVar) && ((PlaceHolderVar *) n)->phlevelsup > *depth)
		return true;
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup > *depth)
		return true;
	if (IsA(n, GroupingFunc) && ((GroupingFunc *) n)->agglevelsup > *depth)
		return true;
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_CTE && ((RangeTblEntry *) n)->ctelevelsup == *depth + 1;
	if (!IsA(n, Query))
		return expression_tree_walker(n, outer_ref_walker, depth);
	(*depth)++;
	r = query_tree_walker((Query *) n, outer_ref_walker, depth, QTW_EXAMINE_RTES_BEFORE);
	(*depth)--;
	return r;
}

/*
 * an IN sub-select worth computing once: it aggregates, or reads a CTE alone once the scope it restated is dropped (a key list each copy would plan again), and reads nothing of
 * the body it is in (CTEs of the WITH around the body are read where they are)
 */
static bool
hoistable(const SubLink *sl, bool restated)
{
	Query	   *sub = castNode(Query, sl->subselect);
	int			depth = -1;

	return sl->subLinkType == ANY_SUBLINK && (restated || sub->hasAggs || sub->groupClause != NIL) && sub->cteList == NIL && !outer_ref_walker((Node *) sub, &depth);
}

/* the CTE of the WITH that computes the sub-select, and the sub-select that reads it in its place (the body the sub-link is in is one level below the WITH) */
static CommonTableExpr *
hoist(SubLink *sl, int n)
{
	CommonTableExpr *cte = makeNode(CommonTableExpr);
	Query	   *sub = castNode(Query, sl->subselect);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *tlist = NIL;

	IncrementVarSublevelsUp((Node *) sub, -1, 1);
	cte->ctename = psprintf("sift_hoisted_%d", n);
	cte->ctematerialized = CTEMaterializeAlways;
	cte->ctequery = (Node *) sub;
	cte->cterefcount = 1;
	rte->rtekind = RTE_CTE;
	rte->ctename = cte->ctename;
	rte->ctelevelsup = 2;
	rte->inFromCl = true;
	rte->eref = makeAlias(cte->ctename, NIL);
	foreach_node(TargetEntry, tle, sub->targetList)
	{
		Oid			type = exprType((Node *) tle->expr);
		int32		typmod = exprTypmod((Node *) tle->expr);
		Oid			coll = exprCollation((Node *) tle->expr);
		char	   *name = tle->resname ? tle->resname : psprintf("c%d", tle->resno);

		if (tle->resjunk)
			continue;
		cte->ctecolnames = lappend(cte->ctecolnames, makeString(name));
		cte->ctecoltypes = lappend_oid(cte->ctecoltypes, type);
		cte->ctecoltypmods = lappend_int(cte->ctecoltypmods, typmod);
		cte->ctecolcollations = lappend_oid(cte->ctecolcollations, coll);
		sift_agg_tlist_add(&tlist, (Expr *) makeVar(1, list_length(tlist) + 1, type, typmod, coll, 0), name, false);
	}
	rte->eref->colnames = cte->ctecolnames;
	rte->coltypes = cte->ctecoltypes;
	rte->coltypmods = cte->ctecoltypmods;
	rte->colcollations = cte->ctecolcollations;
	sl->subselect = (Node *) sift_agg_single_rel_query(rte, NIL, NULL, tlist);
	return cte;
}

typedef struct CteWalk
{
	Query	   *top;			/* the statement walked */
	ScanMemo   *memo;
	List	   *safe_queries;	/* bodies of CTEs already marked CTEMaterializeNever */
	bool		scope_only;		/* inline the scope-key CTEs alone */
	int			found;
	int			scope_keys;		/* of found, the scope-key CTEs: inline, they plan no worse */
	int			hoisted;
} CteWalk;

/* the shared CTEs of one WITH, each after the CTEs hoisted out of its body */
static void
mark_ctes(Query *q, CteWalk *w)
{
	List	   *ctes = NIL;

	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		Query	   *body = castNode(Query, cte->ctequery);

		const bool	shared = shared_cte(cte, q, w->top, w->memo, w->safe_queries);
		const bool	scope_key = !shared && scope_key_cte(cte, q, w->top, w->memo);

		if ((shared && !w->scope_only) || scope_key)
		{
			w->found++;
			w->scope_keys += scope_key;
			cte->ctematerialized = CTEMaterializeNever;
			if (shared)
			{
				w->safe_queries = lappend(w->safe_queries, body);
				foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
					if (IsA(qual, SubLink) && hoistable((SubLink *) qual, body->cteList == NIL && sift_agg_cte_drop_restated((SubLink *) qual, ctes)))
						ctes = lappend(ctes, hoist((SubLink *) qual, ++w->hoisted));
			}
		}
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
	clear_cte_memo(w->memo);
}

static bool
agg_scan_in(const Plan *p)
{
	if (p == NULL)
		return false;
	if (IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p))
		return true;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, SubqueryScan) && agg_scan_in(((const SubqueryScan *) p)->subplan))
		return true;
	return agg_scan_in(p->lefttree) || agg_scan_in(p->righttree);
}

/* does the statement run an aggregate scan, in its plan or in a subplan (a CTE, an InitPlan) */
static bool
runs_agg_scan(const PlannedStmt *stmt)
{
	if (agg_scan_in(stmt->planTree))
		return true;
	foreach_ptr(Plan, sp, stmt->subplans)
		if (agg_scan_in(sp))
			return true;
	return false;
}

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
static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	ScanMemo memo = {0};
	ScanWalk scan;
	CteWalk w = {.memo = &memo};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx;
	Query	   *alt;
	PlannedStmt *plain,
			   *rewritten;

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
	cx = sift_mem_allocset_create(caller, "sift rewritten plan");
	MemoryContextSwitchTo(cx);
	alt = copyObject(parse);
	if (has_cte)
		inline_ctes(alt, &w, false);

	bool		priced = w.found > w.scope_keys,
				rows = w.scope_keys > 0,
				scoped = false,
				keyed = false;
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
		const bool	hit = passes[i].fn(alt);

		if (passes[i].role == 0)
			rows |= hit;
		else if (passes[i].role == 1)
			priced |= hit;
		else if (passes[i].role == 2)
			keyed = hit;
		else
			scoped = hit && !priced && w.scope_keys == 0;
	}
	priced |= scoped | keyed;
	if (!priced && rows && !equal(alt, parse) && !agg_query_reads_rls(parse))
	{
		hash_destroy(memo.rels);
		rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(alt));
		MemoryContextSwitchTo(caller);
		if (runs_agg_scan(rewritten))
			return rewritten;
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

		MemoryContextSwitchTo(cx);
		rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(alt));
		MemoryContextSwitchTo(caller);
		if (runs_agg_scan(rewritten) ? (!scoped || sift_agg_scope_planned(rewritten)) && (!priced || sift_agg_force || no_costlier(rewritten->planTree, plain->planTree)) :
			keyed && !sift_agg_force && !no_costlier(plain->planTree, rewritten->planTree))
			return rewritten;
		sift_agg_arms_restore(saved, runs_agg_scan(rewritten) && !runs_agg_scan(plain) && (!scoped || sift_agg_scope_planned(rewritten)),
							  rewritten->planTree->total_cost, plain->planTree->total_cost);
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
