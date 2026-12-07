/*
 * agg/plan/cte_read_eval.c - query folding, column-read extraction, and row-preservation checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "utils/fmgrprotos.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"
#include "core/subxact.h"

typedef struct FoldConstsCtx
{
	Node	   *n;
	Node	   *out;
} FoldConstsCtx;

static void
fold_consts_cb(void *arg)
{
	FoldConstsCtx *ctx = arg;

	ctx->out = eval_const_expressions(NULL, ctx->n);
}

/*
 * n with its constants folded as the planner folds them, in a subtransaction: an outer branch PostgreSQL drops before it folds this level (CASE WHEN false, false AND) may hold an
 * expression whose folding raises (a constant division by zero, a SQL function that does not parse). False when folding raised
 */
bool
sift_cte_fold_consts(Node *n, Node **out)
{
	FoldConstsCtx ctx = {.n = n,.out = n};
	ErrorData  *e;

	*out = n;
	if (n == NULL)
		return true;
	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(fold_consts_cb, &ctx, NULL, NULL, 0);
	if (e != NULL)
	{
		FreeErrorData(e);
		return false;
	}
	*out = ctx.out;
	return true;
}

/* q with its outputs, WHERE and HAVING folded (sift_cte_fold_consts), the parts the planner keeps of them; NULL when folding raised */
Query *
sift_cte_folded_query(const Query *q)
{
	Query	   *f;
	List	   *parts;

	if (!sift_cte_fold_consts((Node *) list_make3(q->targetList, q->jointree->quals, q->havingQual), (Node **) &parts))
		return NULL;
	f = palloc(sizeof(Query));
	*f = *q;
	f->targetList = linitial(parts);
	f->jointree = makeFromExpr(q->jointree->fromlist, lsecond(parts));
	f->havingQual = lthird(parts);
	return f;
}

typedef struct ColRefs
{
	Index		varno;
	int			depth;
	List	   *qstack;
	bool		all;
	Bitmapset  *cols;
} ColRefs;

static bool
col_refs_walker(Node *n, ColRefs *c)
{
	bool		r;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == c->varno && v->varlevelsup == c->depth)
		{
			if (v->varattno <= 0)
				c->all = true;
			else
				c->cols = bms_add_member(c->cols, v->varattno);
			return false;
		}
		if ((int) v->varlevelsup < list_length(c->qstack))
		{
			const Query *vq = list_nth_node(Query, c->qstack, v->varlevelsup);
			const RangeTblEntry *rte = v->varno >= 1 && v->varno <= list_length(vq->rtable) ? rt_fetch(v->varno, vq->rtable) : NULL;

			if (rte != NULL && rte->rtekind == RTE_JOIN)
			{
				const int	saved_depth = c->depth;
				List	   *saved_qstack = c->qstack;
				List	   *sliced = v->varlevelsup > 0 ? list_copy_tail(saved_qstack, v->varlevelsup) : saved_qstack;

				if (v->varattno < 0 || v->varattno > list_length(rte->joinaliasvars))
				{
					if (sliced != saved_qstack)
						list_free(sliced);
					c->all = true;
					return false;
				}
				c->depth -= v->varlevelsup;
				c->qstack = sliced;
				r = col_refs_walker(v->varattno == 0 ? (Node *) rte->joinaliasvars : list_nth(rte->joinaliasvars, v->varattno - 1), c);
				c->qstack = saved_qstack;
				c->depth = saved_depth;
				if (sliced != saved_qstack)
					list_free(sliced);
				return r;
			}
		}
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, col_refs_walker, c);
	c->depth++;
	c->qstack = lcons(n, c->qstack);
	r = query_tree_walker((Query *) n, col_refs_walker, c, QTW_IGNORE_JOINALIASES);
	c->qstack = list_delete_first(c->qstack);
	c->depth--;
	return r;
}

/* the output columns of the subquery at rti that q reads in the parts of it the planner keeps (*all_out: the whole row) */
Bitmapset *
sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out)
{
	ColRefs		c = {.varno = rti,.qstack = list_make1(q)};
	Query		rest = *q;

	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used))
			col_refs_walker((Node *) te->expr, &c);
	rest.targetList = NIL;
	query_tree_walker(&rest, col_refs_walker, &c, QTW_IGNORE_JOINALIASES);
	list_free(c.qstack);
	*all_out = c.all;
	return c.cols;
}

bool
sift_cte_union_all(const Node *n)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;

	return IsA(n, RangeTblRef) || (s->op == SETOP_UNION && s->all && sift_cte_union_all(s->larg) && sift_cte_union_all(s->rarg));
}

