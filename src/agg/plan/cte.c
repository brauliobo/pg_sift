/*
 * agg/plan/cte.c - a CTE that several readers share, or that the statement writes MATERIALIZED, planned inline when that puts the readers in the aggregate scan: PostgreSQL keeps such a
 * CTE as one shared copy (a CTE Scan), which no scan of the index reads. The statement is planned both ways and the inline plan stays when it runs the scan and costs less. An IN
 * sub-select of the inlined body that aggregates and reads nothing of the query around it would run once per copy: it becomes a MATERIALIZED CTE of the same WITH, computed once;
 * one that restates the condition the CTE it reads keeps its rows by drops it (agg/plan/lineage.h).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/planner.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rls.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/hybrid/hybrid.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_join_order.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_rewrite.h"
#include "agg/plan/cte_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/union_collapse.h"
#include "agg/order/order.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

static planner_hook_type prev_planner_hook;

/*
 * the most copies of the body of a shared CTE that inlining the shared CTEs over it makes, as the product of their readers: a chain of them grows by that product a level.
 * Single-level fanout allows up to SIFT_AGG_FUSE_MAX_ARMS (32) sibling readers; nested chains remain capped at CTE_MAX_NESTED_COPIES (8) to prevent exponential expansion.
 */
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
	bool		inlined;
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
} ScanMemo;

typedef struct CteWalk CteWalk;

typedef struct ScanWalk
{
	ScanMemo   *memo;
	CteWalk    *rewrite;
	List	   *outer;
	bool		scannable;
	int			copies;
	bool		raises;
	List	   *deps;
	const List *hoist_quals;
	bool		skip_copies;
} ScanWalk;

static bool reads_scannable_walker(Node *n, ScanWalk *w);
static void mark_cte(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w);

