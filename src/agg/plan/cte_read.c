/*
 * agg/plan/cte_read.c - the readers of a shared CTE evaluate the columns of its body that may raise on every row (agg/plan/cte_read.h).
 *
 * The columns a query level keeps are those its parent reads (all of them at the top, and of a UNION ALL arm those of the union): PostgreSQL replaces an output no level above reads
 * with a NULL, and an aggregate there is not computed at all. A CTE PostgreSQL inlines is a level of the query that reads it, a kept one a level of its own. A reader evaluates a column
 * on every row when it has no WHERE, no LIMIT and no other relation (it takes every row of the CTE), it groups only when it runs whole (PostgreSQL pushes a condition of the query
 * around a sub-select on its group keys into it), and the column is a key of its GROUP BY or the argument of an aggregate without FILTER that it keeps: an aggregate evaluates its
 * arguments on each row it folds, wherever its result is used. A column that is an aggregate of the body over inputs that raise nothing raises while the body folds its rows: a reader
 * whose conditions each read such a column (PostgreSQL pushes them into the body's HAVING) evaluates it when it reads it at all. A reader of any other shape takes a column on every row when the queries around the body keep every row they read and the reader computes the column, as an
 * output or an aggregate argument without FILTER, in a part of its statement the planner keeps.
 */
#include "postgres.h"

#include "common/hashfn.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"

#include "agg/agg.h"
#include "agg/jsonb_check.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/limits.h"
#include "core/sift.h"

typedef struct FoldedEntry { const Query *q; Query *folded; } FoldedEntry;
typedef struct VisitedKey { const Query *q; uint64 stack_hash; uint32 flags; uint32 used_hash; } VisitedKey;
typedef struct VisitedNode { List *stack; Bitmapset *used; bool done, uncovered, raises, reads, bar, qbar, uncond_reaches; List *mat_deps; struct VisitedNode *next; } VisitedNode;
typedef struct VisitedBucket { VisitedKey key; VisitedNode *head; } VisitedBucket;

typedef struct ReadWalk
{
	const Query *owner;
	const Query *body;
	const char *name;
	const Bitmapset *raising;
	const Bitmapset *folded;	/* the raising columns that are aggregates of the body over inputs that raise nothing */
	const List *safe_queries;	/* CTE bodies already proven safe to inline (ignored for other_raises) */
	const List *parents_top_first;
	SiftCteReaders how;
	List	   *stack;			/* the query levels from the one walked up to the top */
	List	   *seen;			/* the references of the CTE counted: an inlined CTE read twice walks its body twice */
	List	   *uncond_ctes;	/* materialized CTEs reached on an RT_UNCOND path */
	List	   *uncond_reach_ctes;	/* materialized CTEs reaching body on an unconditional-W path */
	List	   *mat_edge_ctes;	/* materialized CTEs with local_mat_deps */
	List	   *mat_edge_deps;	/* parallel list of List * (CommonTableExpr *) */
	List	   *need_uncond_groups; /* list of List * (CommonTableExpr *) for post-scan raises */
	List	   *mat_barriers;	/* non-inlined materialized CTEs relied on via outer-WHERE barrier */
	List	   *fence_rtes;		/* RangeTblEntry *s to wrap in OFFSET 0 on inlined raising-LATERAL arms */
	List	   *deferred_fence_rtes; /* RangeTblEntry *s to wrap if JSONB SRF survives SiftAgg */
	HTAB	   *folded_cache;	/* Query * -> sift_cte_folded_query(q) (or NULL if folding raised) */
	HTAB	   *visited;		/* memoized (q, stack, all, whole, uncond, used) states */
	uint64		steps;
	uint64		max_steps;
	Bitmapset  *covered;		/* raising columns covered by at least one unconditional reader */
	int			readers;
	bool		all_covered;	/* every reader individually covered all raising columns */
	bool		all_uncond;		/* every reader runs unconditionally */
	bool		other_raises;	/* a reader not covering all raising columns has a raising expression of its own */
	bool		union_sibling_raises;	/* a non-reading UNION ALL sibling branch raises */
	bool		where_raises;	/* body->jointree->quals may raise */
	bool		only_hoist_where;	/* raising == NULL and body only raises in hoistable WHERE ANY_SUBLINKs */
	bool		quiet_body;		/* raising == NULL && !where_raises && !rest_raises */
	bool		where_covered;	/* at least one unconditional reader scans all rows of body before any filter */
	bool		rest_raises;	/* body raises in FROM/HAVING/ORDER BY (e.g. lateral SRF) */
	bool		rest_whole;		/* every reader reads body whole without WHERE/LIMIT/JOIN */
	bool		rest_uncond;	/* at least one reader runs body unconditionally */
	bool		aborted;		/* step cap exceeded: fail closed (keep CTE materialized) */
} ReadWalk;

/*
 * the subset of rw->raising that the reader at rti (folded_query) evaluates on every row of the CTE; whole: no query around it pushes a condition into it. With conditions on its folded
 * columns alone (sift_cte_conds_on_folded), every raising column is folded and read: the body folds all its rows into the aggregate, which raises there. A parameter or sub-select of its outputs or
 * HAVING the planner may replace by a value, and fold the aggregate of a raising column away or make a HAVING clause a condition
 */
static Bitmapset *
reader_covers_cols(const Query *q, Index rti, bool all, const Bitmapset *used, bool whole, const ReadWalk *rw)
{
	const List *from = q->jointree->fromlist;
	List	   *conds = sift_cte_reader_conds(q);
	bool		sall;
	const Bitmapset *read = sift_cte_cols_read((Query *) q, rti, all, used, &sall);
	Bitmapset  *cols = NULL;
	int			col = -1;

	if (!(q->hasAggs || q->groupClause != NIL) || (!whole && q->groupClause != NIL) || q->groupingSets != NIL || q->setOperations != NULL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->rowMarks != NIL || sift_cte_planner_replaces((Node *) q->targetList, NULL) || sift_cte_planner_replaces(q->havingQual, NULL) || list_length(from) != 1 || !IsA(linitial(from), RangeTblRef) || linitial_node(RangeTblRef, from)->rtindex != (int) rti ||
		(conds != NIL && !(bms_is_subset(rw->raising, rw->folded) && sift_cte_conds_on_folded(conds, rti, rw->folded))))
		return NULL;
	while ((col = bms_next_member(rw->raising, col)) >= 0)
		if (conds != NIL ? sall || bms_is_member(col, read) : sift_cte_col_evaluated(q, rti, col, all, used))
			cols = bms_add_member(cols, col);
	return cols;
}