static bool
is_col(const Node *e, Index rti, AttrNumber col)
{
	return IsA(e, Var) && ((const Var *) e)->varno == rti && ((const Var *) e)->varattno == col && ((const Var *) e)->varlevelsup == 0;
}

typedef struct AggArg
{
	Index		rti;
	AttrNumber	col;
} AggArg;

/* an aggregate of this level without FILTER that has the column as an argument */
static bool
agg_arg_walker(Node *n, AggArg *a)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup == 0 && ((Aggref *) n)->aggfilter == NULL)
		foreach_node(TargetEntry, arg, ((Aggref *) n)->args)
			if (is_col((Node *) arg->expr, a->rti, a->col))
				return true;
	return !IsA(n, Query) && expression_tree_walker(n, agg_arg_walker, a);
}

bool
sift_cte_col_evaluated(const Query *q, Index rti, AttrNumber col, bool all, const Bitmapset *used)
{
	AggArg		a = {rti, col};

	foreach_node(SortGroupClause, sgc, q->groupClause)
		if (is_col((Node *) get_sortgroupclause_expr(sgc, q->targetList), rti, col))
			return true;
	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used) && agg_arg_walker((Node *) te->expr, &a))
			return true;
	return agg_arg_walker(q->havingQual, &a);
}

/* a node PostgreSQL may replace by a value at planning: a parameter of a custom plan, or a sub-select it pulls up into a join */
bool
sift_cte_planner_replaces(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Param) || IsA(n, SubLink) || expression_tree_walker(n, sift_cte_planner_replaces, cx);
}

/* the conditions of the reader (folded_query) on its rows: its WHERE, and the parts of its HAVING without an aggregate, which PostgreSQL moves to its WHERE */
List *
sift_cte_reader_conds(const Query *q)
{
	List	   *conds = list_copy(make_ands_implicit((Expr *) q->jointree->quals));

	foreach_ptr(Node, clause, make_ands_implicit((Expr *) q->havingQual))
		if (!contain_agg_clause(clause))
			conds = lappend(conds, clause);
	return conds;
}

/*
 * every condition of the reader (folded_query) reads aggregate columns of the body (folded) and nothing else: PostgreSQL pushes it into the body's HAVING, where
 * it drops groups, not the rows the body folds. A condition it would fold away, or turn into one on a group key, would drop the rows before the body folds them
 */
bool
sift_cte_conds_on_folded(List *conds, Index rti, const Bitmapset *folded)
{
	foreach_ptr(Node, cond, conds)
	{
		ColRefs		c = {.varno = rti};

		col_refs_walker(cond, &c);
		if (c.all || bms_is_empty(c.cols) || !bms_is_subset(c.cols, folded) || sift_cte_planner_replaces(cond, NULL))
			return false;
	}
	return true;
}

/* the query passes on every row it reads: no condition, join or limit, and no HAVING without an aggregate once folded (PostgreSQL makes those a WHERE) */
static bool
keeps_rows(const Query *q)
{
	const FromExpr *from = q->jointree;
	Node	   *having;

	if (q->limitCount != NULL || q->limitOffset != NULL ||
		(from != NULL && (from->quals != NULL || list_length(from->fromlist) > 1 || (from->fromlist != NIL && !IsA(linitial(from->fromlist), RangeTblRef)))) ||
		!sift_cte_fold_consts(q->havingQual, &having) || sift_cte_planner_replaces(having, NULL))
		return false;
	foreach_ptr(Node, clause, make_ands_implicit((Expr *) having))
		if (!contain_agg_clause(clause))
			return false;
	return true;
}

/* a sub-select PostgreSQL stops reading at the first row that decides it: EXISTS, ANY and ALL */
static bool
stops_early(const Node *n)
{
	return IsA(n, SubLink) && (((const SubLink *) n)->subLinkType == EXISTS_SUBLINK || ((const SubLink *) n)->subLinkType == ANY_SUBLINK ||
							   ((const SubLink *) n)->subLinkType == ALL_SUBLINK);
}

/* a query of the tree, the body aside, drops some of the rows it reads */
bool
sift_cte_drops_rows(Node *n, const Query *body)
{
	if (n == NULL || n == (const Node *) body)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (stops_early(n))
		return true;
	if (!IsA(n, Query))
		return expression_tree_walker(n, sift_cte_drops_rows, (void *) body);
	return !keeps_rows((Query *) n) || query_tree_walker((Query *) n, sift_cte_drops_rows, (void *) body, QTW_IGNORE_JOINALIASES);
}

