/*
 * agg/plan/cte_read.c - the readers of a shared CTE evaluate the columns of its body that may raise on every row (agg/plan/cte_read.h).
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

typedef struct ReaderCols { const Bitmapset *cols; bool all; } ReaderCols;
typedef struct ReaderOutputs { ReaderCols guaranteed, possible; } ReaderOutputs;

typedef struct VisitedKey { const Query *q; uint64 stack_hash; uint32 flags; uint32 used_hash; } VisitedKey;
typedef enum ReaderRaise { READER_QUIET, READER_RAISES_EXCUSED, READER_RAISES } ReaderRaise;
typedef struct VisitedNode { List *stack; ReaderOutputs outputs; ReaderRaise raises; int copies; bool done, uncovered, reads, bar, qbar, uncond_reaches; List *mat_deps; struct VisitedNode *next; } VisitedNode;
typedef struct VisitedBucket { VisitedKey key; VisitedNode *head; } VisitedBucket;

typedef struct ReadWalk
{
	const Query *owner;
	const Query *body;
	const char *name;
	const Bitmapset *raising;
	const Bitmapset *folded;	/* the raising columns that are aggregates of the body over inputs that raise nothing */
	const List *safe_queries;	/* query levels with their raises already checked */
	const List *parents_top_first;
	List	   *stack;			/* the query levels from the one walked up to the top */
	List	   *seen;			/* the references of the CTE counted: an inlined CTE read twice walks its body twice */
	List	   *uncond_ctes;	/* materialized CTEs reached on an RT_UNCOND path */
	List	   *uncond_reach_ctes;	/* materialized CTEs reaching body on an unconditional-W path */
	List	   *mat_edge_ctes;	/* materialized CTEs with local_mat_deps */
	List	   *mat_edge_deps;	/* parallel list of List * (CommonTableExpr *) */
	List	   *need_uncond_groups; /* list of List * (CommonTableExpr *) for post-scan raises */
	List	   *materialized_readers; /* materialized CTEs read unconditionally whose bodies read this CTE */
	List	   *fold_inputs;		/* materialized inputs to readers whose only raises are quiet-input float folds */
	List	   *mat_barriers;	/* materialized CTEs relied on by reader proofs */
	List	   *fence_rtes;		/* RangeTblEntry *s to wrap in OFFSET 0 on inlined raising-LATERAL arms */
	List	   *deferred_fence_rtes; /* RangeTblEntry *s to wrap if JSONB SRF survives SiftAgg */
	HTAB	   *folded_cache;	/* Query * -> sift_cte_folded_query(q) (or NULL if folding raised) */
	HTAB	   *visited;		/* memoized (q, stack, all, whole, uncond, used) states */
	uint64		steps;
	uint64		max_steps;
	Bitmapset  *covered;		/* raising columns covered by at least one unconditional reader */
	int			readers;
	int			cte_refcount;
	int			copies;
	int			max_copies;
	bool		evaluate_all, inline_dimension, check_join_order, full_join_order_needed;
	bool		all_covered;	/* every reader individually covered all raising columns */
	bool		all_uncond;		/* every reader runs unconditionally */
	bool		other_raises;	/* a reader not covering all raising columns has a raising expression of its own */
	bool		union_sibling_raises;	/* a non-reading UNION ALL sibling branch raises */
	bool		where_raises;	/* body->jointree->quals may raise */
	bool		exact_where;	/* where_raises is proven exact and float8-bounded on a complete sift_col index */
	bool		used_exact_where;
	const Query *exact_union_owner;	/* NULL if unread or non-union readers; else the topmost UNION ALL owning all direct readers */
	int			exact_union_arms;
	bool		exact_mixed_readers;
	bool		only_hoist_where;	/* raising == NULL and body only raises in hoistable WHERE ANY_SUBLINKs */
	bool		quiet_body;		/* raising == NULL && !where_raises && !rest_raises */
	bool		where_covered;	/* at least one unconditional reader scans all rows of body before any filter */
	bool		rest_raises;	/* body raises in FROM/HAVING/ORDER BY (e.g. lateral SRF) */
	bool		rest_whole;		/* every reader reads body whole without WHERE/LIMIT/JOIN */
	bool		rest_uncond;	/* at least one reader runs body unconditionally */
	bool		aborted;		/* step cap exceeded: fail closed (keep CTE materialized) */
} ReadWalk;

