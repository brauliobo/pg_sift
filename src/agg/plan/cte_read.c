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
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/limits.h"
#include "core/sift.h"

typedef struct FoldedEntry { const Query *q; Query *folded; } FoldedEntry;
typedef struct VisitedKey { const Query *q; uint64 stack_hash; uint32 flags; uint32 used_hash; } VisitedKey;
typedef struct VisitedNode { List *stack; Bitmapset *used; bool done, uncovered, raises, reads, bar; struct VisitedNode *next; } VisitedNode;
typedef struct VisitedBucket { VisitedKey key; VisitedNode *head; } VisitedBucket;

typedef struct ReadWalk
{
	const Query *owner;
	const Query *body;
	const char *name;
	const Bitmapset *raising;
	const Bitmapset *folded;	/* the raising columns that are aggregates of the body over inputs that raise nothing */
	const List *safe_queries;	/* CTE bodies already proven safe to inline (ignored for other_raises) */
	SiftCteReaders how;
	List	   *stack;			/* the query levels from the one walked up to the top */
	List	   *seen;			/* the references of the CTE counted: an inlined CTE read twice walks its body twice */
	HTAB	   *folded_cache;	/* Query * -> sift_cte_folded_query(q) (or NULL if folding raised) */
	HTAB	   *visited;		/* memoized (q, stack, all, whole, uncond, used) states */
	uint64		steps;
	uint64		max_steps;
	Bitmapset  *covered;		/* raising columns covered by at least one unconditional reader */
	int			readers;
	bool		all_covered;	/* every reader individually covered all raising columns */
	bool		other_raises;	/* a reader not covering all raising columns has a raising expression of its own */
	bool		where_raises;	/* body->jointree->quals may raise */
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

static RangeTblEntry *
dummy_cte_rte(void)
{
	RangeTblEntry *dummy = makeNode(RangeTblEntry);

	dummy->rtekind = RTE_VALUES; dummy->eref = makeAlias("cte", NIL);
	return dummy;
}

/* Replace child subqueries (at top level) and outer-level CTE references with dummy VALUES RTEs so query_own_raises checks only q's own expressions. */
static bool
strip_sublink_ctes_walker(Node *n, int *depth)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		ListCell   *lc;

		(*depth)++;
		foreach(lc, q->rtable)
		{
			const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);

			if ((*depth == 0 && rte->rtekind == RTE_SUBQUERY) ||
				(rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup >= *depth))
				lfirst(lc) = dummy_cte_rte();
		}
		query_tree_walker(q, strip_sublink_ctes_walker, depth, QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES);
		(*depth)--;
		return false;
	}
	return expression_tree_walker(n, strip_sublink_ctes_walker, depth);
}

/* True if query level q has a raising expression of its own (other than plain Aggrefs over quiet inputs and child subqueries/CTEs). */
static bool
query_own_raises(const Query *q, bool rest_only, bool rest_covered, bool skip_tlist)
{
	Query	   *chk = copyObject(unconstify(Query *, q));
	StripAggCx	cx = {.q = chk,.rest_only = rest_only,.rest_covered = rest_covered};
	List	   *other;
	int			depth = -1;

	chk->cteList = NIL;
	strip_sublink_ctes_walker((Node *) chk, &depth);
	other = list_make4(chk->rtable, chk->jointree, chk->setOperations, list_make2(chk->limitOffset, chk->limitCount));
	if ((!skip_tlist && agg_query_sorts_raise(chk)) || agg_query_expr_may_raise(chk, (Node *) other))
		return true;
	chk->targetList = skip_tlist ? NIL : (List *) strip_aggs_mutator((Node *) chk->targetList, &cx);
	chk->havingQual = strip_aggs_mutator(chk->havingQual, &cx);
	return cx.raises || agg_query_expr_may_raise(chk, (Node *) list_make2(chk->targetList, chk->havingQual));
}

static bool walk_level(Query *q, bool all, const Bitmapset *used, bool whole, bool uncond, ReadWalk *rw, bool *raises_out, bool *reads_out, bool *bar_out);