static HTAB *
scan_memo_table(const char *name, Size key, Size entry)
{
	HASHCTL ctl = {.keysize = key, .entrysize = entry, .hcxt = CurrentMemoryContext};

	return hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static CteRead *
cte_read(ScanWalk *parent, Query *owner, CommonTableExpr *cte)
{
	const CteKey key = {owner, cte};
	bool		exists;
	CteRead    *read = hash_search(parent->memo->ctes, &key, HASH_ENTER, &exists);

	if (!exists)
	{
		ScanWalk	w = {.memo = parent->memo, .rewrite = parent->rewrite, .outer = list_copy(parent->outer)};
		List	   *hoist_quals = NIL;

		if (IsA(cte->ctequery, Query))
		{
			const Query *body = (const Query *) cte->ctequery;

			if (body->jointree != NULL &&
				((cte->ctematerialized != CTEMaterializeNever &&
				  (cte->cterefcount > 1 || cte->ctematerialized == CTEMaterializeAlways)) ||
				 body->cteList == NIL))
				foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
					if (IsA(qual, SubLink) && sift_cte_hoistable((const SubLink *) qual, false, owner, cte))
						hoist_quals = lappend(hoist_quals, qual);
		}
		w.hoist_quals = hoist_quals;
		read->scannable = false;
		read->inlined = false;
		read->copies = 1;
		read->raises_below = false;
		read->raises = false;
		read->deps = NIL;
		reads_scannable_walker(cte->ctequery, &w);
		list_free(hoist_quals);
		list_free(w.outer);
		read->scannable = w.scannable;
		read->copies = Max(w.copies, 1);
		read->raises_below = w.raises;
		read->deps = w.deps;
		if (IsA(cte->ctequery, Query))
		{
			List	   *parents = NIL;
			Query	   *chk;

			for (int i = list_length(parent->outer) - 1; i >= 0; i--)
				parents = lappend(parents, list_nth(parent->outer, i));
			chk = sift_cte_resolve_values_rtes(castNode(Query, cte->ctequery), parents);
			read->raises = sift_cte_body_may_raise(chk);
			list_free(parents);
		}
		else
			read->raises = agg_cte_query_may_raise(cte->ctequery);
		if (parent->rewrite != NULL)
			mark_cte(owner, cte, read, parent->rewrite);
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
	if (w->rewrite != NULL)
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
	Assert(read != NULL);
	w->raises |= read->raises_below || read->raises;
	w->deps = list_append_unique_ptr(w->deps, unconstify(CommonTableExpr *, entry->cte));
	w->deps = list_concat_unique_ptr(w->deps, read->deps);
	if (read->scannable && read->inlined)
	{
		w->scannable = true;
		if (!w->skip_copies)
			w->copies = Min(w->copies + read->copies, CTE_MAX_COPIES + 1);
	}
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
		Query	   *q = castNode(Query, n);

		w->outer = lappend(w->outer, q);
		register_ctes(w, q);
		foreach_node(CommonTableExpr, cte, q->cteList)
		{
			const CteRead *read = cte_read(w, q, cte);

			if (w->rewrite == NULL)
				w->scannable |= read->scannable;
		}
		query_tree_walker(q, reads_scannable_walker, w, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_CTE_SUBQUERIES);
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

struct CteWalk
{
	Query	   *top;			/* the statement walked */
	ScanMemo   *memo;
	List	   *safe_queries;	/* bodies of CTEs already marked CTEMaterializeNever */
	List	   *hoist_reads;	/* CteRead entries */
	List	   *keep_materialized;	/* materialized CTEs relied on by reader proofs */
	List	   *fence_rtes;		/* RangeTblEntry *s to fence with OFFSET 0 */
	List	   *deferred_fence_rtes;
	bool		scope_dimensions;
	bool		plain_dimension;
	bool		scope_only;		/* inline the scope-key CTEs alone */
	int			found;
	int			scope_keys;		/* of found, the scope-key CTEs: inline, they plan no worse */
	int			hoisted;
	bool		serial_append_needed, dual_join_order_needed, union_collapsed;
	const SiftJoinOrigins *join_origins;
	List	   *union_raising_rels;
};

/*
 * a CTE that PostgreSQL keeps as a shared copy, over a table an aggregate scan reads, that locks no row and whose inline plan raises what the copy raises (agg/plan/cte_read.h);
 * inlined with the shared CTEs below it, its readers make at most CTE_MAX_COPIES copies of a body (c1 read twice, by c2 read twice, by c3 read twice, inline; a fourth level does not). PostgreSQL itself refuses to inline the volatile, writing and self-referencing ones.
 * The readers of a CTE below that may raise are proven with this one kept as a copy that computes all of them: one over such a CTE stays a copy
 */
static bool
shared_cte(const CommonTableExpr *cte, const Query *owner, const CteRead *read, CteWalk *w,
		   List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	const Query *body = castNode(Query, cte->ctequery);
	const int	cap = read->copies > 1 ? CTE_MAX_NESTED_COPIES : CTE_MAX_COPIES;
	List	   *eval_safe = NIL;
	bool		force_where_raises = false;
	bool		ok,
				need_serial = false;

	if (cte->cterecursive || cte->ctematerialized == CTEMaterializeNever || (cte->cterefcount <= 1 && cte->ctematerialized != CTEMaterializeAlways) ||
		body->commandType != CMD_SELECT || body->rowMarks != NIL || !read->scannable ||
		(cte->cterefcount > 1 && cte->cterefcount * read->copies > cap))
		return false;
	if (sift_agg_scope && sift_cte_dimension_candidate(cte, w->top))
		return false;
	if (!sift_cte_prepare_safe_queries(w->top, owner, body, read->deps, read->raises_below, w->safe_queries, &eval_safe, &force_where_raises))
		return false;
	const bool	union_body = w->union_collapsed || (body->setOperations != NULL && sift_cte_union_all(body->setOperations));
	const SiftCteReaders proof = union_body ? SIFT_CTE_READERS_UNION : SIFT_CTE_READERS_TAKE_OR_EVALUATE;

	ok = sift_cte_readers_raise_alike(w->top, owner, cte, proof, eval_safe, force_where_raises,
									 &need_serial, w->join_origins != NULL ? &w->full_join_order_needed : NULL,
									 mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out);
	if (ok)
		w->serial_append_needed |= need_serial;
	list_free(eval_safe);
	return ok;
}
/* Each body is visited after earlier siblings and its own nested WITH dependencies. */
static void
mark_cte(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w)
{
	Query	   *body = castNode(Query, cte->ctequery);
	List	   *barriers = NIL,
			   *fence = NIL,
			   *deferred = NIL;

	if (list_member_ptr(w->keep_materialized, cte))
		return;

	const bool	shared = !w->scope_only && shared_cte(cte, q, read, w, &barriers, &fence, &deferred);
	const bool	scope_key = !shared && !read->scannable && sift_cte_scope_key(cte, q, w->top, w->safe_queries);

	if (shared || scope_key)
	{
		w->found++;
		w->scope_keys += scope_key;
		cte->ctematerialized = CTEMaterializeNever;
		if (shared)
		{
			w->safe_queries = lappend(w->safe_queries, body);
			w->keep_materialized = list_concat_unique_ptr(w->keep_materialized, barriers);
			w->fence_rtes = list_concat_unique_ptr(w->fence_rtes, fence);
			w->deferred_fence_rtes = list_concat_unique_ptr(w->deferred_fence_rtes, deferred);
			w->hoist_reads = lappend(w->hoist_reads, read);
		}
	}
	read->inlined = sift_cte_inlined(cte);
	list_free(barriers);
	list_free(fence);
	list_free(deferred);
}

static bool
mark_scope_dimensions(Query *q, CteWalk *w, bool mark)
{
	bool		found = false;

	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		const CteKey key = {q, cte};
		const CteRead *read = hash_search(w->memo->ctes, &key, HASH_FIND, NULL);

		if (read == NULL || list_member_ptr(w->keep_materialized, cte))
			continue;
		const CteDimension kind = sift_cte_quiet_dimension(cte, w->top, q, w->safe_queries);

		if (kind == CTE_DIMENSION_NONE)
			continue;
		if (!mark)
			return true;
		w->plain_dimension |= kind == CTE_DIMENSION_PLAIN;
		cte->ctematerialized = CTEMaterializeNever;
		w->found++;
		found = true;
	}
	return found;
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
inline_ctes(Query *q, CteWalk *w, bool scope_only, bool mark_dimensions)
{
	ScanWalk	scan = {.memo = w->memo, .rewrite = w};

	w->top = q;
	w->scope_only = scope_only;
	/* Collapsing an arm can copy a nested filter CTE. */
	if (w->union_collapsed && w->keep_materialized != NIL)
	{
		list_free(w->keep_materialized);
		w->keep_materialized = sift_cte_prepare_filters(q, false);
	}
	reads_scannable_walker((Node *) q, &scan);
	/* Shared reader decisions determine which scans and copies the dimension will reach. */
	if (!scope_only && sift_agg_scope)
		foreach_ptr(Query, with, w->memo->with_queries)
			if (mark_scope_dimensions(with, w, mark_dimensions))
			{
				w->scope_dimensions = true;
				if (!mark_dimensions)
					break;
			}
	list_free(w->memo->with_queries);
	w->memo->with_queries = NIL;
	list_free(w->keep_materialized);
	w->keep_materialized = NIL;
	if (!scope_only)
	{
		/* Prove readers with each filter still in the body whose evaluation it controls. */
		foreach_ptr(CteRead, read, w->hoist_reads)
			sift_cte_hoist_in_body_and_deps(q, unconstify(Query *, read->key.owner), read->key.cte, read->deps, &w->hoisted);
		list_free(w->hoist_reads);
		w->hoist_reads = NIL;
		foreach_ptr(RangeTblEntry, rte, w->fence_rtes)
			sift_cte_wrap_rte_offset_zero(rte);
		list_free(w->fence_rtes);
		w->fence_rtes = NIL;
	}
	clear_cte_memo(w->memo);
}

static bool is_agg_scan_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p); }
static bool is_agg_family_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p); }
static bool is_par_append_node(const Plan *p, const void *arg) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static bool
plan_has_node(const Plan *p, bool (*pred) (const Plan *, const void *), const void *arg)
{
	if (p == NULL)
		return false;
	if (pred(p, arg))
		return true;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (plan_has_node(c, pred, arg))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (plan_has_node(c, pred, arg))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (plan_has_node(c, pred, arg))
				return true;
	if (IsA(p, SubqueryScan) && plan_has_node(((const SubqueryScan *) p)->subplan, pred, arg))
		return true;
	return plan_has_node(p->lefttree, pred, arg) || plan_has_node(p->righttree, pred, arg);
}