/* the subset of raising columns that the reader at rti computes, for every row it reads, in an output or an aggregate argument the planner keeps */
static Bitmapset *
reader_takes_cols(const Query *q, Index rti, bool all, const Bitmapset *used, const Bitmapset *raising)
{
	Bitmapset  *cols = NULL;
	Bitmapset  *res;

	foreach_node(TargetEntry, te, q->targetList)
	{
		const Aggref *a = IsA(te->expr, Aggref) ? (const Aggref *) te->expr : NULL;
		List	   *args = a != NULL && a->aggfilter == NULL && a->agglevelsup == 0 ? a->args : list_make1(te);

		if (sift_cte_kept(te, all, used))
			foreach_node(TargetEntry, arg, args)
				if (IsA(arg->expr, Var) && ((Var *) arg->expr)->varno == (int) rti && ((Var *) arg->expr)->varlevelsup == 0)
					cols = bms_add_member(cols, ((Var *) arg->expr)->varattno);
	}
	res = bms_intersect(cols, raising);
	bms_free(cols);
	return res;
}

typedef struct StripAggCx { Query *q; bool rest_only; bool rest_covered; bool raises; } StripAggCx;

/* Replace level-0 Aggrefs with NULL constants of their type after checking the Aggref itself and its sort/distinct/args/filter for raising expressions. */
static Node *
strip_aggs_mutator(Node *n, StripAggCx *cx)
{
	if (n == NULL || cx->raises)
		return NULL;
	if (IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup == 0)
	{
		const Aggref *a = (const Aggref *) n;

		if (!((cx->rest_only || cx->rest_covered) && sift_cte_float_agg_ok(a, cx->q)) &&
			((!cx->rest_only && agg_aggref_raises(a)) ||
			 agg_query_expr_may_raise(cx->q, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter))))
			cx->raises = true;
		return (Node *) makeNullConst(a->aggtype, -1, InvalidOid);
	}
	return expression_tree_mutator(n, strip_aggs_mutator, cx);
}

/* True if query level q has a raising expression of its own (other than plain Aggrefs over quiet inputs and child subqueries/CTEs). */
static bool
query_own_raises(const Query *q, bool rest_only, bool rest_covered, bool skip_tlist, bool *pre_scan_raises, const ReadWalk *rw)
{
	Query	   *chk = copyObject(unconstify(Query *, q));
	Query		no_quals;
	StripAggCx	cx = {.q = chk,.rest_only = rest_only,.rest_covered = rest_covered};
	List	   *other;

	sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(rw->stack, 1), rw->owner, rw->body, rw->name);
	chk->cteList = NIL;
	sift_cte_strip_sublinks((Node *) chk, true);
	no_quals = *chk;
	no_quals.jointree = NULL;
	foreach_node(RangeTblEntry, rte, chk->rtable)
		if (agg_query_expr_may_raise(&no_quals, (Node *) list_make5(rte->functions, rte->values_lists,
																	rte->securityQuals, rte->tablesample,
																	rte->tablefunc)))
			return (*pre_scan_raises = true), true;
	other = list_make5(chk->rtable, chk->jointree, chk->setOperations, chk->limitOffset, chk->limitCount);
	if (agg_limit_raises(chk->limitCount) || agg_limit_raises(chk->limitOffset) ||
		agg_query_qual_may_raise(chk, (Node *) other))
		return (*pre_scan_raises = true), true;
	*pre_scan_raises = false;
	if (!skip_tlist && agg_query_sorts_raise(chk))
		return true;
	chk->targetList = skip_tlist ? NIL : (List *) strip_aggs_mutator((Node *) chk->targetList, &cx);
	chk->havingQual = strip_aggs_mutator(chk->havingQual, &cx);
	return cx.raises || agg_query_expr_may_raise(chk, (Node *) list_make2(chk->targetList, chk->havingQual));
}

static bool walk_level(Query *q, bool all, const Bitmapset *used, bool whole, bool uncond, ReadWalk *rw,
					   bool *raises_out, bool *reads_out, bool *bar_out, bool *qbar_out, bool *uncond_reach_out, List **mat_deps_out);

Query *
sift_cte_folded_query_cached(struct HTAB *folded_cache, const Query *q)
{
	bool		found;
	FoldedEntry *entry = hash_search(folded_cache, &q, HASH_ENTER, &found);

	if (!found)
		entry->folded = sift_cte_folded_query(q);
	return entry->folded;
}

static Query *
folded_query_cached(ReadWalk *rw, const Query *q)
{
	return sift_cte_folded_query_cached(rw->folded_cache, q);
}

static CommonTableExpr *
cte_target(const RangeTblEntry *rte, const ReadWalk *rw)
{
	if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup >= (Index) list_length(rw->stack))
		return NULL;
	foreach_node(CommonTableExpr, cte, list_nth_node(Query, rw->stack, rte->ctelevelsup)->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
			return cte;
	return NULL;
}

static Relids
lhs_rels(const Node *n)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, RangeTblRef))
		return bms_make_singleton(((const RangeTblRef *) n)->rtindex);
	if (IsA(n, FromExpr) && ((const FromExpr *) n)->quals == NULL && list_length(((const FromExpr *) n)->fromlist) == 1)
		return lhs_rels(linitial(((const FromExpr *) n)->fromlist));
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		return j->jointype == JOIN_LEFT ? lhs_rels(j->larg) : j->jointype == JOIN_RIGHT ? lhs_rels(j->rarg) : NULL;
	}
	return NULL;
}