static Query *
folded_query_cached(ReadWalk *rw, const Query *q)
{
	bool		found;
	FoldedEntry *entry = hash_search(rw->folded_cache, &q, HASH_ENTER, &found);

	if (!found)
		entry->folded = sift_cte_folded_query(q);
	return entry->folded;
}

static Query *
inlined_body(const RangeTblEntry *rte, const ReadWalk *rw)
{
	if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup >= (Index) list_length(rw->stack))
		return NULL;
	foreach_node(CommonTableExpr, cte, list_nth_node(Query, rw->stack, rte->ctelevelsup)->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
			return sift_cte_inlined(cte) ? castNode(Query, cte->ctequery) : NULL;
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

typedef struct LhsVarCx { const Query *q; const ReadWalk *rw; Relids lhs; int depth; } LhsVarCx;

static bool
lhs_col_nonconst(const RangeTblEntry *lrte, AttrNumber attno, const ReadWalk *rw)
{
	const bool	is_own = lrte->rtekind == RTE_CTE && strcmp(lrte->ctename, rw->name) == 0 &&
		(int) lrte->ctelevelsup < list_length(rw->stack) && list_nth(rw->stack, lrte->ctelevelsup) == rw->owner;
	const Query *body = is_own ? rw->body : lrte->rtekind == RTE_SUBQUERY ? lrte->subquery : inlined_body(lrte, rw);

	if (lrte->rtekind == RTE_RELATION)
		return true;
	if (body == NULL || attno <= 0)
		return attno == 0 && lrte->rtekind == RTE_CTE && (!is_own || !rw->where_raises || list_length(body->rtable) == 1);
	foreach_node(TargetEntry, te, body->targetList)
		if (!te->resjunk && te->resno == attno)
		{
			Relids		tvars;

			if (!contain_var_clause((Node *) te->expr))
				return false;
			if (!is_own || !rw->where_raises || list_length(body->rtable) <= 1 || body->jointree == NULL)
				return true;
			tvars = pull_varnos(NULL, (Node *) te->expr);
			foreach_ptr(Node, c, make_ands_implicit((Expr *) body->jointree->quals))
				if (agg_cte_body_expr_may_raise_except(unconstify(Query *, rw->owner), unconstify(Query *, body), c, rw->safe_queries) &&
					!bms_is_subset(pull_varnos(NULL, c), tvars))
					return false;
			return true;
		}
	return false;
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
			lhs_col_nonconst(rt_fetch(v->varno, c->q->rtable), v->varattno, c->rw);
	}
	return !IsA(n, Query) && expression_tree_walker(n, has_lhs_var_walker, c);
}

static bool
lateral_func_ok(const Query *q, const RangeTblEntry *rte, int depth, Relids lhs, ReadWalk *rw)
{
	Node	   *fns;
	LhsVarCx	cx = {q, rw, lhs, depth};

	return rte->rtekind == RTE_FUNCTION && (depth > 0 || rte->lateral) && rte->securityQuals == NIL &&
		!contain_volatile_functions((Node *) rte->functions) && !sift_cte_planner_replaces((Node *) rte->functions, NULL) &&
		sift_cte_fold_consts((Node *) rte->functions, &fns) && has_lhs_var_walker(fns, &cx);
}

