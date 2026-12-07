/*
 * agg/plan/cte_read_series.c - VALUES and generate_series non-emptiness, quietness, and multi-row checks for agg/plan/cte_read.c.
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

typedef struct SrfScan
{
	int			count;
	FuncExpr   *series;
	bool		bad;
} SrfScan;

static bool
supported_series_oid(Oid funcid, int nargs)
{
	return (nargs == 2 && (funcid == F_GENERATE_SERIES_INT4_INT4 || funcid == F_GENERATE_SERIES_INT8_INT8 ||
						   funcid == F_GENERATE_SERIES_NUMERIC_NUMERIC)) ||
		(nargs == 3 && (funcid == F_GENERATE_SERIES_INT4_INT4_INT4 || funcid == F_GENERATE_SERIES_INT8_INT8_INT8 ||
						funcid == F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC ||
						funcid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL ||
						funcid == F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL));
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
	Datum		start;
	Datum		stop;
	Datum		step;
	bool		compute_nxt;
	Datum		nxt;
} SeriesPlCtx;

static void
series_pl_cb(void *arg)
{
	SeriesPlCtx *c = arg;

	if (c->funcid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL)
	{
		DirectFunctionCall2(timestamp_pl_interval, c->stop, c->step);
		if (c->compute_nxt)
			c->nxt = DirectFunctionCall2(timestamp_pl_interval, c->start, c->step);
	}
	else
	{
		DirectFunctionCall2(timestamptz_pl_interval, c->stop, c->step);
		if (c->compute_nxt)
			c->nxt = DirectFunctionCall2(timestamptz_pl_interval, c->start, c->step);
	}
}

bool
sift_cte_ts_pl_interval_safe(Oid ts_type, Datum ts, Datum iv, Datum *out)
{
	SeriesPlCtx sctx = {ts_type == TIMESTAMPOID ? F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL
												: F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL,
						ts, ts, iv, true, 0};
	ErrorData  *e;

	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(series_pl_cb, &sctx, NULL, NULL, 0);
	if (e != NULL)
	{
		FreeErrorData(e);
		return false;
	}
	*out = sctx.nxt;
	return true;
}

typedef struct NumAddCtx
{
	Datum		start;
	Datum		stop;
	Datum		step;
	bool		compute_nxt;
	Datum		nxt;
} NumAddCtx;

static void
num_add_cb(void *arg)
{
	NumAddCtx *c = arg;

	DirectFunctionCall2(numeric_add, c->stop, c->step);
	if (c->compute_nxt)
		c->nxt = DirectFunctionCall2(numeric_add, c->start, c->step);
}

static bool
tz_calendar_fn(Oid fid)
{
	static const Oid fids[] = {F_DATE_TIMESTAMPTZ, F_TIMESTAMPTZ_DATE, F_TIMESTAMPTZ_TIMESTAMP, F_TIMESTAMP_TIMESTAMPTZ,
		F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMPTZ_PL_INTERVAL, F_TIMESTAMPTZ_MI_INTERVAL, F_INTERVAL_PL_TIMESTAMPTZ};

	for (int i = 0; i < lengthof(fids); i++)
		if (fids[i] == fid)
			return true;
	return false;
}

static bool
tz_calendar_only_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Query) || IsA(n, CaseTestExpr) ||
		IsA(n, SQLValueFunction) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr) || IsA(n, ScalarArrayOpExpr))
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

typedef struct EvalExprCtx
{
	Node	   *n;
	Node	   *out;
} EvalExprCtx;

static void
eval_expr_cb(void *arg)
{
	EvalExprCtx *ctx = arg;
	Expr	   *e = (Expr *) ctx->n;

	ctx->out = (Node *) evaluate_expr(e, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e));
}

static bool
fold_values_expr(Node *n, Node **out)
{
	Node	   *folded;

	if (!sift_cte_fold_spine_expr(n, &folded))
		return false;
	if (folded != NULL && !IsA(folded, Const) && !tz_calendar_only_walker(folded, NULL))
	{
		EvalExprCtx ctx = {.n = folded, .out = folded};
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

static void
add_series_distinct_const(List **vals, Node *folded)
{
	if (folded == NULL || !IsA(folded, Const) || ((const Const *) folded)->constisnull)
		return;
	foreach_ptr(Const, prev, *vals)
		if (equal(prev, folded))
			return;
	*vals = lappend(*vals, folded);
}

static bool
eval_series_row(Oid funcid, List *args, bool *nonempty, bool *raises,
				bool *multi_out, Const **first_out, Const **second_out)
{
	const Const *c0, *c1, *c2;

	*nonempty = false;
	*raises = true;
	if (multi_out != NULL)
		*multi_out = false;
	if (first_out != NULL)
		*first_out = NULL;
	if (second_out != NULL)
		*second_out = NULL;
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
		case F_GENERATE_SERIES_INT8_INT8:
		case F_GENERATE_SERIES_INT8_INT8_INT8:
			{
				const bool	i4 = funcid == F_GENERATE_SERIES_INT4_INT4 || funcid == F_GENERATE_SERIES_INT4_INT4_INT4;
				const int64 start = i4 ? DatumGetInt32(c0->constvalue) : DatumGetInt64(c0->constvalue);
				const int64 stop = i4 ? DatumGetInt32(c1->constvalue) : DatumGetInt64(c1->constvalue);
				const int64 step = c2 == NULL ? 1 : i4 ? DatumGetInt32(c2->constvalue) : DatumGetInt64(c2->constvalue);
				bool		nonemp;

				if (step == 0)
					return false;
				*raises = false;
				nonemp = (step > 0 && start <= stop) || (step < 0 && start >= stop);
				*nonempty = nonemp;
				if (nonemp)
				{
					const bool	multi = step > 0 ? ((uint64) stop - (uint64) start >= (uint64) step)
												 : ((uint64) start - (uint64) stop >= -(uint64) step);

					if (multi_out != NULL)
						*multi_out = multi;
					if (first_out != NULL)
						*first_out = (Const *) c0;
					if (second_out != NULL && multi)
					{
						const Datum d1 = i4 ? Int32GetDatum((int32) ((uint64) start + (uint64) step))
											: Int64GetDatum((int64) ((uint64) start + (uint64) step));

						*second_out = makeConst(c0->consttype, -1, InvalidOid, i4 ? sizeof(int32) : sizeof(int64), d1, false, true);
					}
				}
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
				bool		nonemp;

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
				nonemp = (step_cmp > 0 && cmp <= 0) || (step_cmp < 0 && cmp >= 0);
				if (nonemp)
				{
					const Datum step_d = c2 != NULL ? c2->constvalue : DirectFunctionCall1(int8_numeric, Int64GetDatum(1));
					NumAddCtx	nctx = {.start = c0->constvalue, .stop = c1->constvalue, .step = step_d,
										.compute_nxt = multi_out != NULL || second_out != NULL};
					ErrorData  *e;

					if (IsParallelWorker() || !IsTransactionState())
						return false;
					e = sift_run_in_subxact(num_add_cb, &nctx, NULL, NULL, 0);
					if (e != NULL)
					{
						FreeErrorData(e);
						return false;
					}
					if (first_out != NULL)
						*first_out = (Const *) c0;
					if (nctx.compute_nxt)
					{
						const int32 nxt_cmp = DatumGetInt32(DirectFunctionCall2(numeric_cmp, nctx.nxt, c1->constvalue));
						const bool	multi = step_cmp > 0 ? (nxt_cmp <= 0) : (nxt_cmp >= 0);

						if (multi_out != NULL)
							*multi_out = multi;
						if (second_out != NULL && multi)
							*second_out = makeConst(NUMERICOID, -1, InvalidOid, -1, nctx.nxt, false, false);
					}
				}
				*raises = false;
				*nonempty = nonemp;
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
					SeriesPlCtx sctx = {funcid, c0->constvalue, c1->constvalue, c2->constvalue,
										multi_out != NULL || second_out != NULL, 0};
					ErrorData  *e;

					if (IsParallelWorker() || !IsTransactionState())
						return false;
					e = sift_run_in_subxact(series_pl_cb, &sctx, NULL, NULL, 0);
					if (e != NULL)
					{
						FreeErrorData(e);
						return false;
					}
					if (first_out != NULL)
						*first_out = (Const *) c0;
					if (sctx.compute_nxt)
					{
						const int32 nxt_cmp = timestamp_cmp_internal(DatumGetTimestamp(sctx.nxt), stop);
						const bool	multi = step_cmp > 0 ? (nxt_cmp <= 0) : (nxt_cmp >= 0);

						if (multi_out != NULL)
							*multi_out = multi;
						if (second_out != NULL && multi)
							*second_out = makeConst(c0->consttype, -1, InvalidOid, sizeof(Timestamp), sctx.nxt, false, true);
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
simple_values_query(const Query *q, bool allow_srfs)
{
	return q != NULL && q->commandType == CMD_SELECT && !q->hasAggs && q->groupClause == NIL &&
		q->groupingSets == NIL && q->havingQual == NULL && !q->hasWindowFuncs &&
		q->distinctClause == NIL && !q->hasSubLinks && q->setOperations == NULL &&
		q->limitCount == NULL && q->limitOffset == NULL && q->rowMarks == NIL &&
		(allow_srfs || !q->hasTargetSRFs) && q->jointree != NULL && q->jointree->quals == NULL &&
		list_length(q->jointree->fromlist) == 1 && IsA(linitial(q->jointree->fromlist), RangeTblRef) &&
		!contain_volatile_functions((Node *) q->targetList) &&
		!sift_cte_planner_replaces((Node *) q->targetList, NULL) &&
		!agg_node_has_outer_ref((Node *) q->targetList, 0);
}

static bool
resolve_rte_values_rows(const Query *q, const RangeTblEntry *rte, const List *outer_queries, int depth, List **rows_out)
{
	const Query *cq = NULL;
	List	   *sub_outer = NIL, *inner_rows = NIL;
	bool		ok = false;

	*rows_out = NIL;
	if (depth >= 16 || rte->securityQuals != NIL || rte->lateral)
		return false;
	if (rte->rtekind == RTE_VALUES)
	{
		if (rte->values_lists == NIL || contain_volatile_functions((Node *) rte->values_lists) ||
			sift_cte_planner_replaces((Node *) rte->values_lists, NULL) || agg_node_has_outer_ref((Node *) rte->values_lists, 0))
			return false;
		return (*rows_out = rte->values_lists, true);
	}
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
	{
		cq = rte->subquery;
		sub_outer = lcons(unconstify(Query *, q), list_copy(outer_queries));
	}
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup <= list_length(outer_queries))
	{
		const Query *parent = rte->ctelevelsup == 0 ? q : list_nth_node(Query, outer_queries, rte->ctelevelsup - 1);
		const CommonTableExpr *cte = NULL;

		foreach_node(CommonTableExpr, c, parent->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query))
			{ cte = c; break; }
		if (cte == NULL)
			return false;
		cq = castNode(Query, cte->ctequery);
		sub_outer = rte->ctelevelsup == 0 ? lcons(unconstify(Query *, q), list_copy(outer_queries))
										  : list_copy_tail(outer_queries, rte->ctelevelsup - 1);
	}
	else
		return false;
	if (simple_values_query(cq, false) && list_length(cq->jointree->fromlist) == 1)
	{
		const int	crti = linitial_node(RangeTblRef, cq->jointree->fromlist)->rtindex;

		if (crti >= 1 && crti <= list_length(cq->rtable) &&
			resolve_rte_values_rows(cq, rt_fetch(crti, cq->rtable), sub_outer, depth + 1, &inner_rows))
			ok = eval_values_targetlist(cq, (Index) crti, inner_rows, rows_out);
	}
	list_free(sub_outer);
	return ok;
}

static bool
series_distinct_vals_ok(List **vals, const bool *is_srf, int ntracked)
{
	bool		any_multi = false;

	for (int i = 0; i < ntracked; i++)
		if (list_length(vals[i]) >= 2)
			any_multi = true;
	if (!any_multi)
		return false;
	for (int i = 0; i < ntracked; i++)
		if (list_length(vals[i]) < (is_srf[i] ? 1 : 2))
			return false;
	return true;
}

static bool
fold_series_target(const TargetEntry *te, Index rti, Index fn_varno, const List *rows, Node **folded)
{
	SeriesVarCtx ctx = {.varno = rti, .keep_varno = fn_varno, .row = list_length(rows) == 1 ? linitial(rows) : NIL, .ok = true};
	Node	   *expr;

	if (te == NULL || te->resjunk)
		return false;
	expr = ctx.row == NIL ? (Node *) te->expr : sift_cte_series_subst_mutator((Node *) te->expr, &ctx);
	return ctx.ok && sift_cte_fold_spine_expr(expr, folded);
}

static void
values_query_inspect(const Query *q, const List *outer_queries, const Bitmapset *tracked_atts,
					 bool *nonempty_out, bool *quiet_out, bool *multi_ok_out, bool allow_series)
{
	int			rti, ntracked = 0, total_emitted = 0;
	List	   *values_rows = NIL;
	SrfScan		s = {0};
	bool		any_nonempty = false, all_quiet = true, multi_ok = multi_ok_out != NULL;
	const TargetEntry **tes = NULL;
	bool	   *is_srf = NULL;
	List	  **vals = NULL;

	*nonempty_out = *quiet_out = false;
	if (multi_ok_out != NULL)
		*multi_ok_out = false;
	if (!simple_values_query(q, true) || list_length(q->jointree->fromlist) != 1)
		return;
	rti = linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex;
	if (rti < 1 || rti > list_length(q->rtable) || !resolve_rte_values_rows(q, rt_fetch(rti, q->rtable), outer_queries, 0, &values_rows))
		return;
	find_srf_walker((Node *) q->targetList, &s);
	if (s.bad || (q->hasTargetSRFs && (s.count != 1 || s.series == NULL)))
		return;
	if (q->sortClause != NIL && agg_query_sorts_raise(unconstify(Query *, q)))
		all_quiet = false;
	if (multi_ok)
	{
		int			att = -1, idx = 0;

		if (tracked_atts == NULL || bms_is_empty(tracked_atts))
			multi_ok = false;
		else
		{
			ntracked = bms_num_members(tracked_atts);
			tes = palloc(sizeof(const TargetEntry *) * ntracked);
			is_srf = palloc0(sizeof(bool) * ntracked);
			vals = palloc0(sizeof(List *) * ntracked);
			while ((att = bms_next_member(tracked_atts, att)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(q->targetList, (AttrNumber) att);
				Node	   *folded = NULL;
				SrfScan		hs = {0};

				if (!fold_series_target(te, rti, 0, values_rows, &folded))
					goto cleanup_fail;
				if (s.series != NULL)
					find_srf_walker(folded, &hs);
				is_srf[idx] = hs.count > 0;
				tes[idx++] = te;
			}
		}
	}
	foreach_node(List, row, values_rows)
	{
		bool		row_nonempty = s.series == NULL, row_multi = false;
		Const	   *first = NULL, *second = NULL;

		if (s.series != NULL)
		{
			ValuesSubstCx scx = {(Index) rti, row, true};
			Node	   *args_sub = subst_values_row_rti((Node *) s.series->args, &scx);
			List	   *args_folded = NIL;
			bool		row_raises = true;

			if (!scx.ok || !IsA(args_sub, List))
				goto cleanup_fail;
			foreach_ptr(Node, a, (List *) args_sub)
			{
				Node	   *af;

				if (!fold_values_expr(a, &af))
					goto cleanup_fail;
				args_folded = lappend(args_folded, af);
			}
			if (!eval_series_row(s.series->funcid, args_folded, &row_nonempty, &row_raises,
								 multi_ok_out != NULL ? &row_multi : NULL,
								 multi_ok_out != NULL ? &first : NULL,
								 multi_ok_out != NULL ? &second : NULL) || row_raises)
				goto cleanup_fail;
			any_nonempty |= row_nonempty;
		}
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

				ct->typeId = s.series->funcresulttype;
				ct->typeMod = -1;
				ct->collation = s.series->funccollid;
				sub = subst_values_row_rti(replace_ptr_mutator(expr, &rcx), &scx);
				if (!scx.ok || !sift_cte_fold_spine_expr(sub, &folded) || agg_node_may_raise(folded))
					all_quiet = false;
			}
			else
			{
				sub = subst_values_row_rti(expr, &scx);
				if (!scx.ok || !fold_values_expr(sub, &folded))
					goto cleanup_fail;
				if (agg_node_may_raise(folded))
					all_quiet = false;
			}
		}
		if (multi_ok && row_nonempty)
		{
			total_emitted += row_multi ? 2 : 1;
			for (int i = 0; i < ntracked && multi_ok; i++)
			{
				const int	npass = (is_srf[i] && row_multi && second != NULL) ? 2 : 1;

				for (int pass = 0; pass < npass; pass++)
				{
					ValuesSubstCx scx = {(Index) rti, row, true};
					Node	   *expr = (Node *) tes[i]->expr;
					Node	   *sub, *folded = NULL;

					if (is_srf[i])
					{
						ReplacePtrCx rcx = {(const Node *) s.series, (Node *) (pass == 0 ? first : second)};

						if (rcx.repl == NULL)
						{
							multi_ok = false;
							break;
						}
						expr = replace_ptr_mutator(expr, &rcx);
					}
					sub = subst_values_row_rti(expr, &scx);
					if (!scx.ok || !fold_values_expr(sub, &folded) || agg_node_may_raise(folded))
					{
						multi_ok = false;
						break;
					}
					add_series_distinct_const(&vals[i], folded);
				}
			}
		}
	}
	*quiet_out = all_quiet;
	*nonempty_out = (s.series != NULL) ? any_nonempty : true;
	if (multi_ok_out != NULL)
		*multi_ok_out = *nonempty_out && ((allow_series && ntracked == 1 && is_srf[0]) ||
			(multi_ok && total_emitted >= 2 && series_distinct_vals_ok(vals, is_srf, ntracked)));

cleanup_fail:
	if (vals != NULL)
	{
		for (int i = 0; i < ntracked; i++)
			list_free(vals[i]);
		pfree(vals);
		pfree(is_srf);
		pfree(tes);
	}
}

bool
sift_cte_target_series_nonempty_ex(const Query *q, const List *outer_queries, SiftCteSpineProof proof, const Bitmapset *tracked)
{
	bool		nonempty, quiet, multi_ok = false, need_multi = proof != CTE_SPINE_NONEMPTY;

	values_query_inspect(q, outer_queries, need_multi ? tracked : NULL,
						 &nonempty, &quiet, need_multi ? &multi_ok : NULL, proof == CTE_SPINE_NONCONSTANT);
	return nonempty && (!need_multi || multi_ok);
}

bool
sift_cte_target_series_nonempty(const Query *q, const List *outer_queries)
{
	return sift_cte_target_series_nonempty_ex(q, outer_queries, CTE_SPINE_NONEMPTY, NULL);
}

bool
sift_cte_values_query_quiet(const Query *q, const List *outer_queries)
{
	bool		nonempty, quiet;

	values_query_inspect(q, outer_queries, NULL, &nonempty, &quiet, NULL, false);
	return quiet;
}

bool
sift_cte_series_column_ref(const Query *q, Index r1, Index r2, const List *values_lists, const Bitmapset *tracked)
{
	int			att;
	Node	   *folded;
	Relids		refs;
	bool		found;

	if (!bms_get_singleton_member(tracked, &att) ||
		!fold_series_target(get_tle_by_resno(q->targetList, att), r1, r2, values_lists, &folded))
		return false;
	refs = pull_varnos(NULL, folded);
	found = bms_is_member(r2, refs);
	bms_free(refs);
	return found;
}

bool
sift_cte_series_multi_ok(const Query *rq, const List *values_lists, Index rti, Index fn_varno,
						 const FuncExpr *fn, const RangeTblFunction *rtf, const Bitmapset *tracked)
{
	int			total = 0, ntracked, att = -1, idx = 0;
	const TargetEntry **tes;
	bool	   *is_srf;
	List	  **vals;
	bool		ok = true;

	if (tracked == NULL || bms_is_empty(tracked) || values_lists == NIL ||
		contain_volatile_functions((Node *) values_lists) || sift_cte_planner_replaces((Node *) values_lists, NULL) ||
		agg_node_has_outer_ref((Node *) values_lists, 0) || contain_volatile_functions((Node *) rq->targetList) ||
		sift_cte_planner_replaces((Node *) rq->targetList, NULL) || agg_node_has_outer_ref((Node *) rq->targetList, 0))
		return false;
	ntracked = bms_num_members(tracked);
	tes = palloc(sizeof(const TargetEntry *) * ntracked);
	is_srf = palloc0(sizeof(bool) * ntracked);
	vals = palloc0(sizeof(List *) * ntracked);
	while ((att = bms_next_member(tracked, att)) >= 0)
	{
		const TargetEntry *te = get_tle_by_resno(rq->targetList, (AttrNumber) att);
		Node	   *folded = NULL;
		Relids		vnos;

		if (!fold_series_target(te, rti, fn_varno, values_lists, &folded))
		{ ok = false; break; }
		vnos = pull_varnos(NULL, folded);
		is_srf[idx] = fn_varno != 0 && bms_is_member(fn_varno, vnos);
		bms_free(vnos);
		tes[idx++] = te;
	}
	foreach_node(List, row, values_lists)
	{
		bool		row_multi = false, clean_empty = false;
		Const	   *c0 = NULL, *c1 = NULL;

		if (!ok) break;
		if (!sift_cte_series_eval_fn(fn != NULL ? (Node *) fn : rtf->funcexpr, rti, row, 0, NULL, NULL,
									 &row_multi, &c0, &c1, &clean_empty, NULL))
		{
			if (clean_empty) continue;
			ok = false; break;
		}
		total += row_multi ? 2 : 1;
		for (int i = 0; i < ntracked && ok; i++)
			for (int pass = 0; pass < (is_srf[i] && row_multi && c1 != NULL ? 2 : 1); pass++)
			{
				Node	   *folded = NULL;

				if (!sift_cte_series_eval_fn((Node *) tes[i]->expr, rti, row, fn_varno, fn,
											 pass == 0 ? c0 : c1, NULL, NULL, NULL, NULL, &folded) ||
					!fold_values_expr(folded, &folded))
				{ ok = false; break; }
				add_series_distinct_const(&vals[i], folded);
			}
	}
	ok &= total >= 2 && series_distinct_vals_ok(vals, is_srf, ntracked);
	for (int i = 0; i < ntracked; i++)
		list_free(vals[i]);
	pfree(vals); pfree(is_srf); pfree(tes);
	return ok;
}

typedef struct StripSublinkCx
{
	int			depth;
	bool		strip_sublinks;
} StripSublinkCx;

static RangeTblEntry *
dummy_cte_rte(List *securityQuals)
{
	RangeTblEntry *dummy = makeNode(RangeTblEntry);

	dummy->rtekind = RTE_VALUES;
	dummy->eref = makeAlias("cte", NIL);
	dummy->securityQuals = securityQuals;
	return dummy;
}

static bool
strip_sublink_ctes_walker(Node *n, StripSublinkCx *cx)
{
	if (n == NULL)
		return false;
	if (cx->strip_sublinks && cx->depth == 0 && IsA(n, SubLink))
	{
		SubLink    *sl = (SubLink *) n;
		Query	   *sub = IsA(sl->subselect, Query) ? (Query *) sl->subselect : NULL;

		if (sub != NULL)
		{
			Query	   *clean = makeNode(Query);

			clean->commandType = CMD_SELECT;
			clean->hasAggs = agg_query_one_row(sub);
			if ((sl->subLinkType == ARRAY_SUBLINK || sl->subLinkType == EXPR_SUBLINK) &&
				sub->targetList != NIL)
			{
				Node	   *e = (Node *) linitial_node(TargetEntry, sub->targetList)->expr;
				Const	   *nc = makeNullConst(exprType(e), exprTypmod(e), exprCollation(e));

				clean->targetList = list_make1(makeTargetEntry((Expr *) nc, 1, NULL, false));
			}
			sl->subselect = (Node *) clean;
		}
		return strip_sublink_ctes_walker(sl->testexpr, cx);
	}
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		ListCell   *lc;

		cx->depth++;
		foreach(lc, q->rtable)
		{
			const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);

			if ((cx->depth == 0 && rte->rtekind == RTE_SUBQUERY) ||
				(rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup >= cx->depth))
				lfirst(lc) = dummy_cte_rte(rte->securityQuals);
		}
		query_tree_walker(q, strip_sublink_ctes_walker, cx, QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES);
		cx->depth--;
		return false;
	}
	return expression_tree_walker(n, strip_sublink_ctes_walker, cx);
}

void
sift_cte_strip_sublinks(Node *n, bool strip_sublinks)
{
	StripSublinkCx cx = {-1, strip_sublinks};

	strip_sublink_ctes_walker(n, &cx);
}

typedef struct CteRefSearchCx
{
	const Query *root_q;
	const char *name;
	List	   *visited;
	int			depth;
	int			hop;
} CteRefSearchCx;

static bool
cte_ref_search_walker(Node *n, CteRefSearchCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup == cx->depth)
		{
			if (strcmp(rte->ctename, cx->name) == 0)
				return true;
			if (cx->hop >= 16)
				return true;
			foreach_node(CommonTableExpr, cte, cx->root_q->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && IsA(cte->ctequery, Query) &&
					!list_member_ptr(cx->visited, cte))
				{
					const int	saved = cx->depth;
					bool		found;

					cx->visited = lappend(cx->visited, cte);
					cx->depth = 0;
					cx->hop++;
					found = cte_ref_search_walker(cte->ctequery, cx);
					cx->hop--;
					cx->depth = saved;
					if (found)
						return true;
				}
		}
		return false;
	}
	if (IsA(n, Query))
	{
		bool		r;

		cx->depth++;
		r = query_tree_walker((Query *) n, cte_ref_search_walker, cx, QTW_EXAMINE_RTES_BEFORE);
		cx->depth--;
		return r;
	}
	return expression_tree_walker(n, cte_ref_search_walker, cx);
}

bool
sift_cte_ref_in_reading(const Query *q, const char *name, const Bitmapset *read_rtis, const List *read_ctes)
{
	CteRefSearchCx cx = {q, name, NIL, 0, 0};
	Query		rest = *q;
	int			rti = 0;
	bool		found = false;

	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		rti++;
		if (bms_is_member(rti, read_rtis) && rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL &&
			cte_ref_search_walker((Node *) rte->subquery, &cx))
		{ found = true; break; }
	}
	if (!found)
		foreach_ptr(CommonTableExpr, cte, read_ctes)
			if (cte_ref_search_walker(cte->ctequery, &cx))
			{ found = true; break; }
	if (!found)
	{
		rest.rtable = NIL;
		rest.cteList = NIL;
		rest.setOperations = NULL;
		found = query_tree_walker(&rest, cte_ref_search_walker, &cx, QTW_IGNORE_RANGE_TABLE);
	}
	list_free(cx.visited);
	return found;
}