typedef struct LhsVarCx { const Query *q; const ReadWalk *rw; Relids lhs; const RangeTblEntry *fn_rte; int depth; } LhsVarCx;

static bool
lhs_col_nonconst(const Query *q, Index reader_varno, const RangeTblEntry *lrte, AttrNumber attno, const RangeTblEntry *fn_rte, int depth, const ReadWalk *rw)
{
	if (lrte->rtekind == RTE_RELATION)
		return true;
	if (attno <= 0)
		return false;
	return sift_cte_col_reaches_rel_ex(q, rw->stack, reader_varno, attno, rw->parents_top_first,
									   rw->owner, rw->body, rw->name, rw->safe_queries,
									   reader_varno, fn_rte, depth, rw->where_raises, false, 0);
}

static bool
has_lhs_var_walker(Node *n, LhsVarCx *c)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		return (int) v->varlevelsup == c->depth && bms_is_member(v->varno, c->lhs) &&
			v->varno >= 1 && (int) v->varno <= list_length(c->q->rtable) &&
			lhs_col_nonconst(c->q, v->varno, rt_fetch(v->varno, c->q->rtable), v->varattno, c->fn_rte, c->depth, c->rw);
	}
	return !IsA(n, Query) && expression_tree_walker(n, has_lhs_var_walker, c);
}

static bool
lateral_func_ok(const Query *q, const RangeTblEntry *rte, int depth, Relids lhs, ReadWalk *rw)
{
	Node	   *fns;
	LhsVarCx	cx = {q, rw, lhs, rte, depth};

	return rte->rtekind == RTE_FUNCTION && (depth > 0 || rte->lateral) && rte->securityQuals == NIL &&
		sift_cte_fold_spine_expr_at_depth((Node *) rte->functions, &fns, depth) && has_lhs_var_walker(fns, &cx);
}

static bool
sub_quals_ok(const Node *quals)
{
	if (quals == NULL)
		return true;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		const Node *arg;

		if (IsA(c, Const) && !((const Const *) c)->constisnull && DatumGetBool(((const Const *) c)->constvalue))
			continue;
		if (!IsA(c, NullTest) || ((const NullTest *) c)->nulltesttype != IS_NOT_NULL || ((const NullTest *) c)->argisrow)
			return false;
		for (arg = (const Node *) ((const NullTest *) c)->arg; arg != NULL && IsA(arg, RelabelType); arg = (const Node *) ((const RelabelType *) arg)->arg)
			;
		if (arg == NULL || !IsA(arg, Var) || ((const Var *) arg)->varlevelsup != 0 || ((const Var *) arg)->varattno <= 0)
			return false;
	}
	return true;
}

static bool
lateral_nonempty_rarg(const Query *q, const Node *larg, const Node *n, ReadWalk *rw)
{
	const RangeTblEntry *rte;
	const Query *sub;
	Relids		lhs;

	if (n == NULL)
		return false;
	if (IsA(n, JoinExpr))
		return ((const JoinExpr *) n)->jointype == JOIN_LEFT && lateral_nonempty_rarg(q, larg, ((const JoinExpr *) n)->larg, rw);
	if (!IsA(n, RangeTblRef))
		return false;
	rte = rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable);
	if (!rte->lateral || rte->securityQuals != NIL || (lhs = lhs_rels(larg)) == NULL)
		return false;
	if (rte->rtekind == RTE_FUNCTION)
		return lateral_func_ok(q, rte, 0, lhs, rw);
	if (rte->rtekind != RTE_SUBQUERY || (sub = folded_query_cached(rw, rte->subquery)) == NULL ||
		sub->commandType != CMD_SELECT || sub->limitCount != NULL || sub->limitOffset != NULL || sub->setOperations != NULL ||
		sub->cteList != NIL || sub->rowMarks != NIL || sub->hasAggs || sub->hasWindowFuncs || sub->hasSubLinks ||
		sub->hasTargetSRFs || sub->groupClause != NIL || sub->groupingSets != NIL || sub->havingQual != NULL ||
		sub->distinctClause != NIL || contain_volatile_functions((Node *) sub) || sub->jointree == NULL || !sub_quals_ok(sub->jointree->quals))
		return false;
	if (sub->jointree->fromlist == NIL)
		return sub->jointree->quals == NULL || IsA(sub->jointree->quals, Const);
	if (list_length(sub->jointree->fromlist) == 1 && IsA(linitial(sub->jointree->fromlist), RangeTblRef))
	{
		const int	rti = linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex;

		return rti >= 1 && rti <= list_length(sub->rtable) && lateral_func_ok(q, rt_fetch(rti, sub->rtable), 1, lhs, rw);
	}
	return false;
}

static bool
is_const_true_or_null(const Node *n)
{
	return n == NULL || (IsA(n, Const) && !((const Const *) n)->constisnull && DatumGetBool(((const Const *) n)->constvalue));
}

static void
from_props(const Query *q, const List *stack, const Node *n, uint8 flags, uint8 *rt_flags, int nrtable, ReadWalk *rw)
{
	if (n == NULL)
		return;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;

		if (rti >= 1 && rti <= nrtable)
			rt_flags[rti] = flags;
	}
	else if (IsA(n, FromExpr) && ((const FromExpr *) n)->quals == NULL && list_length(((const FromExpr *) n)->fromlist) == 1)
		from_props(q, stack, linitial(((const FromExpr *) n)->fromlist), flags, rt_flags, nrtable, rw);
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		if (j->jointype == JOIN_FULL)
		{
			from_props(q, stack, j->larg, flags, rt_flags, nrtable, rw);
			from_props(q, stack, j->rarg, flags, rt_flags, nrtable, rw);
		}
		else if (j->jointype == JOIN_LEFT)
		{
			from_props(q, stack, j->larg, flags, rt_flags, nrtable, rw);
			if ((flags & RT_UNCOND) && ((is_const_true_or_null(j->quals) && sift_cte_left_nonempty(q, stack, j->larg)) || sift_cte_left_spine_ok(q, stack, j)))
				from_props(q, stack, j->rarg, flags, rt_flags, nrtable, rw);
		}
		else if (j->jointype == JOIN_RIGHT)
			from_props(q, stack, j->rarg, flags, rt_flags, nrtable, rw);
		if (j->jointype == JOIN_INNER && is_const_true_or_null(j->quals) && (flags & (RT_UNCOND_W | RT_LOCAL_UNCOND_W)) && lateral_nonempty_rarg(q, j->larg, j->rarg, rw))
			from_props(q, stack, j->larg, flags & (RT_UNCOND_W | RT_LOCAL_UNCOND_W), rt_flags, nrtable, rw);
	}
}