static bool
stmt_has_node(const PlannedStmt *stmt, bool (*pred) (const Plan *, const void *), const void *arg)
{
	if (plan_has_node(stmt->planTree, pred, arg))
		return true;
	foreach_ptr(Plan, sp, stmt->subplans)
		if (plan_has_node(sp, pred, arg))
			return true;
	return false;
}

static bool has_parallel_append_stmt(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_par_append_node, NULL); }
static bool runs_agg_scan(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_agg_scan_node, NULL); }
static bool runs_agg_family(const PlannedStmt *stmt) { return stmt_has_node(stmt, is_agg_family_node, NULL); }

typedef struct UnionScanCheck
{
	const List *rtable;
	const List *relations;
	bool		baseline;
} UnionScanCheck;

/* A parameterized fact scan may discard an unmatched row before running its raising WHERE. */
static bool
qual_raises_last(const List *quals)
{
	bool		raises = false;

	foreach_ptr(Node, qual, quals)
	{
		if (agg_node_may_raise(qual))
			raises = true;
		else if (raises)
			return false;
	}
	return true;
}

static bool
unsafe_union_scan(const Plan *plan, const void *arg)
{
	const UnionScanCheck *check = arg;
	const Scan *scan = (const Scan *) plan;

	switch (nodeTag(plan))
	{
		case T_SeqScan:
		case T_SampleScan:
		case T_IndexScan:
		case T_IndexOnlyScan:
		case T_BitmapHeapScan:
		case T_TidScan:
		case T_TidRangeScan:
		case T_ForeignScan:
		case T_CustomScan:
			return scan->scanrelid > 0 &&
				list_member_oid(check->relations, rt_fetch(scan->scanrelid, check->rtable)->relid) &&
				(!check->baseline || !bms_is_empty(plan->extParam) || !qual_raises_last(plan->qual));
		default:
			return false;
	}
}