static bool
sub_quals_ok(const Node *quals)
{
	if (quals == NULL)
		return true;
	if (IsA(quals, Const))
		return !((const Const *) quals)->constisnull && DatumGetBool(((const Const *) quals)->constvalue);
	if (agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
		sift_cte_planner_replaces(unconstify(Node *, quals), NULL) || contain_volatile_functions(unconstify(Node *, quals)))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
		if (!contain_var_clause(c))
			return false;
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
left_nonempty(const Query *q, const List *stack, const Node *n)
{
	List	   *cur_stack = list_copy(stack);
	bool		ok = false;

	for (int hop = 0; hop < 64 && n != NULL && IsA(n, RangeTblRef); hop++)
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte;

		if (rti < 1 || rti > list_length(q->rtable))
			break;
		rte = rt_fetch(rti, q->rtable);
		if (rte->rtekind == RTE_VALUES)
		{
			ok = rte->values_lists != NIL;
			break;
		}
		if (rte->rtekind == RTE_SUBQUERY)
		{
			q = rte->subquery;
			cur_stack = lcons(unconstify(Query *, q), cur_stack);
		}
		else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(cur_stack))
		{
			const int	idx = (int) rte->ctelevelsup;
			const Query *owner = list_nth_node(Query, cur_stack, idx);
			const CommonTableExpr *cte = NULL;
			List	   *next_stack;

			foreach_node(CommonTableExpr, c, owner->cteList)
				if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query))
				{
					cte = c;
					break;
				}
			if (cte == NULL)
				break;
			q = castNode(Query, cte->ctequery);
			next_stack = lcons(unconstify(Query *, q), list_copy_tail(cur_stack, idx));
			list_free(cur_stack);
			cur_stack = next_stack;
		}
		else
			break;
		if (q->commandType != CMD_SELECT || q->setOperations != NULL || q->limitCount != NULL ||
			q->limitOffset != NULL || q->havingQual != NULL || q->jointree == NULL ||
			q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1)
			break;
		if (q->hasTargetSRFs)
		{
			List	   *outer = list_copy_tail(cur_stack, 1);

			ok = sift_cte_target_series_nonempty(q, outer);
			list_free(outer);
			break;
		}
		n = linitial(q->jointree->fromlist);
	}
	list_free(cur_stack);
	return ok;
}

static bool
left_join_quals_ok(const JoinExpr *j)
{
	Relids		lrels;
	Relids		rrels;
	bool		ok = true;

	if (j->quals == NULL)
		return true;
	lrels = get_relids_in_jointree(j->larg, true, true);
	rrels = get_relids_in_jointree(j->rarg, true, true);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		Relids		vnos = pull_varnos(NULL, c);

		ok &= bms_overlap(vnos, lrels) && bms_overlap(vnos, rrels);
		bms_free(vnos);
	}
	bms_free(lrels);
	bms_free(rrels);
	return ok;
}

static bool
window_quals_safe(Node *quals)
{
	if (agg_node_has_outer_ref(quals, 0) || sift_cte_planner_replaces(quals, NULL) ||
		contain_volatile_functions(quals))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
		if (IsA(c, Const) ? (((const Const *) c)->constisnull || !DatumGetBool(((const Const *) c)->constvalue))
						  : !contain_var_clause(c))
			return false;
	return true;
}