static void
full_join_merged_nonnull_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable, ReadWalk *rw)
{
	const JoinExpr *j;

	if (q->limitCount != NULL || q->limitOffset != NULL || f->havingQual != NULL || q->setOperations != NULL ||
		q->rowMarks != NIL || q->hasTargetSRFs || f->jointree == NULL || f->jointree->quals == NULL ||
		list_length(f->jointree->fromlist) != 1 || !IsA(linitial(f->jointree->fromlist), JoinExpr))
		return;
	j = linitial_node(JoinExpr, f->jointree->fromlist);
	if (sift_cte_full_join_merged_nonnull_ok(q, f, j))
		from_props(f, stack, (const Node *) j, RT_UNCOND | (whole ? RT_WHOLE : 0) |
				   (q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0),
				   rt_flags, nrtable, rw);
}

static void
setop_props(const Node *n, uint8 flags, uint8 *rt_flags, int nrtable)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;

	if (n == NULL)
		return;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;

		if (rti >= 1 && rti <= nrtable)
			rt_flags[rti] = flags;
	}
	else if (IsA(n, SetOperationStmt))
	{
		const uint8 u = s->op == SETOP_UNION ? flags : (flags & ~(RT_UNCOND | RT_LOCAL_UNCOND_W));

		setop_props(s->larg, u, rt_flags, nrtable);
		setop_props(s->rarg, u, rt_flags, nrtable);
	}
}

typedef struct SublinkWalk { ReadWalk *rw; bool uncovered; bool raises; bool reads; } SublinkWalk;

/* a sub-select of an expression keeps every output it has, but EXISTS, whose outputs PostgreSQL drops (simplify_EXISTS_query) */
static bool
sublink_walker(Node *n, SublinkWalk *sw)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;
		bool		child_raises = false,
					child_reads = false,
					child_bar = false,
					child_qbar = false,
					child_uncond_reach = false;

		sw->uncovered |= walk_level(castNode(Query, sl->subselect), sl->subLinkType != EXISTS_SUBLINK, NULL, false, false, sw->rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, NULL);
		sw->raises |= child_raises;
		sw->reads |= child_reads;
		return sublink_walker(sl->testexpr, sw);
	}
	return expression_tree_walker(n, sublink_walker, sw);
}

static uint64
stack_hash_of(const List *stack)
{
	uint64		h = UINT64CONST(0x9E3779B97F4A7C15);

	foreach_ptr(void, p, stack)
		h = hash_combine64(h, (uint64) (uintptr_t) p);
	return h;
}

static uint32
bms_hash_of(const Bitmapset *bms)
{
	uint32		h = 0;
	int			x = -1;

	while ((x = bms_next_member(bms, x)) >= 0)
		h = hash_combine(h, (uint32) (x + 1));
	return h;
}

static bool
ptr_list_equal(const List *a, const List *b)
{
	const ListCell *la, *lb;

	if (list_length(a) != list_length(b))
		return false;
	forboth(la, a, lb, b)
		if (lfirst(la) != lfirst(lb))
			return false;
	return true;
}

static VisitedNode *
walk_visited(ReadWalk *rw, const Query *q, bool all, const Bitmapset *used, bool whole, bool uncond)
{
	VisitedKey	key = {.q = q,.stack_hash = stack_hash_of(rw->stack),.flags = (all ? 1U : 0U) | (whole ? 2U : 0U) | (uncond ? 4U : 0U),.used_hash = bms_hash_of(used)};
	bool		found;
	VisitedBucket *bucket = hash_search(rw->visited, &key, HASH_ENTER, &found);
	VisitedNode *node;

	if (!found)
		bucket->head = NULL;
	for (node = bucket->head; node != NULL; node = node->next)
		if (ptr_list_equal(node->stack, rw->stack) && bms_equal(node->used, used))
			return node;
	node = palloc0(sizeof(VisitedNode));
	node->stack = list_copy(rw->stack);
	node->used = bms_copy(used);
	node->next = bucket->head;
	return bucket->head = node;
}