static bool
float_arith_node_ok(Node *n, Query *q)
{
	if (n == NULL)
		return true;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Const))
		return true;
	if (IsA(n, List))
	{
		foreach_ptr(Node, item, (List *) n)
			if (!float_arith_node_ok(item, q))
				return false;
		return true;
	}
	if (IsA(n, TargetEntry))
		return float_arith_node_ok((Node *) ((const TargetEntry *) n)->expr, q);
	if (IsA(n, FuncExpr) || IsA(n, OpExpr))
	{
		Oid			fid = IsA(n, FuncExpr) ? ((FuncExpr *) n)->funcid : InvalidOid;
		List	   *args = IsA(n, FuncExpr) ? ((FuncExpr *) n)->args : ((OpExpr *) n)->args;

		if (IsA(n, OpExpr))
		{
			set_opfuncid((OpExpr *) n);
			fid = ((OpExpr *) n)->opfuncid;
		}
		switch (fid)
		{
			case F_FLOAT4PL: case F_FLOAT4MI: case F_FLOAT4MUL:
			case F_FLOAT8PL: case F_FLOAT8MI: case F_FLOAT8MUL:
			case F_FLOAT48PL: case F_FLOAT48MI: case F_FLOAT48MUL:
			case F_FLOAT84PL: case F_FLOAT84MI: case F_FLOAT84MUL:
			case F_FLOAT4_INT2: case F_FLOAT4_INT4: case F_FLOAT4_INT8:
			case F_FLOAT8_INT2: case F_FLOAT8_INT4: case F_FLOAT8_INT8:
			case F_FLOAT8_FLOAT4:
				return float_arith_node_ok((Node *) args, q);
			default:
				return !agg_query_expr_may_raise(q, n);
		}
	}
	return !agg_query_expr_may_raise(q, n);
}

bool
sift_cte_float_agg_ok(const Aggref *a, Query *q)
{
	return a->aggkind == AGGKIND_NORMAL &&
		!agg_sort_raises(a->aggorder, a->args) && !agg_sort_raises(a->aggdistinct, a->args) &&
		(a->aggfnoid == F_SUM_FLOAT4 || a->aggfnoid == F_SUM_FLOAT8 ||
		 a->aggfnoid == F_AVG_FLOAT4 || a->aggfnoid == F_AVG_FLOAT8) &&
		float_arith_node_ok((Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter), q);
}

static bool
attno_in_all_window_partitions(AttrNumber attno, const Query *sub)
{
	const TargetEntry *te = attno > 0 ? get_tle_by_resno(sub->targetList, attno) : NULL;

	if (te == NULL || te->resjunk)
		return false;
	foreach_node(WindowClause, wc, sub->windowClause)
	{
		bool		in_part = false;

		foreach_node(SortGroupClause, sgc, wc->partitionClause)
			if ((te->ressortgroupref != 0 && sgc->tleSortGroupRef == te->ressortgroupref) ||
				equal(te->expr, get_sortgroupclause_expr(sgc, sub->targetList)))
			{
				in_part = true;
				break;
			}
		if (!in_part)
			return false;
	}
	return true;
}