/* True if query level q has a raising expression of its own (other than plain Aggrefs over quiet inputs and child subqueries/CTEs). */
static bool
query_own_raises(const Query *q, Index direct, bool rest_covered, bool skip_tlist, bool *pre_scan_raises, const ReadWalk *rw)
{
	Query	   *chk = copyObject(unconstify(Query *, q));
	Query		no_quals;
	const bool	rest_only = rw->raising == NULL && rw->rest_raises && !rw->where_raises;
	List	   *other;

	sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(rw->stack, 1), rw->owner, rw->body, rw->name);
	chk->cteList = NIL;
	sift_cte_strip_sublinks((Node *) chk, true);
	no_quals = *chk;
	no_quals.jointree = NULL;
	foreach_node(RangeTblEntry, rte, chk->rtable)
		if (agg_query_expr_may_raise(&no_quals, (Node *) list_make5(rte->functions, rte->values_lists,
																	rte->securityQuals, rte->tablesample,
																	rte->tablefunc)) ||
			(sift_rte_groupexprs(rte) != NIL &&
			 agg_query_expr_may_raise(&no_quals, (Node *) sift_rte_groupexprs(rte)) &&
			 !(direct && rest_covered && !rw->where_raises &&
			   sift_cte_groups_quiet_after_input(q, sift_rte_groupexprs(rte), rw->body, direct))))
			return (*pre_scan_raises = true), true;
	other = list_make5(chk->rtable, chk->jointree, chk->setOperations, chk->limitOffset, chk->limitCount);
	if (agg_limit_raises(chk->limitCount) || agg_limit_raises(chk->limitOffset) ||
		agg_query_qual_may_raise(chk, (Node *) other))
		return (*pre_scan_raises = true), true;
	*pre_scan_raises = false;
	if (!skip_tlist && agg_query_sorts_raise(chk))
		return true;
	return sift_cte_postagg_raises(chk, skip_tlist, rest_only, !rw->where_raises && (rest_only || rest_covered));
}