static bool
union_scans_safe(const PlannedStmt *stmt, const List *relations, bool baseline)
{
	const UnionScanCheck check = {stmt->rtable, relations, baseline};

	return relations == NIL || !stmt_has_node(stmt, unsafe_union_scan, &check);
}

/* a ranks with or before b as PostgreSQL ranks paths: fewer nodes an enable_ setting disabled, then a cost no higher within the given fuzz */
static bool
no_costlier(const Plan *a, const Plan *b, double fuzz)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(a, &ca),
				db = sift_plan_disabled(b, &cb);

	return da != db ? da < db : ca <= cb * fuzz;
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

	if (w->scope_keys == 0)
		return plan_query(SIFT_PLANNER_ARGS(parse));
	keys = copyObject(parse);
	inline_ctes(keys, &kw, true, false);
	stmt = plan_query(SIFT_PLANNER_ARGS(keys));
	return runs_agg_scan(stmt) ? stmt : plan_query(SIFT_PLANNER_ARGS(parse));
}

static PlannedStmt *
plan_with_fences(SIFT_PLANNER_PARAMS, Query *alt_orig, const List *fences, CteWalk *w,
				 CteRewrites *rewrites, void **saved_io, double plain_cost)
{
	const int	n = list_length(fences);
	Bitmapset  *hits;
	PlannedStmt *rewritten;

	if (w->full_join_order_needed)
		sift_cte_tag_join_inputs(parse, w->join_origins);
	rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));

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
		*rewrites = sift_cte_rewrite(plan_q, w->found, w->scope_keys, w->union_collapsed);
		if (w->full_join_order_needed)
			sift_cte_tag_join_inputs(plan_q, w->join_origins);
		rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(plan_q));
		if (!partial)
			break;
	}
	return rewritten;
}

static Query *
prepare_fences(Query *alt, CteWalk *w, List **fences)
{
	*fences = sift_cte_collect_deferred_fences(alt, w->deferred_fence_rtes);
	list_free(w->deferred_fence_rtes);
	w->deferred_fence_rtes = NIL;
	if (*fences == NIL)
		return alt;
	sift_cte_tag_deferred_fences(*fences, NULL);
	{
		Query	   *copy = copyObject(alt);

		sift_cte_restore_deferred_fences(*fences);
		return copy;
	}
}