/* the level q, its expressions folded (sift_cte_folded_query): a reader or subquery the planner drops with a dead branch is not one; returns true if any reader at or below q left raising columns uncovered */
static bool
walk_level(Query *q, bool all, const Bitmapset *used, bool whole, bool uncond, ReadWalk *rw,
		   bool *raises_out, bool *reads_out, bool *bar_out, bool *qbar_out, bool *uncond_reach_out, List **mat_deps_out)
{
	Index		rti = 0;
	Query	   *f;
	const int	nrtable = list_length(q->rtable);
	uint8	   *rt_flags, q_flags = 0;
	bool		uncovered = false, sub_raises = false, own_raises, union_sib_raises = false, sub_unexcused = false;
	bool		direct = false, reads = false, rtable_reads = false, all_bar = true, has_bar = false, all_qbar = true, has_qbar = false;
	bool		uncond_reach = false, independent_raises = false;
	const bool	is_union_all = q->setOperations != NULL && sift_cte_union_all(q->setOperations) &&
							   q->limitCount == NULL && q->limitOffset == NULL;
	List	   *rconds;
	List	   *local_mat_deps = NIL;
	List	   *lat_raising_rtis = NIL;
	List	   *read_ctes = NIL;
	Bitmapset  *uncond_reach_rtis = NULL,
			   *read_reach_rtis = NULL,
			   *all_read_rtis = NULL,
			   *read_rtis = NULL;
	VisitedNode *vnode;
	SublinkWalk sw;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	*uncond_reach_out = false;
	if (mat_deps_out != NULL)
		*mat_deps_out = NIL;
	if (rw->aborted)
		return (*raises_out = true, *reads_out = true, *bar_out = false, *qbar_out = false, true);
	vnode = walk_visited(rw, q, all, used, whole, uncond);
	if (vnode->done)
	{
		*uncond_reach_out = vnode->uncond_reaches;
		if (mat_deps_out != NULL)
			*mat_deps_out = list_copy(vnode->mat_deps);
		return (*raises_out = vnode->raises, *reads_out = vnode->reads, *bar_out = vnode->bar, *qbar_out = vnode->qbar, vnode->uncovered);
	}
	if (++rw->steps > rw->max_steps)
		return (rw->aborted = rw->other_raises = *raises_out = *reads_out = true, rw->all_covered = *bar_out = *qbar_out = false, true);
	if ((f = folded_query_cached(rw, q)) == NULL)
		return (rw->other_raises = *raises_out = *reads_out = true, rw->all_covered = *bar_out = *qbar_out = false, true);
	rt_flags = palloc0(nrtable + 1);
	rconds = f->jointree != NULL ? sift_cte_reader_conds(f) : NIL;
	const bool	no_where_conds = f->jointree != NULL && rconds == NIL && !sift_cte_planner_replaces(f->havingQual, NULL);
	{
		const bool	local_base = no_where_conds && q->limitCount == NULL && q->limitOffset == NULL;
		const bool	local_uncond_w = local_base && q->rowMarks == NIL && q->setOperations == NULL &&
			!sift_cte_planner_replaces((Node *) q->targetList, NULL);

		if (whole && local_base)
			q_flags |= RT_WHOLE;
		if (uncond && local_base)
		{
			q_flags |= RT_UNCOND;
			if (local_uncond_w)
				q_flags |= RT_UNCOND_W;
		}
		if (local_uncond_w)
			q_flags |= RT_LOCAL_UNCOND_W;
	}
	rw->stack = lcons(q, rw->stack);
	if (q->setOperations != NULL)
		setop_props(q->setOperations, (whole ? RT_WHOLE : 0) | (q->limitCount == NULL && q->limitOffset == NULL ? (uncond ? RT_UNCOND : 0) | RT_LOCAL_UNCOND_W : 0), rt_flags, nrtable);
	else if (f->jointree != NULL)
	{
		if (f->jointree->quals == NULL)
			from_props(f, rw->stack, (const Node *) f->jointree, q_flags, rt_flags, nrtable, rw);
		else if (uncond && !sift_cte_window_subquery_props(q, f, rw->stack, whole, rt_flags, nrtable, rw->folded_cache))
		{
			full_join_merged_nonnull_props(q, f, rw->stack, whole, rt_flags, nrtable, rw);
			sift_cte_mat_barrier_props(q, f, rw->stack, rw->owner, rw->name, whole, rt_flags, nrtable, &rw->mat_barriers);
		}
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		bool		sall, child_raises = false, child_reads = false, child_bar = false, child_qbar = false, child_uncond_reach = false;
		const Bitmapset *sub;
		CommonTableExpr *mcte = NULL;
		List	   *stack = rw->stack;
		List	   *child_mat_deps = NIL;

		rti++;
		if (rw->aborted)
			break;
		if (rte->rtekind == RTE_CTE && strcmp(rte->ctename, rw->name) == 0 && rte->ctelevelsup < (Index) list_length(rw->stack) &&
			list_nth(rw->stack, rte->ctelevelsup) == rw->owner)
		{
			Bitmapset  *cols = rw->how == SIFT_CTE_READERS_TAKE ? reader_takes_cols(f, rti, all, used, rw->raising) : reader_covers_cols(f, rti, all, used, whole, rw);
			const bool	u = (rt_flags[rti] & RT_UNCOND) != 0;
			const bool	w = (rt_flags[rti] & RT_WHOLE) != 0;
			const List *from = f->jointree != NULL ? f->jointree->fromlist : NIL;
			const bool	whole_reader = w && f->jointree != NULL && rconds == NIL &&
				q->limitCount == NULL && q->limitOffset == NULL &&
				list_length(from) == 1 && IsA(linitial(from), RangeTblRef) && linitial_node(RangeTblRef, from)->rtindex == (int) rti;

			direct = reads = rtable_reads = true;
			rw->rest_whole &= whole_reader;
			rw->rest_uncond |= u && whole_reader;
			rw->all_uncond &= u;
			if (!list_member_ptr(rw->seen, rte))
			{
				rw->readers++;
				rw->seen = lappend(rw->seen, rte);
			}
			if (!bms_is_subset(rw->raising, cols))
			{
				bool		rall = false;
				Bitmapset  *read = sift_cte_cols_read(f, rti, all, used, &rall);

				rw->all_covered = false;
				uncovered = true;
				if (rall || bms_overlap(read, rw->raising))
					rw->other_raises = true;
				bms_free(read);
			}
			if (u)
				rw->covered = bms_add_members(rw->covered, cols);
			if (rw->where_raises && (rt_flags[rti] & RT_UNCOND_W))
				rw->where_covered = true;
			if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
			{
				uncond_reach = true;
				uncond_reach_rtis = bms_add_member(uncond_reach_rtis, rti);
			}
			if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
				read_reach_rtis = bms_add_member(read_reach_rtis, rti);
			all_read_rtis = bms_add_member(all_read_rtis, rti);
			bms_free(cols);
		}
		else if (rte->rtekind == RTE_SUBQUERY && q->setOperations != NULL)
		{
			uncovered |= walk_level(rte->subquery, all || !sift_cte_union_all(q->setOperations), used, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, &child_mat_deps);
			if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
			{
				uncond_reach |= child_uncond_reach;
				if (child_uncond_reach)
					uncond_reach_rtis = bms_add_member(uncond_reach_rtis, rti);
				local_mat_deps = list_concat_unique_ptr(local_mat_deps, child_mat_deps);
			}
			if (child_reads)
			{
				all_read_rtis = bms_add_member(all_read_rtis, rti);
				if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
					read_reach_rtis = bms_add_member(read_reach_rtis, rti);
			}
		}
		else if (rte->rtekind == RTE_SUBQUERY)
		{
			sub = sift_cte_cols_read(f, rti, all, used, &sall);
			uncovered |= walk_level(rte->subquery, sall, sub, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, &child_mat_deps);
			if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
			{
				uncond_reach |= child_uncond_reach;
				if (child_uncond_reach)
					uncond_reach_rtis = bms_add_member(uncond_reach_rtis, rti);
				local_mat_deps = list_concat_unique_ptr(local_mat_deps, child_mat_deps);
			}
			if (child_reads)
			{
				all_read_rtis = bms_add_member(all_read_rtis, rti);
				if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
					read_reach_rtis = bms_add_member(read_reach_rtis, rti);
			}
		}
		else if ((mcte = cte_target(rte, rw)) != NULL)
		{
			if (sift_cte_inlined(mcte))
			{
				List	   *trimmed = list_copy_tail(stack, rte->ctelevelsup);

				sub = sift_cte_cols_read(f, rti, all, used, &sall);
				rw->stack = trimmed;
				uncovered |= walk_level(castNode(Query, mcte->ctequery), sall, sub, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw,
										&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, &child_mat_deps);
				rw->stack = stack;
				if (trimmed != stack)
					list_free(trimmed);
				if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
				{
					uncond_reach |= child_uncond_reach;
					if (child_uncond_reach)
						uncond_reach_rtis = bms_add_member(uncond_reach_rtis, rti);
					local_mat_deps = list_concat_unique_ptr(local_mat_deps, child_mat_deps);
				}
				if (child_reads)
				{
					all_read_rtis = bms_add_member(all_read_rtis, rti);
					if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
						read_reach_rtis = bms_add_member(read_reach_rtis, rti);
				}
			}
			else if (!mcte->cterecursive)
			{
				if (rt_flags[rti] & RT_UNCOND)
					rw->uncond_ctes = list_append_unique_ptr(rw->uncond_ctes, mcte);
				if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
					local_mat_deps = list_append_unique_ptr(local_mat_deps, mcte);
			}
		}
		list_free(child_mat_deps);
		if (child_raises && !child_reads)
		{
			if (is_union_all && rte->rtekind == RTE_SUBQUERY)
				union_sib_raises = true;
			else if ((((rw->where_raises && rw->raising == NULL && !rw->rest_raises && uncond) || rw->quiet_body) &&
					  q->limitCount == NULL && q->limitOffset == NULL &&
					  q->setOperations == NULL && q->rowMarks == NIL &&
					  rte->rtekind == RTE_SUBQUERY && rte->lateral))
				lat_raising_rtis = lappend_int(lat_raising_rtis, rti);
			else if (rw->quiet_body && sift_cte_independent_agg_branch(f, rte, mcte, rti, rt_flags[rti]))
				independent_raises = true;
			else
				sub_unexcused = true;
		}
		else
			sub_raises |= child_raises;
		if (child_reads)
		{
			reads = rtable_reads = true;
			if (q->setOperations != NULL && rte->rtekind == RTE_SUBQUERY)
				read_rtis = bms_add_member(read_rtis, rti);
			all_bar &= child_bar;
			has_bar |= child_bar;
			all_qbar &= child_qbar;
			has_qbar |= child_qbar;
		}
	}
	for (int ci = list_length(q->cteList) - 1; ci >= 0; ci--)
	{
		CommonTableExpr *cte = list_nth_node(CommonTableExpr, q->cteList, ci);
		bool		child_raises = false, child_reads = false, child_bar = false, child_qbar = false, child_uncond_reach = false;
		List	   *child_mat_deps = NIL;

		if (rw->aborted)
			break;
		if (cte->cterefcount > 0 && !sift_cte_inlined(cte) && !(q == rw->owner && strcmp(cte->ctename, rw->name) == 0))
		{
			const bool	cte_uncond = !cte->cterecursive && list_member_ptr(rw->uncond_ctes, cte);

			uncovered |= walk_level(castNode(Query, cte->ctequery), true, NULL, true, cte_uncond, rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, &child_mat_deps);
			if (child_raises && !child_reads)
			{
				if (is_union_all && !sift_cte_ref_in_reading(q, cte->ctename, read_rtis, read_ctes))
					union_sib_raises = true;
				else
					sub_unexcused = true;
			}
			else
				sub_raises |= child_raises;
			if (child_reads)
				read_ctes = lappend(read_ctes, cte);
			reads |= child_reads;
			all_bar &= !child_reads;
			all_qbar &= !child_reads;
			if (child_uncond_reach)
				rw->uncond_reach_ctes = list_append_unique_ptr(rw->uncond_reach_ctes, cte);
			if (child_mat_deps != NIL)
			{
				rw->mat_edge_ctes = lappend(rw->mat_edge_ctes, cte);
				rw->mat_edge_deps = lappend(rw->mat_edge_deps, child_mat_deps);
			}
		}
	}
	if (!rw->aborted)
	{
		const bool	skip_tlist = !direct && !uncovered && all_bar && has_bar;
		bool		pre_scan_raises = true;
		bool		own_unexcused = false;

		foreach_int(lrti, lat_raising_rtis)
		{
			bool		is_jsonb = false;
			const Bitmapset *reach = rw->only_hoist_where ? uncond_reach_rtis : read_reach_rtis;

			if (!sift_cte_lateral_subq_after_body_ok(f, (Index) lrti, reach, rw->folded_cache,
													 rw->stack, rw->parents_top_first, rw->owner,
													 rw->body, rw->name, rw->safe_queries, rw->where_raises, &is_jsonb))
			{
				sub_unexcused = true;
				break;
			}
			sift_cte_record_lat_fence(q, all_read_rtis, rw->body, rw->only_hoist_where, is_jsonb,
									  &rw->fence_rtes, &rw->deferred_fence_rtes);
		}
		sw = (SublinkWalk) {.rw = rw};
		query_tree_walker(f, sublink_walker, &sw, QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES);
		uncovered |= sw.uncovered;
		sub_raises |= sw.raises;
		if (sw.raises && !list_member_ptr(rw->safe_queries, q))
			sub_unexcused = true;
		reads |= sw.reads;
		all_bar &= !sw.reads;
		all_qbar &= !sw.reads;
		own_raises = !list_member_ptr(rw->safe_queries, q) &&
			query_own_raises(f, rw->raising == NULL && rw->rest_raises,
							 (direct && !uncovered && rw->rest_raises) || rw->quiet_body,
							 skip_tlist && !sw.reads, &pre_scan_raises, rw);
		if (own_raises)
		{
			List	   *outer = list_copy_tail(rw->stack, 1);

			if (sift_cte_values_query_quiet(f, outer) ||
				(!reads && !sw.reads && sift_cte_series_query_safe(f, outer)))
				own_raises = false;
			list_free(outer);
		}
		if (own_raises)
		{
			if ((rw->quiet_body ||
				 (rw->where_raises && rw->raising == NULL && !rw->rest_raises &&
				  uncond && f->jointree != NULL &&
				  (f->jointree->quals == NULL || !agg_query_qual_may_raise(f, f->jointree->quals)) &&
				  f->havingQual == NULL && f->sortClause == NIL)) &&
				reads && sift_cte_quiet_own_raises_ok(q, f, uncond, rw->where_raises, read_reach_rtis,
													  all_read_rtis, rw->stack, rw->parents_top_first, rw->owner,
													  rw->body, rw->name, rw->safe_queries,
													  &rw->fence_rtes, &rw->deferred_fence_rtes))
			{
				/* Correlated raising LATERAL after quiet or single-rel/fenced WHERE body */
			}
			else if (rw->quiet_body && reads && ((!rtable_reads && !sw.reads) || (!direct && all_qbar && has_qbar)))
			{
				/* Quiet body is isolated behind materialized CTEs or query-level barriers. */
			}
			else if (rw->only_hoist_where && !pre_scan_raises && q->limitCount == NULL && q->limitOffset == NULL)
			{
				if (!uncond_reach)
				{
					if (local_mat_deps == NIL)
						own_unexcused = true;
					else
						rw->need_uncond_groups = lappend(rw->need_uncond_groups, list_copy(local_mat_deps));
				}
			}
			else
				own_unexcused = true;
		}
		if ((own_unexcused || sub_unexcused || (independent_raises && (own_raises || sub_raises))) &&
			reads && !(rw->quiet_body && ((!rtable_reads && !sw.reads) || (!direct && all_qbar && has_qbar))))
			rw->other_raises = true;
		rw->union_sibling_raises |= union_sib_raises && reads;
		sub_raises |= union_sib_raises && !reads;
		vnode->uncovered = uncovered;
		vnode->raises = *raises_out = own_unexcused || sub_raises || sub_unexcused || independent_raises;
		vnode->reads = *reads_out = reads;
		vnode->bar = *bar_out = reads && !uncovered && !sw.reads &&
			((!direct && all_bar && has_bar) ||
			 ((q->hasAggs || q->groupClause != NIL) && no_where_conds &&
			  q->limitCount == NULL && q->limitOffset == NULL &&
			  q->groupingSets == NIL && q->setOperations == NULL));
		vnode->qbar = *qbar_out = reads && !sw.reads &&
			((!direct && all_qbar && has_qbar) ||
			 q->limitCount != NULL || q->limitOffset != NULL ||
			 (q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL &&
			  !q->hasWindowFuncs && q->distinctClause == NIL && q->setOperations == NULL));
		vnode->uncond_reaches = *uncond_reach_out = uncond_reach;
		vnode->mat_deps = local_mat_deps;
		if (mat_deps_out != NULL)
			*mat_deps_out = list_copy(local_mat_deps);
		vnode->done = true;
	}
	else
	{
		list_free(local_mat_deps);
		uncovered = *raises_out = *reads_out = true, *bar_out = *qbar_out = false;
	}
	bms_free(uncond_reach_rtis); bms_free(read_reach_rtis); bms_free(all_read_rtis); bms_free(read_rtis);
	list_free(lat_raising_rtis);
	list_free(read_ctes);
	list_free(rconds);
	rw->stack = list_delete_first(rw->stack);
	pfree(rt_flags);
	return uncovered;
}