static bool
window_subquery_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable, ReadWalk *rw)
{
	const Query *cur_q = f, *win_sub = NULL, *wraps[8];
	Index		wrap_rtis[8];
	int			rti, cur_rti, nwrap = 0;
	List	   *cur_stack = list_copy(stack);
	bool		any_push = false, ok = false;

	if (q->limitCount != NULL || q->limitOffset != NULL || f->havingQual != NULL ||
		q->setOperations != NULL || q->rowMarks != NIL || q->hasTargetSRFs ||
		f->jointree == NULL || f->jointree->quals == NULL ||
		list_length(f->jointree->fromlist) != 1 || !IsA(linitial(f->jointree->fromlist), RangeTblRef) ||
		!window_quals_safe(f->jointree->quals))
		return (list_free(cur_stack), false);
	cur_rti = rti = linitial_node(RangeTblRef, f->jointree->fromlist)->rtindex;
	for (int hop = 0; hop <= 8 && cur_rti >= 1 && cur_rti <= list_length(cur_q->rtable); hop++)
	{
		const RangeTblEntry *rte = rt_fetch(cur_rti, cur_q->rtable);
		const Query *sub = NULL, *fsub;
		List	   *next_stack = NIL;

		if (rte->securityQuals != NIL || rte->lateral)
			break;
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
		{
			sub = rte->subquery;
			next_stack = lcons(unconstify(Query *, sub), list_copy(cur_stack));
		}
		else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(cur_stack))
		{
			const Query *owner = list_nth_node(Query, cur_stack, rte->ctelevelsup);

			foreach_node(CommonTableExpr, c, owner->cteList)
				if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query) && sift_cte_inlined(c))
				{
					sub = castNode(Query, c->ctequery);
					next_stack = lcons(unconstify(Query *, sub), list_copy_tail(cur_stack, rte->ctelevelsup));
					break;
				}
		}
		list_free(cur_stack);
		cur_stack = next_stack;
		if (sub == NULL || sub->commandType != CMD_SELECT || sub->rowMarks != NIL ||
			sub->setOperations != NULL || sub->limitCount != NULL || sub->limitOffset != NULL ||
			contain_volatile_functions((Node *) sub) || (fsub = folded_query_cached(rw, sub)) == NULL)
			break;
		if (sub->hasWindowFuncs && sub->windowClause != NIL)
		{
			win_sub = sub;
			break;
		}
		if (hop == 8 || sub->hasAggs || sub->groupClause != NIL || sub->groupingSets != NIL ||
			fsub->havingQual != NULL || sub->hasWindowFuncs || sub->distinctClause != NIL ||
			sub->hasTargetSRFs || sub->hasSubLinks || fsub->jointree == NULL ||
			list_length(fsub->jointree->fromlist) != 1 || !IsA(linitial(fsub->jointree->fromlist), RangeTblRef) ||
			(fsub->jointree->quals != NULL && !window_quals_safe(fsub->jointree->quals)))
			break;
		cur_rti = linitial_node(RangeTblRef, fsub->jointree->fromlist)->rtindex;
		wraps[nwrap] = fsub;
		wrap_rtis[nwrap++] = (Index) cur_rti;
		cur_q = fsub;
	}
	list_free(cur_stack);
	if (win_sub != NULL && rti >= 1 && rti <= nrtable &&
		sift_cte_window_quals_status(f->jointree->quals, (Index) rti, wraps, wrap_rtis, 0, nwrap, win_sub, &any_push))
	{
		ok = true;
		for (int i = 0; i < nwrap && ok; i++)
			if (wraps[i]->jointree->quals != NULL)
				ok = sift_cte_window_quals_status(wraps[i]->jointree->quals, wrap_rtis[i], wraps, wrap_rtis, i + 1, nwrap, win_sub, &any_push);
	}
	if (!ok || any_push)
		return false;
	rt_flags[rti] = RT_UNCOND | (whole ? RT_WHOLE : 0) |
		(q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL) &&
		 !sift_cte_planner_replaces(q->havingQual, NULL) ? RT_UNCOND_W : 0);
	return true;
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
			if ((flags & RT_UNCOND) && left_nonempty(q, stack, j->larg) && left_join_quals_ok(j))
				from_props(q, stack, j->rarg, flags, rt_flags, nrtable, rw);
		}
		else if (j->jointype == JOIN_RIGHT)
			from_props(q, stack, j->rarg, flags, rt_flags, nrtable, rw);
		if (j->jointype == JOIN_INNER && is_const_true_or_null(j->quals) && (flags & RT_UNCOND_W) && lateral_nonempty_rarg(q, j->larg, j->rarg, rw))
			from_props(q, stack, j->larg, RT_UNCOND_W, rt_flags, nrtable, rw);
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
				   (q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL) ? RT_UNCOND_W : 0),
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
		const uint8 u = s->op == SETOP_UNION ? flags : (flags & ~RT_UNCOND);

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
					child_bar = false;

		sw->uncovered |= walk_level(castNode(Query, sl->subselect), sl->subLinkType != EXISTS_SUBLINK, NULL, false, false, sw->rw,
									&child_raises, &child_reads, &child_bar);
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
walk_level(Query *q, bool all, const Bitmapset *used, bool whole, bool uncond, ReadWalk *rw, bool *raises_out, bool *reads_out, bool *bar_out)
{
	Index		rti = 0;
	Query	   *f;
	const int	nrtable = list_length(q->rtable);
	uint8	   *rt_flags, q_flags = 0;
	bool		uncovered = false, sub_raises = false, own_raises;
	bool		direct = false, reads = false, all_bar = true, has_bar = false;
	bool		no_where_conds;
	List	   *rconds;
	VisitedNode *vnode;
	SublinkWalk sw;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (rw->aborted)
		return (*raises_out = true, *reads_out = true, *bar_out = false, true);
	vnode = walk_visited(rw, q, all, used, whole, uncond);
	if (vnode->done)
		return (*raises_out = vnode->raises, *reads_out = vnode->reads, *bar_out = vnode->bar, vnode->uncovered);
	if (++rw->steps > rw->max_steps)
		return (rw->aborted = rw->other_raises = *raises_out = *reads_out = true, rw->all_covered = *bar_out = false, true);
	if ((f = folded_query_cached(rw, q)) == NULL)
		return (rw->other_raises = *raises_out = *reads_out = true, rw->all_covered = *bar_out = false, true);
	rt_flags = palloc0(nrtable + 1);
	rconds = f->jointree != NULL ? sift_cte_reader_conds(f) : NIL;
	no_where_conds = f->jointree != NULL && rconds == NIL && !sift_cte_planner_replaces(f->havingQual, NULL);
	if (whole && no_where_conds && q->limitCount == NULL && q->limitOffset == NULL)
		q_flags |= RT_WHOLE;
	if (uncond && no_where_conds && q->limitCount == NULL && q->limitOffset == NULL)
	{
		q_flags |= RT_UNCOND;
		if (q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL))
			q_flags |= RT_UNCOND_W;
	}
	rw->stack = lcons(q, rw->stack);
	if (q->setOperations != NULL)
		setop_props(q->setOperations, (whole ? RT_WHOLE : 0) | (uncond && q->limitCount == NULL && q->limitOffset == NULL ? RT_UNCOND : 0), rt_flags, nrtable);
	else if (f->jointree != NULL)
	{
		if (f->jointree->quals == NULL)
			from_props(f, rw->stack, (Node *) f->jointree, q_flags, rt_flags, nrtable, rw);
		else if (uncond && !window_subquery_props(q, f, rw->stack, whole, rt_flags, nrtable, rw))
			full_join_merged_nonnull_props(q, f, rw->stack, whole, rt_flags, nrtable, rw);
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		bool		sall, child_raises = false, child_reads = false, child_bar = false;
		const Bitmapset *sub;
		Query	   *body;
		List	   *stack = rw->stack;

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
			const bool	whole_reader = w && f->jointree != NULL && sift_cte_reader_conds(f) == NIL &&
				q->limitCount == NULL && q->limitOffset == NULL &&
				list_length(from) == 1 && IsA(linitial(from), RangeTblRef) && linitial_node(RangeTblRef, from)->rtindex == (int) rti;

			direct = reads = true;
			rw->rest_whole &= whole_reader;
			rw->rest_uncond |= u && whole_reader;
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
			bms_free(cols);
		}
		else if (rte->rtekind == RTE_SUBQUERY && q->setOperations != NULL)
			uncovered |= walk_level(rte->subquery, all || !sift_cte_union_all(q->setOperations), used, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw, &child_raises, &child_reads, &child_bar);
		else if (rte->rtekind == RTE_SUBQUERY)
		{
			sub = sift_cte_cols_read(f, rti, all, used, &sall);
			uncovered |= walk_level(rte->subquery, sall, sub, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw, &child_raises, &child_reads, &child_bar);
		}
		else if ((body = inlined_body(rte, rw)) != NULL)
		{
			List	   *trimmed = list_copy_tail(stack, rte->ctelevelsup);

			sub = sift_cte_cols_read(f, rti, all, used, &sall);
			rw->stack = trimmed;
			uncovered |= walk_level(body, sall, sub, (rt_flags[rti] & RT_WHOLE) != 0, (rt_flags[rti] & RT_UNCOND) != 0, rw, &child_raises, &child_reads, &child_bar);
			rw->stack = stack;
			if (trimmed != stack)
				list_free(trimmed);
		}
		sub_raises |= child_raises;
		if (child_reads)
		{
			reads = true;
			all_bar &= child_bar;
			has_bar |= child_bar;
		}
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		bool		child_raises = false, child_reads = false, child_bar = false;

		if (rw->aborted)
			break;
		if (cte->cterefcount > 0 && !sift_cte_inlined(cte) && !(q == rw->owner && strcmp(cte->ctename, rw->name) == 0))
		{
			uncovered |= walk_level(castNode(Query, cte->ctequery), true, NULL, true, false, rw, &child_raises, &child_reads, &child_bar);
			sub_raises |= child_raises;
			reads |= child_reads;
			all_bar &= !child_reads;
		}
	}
	if (!rw->aborted)
	{
		const bool	skip_tlist = !direct && !uncovered && all_bar && has_bar;

		sw = (SublinkWalk) {.rw = rw};
		query_tree_walker(f, sublink_walker, &sw, QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES);
		uncovered |= sw.uncovered;
		sub_raises |= sw.raises;
		reads |= sw.reads;
		all_bar &= !sw.reads;
		own_raises = !list_member_ptr(rw->safe_queries, q) &&
			query_own_raises(f, rw->raising == NULL && rw->rest_raises,
							 direct && !uncovered && rw->rest_raises, skip_tlist && !sw.reads);
		if (own_raises)
		{
			List	   *outer = list_copy_tail(rw->stack, 1);

			if (sift_cte_values_query_quiet(f, outer))
				own_raises = false;
			list_free(outer);
		}
		if (own_raises || sub_raises)
			rw->other_raises = true;
		vnode->uncovered = uncovered;
		vnode->raises = *raises_out = own_raises || sub_raises;
		vnode->reads = *reads_out = reads;
		vnode->bar = *bar_out = reads && !uncovered && !sw.reads &&
			((!direct && all_bar && has_bar) ||
			 ((q->hasAggs || q->groupClause != NIL) && no_where_conds &&
			  q->limitCount == NULL && q->limitOffset == NULL &&
			  q->groupingSets == NIL && q->setOperations == NULL));
		vnode->done = true;
	}
	else
		uncovered = *raises_out = *reads_out = true, *bar_out = false;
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
			list_free(n->stack); bms_free(n->used); pfree(n);
		}
	hash_destroy(visited);
}