static PlannedStmt *
plan_postgres(SIFT_PLANNER_PARAMS)
{
	PlannedStmt *stmt;

	sift_enable_agg = false;
	PG_TRY();
	{
		stmt = plan_query(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		sift_enable_agg = true;
	}
	PG_END_TRY();
	return stmt;
}

static bool
alternative_order_ok(const CteWalk *w, const PlannedStmt *plain, const PlannedStmt *rewritten)
{
	return (!w->serial_append_needed || !has_parallel_append_stmt(rewritten)) &&
		(!w->full_join_order_needed || (w->hoisted == 0 && sift_cte_same_join_order(plain, rewritten, w->join_origins)));
}

static PlannedStmt *
plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *alt_orig, CteWalk *w, MemoryContext caller, MemoryContext cx,
					 PlannedStmt **baseline, Query *postgres)
{
	List	   *fences;
	Query	   *alt = prepare_fences(alt_orig, w, &fences);
	PlannedStmt *plain, *rewritten;
	CteRewrites rewrites = sift_cte_rewrite(alt, w->found, w->scope_keys, w->union_collapsed);

	if (postgres == NULL && !rewrites.priced && rewrites.rows && !equal(alt, parse))
	{
		void	   *saved = fences != NIL ? sift_agg_arms_save() : NULL;

		rewritten = plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, w,
									 &rewrites,
									 saved != NULL ? &saved : NULL, 0);
		MemoryContextSwitchTo(caller);
		if (runs_agg_scan(rewritten))
		{
			if (baseline != NULL)
				*baseline = plan_scope_keys_inline(SIFT_PLANNER_ARGS(parse), w);
			return rewritten;
		}
		if (saved != NULL)
			sift_agg_arms_restore(saved, NULL, 0, rewritten->planTree->total_cost, 0);
		MemoryContextDelete(cx);
		plain = plan_query(SIFT_PLANNER_ARGS(parse));
		if (baseline != NULL)
			*baseline = plain;
		return plain;
	}
	MemoryContextSwitchTo(caller);
	if (postgres != NULL)
	{
		postgres = copyObject(postgres);
		sift_cte_tag_join_inputs(postgres, w->join_origins);
	}
	plain = postgres == NULL ? plan_scope_keys_inline(SIFT_PLANNER_ARGS(parse), w) : plan_postgres(SIFT_PLANNER_ARGS(postgres));
	if (baseline != NULL)
		*baseline = plain;
	if (!rewrites.priced || equal(alt, parse) || !union_scans_safe(plain, w->union_raising_rels, true) ||
		(rewrites.scoped && !rewrites.keyed && w->found == 0 && sift_agg_scope_planned(plain)))
	{
		MemoryContextDelete(cx);
		return plain;
	}
	{
		void	   *saved = sift_agg_arms_save();
		bool		agg_ok, order_ok;

		MemoryContextSwitchTo(cx);
		rewritten = plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, w,
									 &rewrites,
									 &saved, plain->planTree->total_cost);
		MemoryContextSwitchTo(caller);
		agg_ok = (runs_agg_scan(rewritten) && union_scans_safe(rewritten, w->union_raising_rels, false)) ||
			(!w->union_collapsed && rewrites.left_partials && runs_agg_family(rewritten) && !runs_agg_family(plain));
		order_ok = alternative_order_ok(w, plain, rewritten);
		if (order_ok &&
			(agg_ok ? (!rewrites.scoped || sift_agg_scope_planned(rewritten)) &&
			 ((!w->union_collapsed && (!rewrites.priced || sift_agg_force)) ||
			  no_costlier(rewritten->planTree, plain->planTree, w->union_collapsed ? 1.0 : CTE_COST_FUZZ)) :
			 !w->union_collapsed && rewrites.keyed && !sift_agg_force &&
			 !no_costlier(plain->planTree, rewritten->planTree, CTE_COST_FUZZ)))
			return rewritten;
		{
			const char *cost_arm = order_ok ? (sift_agg_scope_planned(rewritten) && !sift_agg_scope_planned(plain) ? "scope" :
				 agg_ok && !runs_agg_scan(plain) && (!rewrites.scoped || sift_agg_scope_planned(rewritten)) ? "single" : NULL) : NULL;
			sift_agg_arms_restore(saved, cost_arm, order_ok ? ((!runs_agg_scan(plain) ? 1U : 0U) | (!sift_agg_scope_planned(plain) ? 2U : 0U)) : 0U, rewritten->planTree->total_cost, plain->planTree->total_cost);
		}
	}
	MemoryContextDelete(cx);
	return plain;
}