/* an aggregate of the body whose inputs raise nothing: it raises only while it folds the rows of a group */
static bool
folds_safe_inputs(Query *body, Expr *e)
{
	const Aggref *a = (const Aggref *) e;

	return IsA(e, Aggref) && a->agglevelsup == 0 && !agg_query_expr_may_raise(body, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter));
}

static void
free_visited_cache(HTAB *visited)
{
	HASH_SEQ_STATUS seq;
	VisitedBucket *b;

	hash_seq_init(&seq, visited);
	while ((b = hash_seq_search(&seq)) != NULL)
		for (VisitedNode *n = b->head, *next; n != NULL; n = next)
		{
			next = n->next;
			list_free(n->stack); bms_free(n->used); list_free(n->mat_deps); pfree(n);
		}
	hash_destroy(visited);
}

bool
sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, SiftCteReaders how, const List *safe_queries, bool force_where_raises, bool *serial_append_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	Query	   *body = castNode(Query, cte->ctequery);
	List	   *ancestors = sift_cte_ancestors(top, owner);
	List	   *parents_top_first = sift_cte_parents_top_first(ancestors);
	Query	   *chk_body = copyObject(sift_cte_resolve_values_rtes(body, ancestors));
	Query		rest;
	Bitmapset  *raising = NULL, *folded = NULL;
	ReadWalk	rw = {.owner = owner,.body = body,.name = cte->ctename,.safe_queries = safe_queries,.parents_top_first = parents_top_first,.how = how,.all_covered = true,.all_uncond = true,.rest_whole = true};
	HASHCTL		fctl = {.keysize = sizeof(const Query *),.entrysize = sizeof(FoldedEntry),.hcxt = CurrentMemoryContext};
	HASHCTL		vctl = {.keysize = sizeof(VisitedKey),.entrysize = sizeof(VisitedBucket),.hcxt = CurrentMemoryContext};
	bool		any_raises = false, any_reads = false, any_bar = false, any_qbar = false, any_uncond_reach = false, projection_quals, ok;

	if (serial_append_needed != NULL)
		*serial_append_needed = false;
	if (mat_barriers_out != NULL)
		*mat_barriers_out = NIL;
	if (fence_rtes_out != NULL)
		*fence_rtes_out = NIL;
	if (deferred_fence_rtes_out != NULL)
		*deferred_fence_rtes_out = NIL;
	sift_agg_strip_checked_jsonb_srfs(chk_body, ancestors, owner, body, cte->ctename);
	rest = *(Query *) copyObject(chk_body);
	/* Caller checked !read->raises_below: every outer CTE referenced inside body was already proven quiet. */
	sift_cte_strip_sublinks((Node *) &rest, false);
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL;
	rest.havingQual = NULL;
	if (rest.jointree != NULL)
		rest.jointree = makeFromExpr(chk_body->jointree->fromlist, NULL);
	rw.rest_raises = agg_query_sorts_raise(chk_body) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) &rest, safe_queries, false) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->havingQual, safe_queries, true);
	rw.where_raises = force_where_raises || (chk_body->jointree != NULL && chk_body->jointree->quals != NULL &&
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->jointree->quals, safe_queries, false));
	if (rw.where_raises && (chk_body->hasAggs || chk_body->groupClause != NIL || chk_body->groupingSets != NIL || chk_body->havingQual != NULL ||
		chk_body->limitCount != NULL || chk_body->limitOffset != NULL || chk_body->setOperations != NULL || chk_body->hasWindowFuncs || chk_body->distinctClause != NIL))
	{
		list_free(ancestors);
		list_free(parents_top_first);
		return false;
	}
	projection_quals = !rw.where_raises && !rw.rest_raises;

	foreach_node(TargetEntry, te, chk_body->targetList)
	{
		if (!agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, IsA(te->expr, Aggref)) ||
			(projection_quals && !agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, true) &&
			 sift_cte_projects_after_join(top, owner, cte, te->resno)))
			continue;
		if (te->resjunk)
		{
			list_free(ancestors);
			list_free(parents_top_first);
			return false;
		}
		raising = bms_add_member(raising, te->resno);
		if (folds_safe_inputs(chk_body, te->expr))
			folded = bms_add_member(folded, te->resno);
	}
	rw.quiet_body = raising == NULL && !rw.where_raises && !rw.rest_raises;
	rw.only_hoist_where = raising == NULL && rw.where_raises && !rw.rest_raises &&
		sift_cte_body_only_hoist_where_raises(parents_top_first, ancestors, cte, safe_queries);
	list_free(ancestors);
	if (!rw.quiet_body && how == SIFT_CTE_READERS_TAKE && sift_cte_drops_rows((Node *) owner, body))
	{
		list_free(parents_top_first);
		return false;
	}
	rw.raising = raising; rw.folded = folded;
	rw.max_steps = (uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS);
	rw.folded_cache = hash_create("sift cte folded cache", 32, &fctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	rw.visited = hash_create("sift cte visited cache", 64, &vctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	walk_level(top, true, NULL, true, true, &rw, &any_raises, &any_reads, &any_bar, &any_qbar, &any_uncond_reach, NULL);
	ok = !rw.aborted && !rw.other_raises &&
		(rw.quiet_body ||
		 (rw.readers == cte->cterefcount &&
		  (!rw.where_raises || rw.where_covered) && (!rw.rest_raises || (rw.rest_whole && rw.rest_uncond)) &&
		  (!rw.union_sibling_raises || (rw.all_covered && rw.rest_whole && rw.all_uncond)) &&
		  (rw.all_covered || bms_is_subset(rw.raising, rw.covered)) &&
		  sift_cte_resolve_uncond_reach_ctes(rw.uncond_reach_ctes, rw.mat_edge_ctes, rw.mat_edge_deps, rw.need_uncond_groups)));
	if (serial_append_needed != NULL)
		*serial_append_needed = ok && !rw.quiet_body && rw.union_sibling_raises;
	if (ok && mat_barriers_out != NULL && (rw.raising != NULL || rw.where_raises || rw.rest_raises))
		*mat_barriers_out = rw.mat_barriers;
	else
		list_free(rw.mat_barriers);
	if (ok && fence_rtes_out != NULL)
		*fence_rtes_out = rw.fence_rtes;
	else
		list_free(rw.fence_rtes);
	if (ok && deferred_fence_rtes_out != NULL)
		*deferred_fence_rtes_out = rw.deferred_fence_rtes;
	else
		list_free(rw.deferred_fence_rtes);
	hash_destroy(rw.folded_cache); free_visited_cache(rw.visited); list_free(rw.seen);
	list_free(rw.uncond_ctes); list_free(rw.uncond_reach_ctes); list_free(rw.mat_edge_ctes);
	sift_cte_free_list_of_lists(rw.mat_edge_deps); sift_cte_free_list_of_lists(rw.need_uncond_groups);
	list_free(parents_top_first);
	bms_free(rw.covered); bms_free(raising); bms_free(folded);
	return ok;
}