bool
sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, SiftCteReaders how, const List *safe_queries, bool force_where_raises)
{
	Query	   *body = castNode(Query, cte->ctequery);
	Query	   *chk_body = sift_cte_resolve_values_rtes(body, list_make1((void *) owner));
	Query		rest = *(Query *) copyObject(chk_body);
	int			depth = 0;
	Bitmapset  *raising = NULL, *folded = NULL;
	ReadWalk	rw = {.owner = owner,.body = body,.name = cte->ctename,.safe_queries = safe_queries,.how = how,.all_covered = true,.rest_whole = true};
	HASHCTL		fctl = {.keysize = sizeof(const Query *),.entrysize = sizeof(FoldedEntry),.hcxt = CurrentMemoryContext};
	HASHCTL		vctl = {.keysize = sizeof(VisitedKey),.entrysize = sizeof(VisitedBucket),.hcxt = CurrentMemoryContext};
	bool		any_raises = false, any_reads = false, any_bar = false, ok;

	/* Caller checked !read->raises_below: every outer CTE referenced inside body was already proven quiet. */
	strip_sublink_ctes_walker((Node *) &rest, &depth);
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL;
	rest.havingQual = NULL;
	if (rest.jointree != NULL)
		rest.jointree = makeFromExpr(chk_body->jointree->fromlist, NULL);
	rw.rest_raises = agg_query_sorts_raise(chk_body) ||
		agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), chk_body, (Node *) &rest, safe_queries) ||
		agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), chk_body, chk_body->havingQual, safe_queries);
	rw.where_raises = force_where_raises || (chk_body->jointree != NULL && chk_body->jointree->quals != NULL &&
		agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), chk_body, chk_body->jointree->quals, safe_queries));
	if (rw.where_raises && (chk_body->hasAggs || chk_body->groupClause != NIL || chk_body->groupingSets != NIL || chk_body->havingQual != NULL ||
		chk_body->limitCount != NULL || chk_body->limitOffset != NULL || chk_body->setOperations != NULL || chk_body->hasWindowFuncs || chk_body->distinctClause != NIL))
		return false;
	foreach_node(TargetEntry, te, chk_body->targetList)
	{
		if (!agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), chk_body, (Node *) te->expr, safe_queries))
			continue;
		if (te->resjunk)
			return false;
		raising = bms_add_member(raising, te->resno);
		if (folds_safe_inputs(chk_body, te->expr))
			folded = bms_add_member(folded, te->resno);
	}
	if (raising == NULL && !rw.where_raises && !rw.rest_raises)
		return true;
	if (how == SIFT_CTE_READERS_TAKE && sift_cte_drops_rows((Node *) owner, body))
		return false;
	rw.raising = raising; rw.folded = folded;
	rw.max_steps = (uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS);
	rw.folded_cache = hash_create("sift cte folded cache", 32, &fctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	rw.visited = hash_create("sift cte visited cache", 64, &vctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	walk_level(top, true, NULL, true, true, &rw, &any_raises, &any_reads, &any_bar);
	ok = !rw.aborted && rw.readers == cte->cterefcount && !rw.other_raises &&
		(!rw.where_raises || rw.where_covered) && (!rw.rest_raises || (rw.rest_whole && rw.rest_uncond)) &&
		(rw.all_covered || bms_is_subset(rw.raising, rw.covered));
	hash_destroy(rw.folded_cache); free_visited_cache(rw.visited); list_free(rw.seen);
	bms_free(rw.covered); bms_free(raising); bms_free(folded);
	return ok;
}

static bool
writes_or_locks(Node *n, void *cx)
{
	if (n == NULL) return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return !IsA(n, Query) ? expression_tree_walker(n, writes_or_locks, cx)
		: ((Query *) n)->commandType != CMD_SELECT || ((Query *) n)->rowMarks != NIL || query_tree_walker((Query *) n, writes_or_locks, cx, 0);
}

static bool
outer_selfref(Node *n, Index *depth)
{
	bool		r;

	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_CTE && ((RangeTblEntry *) n)->self_reference && ((RangeTblEntry *) n)->ctelevelsup >= *depth;
	if (!IsA(n, Query))
		return expression_tree_walker(n, outer_selfref, depth);
	(*depth)++; r = query_tree_walker((Query *) n, outer_selfref, depth, QTW_EXAMINE_RTES_BEFORE); (*depth)--;
	return r;
}

bool
sift_cte_body_may_raise(Query *chk)
{
	Query		rest;

	if (!agg_cte_query_may_raise((Node *) chk))
		return false;
	if (chk->jointree == NULL || chk->jointree->quals == NULL || agg_query_sorts_raise(chk))
		return true;
	rest = *chk;
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL; rest.havingQual = NULL;
	return agg_cte_query_may_raise((Node *) &rest) || agg_query_expr_may_raise(chk, (Node *) list_make2(chk->targetList, chk->havingQual));
}

bool
sift_cte_inlined(const CommonTableExpr *cte)
{
	Index		depth = 0;

	return (cte->ctematerialized == CTEMaterializeNever || (cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount == 1)) && !cte->cterecursive && !writes_or_locks(cte->ctequery, NULL) && (cte->cterefcount <= 1 || !outer_selfref(cte->ctequery, &depth)) && !contain_volatile_functions(cte->ctequery);
}