static PlannedStmt *
plan_dimension_alternative(SIFT_PLANNER_PARAMS, CteWalk *w, MemoryContext cx, PlannedStmt *best, const PlannedStmt *plain)
{
	MemoryContext caller = MemoryContextSwitchTo(cx);
	List	   *fences;
	Query	   *alt = prepare_fences(parse, w, &fences);
	PlannedStmt *rewritten;
	void	   *saved = sift_agg_arms_save();
	CteRewrites rewrites = sift_cte_rewrite(alt, w->found, w->scope_keys, w->union_collapsed);

	rewritten = plan_with_fences(SIFT_PLANNER_ARGS(alt), parse, fences, w, &rewrites,
								 &saved, plain->planTree->total_cost);
	MemoryContextSwitchTo(caller);
	const bool	new_scope = sift_agg_scope_planned(rewritten) && !sift_agg_scope_planned(best);
	const bool	cheaper_union = w->scope_dimensions && !w->plain_dimension && !sift_agg_force &&
		!no_costlier(best->planTree, rewritten->planTree, CTE_COST_FUZZ);

	if (alternative_order_ok(w, plain, rewritten) &&
		union_scans_safe(plain, w->union_raising_rels, true) && union_scans_safe(rewritten, w->union_raising_rels, false) &&
		(new_scope || ((w->union_collapsed || cheaper_union) && runs_agg_scan(rewritten))) &&
		no_costlier(rewritten->planTree, plain->planTree, w->union_collapsed ? 1.0 : CTE_COST_FUZZ) &&
		no_costlier(rewritten->planTree, best->planTree, new_scope ? 1.05 : CTE_COST_FUZZ))
		return rewritten;
	sift_agg_arms_restore(saved, NULL, 0, rewritten->planTree->total_cost, best->planTree->total_cost);
	MemoryContextDelete(cx);
	return best;
}

static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	ScanMemo	memo = {0};
	ScanWalk	scan;
	CteWalk		w = {.memo = &memo}, dw = {.memo = &memo};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx, dcx = NULL;
	Query	   *alt, *dimensions = NULL, *postgres = NULL;
	PlannedStmt *best, *plain = NULL;

	if (!sift_enable_agg || parse->rowMarks != NIL || parse->hasModifyingCTE || parse->commandType == CMD_UTILITY)
		return plan_query(SIFT_PLANNER_ARGS(parse));
	memo.rels = scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead));
	scan = (ScanWalk) {.memo = &memo};
	reads_scannable_walker((Node *) parse, &scan);
	if (!scan.scannable)
	{
		clear_cte_memo(&memo);
		hash_destroy(memo.rels);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	const bool	has_cte = memo.ctes != NULL;

	if (has_cte && parse->commandType == CMD_SELECT)
	{
		w.join_origins = dw.join_origins = sift_cte_mark_join_origins(parse);
		if (w.join_origins != NULL)
		{
			postgres = parse;
			parse = copyObject(parse);
		}
	}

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
	{
		w.keep_materialized = sift_cte_prepare_filters(alt, true);
		w.union_collapsed = sift_agg_union_cte_collapse(alt, &w.union_raising_rels);
		inline_ctes(alt, &w, false, false);
	}
	if (w.scope_dimensions)
	{
		dcx = sift_mem_allocset_create(caller, "sift inlined dimensions plan");
		MemoryContextSwitchTo(dcx);
		dimensions = copyObject(parse);
		dw.keep_materialized = sift_cte_prepare_filters(dimensions, true);
		dw.union_collapsed = sift_agg_union_cte_collapse(dimensions, &dw.union_raising_rels);
		inline_ctes(dimensions, &dw, false, true);
		MemoryContextSwitchTo(cx);
	}
	if (w.full_join_order_needed || dw.full_join_order_needed)
		w.full_join_order_needed = dw.full_join_order_needed = true;
	else
		postgres = NULL;
	best = plan_cte_alternative(SIFT_PLANNER_ARGS(parse), alt, &w, caller, cx, dimensions != NULL ? &plain : NULL, postgres);
	hash_destroy(memo.rels);
	if (dimensions != NULL)
	{
		PlannedStmt *chosen = plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), &dw, dcx, best, plain);

		if (chosen != best && best != plain)
			MemoryContextDelete(cx);
		best = chosen;
	}
	if (w.join_origins != NULL)
		sift_cte_restore_join_origins(best, w.join_origins);
	return best;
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
