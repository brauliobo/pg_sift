/*
 * agg/plan/cte_read_eval.c - query folding, column-read extraction, and row-preservation checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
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

typedef struct SrfScan
{
	int			count;
	FuncExpr   *series;
	bool		bad;
} SrfScan;

static bool
supported_series_oid(Oid funcid, int nargs)
{
	switch (funcid)
	{
		case F_GENERATE_SERIES_INT4_INT4:
		case F_GENERATE_SERIES_INT8_INT8:
		case F_GENERATE_SERIES_NUMERIC_NUMERIC:
			return nargs == 2;
		case F_GENERATE_SERIES_INT4_INT4_INT4:
		case F_GENERATE_SERIES_INT8_INT8_INT8:
		case F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC:
		case F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL:
		case F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL:
			return nargs == 3;
		default:
			return false;
	}
}

static bool
find_srf_walker(Node *n, SrfScan *s)
{
	if (n == NULL || s->bad)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query) || (IsA(n, OpExpr) && ((const OpExpr *) n)->opretset))
	{
		s->bad = true;
		return true;
	}
	if (IsA(n, FuncExpr) && ((const FuncExpr *) n)->funcretset)
	{
		const FuncExpr *f = (const FuncExpr *) n;

		s->count++;
		if (s->count > 1 || !supported_series_oid(f->funcid, list_length(f->args)))
		{
			s->bad = true;
			return true;
		}
		s->series = unconstify(FuncExpr *, f);
	}
	return expression_tree_walker(n, find_srf_walker, s);
}

typedef struct ValuesSubstCx
{
	Index		rti;
	const List *row;
	bool		ok;
} ValuesSubstCx;

static Node *
subst_values_row_rti(Node *n, ValuesSubstCx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || v->varno != c->rti || v->varattno < 1 || v->varattno > list_length(c->row))
		{
			c->ok = false;
			return NULL;
		}
		return copyObject((Node *) list_nth(c->row, v->varattno - 1));
	}
	return expression_tree_mutator(n, subst_values_row_rti, c);
}

typedef struct ReplacePtrCx
{
	const Node *target;
	Node	   *repl;
} ReplacePtrCx;

static Node *
replace_ptr_mutator(Node *n, ReplacePtrCx *c)
{
	if (n == NULL)
		return NULL;
	if (n == c->target)
		return copyObject(c->repl);
	return expression_tree_mutator(n, replace_ptr_mutator, c);
}

typedef struct SeriesPlCtx
{
	Oid			funcid;
	Datum		stop;
	Datum		step;
} SeriesPlCtx;

static void
series_pl_cb(void *arg)
{
	SeriesPlCtx *c = arg;

	if (c->funcid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL)
		DirectFunctionCall2(timestamp_pl_interval, c->stop, c->step);
	else
		DirectFunctionCall2(timestamptz_pl_interval, c->stop, c->step);
}

static bool
tz_calendar_fn(Oid fid)
{
	switch (fid)
	{
		case F_DATE_TIMESTAMPTZ:
		case F_TIMESTAMPTZ_DATE:
		case F_TIMESTAMPTZ_TIMESTAMP:
		case F_TIMESTAMP_TIMESTAMPTZ:
		case F_DATE_TRUNC_TEXT_TIMESTAMPTZ:
		case F_TIMESTAMPTZ_PL_INTERVAL:
		case F_TIMESTAMPTZ_MI_INTERVAL:
		case F_INTERVAL_PL_TIMESTAMPTZ:
			return true;
		default:
			return false;
	}
}

static bool
tz_calendar_only_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Query) || IsA(n, CaseTestExpr))
		return true;
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;

		if (func_volatile(f->funcid) != PROVOLATILE_IMMUTABLE && !tz_calendar_fn(f->funcid))
			return true;
	}
	else if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Oid	fid = get_opcode(op->opno);

		if (!OidIsValid(fid) || (func_volatile(fid) != PROVOLATILE_IMMUTABLE && !tz_calendar_fn(fid)))
			return true;
	}
	return expression_tree_walker(n, tz_calendar_only_walker, cx);
}

static void
eval_expr_cb(void *arg)
{
	FoldConstsCtx *ctx = arg;
	Expr	   *e = (Expr *) ctx->n;

	ctx->out = (Node *) evaluate_expr(e, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e));
}

static bool
fold_values_expr(Node *n, Node **out)
{
	Node	   *folded;

	if (!sift_cte_fold_consts(n, &folded))
		return false;
	if (folded != NULL && !IsA(folded, Const) && !tz_calendar_only_walker(folded, NULL))
	{
		FoldConstsCtx ctx = {.n = folded, .out = folded};
		ErrorData  *e;

		if (IsParallelWorker() || !IsTransactionState())
			return false;
		e = sift_run_in_subxact(eval_expr_cb, &ctx, NULL, NULL, 0);
		if (e != NULL)
		{
			FreeErrorData(e);
			return false;
		}
		folded = ctx.out;
	}
	*out = folded;
	return true;
}

static bool
eval_series_row(Oid funcid, List *args, bool *nonempty, bool *raises)
{
	const Const *c0, *c1, *c2;

	*nonempty = false;
	*raises = true;
	foreach_ptr(Node, a, args)
		if (!IsA(a, Const))
			return false;
	c0 = linitial_node(Const, args);
	c1 = lsecond_node(Const, args);
	c2 = list_length(args) == 3 ? lthird_node(Const, args) : NULL;
	if (c0->constisnull || c1->constisnull || (c2 != NULL && c2->constisnull))
	{
		*raises = false;
		return true;
	}
	switch (funcid)
	{
		case F_GENERATE_SERIES_INT4_INT4:
		case F_GENERATE_SERIES_INT4_INT4_INT4:
			{
				const int32 start = DatumGetInt32(c0->constvalue);
				const int32 stop = DatumGetInt32(c1->constvalue);
				const int32 step = c2 != NULL ? DatumGetInt32(c2->constvalue) : 1;

				if (step == 0)
					return false;
				*raises = false;
				*nonempty = (step > 0 && start <= stop) || (step < 0 && start >= stop);
				return true;
			}
		case F_GENERATE_SERIES_INT8_INT8:
		case F_GENERATE_SERIES_INT8_INT8_INT8:
			{
				const int64 start = DatumGetInt64(c0->constvalue);
				const int64 stop = DatumGetInt64(c1->constvalue);
				const int64 step = c2 != NULL ? DatumGetInt64(c2->constvalue) : 1;

				if (step == 0)
					return false;
				*raises = false;
				*nonempty = (step > 0 && start <= stop) || (step < 0 && start >= stop);
				return true;
			}
		case F_GENERATE_SERIES_NUMERIC_NUMERIC:
		case F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC:
			{
				const Numeric start = DatumGetNumeric(c0->constvalue);
				const Numeric stop = DatumGetNumeric(c1->constvalue);
				const Numeric step = c2 != NULL ? DatumGetNumeric(c2->constvalue) : NULL;
				int32		step_cmp = 1;
				int32		cmp;

				if (numeric_is_nan(start) || numeric_is_inf(start) ||
					numeric_is_nan(stop) || numeric_is_inf(stop) ||
					(step != NULL && (numeric_is_nan(step) || numeric_is_inf(step))))
					return false;
				if (step != NULL)
				{
					const Datum zero = DirectFunctionCall1(int8_numeric, Int64GetDatum(0));

					step_cmp = DatumGetInt32(DirectFunctionCall2(numeric_cmp, c2->constvalue, zero));
					if (step_cmp == 0)
						return false;
				}
				cmp = DatumGetInt32(DirectFunctionCall2(numeric_cmp, c0->constvalue, c1->constvalue));
				*raises = false;
				*nonempty = (step_cmp > 0 && cmp <= 0) || (step_cmp < 0 && cmp >= 0);
				return true;
			}
		case F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL:
		case F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL:
			{
				const Timestamp start = DatumGetTimestamp(c0->constvalue);
				const Timestamp stop = DatumGetTimestamp(c1->constvalue);
				const Interval *step = DatumGetIntervalP(c2->constvalue);
				Interval	zero = {0};
				int32		step_cmp;
				int32		cmp;
				bool		nonemp;

				if (TIMESTAMP_NOT_FINITE(start) || TIMESTAMP_NOT_FINITE(stop) || INTERVAL_NOT_FINITE(step))
					return false;
				if ((step->month > 0 || step->day > 0 || step->time > 0) &&
					(step->month < 0 || step->day < 0 || step->time < 0))
					return false;
				step_cmp = DatumGetInt32(DirectFunctionCall2(interval_cmp, c2->constvalue, PointerGetDatum(&zero)));
				if (step_cmp == 0)
					return false;
				cmp = timestamp_cmp_internal(start, stop);
				nonemp = (step_cmp > 0 && cmp <= 0) || (step_cmp < 0 && cmp >= 0);
				if (nonemp)
				{
					SeriesPlCtx sctx = {funcid, c1->constvalue, c2->constvalue};
					ErrorData  *e;

					if (IsParallelWorker() || !IsTransactionState())
						return false;
					e = sift_run_in_subxact(series_pl_cb, &sctx, NULL, NULL, 0);
					if (e != NULL)
					{
						FreeErrorData(e);
						return false;
					}
				}
				*raises = false;
				*nonempty = nonemp;
				return true;
			}
		default:
			return false;
	}
}

static bool
eval_values_targetlist(const Query *q, Index rti, const List *inner_rows, List **rows_out)
{
	*rows_out = NIL;
	foreach_node(List, row, inner_rows)
	{
		List	   *mrow = NIL;

		foreach_node(TargetEntry, te, q->targetList)
		{
			ValuesSubstCx scx = {rti, row, true};
			Node	   *sub, *folded;

			if (te->resjunk)
				continue;
			sub = subst_values_row_rti((Node *) te->expr, &scx);
			if (!scx.ok || !fold_values_expr(sub, &folded) || agg_node_may_raise(folded))
				return false;
			mrow = lappend(mrow, folded);
		}
		*rows_out = lappend(*rows_out, mrow);
	}
	return *rows_out != NIL;
}

static bool
simple_values_query(const Query *q)
{
	return q != NULL && q->commandType == CMD_SELECT && !q->hasAggs && q->groupClause == NIL &&
		q->groupingSets == NIL && q->havingQual == NULL && !q->hasWindowFuncs &&
		q->distinctClause == NIL && !q->hasSubLinks && q->setOperations == NULL &&
		q->limitCount == NULL && q->limitOffset == NULL && q->rowMarks == NIL &&
		!q->hasTargetSRFs && q->jointree != NULL && q->jointree->quals == NULL &&
		list_length(q->jointree->fromlist) == 1 && IsA(linitial(q->jointree->fromlist), RangeTblRef) &&
		!contain_volatile_functions((Node *) q->targetList) &&
		!sift_cte_planner_replaces((Node *) q->targetList, NULL) &&
		!agg_node_has_outer_ref((Node *) q->targetList, 0);
}

static bool
resolve_rte_values_rows(const Query *q, const RangeTblEntry *rte, const List *outer_queries, int depth, List **rows_out)
{
	const Query *cq = NULL;
	List	   *sub_outer = NIL;
	List	   *inner_rows = NIL;
	bool		ok = false;

	*rows_out = NIL;
	if (depth >= 16 || rte->securityQuals != NIL || rte->lateral)
		return false;
	if (rte->rtekind == RTE_VALUES)
	{
		if (rte->values_lists == NIL ||
			contain_volatile_functions((Node *) rte->values_lists) ||
			sift_cte_planner_replaces((Node *) rte->values_lists, NULL) ||
			agg_node_has_outer_ref((Node *) rte->values_lists, 0))
			return false;
		*rows_out = rte->values_lists;
		return true;
	}
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
	{
		cq = rte->subquery;
		sub_outer = lcons(unconstify(Query *, q), list_copy(outer_queries));
	}
	else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
			 (int) rte->ctelevelsup <= list_length(outer_queries))
	{
		const Query *parent = rte->ctelevelsup == 0 ? q :
			list_nth_node(Query, outer_queries, rte->ctelevelsup - 1);
		const CommonTableExpr *cte = NULL;

		foreach_node(CommonTableExpr, c, parent->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query))
			{
				cte = c;
				break;
			}
		if (cte == NULL)
			return false;
		cq = castNode(Query, cte->ctequery);
		sub_outer = rte->ctelevelsup == 0 ?
			lcons(unconstify(Query *, q), list_copy(outer_queries)) :
			list_copy_tail(outer_queries, rte->ctelevelsup - 1);
	}
	else
		return false;
	if (simple_values_query(cq) && list_length(cq->jointree->fromlist) == 1)
	{
		const int	crti = linitial_node(RangeTblRef, cq->jointree->fromlist)->rtindex;

		if (crti >= 1 && crti <= list_length(cq->rtable) &&
			resolve_rte_values_rows(cq, rt_fetch(crti, cq->rtable), sub_outer, depth + 1, &inner_rows))
			ok = eval_values_targetlist(cq, (Index) crti, inner_rows, rows_out);
	}
	list_free(sub_outer);
	return ok;
}

static void
values_query_inspect(const Query *q, const List *outer_queries, bool *nonempty_out, bool *quiet_out)
{
	int			rti;
	List	   *values_rows = NIL;
	SrfScan		s = {0};
	bool		any_nonempty = false;
	bool		all_quiet = true;

	*nonempty_out = false;
	*quiet_out = false;
	if (q == NULL || q->commandType != CMD_SELECT || q->hasAggs || q->groupClause != NIL ||
		q->groupingSets != NIL || q->havingQual != NULL || q->hasWindowFuncs ||
		q->distinctClause != NIL || q->hasSubLinks || q->setOperations != NULL ||
		q->limitCount != NULL || q->limitOffset != NULL || q->rowMarks != NIL ||
		q->jointree == NULL || q->jointree->quals != NULL ||
		list_length(q->jointree->fromlist) != 1 || !IsA(linitial(q->jointree->fromlist), RangeTblRef) ||
		contain_volatile_functions((Node *) q->targetList) ||
		sift_cte_planner_replaces((Node *) q->targetList, NULL) ||
		agg_node_has_outer_ref((Node *) q->targetList, 0))
		return;
	rti = linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex;
	if (rti < 1 || rti > list_length(q->rtable))
		return;
	if (!resolve_rte_values_rows(q, rt_fetch(rti, q->rtable), outer_queries, 0, &values_rows))
		return;
	find_srf_walker((Node *) q->targetList, &s);
	if (s.bad || (q->hasTargetSRFs && (s.count != 1 || s.series == NULL)))
		return;
	if (q->sortClause != NIL && agg_query_sorts_raise(unconstify(Query *, q)))
		all_quiet = false;
	foreach_node(List, row, values_rows)
	{
		foreach_node(TargetEntry, te, q->targetList)
		{
			ValuesSubstCx scx = {(Index) rti, row, true};
			Node	   *expr = (Node *) te->expr;
			Node	   *sub, *folded;
			SrfScan		has_s = {0};

			if (s.series != NULL)
				find_srf_walker(expr, &has_s);
			if (has_s.count > 0)
			{
				CaseTestExpr *ct = makeNode(CaseTestExpr);
				ReplacePtrCx rcx = {(const Node *) s.series, (Node *) ct};
				Node	   *args_sub;
				List	   *args_folded = NIL;
				bool		row_nonempty = false, row_raises = true;

				ct->typeId = s.series->funcresulttype;
				ct->typeMod = -1;
				ct->collation = s.series->funccollid;
				sub = subst_values_row_rti(replace_ptr_mutator(expr, &rcx), &scx);
				if (!scx.ok || !sift_cte_fold_consts(sub, &folded) || agg_node_may_raise(folded))
					all_quiet = false;
				scx.ok = true;
				args_sub = subst_values_row_rti((Node *) s.series->args, &scx);
				if (!scx.ok || !IsA(args_sub, List))
					return;
				args_folded = NIL;
				foreach_ptr(Node, a, (List *) args_sub)
				{
					Node	   *af;

					if (!fold_values_expr(a, &af))
						return;
					args_folded = lappend(args_folded, af);
				}
				if (!eval_series_row(s.series->funcid, args_folded, &row_nonempty, &row_raises) || row_raises)
					return;
				any_nonempty |= row_nonempty;
			}
			else
			{
				sub = subst_values_row_rti(expr, &scx);
				if (!scx.ok || !fold_values_expr(sub, &folded))
					return;
				if (agg_node_may_raise(folded))
					all_quiet = false;
			}
		}
	}
	*quiet_out = all_quiet;
	*nonempty_out = (s.series != NULL) ? any_nonempty : true;
}

bool
sift_cte_target_series_nonempty(const Query *q, const List *outer_queries)
{
	bool		nonempty, quiet;

	values_query_inspect(q, outer_queries, &nonempty, &quiet);
	return nonempty;
}

bool
sift_cte_values_query_quiet(const Query *q, const List *outer_queries)
{
	bool		nonempty, quiet;

	values_query_inspect(q, outer_queries, &nonempty, &quiet);
	return quiet;
}