static bool walk_level(Query *q, ReaderOutputs outputs, bool whole, bool uncond, ReadWalk *rw,
					   ReaderRaise *raises_out, bool *reads_out, bool *bar_out, bool *qbar_out, bool *uncond_reach_out, List **mat_deps_out);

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
	if ((lhs = sift_cte_lhs_rels(larg)) == NULL)
		return false;
	for (int depth = 0;; depth++)
	{
		check_stack_depth();
		if (rte->rtekind == RTE_FUNCTION)
			return lateral_func_ok(q, rte, depth, lhs, rw);
		if (rte->rtekind != RTE_SUBQUERY || !rte->lateral || rte->securityQuals != NIL || (sub = sift_cte_folded_query_cached(rw->folded_cache, rte->subquery)) == NULL ||
			sub->commandType != CMD_SELECT || sub->limitCount != NULL || sub->limitOffset != NULL || sub->setOperations != NULL ||
			sub->cteList != NIL || sub->rowMarks != NIL || sub->hasAggs || sub->hasWindowFuncs || sub->hasSubLinks ||
			sub->hasTargetSRFs || sub->groupClause != NIL || sub->groupingSets != NIL || sub->havingQual != NULL ||
			sub->distinctClause != NIL || contain_volatile_functions((Node *) sub) || sub->jointree == NULL || !sift_cte_sub_quals_ok(sub->jointree->quals))
			return false;
		if (sub->jointree->fromlist == NIL)
			return depth == 0 && (sub->jointree->quals == NULL || IsA(sub->jointree->quals, Const));
		if (list_length(sub->jointree->fromlist) != 1 || !IsA(linitial(sub->jointree->fromlist), RangeTblRef))
			return false;
		rte = rt_fetch(linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex, sub->rtable);
		if (rte->rtekind != RTE_FUNCTION && sub->jointree->quals != NULL)
			return false;
	}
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
full_join_merged_nonnull_props(const Query *q, Query *f, const List *stack, const JoinExpr *j, const Bitmapset *leaves,
							  bool whole, uint8 *rt_flags, int nrtable, ReadWalk *rw)
{
	if (q->limitCount == NULL && q->limitOffset == NULL && f->havingQual == NULL && q->setOperations == NULL &&
		q->rowMarks == NIL && !q->hasTargetSRFs && sift_cte_full_join_merged_nonnull_ok(f, leaves))
		from_props(f, stack, (const Node *) j, RT_UNCOND | (whole ? RT_WHOLE : 0) |
				   (!sift_cte_planner_replaces((Node *) q->targetList, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0),
				   rt_flags, nrtable, rw);
}

typedef struct SublinkWalk { ReadWalk *rw; ReaderRaise raises; bool uncovered; bool reads; } SublinkWalk;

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
		ReaderRaise child_raises = READER_QUIET;
		bool		child_reads = false,
					child_bar = false,
					child_qbar = false,
					child_uncond_reach = false;

		sw->uncovered |= walk_level(castNode(Query, sl->subselect), (ReaderOutputs) {{NULL, sl->subLinkType != EXISTS_SUBLINK}, {NULL, sl->subLinkType != EXISTS_SUBLINK}}, false, false, sw->rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, NULL);
		sw->raises = Max(sw->raises, child_raises);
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
walk_visited(ReadWalk *rw, const Query *q, ReaderOutputs outputs, bool whole, bool uncond)
{
	VisitedKey	key = {.q = q,.stack_hash = stack_hash_of(rw->stack),.flags = (outputs.guaranteed.all ? 1U : 0U) | (whole ? 2U : 0U) | (uncond ? 4U : 0U) | (outputs.possible.all ? 8U : 0U),
		.used_hash = hash_combine(bms_hash_of(outputs.guaranteed.cols), bms_hash_of(outputs.possible.cols))};
	bool		found;
	VisitedBucket *bucket = hash_search(rw->visited, &key, HASH_ENTER, &found);
	VisitedNode *node;

	if (!found)
		bucket->head = NULL;
	for (node = bucket->head; node != NULL; node = node->next)
		if (ptr_list_equal(node->stack, rw->stack) && bms_equal(node->outputs.guaranteed.cols, outputs.guaranteed.cols) &&
			bms_equal(node->outputs.possible.cols, outputs.possible.cols))
			return node;
	node = palloc0(sizeof(VisitedNode));
	node->stack = list_copy(rw->stack);
	node->outputs = (ReaderOutputs) {{bms_copy(outputs.guaranteed.cols), outputs.guaranteed.all},
		{bms_copy(outputs.possible.cols), outputs.possible.all}};
	node->next = bucket->head;
	return bucket->head = node;
}

static ReaderOutputs
child_outputs(Query *q, Index rti, ReaderOutputs parent, ReadWalk *rw)
{
	ReaderOutputs child;

	child.possible.cols = sift_cte_child_cols_read(q, rti, parent.possible.all, parent.possible.cols,
												 &child.possible.all, rw->folded_cache, false);
	child.guaranteed = child.possible;
	if (rw->raising != NULL)
		child.guaranteed.cols = sift_cte_child_cols_read(q, rti, parent.guaranteed.all, parent.guaranteed.cols,
													   &child.guaranteed.all, rw->folded_cache, true);
	return child;
}

/* the level q, its expressions folded (sift_cte_folded_query): a reader or subquery the planner drops with a dead branch is not one; returns true if any reader at or below q left raising columns uncovered */
/* True when a single-table reader's WHERE filters only reference CTE outputs that depend on every raising SRF in body. */
static bool
post_srf_whole_reader(const Query *q, Query *f, Index rti, bool whole, bool grouped_bounds, const List *rconds, const ReadWalk *rw)
{
	Query	   *body = unconstify(Query *, rw->body);
	const List *from = f->jointree != NULL ? f->jointree->fromlist : NIL;
	Bitmapset  *srf_rtis = NULL;
	Index		bi = 0;

	if (!whole || !rw->rest_raises || rw->where_raises || rw->raising != NULL ||
		f->jointree == NULL || rconds == NIL || sift_cte_planner_replaces(f->havingQual, NULL) ||
		!((q->limitCount == NULL && q->limitOffset == NULL) || grouped_bounds) ||
		list_length(from) != 1 || !IsA(linitial(from), RangeTblRef) ||
		linitial_node(RangeTblRef, from)->rtindex != (int) rti ||
		body->havingQual != NULL || body->sortClause != NIL || body->limitCount != NULL ||
		body->limitOffset != NULL || body->hasAggs || body->groupClause != NIL || body->setOperations != NULL)
		return false;
	foreach_node(RangeTblEntry, brte, body->rtable)
	{
		bi++;
		if (brte->rtekind == RTE_FUNCTION && agg_query_expr_may_raise(body, (Node *) brte->functions))
			srf_rtis = bms_add_member(srf_rtis, bi);
		else if (agg_query_expr_may_raise(body, (Node *) list_make5(brte->functions, brte->values_lists,
																	brte->securityQuals, brte->tablesample, brte->tablefunc)))
			return bms_free(srf_rtis), false;
	}
	if (bms_is_empty(srf_rtis))
		return false;
	foreach_ptr(Node, cond, rconds)
	{
		Bitmapset  *atts = NULL;
		Bitmapset  *bvars = NULL;
		int			att = -1;

		if (agg_query_qual_may_raise(f, cond))
			return bms_free(srf_rtis), false;
		pull_varattnos(cond, rti, &atts);
		while ((att = bms_next_member(atts, att)) >= 0)
		{
			AttrNumber	a = att + FirstLowInvalidHeapAttributeNumber;
			const TargetEntry *te = a > 0 ? get_tle_by_resno(body->targetList, a) : NULL;

			if (te != NULL)
			{
				Relids		v = pull_varnos(NULL, (Node *) te->expr);

				bvars = bms_add_members(bvars, v);
				bms_free(v);
			}
		}
		bms_free(atts);
		if (!bms_is_subset(srf_rtis, bvars))
			return bms_free(bvars), bms_free(srf_rtis), false;
		bms_free(bvars);
	}
	bms_free(srf_rtis);
	return true;
}

static bool
walk_level(Query *q, ReaderOutputs outputs, bool whole, bool uncond, ReadWalk *rw,
		   ReaderRaise *raises_out, bool *reads_out, bool *bar_out, bool *qbar_out, bool *uncond_reach_out, List **mat_deps_out)
{
	Index		rti = 0, direct = 0;
	const JoinExpr *full_join = NULL;
	Bitmapset  *full_join_leaves = NULL, *excused_readers = NULL, *independent_rtis = NULL;
	Query	   *f;
	const int	nrtable = list_length(q->rtable);
	const int	copies_before = rw->copies;
	uint8	   *rt_flags, q_flags = 0;
	bool		post_join_filter = false;
	bool		uncovered = false, sub_raises = false, own_raises, union_sib_raises = false, sub_unexcused = false, cte_unexcused = false;
	bool		reads = false, rtable_reads = false, all_bar = true, has_bar = false, all_qbar = true, has_qbar = false;
	bool		uncond_reach = false, sub_excused = false;
	const bool	is_union_all = q->setOperations != NULL && sift_cte_union_all(q->setOperations) &&
							   q->limitCount == NULL && q->limitOffset == NULL;
	List	   *rconds;
	List	   *local_mat_deps = NIL;
	List	   *lat_raising_rtis = NIL;
	List	   *read_ctes = NIL;
	List	   *mat_bar_ctes = NIL;
	Bitmapset  *uncond_reach_rtis = NULL,
			   *child_uncond_rtis = NULL,
			   *read_reach_rtis = NULL,
			   *all_read_rtis = NULL,
			   *read_rtis = NULL,
			   *raising_readers = NULL;
	const ReaderCols guaranteed = outputs.guaranteed, possible = outputs.possible;
	VisitedNode *vnode;
	SublinkWalk sw;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	*uncond_reach_out = false;
	if (mat_deps_out != NULL)
		*mat_deps_out = NIL;
	if (rw->aborted)
		return (*raises_out = READER_RAISES, *reads_out = true, *bar_out = false, *qbar_out = false, true);
	vnode = walk_visited(rw, q, outputs, whole, uncond);
	if (vnode->done)
	{
		rw->copies = Min(rw->copies + vnode->copies, rw->max_copies + 1);
		*uncond_reach_out = vnode->uncond_reaches;
		if (mat_deps_out != NULL)
			*mat_deps_out = list_copy(vnode->mat_deps);
		return (*raises_out = vnode->raises, *reads_out = vnode->reads, *bar_out = vnode->bar, *qbar_out = vnode->qbar, vnode->uncovered);
	}
	if (++rw->steps > rw->max_steps)
		return (rw->aborted = rw->other_raises = true, *raises_out = READER_RAISES, *reads_out = true, rw->all_covered = *bar_out = *qbar_out = false, true);
	if ((f = sift_cte_folded_query_cached(rw->folded_cache, q)) == NULL)
		return (rw->other_raises = true, *raises_out = READER_RAISES, *reads_out = true, rw->all_covered = *bar_out = *qbar_out = false, true);
	rt_flags = palloc0(nrtable + 1);
	rconds = f->jointree != NULL ? sift_cte_reader_conds(f) : NIL;
	const bool	grouped_bounds = sift_cte_grouped_bounds_ok(q);
	const bool	no_where_conds = f->jointree != NULL && rconds == NIL && !sift_cte_planner_replaces(f->havingQual, NULL);
	{
		const bool	local_base = no_where_conds && ((q->limitCount == NULL && q->limitOffset == NULL) || grouped_bounds);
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
		sift_cte_setop_props(q->setOperations, (whole ? RT_WHOLE : 0) | (q->limitCount == NULL && q->limitOffset == NULL ? (uncond ? RT_UNCOND : 0) | RT_LOCAL_UNCOND_W : 0), rt_flags, nrtable);
	else if (f->jointree != NULL)
	{
		const List *from = f->jointree->fromlist;

		if (list_length(from) == 1 && IsA(linitial(from), JoinExpr) && linitial_node(JoinExpr, from)->jointype == JOIN_FULL)
			full_join = linitial_node(JoinExpr, from);
		full_join_leaves = sift_cte_full_join_leaves(f, full_join);
		if (f->jointree->quals == NULL)
			from_props(f, rw->stack, (const Node *) f->jointree, q_flags, rt_flags, nrtable, rw);
		else if (uncond && !sift_cte_window_subquery_props(q, f, rw->stack, whole, rt_flags, nrtable, rw->folded_cache,
														rw->check_join_order ? &post_join_filter : NULL))
		{
			full_join_merged_nonnull_props(q, f, rw->stack, full_join, full_join_leaves, whole, rt_flags, nrtable, rw);
			sift_cte_mat_barrier_props(q, f, rw->stack, rw->owner, rw->name, whole, rt_flags, nrtable, &rw->mat_barriers);
		}
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		ReaderRaise child_raises = READER_QUIET;
		bool		child_reads = false, child_bar = false, child_qbar = false, child_uncond_reach = false;
		CommonTableExpr *mcte = NULL;
		List	   *stack = rw->stack;
		List	   *child_mat_deps = NIL;

		rti++;
		if (rw->aborted)
			break;
		if (rte->rtekind == RTE_CTE && strcmp(rte->ctename, rw->name) == 0 && rte->ctelevelsup < (Index) list_length(rw->stack) &&
			list_nth(rw->stack, rte->ctelevelsup) == rw->owner)
		{
			Bitmapset  *cols = rw->evaluate_all ? sift_cte_reader_covers_cols(f, rti, guaranteed.all, guaranteed.cols, whole, rw->raising, rw->folded)
												: sift_cte_reader_takes_cols(f, rti, guaranteed.all, guaranteed.cols, rw->raising);
			const bool	u = (rt_flags[rti] & RT_UNCOND) != 0;
			const bool	w = (rt_flags[rti] & RT_WHOLE) != 0;
			const List *from = f->jointree != NULL ? f->jointree->fromlist : NIL;
			const bool	whole_reader = w && f->jointree != NULL && rconds == NIL &&
				((q->limitCount == NULL && q->limitOffset == NULL) || grouped_bounds) &&
				list_length(from) == 1 && IsA(linitial(from), RangeTblRef) && linitial_node(RangeTblRef, from)->rtindex == (int) rti;

			direct = rti;
			reads = rtable_reads = true;
			rw->copies = Min(rw->copies + 1, rw->max_copies + 1);
			rw->rest_whole &= whole_reader || post_srf_whole_reader(q, f, rti, whole, grouped_bounds, rconds, rw);
			rw->rest_uncond |= u && whole_reader;
			rw->all_uncond &= u;
			if (!list_member_ptr(rw->seen, rte))
			{
				rw->readers++;
				rw->seen = lappend(rw->seen, rte);
				sift_cte_note_exact_reader(q, rw->stack, rw->readers,
										   &rw->exact_union_owner, &rw->exact_union_arms, &rw->exact_mixed_readers);
			}
			if (!bms_is_subset(rw->raising, cols))
			{
				bool		rall = false;
				Bitmapset  *read = sift_cte_child_cols_read(f, rti, possible.all, possible.cols, &rall, rw->folded_cache, false);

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
			child_uncond_rtis = bms_add_member(child_uncond_rtis, rti);
			if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
				read_reach_rtis = bms_add_member(read_reach_rtis, rti);
			all_read_rtis = bms_add_member(all_read_rtis, rti);
			bms_free(cols);
		}
		else if (rte->rtekind == RTE_SUBQUERY || ((mcte = cte_target(rte, rw)) != NULL && sift_cte_inlined(mcte)))
		{
			const bool	setop = rte->rtekind == RTE_SUBQUERY && q->setOperations != NULL;
			List	   *trimmed = mcte != NULL ? list_copy_tail(stack, rte->ctelevelsup) : stack;
			ReaderOutputs child = setop ? outputs : child_outputs(f, rti, outputs, rw);

			if (setop && !sift_cte_union_all(q->setOperations))
				child.guaranteed.all = child.possible.all = true;
			rw->stack = trimmed;
			uncovered |= walk_level(mcte != NULL ? castNode(Query, mcte->ctequery) : rte->subquery, child, (rt_flags[rti] & RT_WHOLE) != 0,
									(rt_flags[rti] & RT_UNCOND) != 0, rw, &child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach,
									&child_mat_deps);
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
			if (child_uncond_reach)
				child_uncond_rtis = bms_add_member(child_uncond_rtis, rti);
			if (child_reads)
			{
				all_read_rtis = bms_add_member(all_read_rtis, rti);
				if (sift_cte_rel_unnullable_in_from((const Node *) f->jointree, rti))
					read_reach_rtis = bms_add_member(read_reach_rtis, rti);
			}
		}
		else if (mcte != NULL && !mcte->cterecursive)
		{
			if (rt_flags[rti] & RT_UNCOND)
				rw->uncond_ctes = list_append_unique_ptr(rw->uncond_ctes, mcte);
			if (rt_flags[rti] & RT_LOCAL_UNCOND_W)
				local_mat_deps = list_append_unique_ptr(local_mat_deps, mcte);
		}
		list_free(child_mat_deps);
		if (child_raises == READER_RAISES && !child_reads)
		{
			if (is_union_all && rte->rtekind == RTE_SUBQUERY)
				union_sib_raises = true;
			else if ((((rw->where_raises && rw->raising == NULL && !rw->rest_raises && uncond) || rw->quiet_body) &&
					  q->limitCount == NULL && q->limitOffset == NULL &&
					  q->setOperations == NULL && q->rowMarks == NIL &&
					  rte->rtekind == RTE_SUBQUERY && rte->lateral))
				lat_raising_rtis = lappend_int(lat_raising_rtis, rti);
			else if (rw->quiet_body && sift_cte_independent_agg_branch(f, stack, rte, mcte, rti, rt_flags[rti], full_join_leaves))
				independent_rtis = bms_add_member(independent_rtis, rti);
			else
				sub_unexcused = true;
		}
		else
			sub_raises |= child_raises == READER_RAISES;
		sub_excused |= child_raises == READER_RAISES_EXCUSED;
		if (child_reads)
		{
			if (child_raises != READER_QUIET)
				raising_readers = bms_add_member(raising_readers, rti);
			if (child_raises == READER_RAISES_EXCUSED)
				excused_readers = bms_add_member(excused_readers, rti);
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
		ReaderRaise child_raises = READER_QUIET;
		bool		child_reads = false, child_bar = false, child_qbar = false, child_uncond_reach = false;
		List	   *child_mat_deps = NIL;

		if (rw->aborted)
			break;
		if (cte->cterefcount > 0 && !sift_cte_inlined(cte) && !(q == rw->owner && strcmp(cte->ctename, rw->name) == 0))
		{
			const bool	cte_uncond = !cte->cterecursive && list_member_ptr(rw->uncond_ctes, cte);

			uncovered |= walk_level(castNode(Query, cte->ctequery), (ReaderOutputs) {{NULL, true}, {NULL, true}}, true, cte_uncond, rw,
									&child_raises, &child_reads, &child_bar, &child_qbar, &child_uncond_reach, &child_mat_deps);
			if (child_raises == READER_RAISES && !child_reads)
			{
				if (is_union_all && !sift_cte_ref_in_reading(q, cte->ctename, read_rtis, read_ctes))
					union_sib_raises = true;
				else
					cte_unexcused = true;
			}
			else
				sub_raises |= child_raises == READER_RAISES;
			sub_excused |= child_raises == READER_RAISES_EXCUSED;
			if (child_reads)
			{
				const bool	mat_bar = cte_uncond && child_bar;
				const bool	mat_qbar = cte_uncond && child_qbar;

				read_ctes = lappend(read_ctes, cte);
				if (mat_bar)
					mat_bar_ctes = lappend(mat_bar_ctes, cte);
				all_bar &= mat_bar;
				has_bar |= mat_bar;
				all_qbar &= mat_qbar;
				has_qbar |= mat_qbar;
			}
			reads |= child_reads;
			if (rw->where_raises && child_reads && cte_uncond)
				rw->materialized_readers = list_append_unique_ptr(rw->materialized_readers, cte);
			if (child_uncond_reach)
				rw->uncond_reach_ctes = list_append_unique_ptr(rw->uncond_reach_ctes, cte);
			if (child_mat_deps != NIL)
			{
				rw->mat_edge_ctes = lappend(rw->mat_edge_ctes, cte);
				rw->mat_edge_deps = lappend(rw->mat_edge_deps, child_mat_deps);
			}
		}
	}
	if (q->setOperations == NULL && f->jointree != NULL && (q_flags & RT_LOCAL_UNCOND_W) &&
		!bms_is_empty(child_uncond_rtis) && sift_cte_from_covers_uncond((const Node *) f->jointree, child_uncond_rtis))
	{
		uncond_reach = true;
		if (uncond && rw->where_raises)
			rw->where_covered = true;
	}
	if (!rw->aborted)
	{
		const bool	skip_tlist = !direct && !uncovered && all_bar && has_bar;
		bool		pre_scan_raises = true;
		bool		own_unexcused = false, quiet_barrier;
		CommonTableExpr *post_mat_barrier = NULL;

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
		sub_raises |= sw.raises == READER_RAISES;
		sub_excused |= sw.raises == READER_RAISES_EXCUSED;
		if (sw.raises == READER_RAISES && !list_member_ptr(rw->safe_queries, q))
			sub_unexcused = true;
		reads |= sw.reads;
		all_bar &= !sw.reads;
		all_qbar &= !sw.reads;
		if (reads && skip_tlist && !sw.reads && sw.raises == READER_QUIET && mat_bar_ctes != NIL)
		{
			CommonTableExpr *mbar = sift_cte_query_mat_barrier(q, f, rw->stack, rw->owner, rw->name);

			if (mbar != NULL && list_member_ptr(mat_bar_ctes, mbar))
			{
				post_mat_barrier = mbar;
				rw->mat_barriers = list_append_unique_ptr(rw->mat_barriers, mbar);
				sub_unexcused = false;
			}
		}
		sub_unexcused |= cte_unexcused;
		quiet_barrier = rw->quiet_body && ((!rtable_reads && !sw.reads) || (!direct && all_qbar && has_qbar));
		rw->full_join_order_needed |= reads && post_join_filter;
		own_raises = !(reads && post_join_filter) && !list_member_ptr(rw->safe_queries, q) &&
			query_own_raises(f, direct, (direct && !uncovered && rw->rest_raises) || rw->quiet_body,
							 skip_tlist && !sw.reads, &pre_scan_raises, rw);
		if (skip_tlist && !sw.reads && mat_bar_ctes != NIL && !own_raises)
			rw->mat_barriers = list_concat_unique_ptr(rw->mat_barriers, mat_bar_ctes);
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
			const bool	exact_fold = rw->exact_where && !rw->exact_mixed_readers &&
				(rw->exact_union_owner == NULL || rw->exact_union_arms == rw->cte_refcount);
			const bool	grouped_stage_ok = uncond && grouped_bounds && !agg_query_sorts_raise(f);
			const bool	where_only = rw->where_raises && rw->raising == NULL && !rw->rest_raises &&
				(uncond || exact_fold) && f->jointree != NULL &&
				(f->havingQual == NULL || grouped_stage_ok) && (f->sortClause == NIL || grouped_stage_ok) &&
				(f->jointree->quals == NULL || !agg_query_qual_may_raise(f, f->jointree->quals) || exact_fold);
			const bool	plain_mat_reader = !reads && no_where_conds && list_length(local_mat_deps) == 1 &&
				list_length(f->jointree->fromlist) == 1 && IsA(linitial(f->jointree->fromlist), RangeTblRef);

			bool		where_float_fold = false;

			if (((reads && (rw->quiet_body || where_only)) || (where_only && (plain_mat_reader || exact_fold))) &&
				sift_cte_quiet_own_raises_ok(q, f, uncond, rw->where_raises, exact_fold, read_reach_rtis,
													  all_read_rtis, rw->inline_dimension, rw->stack, rw->parents_top_first, rw->owner,
													  rw->body, rw->name, rw->safe_queries,
													  &rw->fence_rtes, &rw->deferred_fence_rtes, &where_float_fold))
			{
				if (exact_fold)
					rw->used_exact_where = true;
				if (where_float_fold && !plain_mat_reader && !exact_fold)
					own_unexcused = true;
				else if (where_float_fold && plain_mat_reader && !exact_fold)
					rw->fold_inputs = list_append_unique_ptr(rw->fold_inputs, linitial(local_mat_deps));
			}
			else if (reads && (quiet_barrier || post_mat_barrier != NULL))
			{
				/* Body is isolated behind a materialized CTE barrier or quiet-body barrier. */
			}
			else if (rw->only_hoist_where && !pre_scan_raises &&
					 ((q->limitCount == NULL && q->limitOffset == NULL) || grouped_bounds) &&
					 (uncond_reach || local_mat_deps != NIL))
			{
				if (!uncond_reach)
					rw->need_uncond_groups = lappend(rw->need_uncond_groups, list_copy(local_mat_deps));
			}
			else if (!reads && !pre_scan_raises && f->hasAggs && f->jointree != NULL &&
					 list_length(f->jointree->fromlist) == 1 && IsA(linitial(f->jointree->fromlist), RangeTblRef))
			{
				const Index drti = linitial_node(RangeTblRef, f->jointree->fromlist)->rtindex;
				CommonTableExpr *mcte = drti >= 1 && drti <= list_length(f->rtable)
					? cte_target(rt_fetch(drti, f->rtable), rw) : NULL;

				if (mcte != NULL && !sift_cte_inlined(mcte) && !mcte->cterecursive &&
					sift_cte_postagg_mat_dep_ok(f, rw->stack, rw->owner, rw->body, rw->name, rw->where_raises))
					rw->need_uncond_groups = lappend(rw->need_uncond_groups, list_make1(mcte));
				else
					own_unexcused = true;
			}
			else
				own_unexcused = true;
		}
		const bool	independent_raises = !bms_is_empty(independent_rtis);
		const bool	multi_raises = bms_membership(excused_readers) == BMS_MULTIPLE ||
			bms_membership(independent_rtis) == BMS_MULTIPLE || (sub_excused && (sub_raises || sub_unexcused));
		const bool	competing = independent_raises && (own_raises || sub_raises || sub_excused);
		const bool	unexcused = (own_unexcused || sub_unexcused) && !quiet_barrier;
		const bool	full_order = reads && (multi_raises || competing || unexcused) &&
			(full_join != NULL || (f->jointree != NULL && sift_cte_from_has_full_join((const Node *) f->jointree)));

		if (reads && (full_order || competing || unexcused))
		{
			rw->full_join_order_needed |= full_order;
			if (full_join_leaves == NULL || !rw->quiet_body || own_raises || own_unexcused || sub_raises || sub_unexcused ||
				union_sib_raises || rw->inline_dimension || sw.raises != READER_QUIET ||
				(sub_excused && bms_is_empty(excused_readers)) ||
				!bms_is_subset(excused_readers, full_join_leaves) || !bms_is_subset(independent_rtis, full_join_leaves) ||
				(rt_flags[bms_next_member(full_join_leaves, -1)] & (RT_WHOLE | RT_UNCOND)) != (RT_WHOLE | RT_UNCOND))
				rw->other_raises = true;
		}
		if (!rw->full_join_order_needed && bms_num_members(raising_readers) > 1)
			rw->full_join_order_needed = sift_cte_full_join_reads_both((Node *) f->jointree, raising_readers);
		rw->union_sibling_raises |= union_sib_raises && reads;
		sub_raises |= union_sib_raises;
		vnode->uncovered = uncovered;
		vnode->copies = rw->copies - copies_before;
		vnode->raises = *raises_out = (own_unexcused || sub_raises || sub_unexcused || independent_raises) ? READER_RAISES :
			(own_raises || sub_excused) ? READER_RAISES_EXCUSED : READER_QUIET;
		vnode->reads = *reads_out = reads;
		vnode->bar = *bar_out = reads && !uncovered && !sw.reads &&
			((!direct && all_bar && has_bar) ||
			 ((q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL) && no_where_conds &&
			  ((q->limitCount == NULL && q->limitOffset == NULL) || grouped_bounds) &&
			  q->setOperations == NULL));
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
		uncovered = true, *raises_out = READER_RAISES, *reads_out = true, *bar_out = *qbar_out = false;
	}
	bms_free(uncond_reach_rtis); bms_free(child_uncond_rtis); bms_free(read_reach_rtis); bms_free(all_read_rtis); bms_free(read_rtis);
	bms_free(raising_readers);
	bms_free(full_join_leaves); bms_free(excused_readers); bms_free(independent_rtis);
	list_free(lat_raising_rtis);
	list_free(read_ctes);
	list_free(mat_bar_ctes);
	list_free(rconds);
	rw->stack = list_delete_first(rw->stack);
	pfree(rt_flags);
	return uncovered;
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
			list_free(n->stack); bms_free(unconstify(Bitmapset *, n->outputs.guaranteed.cols));
			bms_free(unconstify(Bitmapset *, n->outputs.possible.cols)); list_free(n->mat_deps); pfree(n);
		}
	hash_destroy(visited);
}

static bool
try_readers(Query *top, const CommonTableExpr *cte, ReadWalk rw, bool *serial_append_needed, int *copies_out, bool *full_join_order_needed,
			List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	HASHCTL		vctl = {.keysize = sizeof(VisitedKey),.entrysize = sizeof(VisitedBucket),.hcxt = CurrentMemoryContext};
	ReaderRaise any_raises = READER_QUIET;
	bool		any_reads = false, any_bar = false, any_qbar = false, any_uncond_reach = false, ok;

	rw.visited = hash_create("sift cte visited cache", 64, &vctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	walk_level(top, (ReaderOutputs) {{NULL, true}, {NULL, true}}, true, true, &rw, &any_raises, &any_reads, &any_bar, &any_qbar, &any_uncond_reach, NULL);
	ok = !rw.aborted && (rw.max_copies == 0 || rw.copies <= rw.max_copies) && !rw.other_raises &&
		(rw.exact_where || !rw.full_join_order_needed || full_join_order_needed != NULL) &&
		(!rw.used_exact_where || (!rw.exact_mixed_readers && (rw.exact_union_owner == NULL || rw.exact_union_arms == cte->cterefcount))) &&
		(rw.quiet_body ||
		 (rw.readers == cte->cterefcount &&
		  (!rw.where_raises || rw.where_covered || rw.used_exact_where) &&
		  (!rw.rest_raises || rw.rest_uncond) &&
		  (!rw.union_sibling_raises || (rw.all_covered && rw.rest_whole && rw.all_uncond)) &&
		  (rw.all_covered || bms_is_subset(rw.raising, rw.covered)) &&
		  sift_cte_resolve_uncond_reach_ctes(rw.uncond_reach_ctes, rw.mat_edge_ctes, rw.mat_edge_deps, rw.need_uncond_groups, &rw.mat_barriers)));
	foreach_ptr(CommonTableExpr, source, rw.fold_inputs)
		ok &= list_member_ptr(rw.materialized_readers, source);
	if (ok && copies_out != NULL)
		*copies_out = rw.copies;
	if (ok && serial_append_needed != NULL)
		*serial_append_needed = !rw.quiet_body && rw.union_sibling_raises;
	if (ok && full_join_order_needed != NULL)
		*full_join_order_needed |= !rw.exact_where && rw.full_join_order_needed;
	if (ok && mat_barriers_out != NULL && !rw.quiet_body && !rw.exact_where)
	{
		foreach_ptr(CommonTableExpr, source, rw.fold_inputs)
			rw.mat_barriers = list_append_unique_ptr(rw.mat_barriers, source);
		*mat_barriers_out = rw.mat_barriers;
	}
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
	free_visited_cache(rw.visited); list_free(rw.seen);
	list_free(rw.uncond_ctes); list_free(rw.uncond_reach_ctes); list_free(rw.mat_edge_ctes);
	list_free(rw.materialized_readers); list_free(rw.fold_inputs);
	sift_cte_free_list_of_lists(rw.mat_edge_deps); sift_cte_free_list_of_lists(rw.need_uncond_groups);
	bms_free(rw.covered);
	return ok;
}

bool
sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, struct HTAB *folded_cache, SiftCteReaders proof, int max_copies, int *copies_out, const List *safe_queries, bool force_where_raises, bool *serial_append_needed, bool *full_join_order_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	const Query *body = castNode(Query, cte->ctequery);
	List	   *ancestors = sift_cte_ancestors(top, owner);
	List	   *parents_top_first = sift_cte_parents_top_first(ancestors);
	CteBodyRaises raises = {0};
	ReadWalk	rw = {.owner = owner,.body = body,.name = cte->ctename,.safe_queries = safe_queries,.parents_top_first = parents_top_first,
		.max_copies = max_copies,.inline_dimension = proof == SIFT_CTE_READERS_DIMENSION,.all_covered = true,.all_uncond = true,.rest_whole = true};
	bool		ok = sift_cte_check_body(top, owner, cte, ancestors, parents_top_first, safe_queries, force_where_raises, &raises);

	list_free(ancestors);
	if (ok)
	{
		rw.raising = raises.raising;
		rw.folded = raises.folded;
		rw.check_join_order = full_join_order_needed != NULL && !raises.where;
		rw.rest_raises = raises.rest;
		rw.where_raises = raises.where;
		rw.exact_where = raises.exact_where;
		rw.cte_refcount = cte->cterefcount;
		rw.quiet_body = raises.raising == NULL && !raises.where && !raises.rest;
		rw.only_hoist_where = raises.only_hoist_where;
		rw.max_steps = (uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS);
		rw.folded_cache = folded_cache;
		ok = (rw.quiet_body || (!rw.inline_dimension && !sift_cte_drops_rows((Node *) owner, body))) &&
			try_readers(top, cte, rw, serial_append_needed, copies_out, full_join_order_needed, mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out);
		if (!ok && (proof == SIFT_CTE_READERS_TAKE_OR_EVALUATE || proof == SIFT_CTE_READERS_UNION))
		{
			rw.evaluate_all = true;
			ok = try_readers(top, cte, rw, serial_append_needed, copies_out, full_join_order_needed, mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out);
		}
	}
	list_free(parents_top_first);
	bms_free(raises.raising); bms_free(raises.folded);
	return ok;
}