static bool
map_var_to_win_cols(const Var *v, const Query *const *wraps, const Index *wrap_rtis, int from_wrap, int nwrap, Bitmapset **out)
{
	Bitmapset  *cur;

	if (v->varattno <= 0)
		return false;
	cur = bms_make_singleton(v->varattno);
	for (int i = from_wrap; i < nwrap; i++)
	{
		Bitmapset  *next = NULL;
		int			att = -1;

		while ((att = bms_next_member(cur, att)) >= 0)
		{
			const TargetEntry *te = get_tle_by_resno(wraps[i]->targetList, (AttrNumber) att);
			List	   *vars;

			if (te == NULL || te->resjunk ||
				contain_volatile_functions((Node *) te->expr) ||
				sift_cte_planner_replaces((Node *) te->expr, NULL) ||
				agg_node_has_outer_ref((Node *) te->expr, 0))
				return (bms_free(cur), bms_free(next), false);
			vars = pull_var_clause((Node *) te->expr, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
			if (vars == NIL)
				return (bms_free(cur), bms_free(next), false);
			foreach_node(Var, wv, vars)
			{
				if (wv->varlevelsup != 0 || wv->varno != wrap_rtis[i] || wv->varattno <= 0)
					return (list_free(vars), bms_free(cur), bms_free(next), false);
				next = bms_add_member(next, wv->varattno);
			}
			list_free(vars);
		}
		bms_free(cur);
		cur = next;
	}
	*out = cur;
	return true;
}

bool
sift_cte_window_quals_status(Node *quals, Index rti, const Query *const *wraps, const Index *wrap_rtis,
							 int from_wrap, int nwrap, const Query *win_sub, bool *any_pushable)
{
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		List	   *vars;
		bool		c_push = true;

		if (IsA(c, Const))
			continue;
		vars = pull_var_clause(c, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
		if (vars == NIL)
			return false;
		foreach_node(Var, v, vars)
		{
			Bitmapset  *win_atts = NULL;
			int			att = -1;

			if (v->varlevelsup != 0 || v->varno != rti ||
				!map_var_to_win_cols(v, wraps, wrap_rtis, from_wrap, nwrap, &win_atts))
				return (list_free(vars), false);
			while ((att = bms_next_member(win_atts, att)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(win_sub->targetList, (AttrNumber) att);

				if (te == NULL || te->resjunk || contain_window_function((Node *) te->expr))
					return (bms_free(win_atts), list_free(vars), false);
				c_push &= attno_in_all_window_partitions((AttrNumber) att, win_sub);
			}
			bms_free(win_atts);
		}
		list_free(vars);
		*any_pushable |= c_push;
	}
	return true;
}

static bool
coalesce_covers_both(const CoalesceExpr *ce, Relids lrels, Relids rrels)
{
	bool		has_l = false, has_r = false;

	if (contain_volatile_functions((Node *) ce) || sift_cte_planner_replaces((Node *) ce, NULL) || agg_node_has_outer_ref((Node *) ce, 0))
		return false;
	foreach_ptr(Node, a, ce->args)
	{
		const Var  *v;

		while (a != NULL && IsA(a, RelabelType))
			a = (Node *) ((const RelabelType *) a)->arg;
		if (a == NULL || !IsA(a, Var))
			return false;
		v = (const Var *) a;
		if (v->varlevelsup != 0 || v->varattno <= 0)
			return false;
		if (bms_is_member(v->varno, lrels))
			has_l = true;
		else if (bms_is_member(v->varno, rrels))
			has_r = true;
		else
			return false;
	}
	return has_l && has_r;
}

bool
sift_cte_full_join_merged_nonnull_ok(const Query *q, const Query *f, const JoinExpr *j)
{
	const RangeTblEntry *rte;
	Relids		lrels, rrels;
	bool		ok = true;

	if (j->jointype != JOIN_FULL || j->rtindex < 1 || j->rtindex > list_length(f->rtable))
		return false;
	rte = rt_fetch(j->rtindex, f->rtable);
	if (rte->rtekind != RTE_JOIN || rte->jointype != JOIN_FULL ||
		agg_node_has_outer_ref(f->jointree->quals, 0) || sift_cte_planner_replaces(f->jointree->quals, NULL) ||
		contain_volatile_functions(f->jointree->quals) || agg_query_expr_may_raise(unconstify(Query *, f), f->jointree->quals) ||
		(j->quals != NULL && (agg_node_has_outer_ref(j->quals, 0) || sift_cte_planner_replaces(j->quals, NULL) || contain_volatile_functions(j->quals))))
		return false;
	lrels = get_relids_in_jointree(j->larg, true, true);
	rrels = get_relids_in_jointree(j->rarg, true, true);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) f->jointree->quals))
	{
		Node	   *arg = IsA(c, NullTest) ? (Node *) ((const NullTest *) c)->arg : NULL;

		if (IsA(c, Const) && !((const Const *) c)->constisnull && DatumGetBool(((const Const *) c)->constvalue))
			continue;
		if (!IsA(c, NullTest) || ((const NullTest *) c)->nulltesttype != IS_NOT_NULL || ((const NullTest *) c)->argisrow)
		{ ok = false; break; }
		while (arg != NULL && IsA(arg, RelabelType))
			arg = (Node *) ((const RelabelType *) arg)->arg;
		if (arg != NULL && IsA(arg, Var))
		{
			const Var  *v = (const Var *) arg;

			arg = (v->varlevelsup == 0 && v->varno == j->rtindex && v->varattno >= 1 && v->varattno <= list_length(rte->joinaliasvars))
				? (Node *) list_nth(rte->joinaliasvars, v->varattno - 1) : NULL;
		}
		if (arg == NULL || !IsA(arg, CoalesceExpr) || !coalesce_covers_both((const CoalesceExpr *) arg, lrels, rrels))
		{ ok = false; break; }
	}
	bms_free(lrels); bms_free(rrels);
	return ok;
}
