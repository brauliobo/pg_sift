/*
 * agg/plan/cte_read_props.c - LEFT/window/generate_series FROM-tree safety and non-emptiness checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/jsonb_check.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"

Node *
sift_cte_series_subst_mutator(Node *n, SeriesVarCtx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (c->fn != NULL && n == (const Node *) c->fn)
		return c->fn_val != NULL ? copyObject((Node *) c->fn_val) : ((c->ok = false), NULL);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && c->fn_varno != 0 && v->varno == c->fn_varno)
		{
			if (v->varattno != 1 || c->fn_val == NULL)
				return (c->ok = false), NULL;
			return copyObject((Node *) c->fn_val);
		}
		if (v->varlevelsup == 0 && c->keep_varno != 0 && v->varno == c->keep_varno)
			return copyObject(n);
		if (v->varlevelsup != 0 || v->varno != c->varno || v->varattno < 1 || v->varattno > list_length(c->row))
			return (c->ok = false), NULL;
		return copyObject((Node *) list_nth(c->row, v->varattno - 1));
	}
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, Query))
		return (c->ok = false), NULL;
	return expression_tree_mutator(n, sift_cte_series_subst_mutator, c);
}

bool
sift_cte_trunc_unit_year_or_finer(const Node *n)
{
	const Const *uc = (const Const *) n;
	static const char *const units[] = {"microsecond", "microseconds", "millisecond", "milliseconds",
		"second", "seconds", "minute", "minutes", "hour", "hours", "day", "days", "week", "weeks",
		"month", "months", "quarter", "quarters", "year", "years"};
	char	   *s;

	if (uc == NULL || !IsA(uc, Const) || uc->constisnull || uc->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(uc->constvalue);
	for (int i = 0; i < lengthof(units); i++)
		if (pg_strcasecmp(s, units[i]) == 0)
			return (pfree(s), true);
	pfree(s);
	return false;
}

static bool
unwrap_date_trunc(const Node *n, Oid *trunc_fn, const Const **unit, const Const **d)
{
	const FuncExpr *fn,
			   *cast_fn;
	const Const *uc,
			   *dc;

	if (n == NULL || !IsA(n, FuncExpr))
		return false;
	fn = (const FuncExpr *) n;
	if ((fn->funcid != F_DATE_TRUNC_TEXT_TIMESTAMP && fn->funcid != F_DATE_TRUNC_TEXT_TIMESTAMPTZ) ||
		list_length(fn->args) != 2)
		return false;
	uc = (const Const *) linitial(fn->args);
	if (!sift_cte_trunc_unit_year_or_finer((const Node *) uc))
		return false;
	if (!IsA(lsecond(fn->args), FuncExpr))
		return false;
	cast_fn = (const FuncExpr *) lsecond(fn->args);
	if ((cast_fn->funcid != F_TIMESTAMP_DATE && cast_fn->funcid != F_TIMESTAMPTZ_DATE) ||
		list_length(cast_fn->args) != 1 || !IsA(linitial(cast_fn->args), Const))
		return false;
	dc = (const Const *) linitial(cast_fn->args);
	if (dc->constisnull || dc->consttype != DATEOID || DATE_NOT_FINITE(DatumGetDateADT(dc->constvalue)))
		return false;
	*trunc_fn = fn->funcid;
	*unit = uc;
	*d = dc;
	return true;
}

static int
interval_sign(Datum d)
{
	const Interval zero = {0};

	return DatumGetInt32(DirectFunctionCall2(interval_cmp, d, IntervalPGetDatum(&zero)));
}

static bool
interval_max_days(const Interval *v, int64 *days_out)
{
	const int64 max_months = 12000;
	const int64 max_days = 400000;
	int64		am,
				ad,
				au;

	if (v->month < -max_months || v->month > max_months || v->day < -max_days || v->day > max_days ||
		v->time < -max_days * USECS_PER_DAY || v->time > max_days * USECS_PER_DAY)
		return false;
	am = v->month < 0 ? -(int64) v->month : (int64) v->month;
	ad = v->day < 0 ? -(int64) v->day : (int64) v->day;
	au = v->time < 0 ? -v->time : v->time;
	*days_out = am * 31 + ad + au / USECS_PER_DAY + 2;
	return true;
}

static bool
ts_trunc_multi(Oid fn1, const Const *unit, const Const *d1, const Const *d2, const Node *step, Datum *ts1_out, Datum *nxt_out)
{
	const Datum ts1 = DirectFunctionCall2(fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? timestamp_trunc : timestamptz_trunc,
										  unit->constvalue, DirectFunctionCall1(fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? date_timestamp : date_timestamptz, d1->constvalue));
	const Datum ts2 = DirectFunctionCall2(fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? timestamp_trunc : timestamptz_trunc,
										  unit->constvalue, DirectFunctionCall1(fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? date_timestamp : date_timestamptz, d2->constvalue));
	const Datum nxt = DirectFunctionCall2(fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? timestamp_pl_interval : timestamptz_pl_interval,
										  ts1, ((const Const *) step)->constvalue);

	if (ts1_out != NULL)
		*ts1_out = ts1;
	if (nxt_out != NULL)
		*nxt_out = nxt;
	return timestamp_cmp_internal(DatumGetTimestamp(nxt), DatumGetTimestamp(ts2)) <= 0;
}

static bool
series_args_nonempty(const FuncExpr *fn, bool *has_date_bounds, DateADT *lo_d, DateADT *hi_d,
					 bool *multi_out, Const **c0_out, Const **c1_out, bool *clean_empty_out)
{
	const Node *lo, *hi, *step;
	Oid			fn1, fn2;
	const Const *u1, *u2, *d1, *d2;

	if (has_date_bounds != NULL) *has_date_bounds = false;
	if (multi_out != NULL) *multi_out = false;
	if (c0_out != NULL) *c0_out = NULL;
	if (c1_out != NULL) *c1_out = NULL;
	if (clean_empty_out != NULL) *clean_empty_out = false;
	if (list_length(fn->args) < 2 || list_length(fn->args) > 3)
		return false;
	lo = (const Node *) linitial(fn->args);
	hi = (const Node *) lsecond(fn->args);
	step = list_length(fn->args) == 3 ? (const Node *) lthird(fn->args) : NULL;
	if (IsA(lo, Const) && IsA(hi, Const) && (step == NULL || IsA(step, Const)))
	{
		const Const *cl = (const Const *) lo, *ch = (const Const *) hi, *cs = (const Const *) step;

		if (cl->constisnull || ch->constisnull || (cs != NULL && cs->constisnull))
		{
			if (clean_empty_out != NULL) *clean_empty_out = true;
			return false;
		}
		if (cl->consttype != ch->consttype)
			return false;
		if ((cl->consttype == INT4OID && (cs == NULL || cs->consttype == INT4OID)) ||
			(cl->consttype == INT8OID && (cs == NULL || cs->consttype == INT8OID)))
		{
			const bool	i4 = cl->consttype == INT4OID;
			const int64 a = i4 ? DatumGetInt32(cl->constvalue) : DatumGetInt64(cl->constvalue);
			const int64 b = i4 ? DatumGetInt32(ch->constvalue) : DatumGetInt64(ch->constvalue);
			const int64 s = cs == NULL ? 1 : i4 ? DatumGetInt32(cs->constvalue) : DatumGetInt64(cs->constvalue);
			bool		multi;

			if (s == 0)
				return false;
			if (s > 0 ? a > b : a < b)
			{
				if (clean_empty_out != NULL) *clean_empty_out = true;
				return false;
			}
			multi = s > 0 ? ((uint64) b - (uint64) a >= (uint64) s) : ((uint64) a - (uint64) b >= -(uint64) s);
			if (multi_out != NULL) *multi_out = multi;
			if (c0_out != NULL) *c0_out = (Const *) cl;
			if (c1_out != NULL && multi)
				*c1_out = makeConst(cl->consttype, -1, InvalidOid, i4 ? sizeof(int32) : sizeof(int64),
									i4 ? Int32GetDatum((int32) (a + s)) : Int64GetDatum((int64) ((uint64) a + (uint64) s)),
									false, true);
			return true;
		}
		if ((cl->consttype == TIMESTAMPOID || cl->consttype == TIMESTAMPTZOID) && cs != NULL && cs->consttype == INTERVALOID)
		{
			const Timestamp start = DatumGetTimestamp(cl->constvalue);
			const Timestamp stop = DatumGetTimestamp(ch->constvalue);
			const Interval *iv = DatumGetIntervalP(cs->constvalue);
			const int	ss = interval_sign(cs->constvalue);
			const int	cmp = timestamp_cmp_internal(start, stop);
			int64		days;
			DateADT		lower, upper;

			if (ss == 0 || TIMESTAMP_NOT_FINITE(start) || TIMESTAMP_NOT_FINITE(stop) || INTERVAL_NOT_FINITE(iv) ||
				((iv->month > 0 || iv->day > 0 || iv->time > 0) && (iv->month < 0 || iv->day < 0 || iv->time < 0)) ||
				!interval_max_days(iv, &days))
				return false;
			if (ss > 0 ? cmp > 0 : cmp < 0)
			{
				if (clean_empty_out != NULL) *clean_empty_out = true;
				return false;
			}
			lower = DatumGetDateADT(DirectFunctionCall1(timestamp_date, cmp <= 0 ? cl->constvalue : ch->constvalue));
			upper = DatumGetDateADT(DirectFunctionCall1(timestamp_date, cmp <= 0 ? ch->constvalue : cl->constvalue));
			if ((int64) lower - days < DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE ||
				(int64) upper + days >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE)
				return false;
			if (has_date_bounds != NULL)
			{
				const int	margin = cl->consttype == TIMESTAMPTZOID;

				*has_date_bounds = true;
				*lo_d = lower - margin;
				*hi_d = upper + margin;
			}
			if (c0_out != NULL) *c0_out = (Const *) cl;
			if ((multi_out != NULL || c1_out != NULL) && ss > 0)
			{
				Datum		nxt = 0;
				bool		multi;

				if (!sift_cte_ts_pl_interval_safe(cl->consttype, cl->constvalue, cs->constvalue, &nxt))
					return false;
				multi = timestamp_cmp_internal(DatumGetTimestamp(nxt), DatumGetTimestamp(ch->constvalue)) <= 0;
				if (multi_out != NULL) *multi_out = multi;
				if (c1_out != NULL && multi)
					*c1_out = makeConst(cl->consttype, -1, InvalidOid, sizeof(Timestamp), nxt, false, true);
			}
			return true;
		}
		return false;
	}
	if (step != NULL && IsA(step, Const) && !((const Const *) step)->constisnull && ((const Const *) step)->consttype == INTERVALOID &&
		unwrap_date_trunc(lo, &fn1, &u1, &d1) && unwrap_date_trunc(hi, &fn2, &u2, &d2) &&
		fn1 == fn2 && equal(u1, u2) && interval_sign(((const Const *) step)->constvalue) > 0)
	{
		const DateADT a = DatumGetDateADT(d1->constvalue), b = DatumGetDateADT(d2->constvalue);
		/* 368-day margin covers date_trunc('year', d) backward shift plus timezone day boundary. */
		const DateADT min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + 368;
		const DateADT ts_end_d = TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		int64		step_days = 0;
		Datum		ts1 = 0, nxt = 0;
		bool		multi;
		Oid			ts_oid = fn1 == F_DATE_TRUNC_TEXT_TIMESTAMP ? TIMESTAMPOID : TIMESTAMPTZOID;

		if (!interval_max_days(DatumGetIntervalP(((const Const *) step)->constvalue), &step_days) ||
			a < min_d || a > b || (int64) b + step_days > ts_end_d)
			return false;
		if (has_date_bounds != NULL) { *has_date_bounds = true; *lo_d = a; *hi_d = b; }
		multi = ts_trunc_multi(fn1, u1, d1, d2, step, &ts1, &nxt);
		if (multi_out != NULL) *multi_out = multi;
		if (c0_out != NULL) *c0_out = makeConst(ts_oid, -1, InvalidOid, sizeof(Timestamp), ts1, false, true);
		if (c1_out != NULL && multi) *c1_out = makeConst(ts_oid, -1, InvalidOid, sizeof(Timestamp), nxt, false, true);
		return true;
	}
	if (step != NULL && IsA(step, Const) && !castNode(Const, step)->constisnull &&
		castNode(Const, step)->consttype == INTERVALOID && c0_out == NULL && c1_out == NULL &&
		fn->funcid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL)
	{
		const Interval *iv = DatumGetIntervalP(castNode(Const, step)->constvalue);
		int64		a_lo, a_hi, b_lo, b_hi, days;

		if (!INTERVAL_NOT_FINITE(iv) && iv->month >= 0 && iv->day >= 0 && iv->time >= 0 &&
			interval_sign(castNode(Const, step)->constvalue) > 0 && interval_max_days(iv, &days) &&
			sift_cte_calendar_endpoint(unconstify(Node *, lo), &a_lo, &a_hi) &&
			sift_cte_calendar_endpoint(unconstify(Node *, hi), &b_lo, &b_hi) && a_hi <= b_lo &&
			b_hi + days < TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE)
		{
			if (has_date_bounds != NULL) { *has_date_bounds = true; *lo_d = a_lo; *hi_d = b_hi; }
			if (multi_out != NULL) *multi_out = a_hi + days <= b_lo;
			return true;
		}
	}
	return false;
}

static bool
series_rel_unpack(const Query *q, const List *outer_queries, Query **rq_out, Index *r1_out, Index *r2_out,
				  const RangeTblEntry **rte1_out, const RangeTblFunction **rtf_out)
{
	Query	   *rq;
	Node	   *n1,
			   *n2;
	Index		r1,
				r2;
	const RangeTblEntry *rte1,
			   *rte2;

	if (q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL ||
		q->hasWindowFuncs || q->hasTargetSRFs || q->jointree == NULL)
		return false;
	if (list_length(q->jointree->fromlist) == 1 && IsA(linitial(q->jointree->fromlist), JoinExpr))
	{
		const JoinExpr *j = linitial_node(JoinExpr, q->jointree->fromlist);

		if (j->jointype != JOIN_INNER || j->quals != NULL)
			return false;
		n1 = j->larg;
		n2 = j->rarg;
	}
	else if (list_length(q->jointree->fromlist) == 2)
	{
		n1 = linitial(q->jointree->fromlist);
		n2 = lsecond(q->jointree->fromlist);
	}
	else
		return false;
	if (!IsA(n1, RangeTblRef) || !IsA(n2, RangeTblRef))
		return false;
	rq = sift_cte_resolve_values_rtes(unconstify(Query *, q), outer_queries);
	if (rq->jointree == NULL || rq->jointree->quals != NULL)
		return false;
	r1 = ((const RangeTblRef *) n1)->rtindex;
	r2 = ((const RangeTblRef *) n2)->rtindex;
	rte1 = rt_fetch(r1, rq->rtable);
	rte2 = rt_fetch(r2, rq->rtable);
	if (rte1->rtekind != RTE_VALUES || rte1->values_lists == NIL)
	{
		const RangeTblEntry *tmp = rte1;
		Index		tr = r1;

		rte1 = rte2;
		r1 = r2;
		rte2 = tmp;
		r2 = tr;
	}
	if (rte1->rtekind != RTE_VALUES || rte1->values_lists == NIL || rte2->rtekind != RTE_FUNCTION ||
		list_length(rte2->functions) != 1 || contain_volatile_functions((Node *) rte2->functions))
		return false;
	*rq_out = rq;
	*r1_out = r1;
	*r2_out = r2;
	*rte1_out = rte1;
	*rtf_out = linitial_node(RangeTblFunction, rte2->functions);
	return true;
}

static bool
series_fn_ok(Node *fexpr, bool *has_date_bounds, DateADT *lo_d, DateADT *hi_d,
			 bool *multi_out, Const **c0_out, Const **c1_out, bool *clean_empty_out)
{
	const FuncExpr *fn;
	char	   *name;
	bool		is_gs;

	if (clean_empty_out != NULL) *clean_empty_out = false;
	if (!sift_cte_fold_spine_expr(fexpr, &fexpr) || fexpr == NULL || !IsA(fexpr, FuncExpr))
		return false;
	fn = (const FuncExpr *) fexpr;
	name = get_func_name(fn->funcid);
	is_gs = get_func_namespace(fn->funcid) == PG_CATALOG_NAMESPACE && name != NULL && strcmp(name, "generate_series") == 0;
	if (name != NULL) pfree(name);
	return is_gs && series_args_nonempty(fn, has_date_bounds, lo_d, hi_d, multi_out, c0_out, c1_out, clean_empty_out);
}

static bool
series_row_ok(const RangeTblFunction *rtf, Index r1, const List *row, bool *has_date_bounds, DateADT *lo_d, DateADT *hi_d, bool *multi_out)
{
	SeriesVarCtx ctx = {.varno = r1,.row = row,.ok = true};
	Node	   *fexpr = sift_cte_series_subst_mutator(rtf->funcexpr, &ctx);

	if (!ctx.ok)
		return false;
	return series_fn_ok(fexpr, has_date_bounds, lo_d, hi_d, multi_out, NULL, NULL, NULL);
}

bool
sift_cte_series_eval_fn(Node *fn_expr, Index rti, const List *row, Index fn_varno,
						  const FuncExpr *fn, const Const *fn_val,
						  bool *multi_out, Const **c0_out, Const **c1_out, bool *clean_empty_out,
						  Node **expr_out)
{
	SeriesVarCtx ctx = {.varno = rti,.fn_varno = fn_varno,.fn = fn,.fn_val = fn_val,.row = row,.ok = true};
	Node	   *sub = sift_cte_series_subst_mutator(fn_expr, &ctx);

	if (clean_empty_out != NULL) *clean_empty_out = false;
	if (!ctx.ok)
		return false;
	if (expr_out != NULL)
		return sift_cte_fold_spine_expr(sub, expr_out);
	return series_fn_ok(sub, NULL, NULL, NULL, multi_out, c0_out, c1_out, clean_empty_out);
}

bool
sift_cte_series_nonempty_ex(const Query *q, const List *outer_queries, SiftCteSpineProof proof, const Bitmapset *tracked)
{
	Query	   *rq;
	Index		r1, r2;
	const RangeTblEntry *rte1;
	const RangeTblFunction *rtf;

	if (!series_rel_unpack(q, outer_queries, &rq, &r1, &r2, &rte1, &rtf))
		return false;
	if (proof == CTE_SPINE_DISTINCT || (proof == CTE_SPINE_NONCONSTANT &&
		!sift_cte_series_column_ref(rq, r1, r2, rte1->values_lists, tracked)))
		return sift_cte_series_multi_ok(rq, rte1->values_lists, r1, r2, NULL, rtf, tracked);
	foreach_node(List, row, rte1->values_lists)
		if (series_row_ok(rtf, r1, row, NULL, NULL, NULL, NULL))
			return true;
	return false;
}

bool
sift_cte_func_series_nonempty(const RangeTblFunction *rtf)
{
	Node	   *fexpr = NULL;
	bool		ok = false;

	if (rtf != NULL && sift_cte_fold_spine_expr(rtf->funcexpr, &fexpr) && fexpr != NULL && IsA(fexpr, FuncExpr))
	{
		const FuncExpr *fn = (const FuncExpr *) fexpr;
		char	   *name = get_func_name(fn->funcid);

		ok = get_func_namespace(fn->funcid) == PG_CATALOG_NAMESPACE && name != NULL && strcmp(name, "generate_series") == 0 &&
			series_args_nonempty(fn, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
		if (name != NULL)
			pfree(name);
	}
	return ok;
}

bool
sift_cte_series_nonempty(const Query *q, const List *outer_queries)
{
	return sift_cte_series_nonempty_ex(q, outer_queries, CTE_SPINE_NONEMPTY, NULL);
}

static bool
series_expr_safe(Node *n, Index r2, DateADT lo_d, DateADT hi_d)
{
	const DateADT min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + 2;
	const DateADT max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE) - 2;

	if (n == NULL)
		return true;
	if (IsA(n, Const))
		return true;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		return v->varlevelsup == 0 && v->varno == r2 && v->varattno == 1;
	}
	if (IsA(n, RelabelType))
		return series_expr_safe((Node *) ((const RelabelType *) n)->arg, r2, lo_d, hi_d);
	if (IsA(n, FuncExpr) || IsA(n, OpExpr))
	{
		const Oid	fid = IsA(n, FuncExpr) ? ((const FuncExpr *) n)->funcid : get_opcode(((const OpExpr *) n)->opno);
		const List *args = IsA(n, FuncExpr) ? ((const FuncExpr *) n)->args : ((const OpExpr *) n)->args;

		if ((fid == F_DATE_TIMESTAMPTZ || fid == F_DATE_TIMESTAMP) && list_length(args) == 1)
			return series_expr_safe(linitial(args), r2, lo_d, hi_d);
		if ((fid == F_DATE_PL_INTERVAL || fid == F_DATE_MI_INTERVAL || fid == F_INTERVAL_PL_DATE) &&
			list_length(args) == 2)
		{
			const bool	iv_first = fid == F_INTERVAL_PL_DATE;
			Node	   *darg = iv_first ? lsecond(args) : linitial(args);
			const Const *iv = (const Const *) (iv_first ? linitial(args) : lsecond(args));
			int64		days = 0;

			if (!IsA(iv, Const) || iv->consttype != INTERVALOID)
				return false;
			if (iv->constisnull)
				return true;
			/* Allow 368 days for date_trunc backward shift when checking lower date bound. */
			return interval_max_days(DatumGetIntervalP(iv->constvalue), &days) &&
				(int64) lo_d - (days + 368) >= min_d && (int64) hi_d + days <= max_d &&
				series_expr_safe(darg, r2, lo_d, hi_d);
		}
	}
	return !contain_var_clause(n) && !contain_subplans(n) && !contain_volatile_functions(n) && !agg_node_may_raise(n);
}

bool
sift_cte_series_query_safe(const Query *q, const List *outer_queries)
{
	Query	   *rq;
	Index		r1,
				r2;
	const RangeTblEntry *rte1;
	const RangeTblFunction *rtf;

	if (q->setOperations != NULL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->sortClause != NIL || q->distinctClause != NIL ||
		!series_rel_unpack(q, outer_queries, &rq, &r1, &r2, &rte1, &rtf))
		return false;
	foreach_node(List, row, rte1->values_lists)
	{
		bool		has_date_bounds = false;
		DateADT		lo_d = 0,
					hi_d = 0;

		if (!series_row_ok(rtf, r1, row, &has_date_bounds, &lo_d, &hi_d, NULL) || !has_date_bounds)
			return false;
		foreach_node(TargetEntry, te, rq->targetList)
		{
			SeriesVarCtx ctx = {.varno = r1,.keep_varno = r2,.row = row,.ok = true};
			Node	   *e = sift_cte_series_subst_mutator((Node *) te->expr, &ctx);

			if (!ctx.ok || !sift_cte_fold_spine_expr(e, &e) || !series_expr_safe(e, r2, lo_d, hi_d))
				return false;
		}
	}
	return true;
}

static bool
window_quals_safe(Node *quals)
{
	return !agg_node_has_outer_ref(quals, 0) && !sift_cte_planner_replaces(quals, NULL) &&
		!contain_volatile_functions(quals) && sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP);
}

static bool
window_qual_cols_distinct(Node *quals, Index rti, const Query *const *wraps, const Index *wrap_rtis,
						  int from_wrap, int nwrap, const Query *win_sub, Bitmapset **seen_atts, List **seen_exprs)
{
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		List	   *vars;
		Var		   *v;
		Bitmapset  *cur;

		if (IsA(c, Const))
			continue;
		vars = pull_var_clause(c, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
		if (list_length(vars) != 1)
			return (list_free(vars), false);
		v = linitial_node(Var, vars);
		list_free(vars);
		if (v->varlevelsup != 0 || v->varno != rti || v->varattno <= 0)
			return false;
		cur = bms_make_singleton(v->varattno);
		for (int i = from_wrap; i < nwrap; i++)
		{
			Bitmapset  *next = NULL;
			int			att = -1;

			while ((att = bms_next_member(cur, att)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(wraps[i]->targetList, (AttrNumber) att);
				List	   *wvars = te != NULL && !te->resjunk ? pull_var_clause((Node *) te->expr, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS) : NIL;

				if (wvars == NIL)
					return (bms_free(cur), bms_free(next), false);
				foreach_node(Var, wv, wvars)
				{
					if (wv->varlevelsup != 0 || wv->varno != wrap_rtis[i] || wv->varattno <= 0)
						return (list_free(wvars), bms_free(cur), bms_free(next), false);
					next = bms_add_member(next, wv->varattno);
				}
				list_free(wvars);
			}
			bms_free(cur);
			cur = next;
		}
		{
			int			att = -1;

			while ((att = bms_next_member(cur, att)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(win_sub->targetList, (AttrNumber) att);

				if (te == NULL || te->resjunk || bms_is_member(att, *seen_atts))
					return (bms_free(cur), false);
				foreach_ptr(Node, prev, *seen_exprs)
					if (equal(te->expr, prev))
						return (bms_free(cur), false);
				*seen_atts = bms_add_member(*seen_atts, att);
				*seen_exprs = lappend(*seen_exprs, te->expr);
			}
		}
		bms_free(cur);
	}
	return true;
}

bool
sift_cte_window_subquery_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable, struct HTAB *folded_cache)
{
	const Query *cur_q = f, *win_sub = NULL, **wraps = NULL;
	Index	   *wrap_rtis = NULL;
	int			cap = 0;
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
	while (cur_rti >= 1 && cur_rti <= list_length(cur_q->rtable))
	{
		const RangeTblEntry *rte = rt_fetch(cur_rti, cur_q->rtable);
		const Query *sub = NULL, *fsub;
		List	   *next_stack = NIL;

		check_stack_depth();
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
			contain_volatile_functions((Node *) sub) || (fsub = sift_cte_folded_query_cached(folded_cache, sub)) == NULL)
			break;
		if (sub->hasWindowFuncs && sub->windowClause != NIL)
		{
			win_sub = sub;
			break;
		}
		if (sub->hasAggs || sub->groupClause != NIL || sub->groupingSets != NIL ||
			fsub->havingQual != NULL || sub->hasWindowFuncs || sub->distinctClause != NIL ||
			sub->hasTargetSRFs || sub->hasSubLinks || fsub->jointree == NULL ||
			list_length(fsub->jointree->fromlist) != 1 || !IsA(linitial(fsub->jointree->fromlist), RangeTblRef) ||
			(fsub->jointree->quals != NULL && !window_quals_safe(fsub->jointree->quals)))
			break;
		cur_rti = linitial_node(RangeTblRef, fsub->jointree->fromlist)->rtindex;
		if (nwrap == cap)
		{
			cap = cap == 0 ? 8 : 2 * cap;
			wraps = wraps == NULL ? palloc_array(const Query *, cap) : repalloc_array(wraps, const Query *, cap);
			wrap_rtis = wrap_rtis == NULL ? palloc_array(Index, cap) : repalloc_array(wrap_rtis, Index, cap);
		}
		wraps[nwrap] = fsub;
		wrap_rtis[nwrap++] = (Index) cur_rti;
		cur_q = fsub;
	}
	list_free(cur_stack);
	if (win_sub != NULL && rti >= 1 && rti <= nrtable &&
		sift_cte_window_quals_status(f->jointree->quals, (Index) rti, wraps, wrap_rtis, 0, nwrap, win_sub, &any_push))
	{
		Bitmapset  *seen_atts = NULL;
		List	   *seen_exprs = NIL;

		ok = window_qual_cols_distinct(f->jointree->quals, (Index) rti, wraps, wrap_rtis, 0, nwrap, win_sub, &seen_atts, &seen_exprs);
		for (int i = 0; i < nwrap && ok; i++)
			if (wraps[i]->jointree->quals != NULL)
				ok = sift_cte_window_quals_status(wraps[i]->jointree->quals, wrap_rtis[i], wraps, wrap_rtis, i + 1, nwrap, win_sub, &any_push) &&
					window_qual_cols_distinct(wraps[i]->jointree->quals, wrap_rtis[i], wraps, wrap_rtis, i + 1, nwrap, win_sub, &seen_atts, &seen_exprs);
		bms_free(seen_atts);
		list_free(seen_exprs);
	}
	if (nwrap != 0)
	{
		pfree(wraps);
		pfree(wrap_rtis);
	}
	if (!ok || any_push)
		return false;
	rt_flags[rti] = RT_UNCOND | (whole ? RT_WHOLE : 0) |
		(q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL) &&
		 !sift_cte_planner_replaces(q->havingQual, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0);
	return true;
}

bool
sift_cte_rel_unnullable_in_from(const Node *n, Index rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex == (int) rti;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (sift_cte_rel_unnullable_in_from(item, rti))
				return true;
		return false;
	}
	return IsA(n, JoinExpr) &&
		((((const JoinExpr *) n)->jointype == JOIN_INNER &&
		  (sift_cte_rel_unnullable_in_from(((const JoinExpr *) n)->larg, rti) || sift_cte_rel_unnullable_in_from(((const JoinExpr *) n)->rarg, rti))) ||
		 ((((const JoinExpr *) n)->jointype == JOIN_LEFT || ((const JoinExpr *) n)->jointype == JOIN_SEMI || ((const JoinExpr *) n)->jointype == JOIN_ANTI) &&
		  sift_cte_rel_unnullable_in_from(((const JoinExpr *) n)->larg, rti)) ||
		 (((const JoinExpr *) n)->jointype == JOIN_RIGHT && sift_cte_rel_unnullable_in_from(((const JoinExpr *) n)->rarg, rti)));
}

typedef struct ExistsVarsCx { int depth; bool ok; } ExistsVarsCx;

static bool
exists_vars_at_depth_walker(Node *n, ExistsVarsCx *cx)
{
	if (n == NULL || !cx->ok)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
		return ((int) ((const Var *) n)->varlevelsup != cx->depth || ((const Var *) n)->varattno <= 0 ||
				!bms_is_empty(((const Var *) n)->varnullingrels)) ? ((cx->ok = false), true) : false;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, Query) || IsA(n, Aggref) ||
		IsA(n, WindowFunc) || IsA(n, GroupingFunc) || IsA(n, PlaceHolderVar))
		return (cx->ok = false), true;
	return expression_tree_walker(n, exists_vars_at_depth_walker, cx);
}

static bool
match_srf_rte(const Query *body, Index reader_varno, const RangeTblEntry *fn_rte, int depth,
			  const RangeTblEntry *er, int er_depth, const Bitmapset *tvars)
{
	const RangeTblFunction *rd_rtf, *er_rtf;
	const FuncExpr *rd_fn, *er_fn;
	ExistsVarsCx ecx = {.depth = er_depth, .ok = true};
	Node	   *remapped_args, *er_args;
	Relids		rvars;
	bool		args_match;

	if (fn_rte == NULL || er == NULL || fn_rte->rtekind != RTE_FUNCTION || er->rtekind != RTE_FUNCTION ||
		fn_rte->securityQuals != NIL || er->securityQuals != NIL || fn_rte->funcordinality != er->funcordinality ||
		list_length(fn_rte->functions) != 1 || list_length(er->functions) != 1)
		return false;
	rd_rtf = linitial_node(RangeTblFunction, fn_rte->functions);
	er_rtf = linitial_node(RangeTblFunction, er->functions);
	if (rd_rtf->funcparams != NULL || er_rtf->funcparams != NULL || rd_rtf->funccolcount != er_rtf->funccolcount ||
		!equal(rd_rtf->funccolnames, er_rtf->funccolnames) || !equal(rd_rtf->funccoltypes, er_rtf->funccoltypes) ||
		!equal(rd_rtf->funccoltypmods, er_rtf->funccoltypmods) || !equal(rd_rtf->funccolcollations, er_rtf->funccolcollations) ||
		!IsA(rd_rtf->funcexpr, FuncExpr) || !IsA(er_rtf->funcexpr, FuncExpr) ||
		!sift_cte_no_sql_func((const Node *) er->functions) || !sift_cte_no_sql_func((const Node *) fn_rte->functions))
		return false;
	rd_fn = (const FuncExpr *) rd_rtf->funcexpr;
	er_fn = (const FuncExpr *) er_rtf->funcexpr;
	if (rd_fn->funcid != er_fn->funcid || rd_fn->funcresulttype != er_fn->funcresulttype ||
		rd_fn->funccollid != er_fn->funccollid || rd_fn->inputcollid != er_fn->inputcollid || rd_fn->funcvariadic != er_fn->funcvariadic)
		return false;
	if (!sift_cte_remap_reader_expr((Node *) rd_fn->args, body, reader_varno, depth, false, &remapped_args) ||
		!sift_cte_fold_spine_expr(remapped_args, &remapped_args))
		return false;
	rvars = pull_varnos(NULL, remapped_args);
	args_match = bms_is_subset(rvars, tvars);
	bms_free(rvars);
	exists_vars_at_depth_walker((Node *) er_fn->args, &ecx);
	if (!args_match || !ecx.ok)
		return false;
	er_args = copyObject((Node *) er_fn->args);
	IncrementVarSublevelsUp(er_args, -er_depth, er_depth);
	return sift_cte_fold_spine_expr(er_args, &er_args) && equal(er_args, remapped_args);
}

typedef struct RemapSeenCx { Index cur_rti; const List *sub_tlist; bool ok; bool other; } RemapSeenCx;

static Node *
remap_seen_lhs_mutator(Node *n, RemapSeenCx *cx)
{
	if (n == NULL || !cx->ok)
		return NULL;
	if (IsA(n, Var))
	{
		Var *v = (Var *) n;
		const TargetEntry *te;
		const Node *e;

		if (v->varlevelsup != 0 || v->varno != cx->cur_rti)
		{
			Var *outer = copyObject(v);

			outer->varlevelsup++;
			cx->other = true;
			return (Node *) outer;
		}
		if (v->varattno <= 0 ||
			(te = get_tle_by_resno((List *) cx->sub_tlist, v->varattno)) == NULL || te->resjunk)
			return (cx->ok = false), NULL;
		e = (const Node *) te->expr;
		while (e != NULL && IsA(e, RelabelType))
			e = (const Node *) ((const RelabelType *) e)->arg;
		return copyObject(unconstify(Node *, e));
	}
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, Query))
		return (cx->ok = false), NULL;
	return expression_tree_mutator(n, remap_seen_lhs_mutator, cx);
}

bool
sift_cte_exists_same_srf(const List *parents_top_first, const Query *body, Node *c,
						 Index reader_varno, const RangeTblEntry *fn_rte, int depth,
						 const Bitmapset *tvars, const List *safe_queries)
{
	const SubLink *sl = IsA(c, SubLink) ? (const SubLink *) c : NULL;
	const Query *sq, *cur;
	const RangeTblEntry *er = NULL;
	int			path_rtis[4], path_len = 0, r = -1;
	List	   *seen_lhs = NIL;
	Query	   *chk_sq, *cq;

	if (sl == NULL || bms_is_empty(tvars) || sl->subLinkType != EXISTS_SUBLINK ||
		sl->testexpr != NULL || sl->subselect == NULL || !IsA(sl->subselect, Query))
		return false;
	while ((r = bms_next_member(tvars, r)) >= 0)
		if (r < 1 || r > list_length(body->rtable) || rt_fetch(r, body->rtable)->rtekind == RTE_JOIN ||
			!sift_cte_rel_unnullable_in_from((const Node *) body->jointree, (Index) r))
			return false;
	cur = sq = (const Query *) sl->subselect;
	for (int hop = 0; hop < lengthof(path_rtis); hop++)
	{
		Node	   *n;
		int			rti;
		const RangeTblEntry *rte;
		List	   *next_seen = NIL,
				   *other_seen = NIL,
				   *qvars;
		bool		only_rti = true;

		if (cur == NULL || cur->commandType != CMD_SELECT || cur->hasModifyingCTE || cur->hasRowSecurity ||
			cur->setOperations != NULL || cur->limitCount != NULL || cur->limitOffset != NULL ||
			cur->cteList != NIL || cur->rowMarks != NIL || cur->hasTargetSRFs || cur->hasWindowFuncs ||
			cur->hasAggs || cur->groupClause != NIL || cur->groupingSets != NIL || cur->havingQual != NULL ||
			cur->distinctClause != NIL || cur->jointree == NULL ||
			list_length(cur->jointree->fromlist) != 1 ||
			!sift_cte_quals_ec_safe_seen(cur->jointree->quals, EC_ALLOW_EXPR_EQ | EC_LEVEL0_ONLY, &seen_lhs))
		{
			list_free(seen_lhs);
			return false;
		}
		for (n = linitial(cur->jointree->fromlist); IsA(n, JoinExpr); n = ((const JoinExpr *) n)->larg)
			if (((const JoinExpr *) n)->jointype != JOIN_LEFT)
			{
				list_free(seen_lhs);
				return false;
			}
		if (!IsA(n, RangeTblRef) || (rti = ((const RangeTblRef *) n)->rtindex) < 1 || rti > list_length(cur->rtable))
		{
			list_free(seen_lhs);
			return false;
		}
		foreach_ptr(Node, qual, make_ands_implicit((Expr *) cur->jointree->quals))
			if (IsA(qual, NullTest) || !agg_node_nonstrict(qual))
			{
				qvars = pull_var_clause(qual, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
				foreach_node(Var, v, qvars)
					if (v->varlevelsup == 0 && (v->varno != (Index) rti || v->varattno <= 0))
					{ only_rti = false; break; }
				list_free(qvars);
				if (!only_rti)
					break;
			}
		if (!only_rti)
		{
			list_free(seen_lhs);
			return false;
		}
		path_rtis[path_len++] = rti;
		rte = rt_fetch(rti, cur->rtable);
		if (rte->rtekind == RTE_FUNCTION) { er = rte; break; }
		if (rte->rtekind != RTE_SUBQUERY || rte->subquery == NULL || rte->securityQuals != NIL)
		{
			list_free(seen_lhs);
			return false;
		}
		foreach_ptr(Node, prev, seen_lhs)
		{
			RemapSeenCx rcx = {.cur_rti = (Index) rti, .sub_tlist = rte->subquery->targetList, .ok = true};
			Node	   *mapped = remap_seen_lhs_mutator(prev, &rcx);
			Node	   *folded = NULL;
			bool		dup = false;

			if (!rcx.ok || mapped == NULL || !sift_cte_fold_spine_expr_at_depth(mapped, &folded, path_len + 1) ||
				!contain_vars_of_level(folded, 0))
			{
				list_free(other_seen); list_free(next_seen); list_free(seen_lhs);
				return false;
			}
			while (IsA(folded, RelabelType))
				folded = (Node *) ((const RelabelType *) folded)->arg;
			foreach_ptr(Node, ex, next_seen)
				if (equal(ex, folded)) { dup = true; break; }
			foreach_ptr(Node, ex, other_seen)
				if (equal(ex, folded)) { dup = true; break; }
			if (dup)
			{
				list_free(other_seen); list_free(next_seen); list_free(seen_lhs);
				return false;
			}
			if (rcx.other)
				other_seen = lappend(other_seen, folded);
			else
				next_seen = lappend(next_seen, folded);
		}
		list_free(other_seen);
		list_free(seen_lhs);
		seen_lhs = next_seen;
		cur = rte->subquery;
	}
	list_free(seen_lhs);
	if (!match_srf_rte(body, reader_varno, fn_rte, depth, er, path_len, tvars))
		return false;
	cq = chk_sq = copyObject(unconstify(Query *, sq));
	for (int i = 0; i < path_len - 1; i++)
		cq = rt_fetch(path_rtis[i], cq->rtable)->subquery;
	rt_fetch(path_rtis[path_len - 1], cq->rtable)->functions = NIL;
	return !contain_volatile_functions((Node *) chk_sq) && !agg_query_has_extern_param((Node *) chk_sq) &&
		!agg_cte_body_expr_may_raise_stack(parents_top_first, unconstify(Query *, body), (Node *) list_make1(chk_sq), safe_queries, false);
}

static void
mat_barrier_from_walk(const Query *q, const List *stack, const Node *n, const Query *owner, const char *name,
					  const Bitmapset *qvars, uint8 keep_flags, uint8 *rt_flags, int nrtable, List **barriers_out)
{
	if (n == NULL)
		return;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte = (rti >= 1 && rti <= nrtable && rt_flags[rti] == 0) ? rt_fetch(rti, q->rtable) : NULL;
		CommonTableExpr *cte = NULL;

		if (rte == NULL || rte->rtekind != RTE_CTE || rte->self_reference || rte->securityQuals != NIL ||
			rte->lateral || rte->ctelevelsup >= (Index) list_length(stack))
			return;
		foreach_node(CommonTableExpr, c, list_nth_node(Query, stack, rte->ctelevelsup)->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0) { cte = c; break; }
		if (cte == NULL || cte->cterecursive || (list_nth(stack, rte->ctelevelsup) == owner && strcmp(cte->ctename, name) == 0) ||
			sift_cte_inlined(cte) || !(cte->ctematerialized == CTEMaterializeAlways ||
									   (cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount > 1)) ||
			(!bms_is_empty(qvars) && (bms_num_members(qvars) != 1 || !bms_is_member(rti, qvars))))
			return;
		rt_flags[rti] = keep_flags;
		if (barriers_out != NULL)
			*barriers_out = list_append_unique_ptr(*barriers_out, cte);
	}
	else if (IsA(n, FromExpr) && list_length(((const FromExpr *) n)->fromlist) == 1)
		mat_barrier_from_walk(q, stack, linitial(((const FromExpr *) n)->fromlist), owner, name, qvars, keep_flags, rt_flags, nrtable, barriers_out);
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;
		const Node *sides[2] = {(j->jointype == JOIN_LEFT || j->jointype == JOIN_FULL) ? j->larg : NULL,
			(j->jointype == JOIN_RIGHT || j->jointype == JOIN_FULL) ? j->rarg : NULL}, *other[2] = {j->rarg, j->larg};

		for (int i = 0; i < 2; i++)
			if (sides[i] != NULL)
			{
				Relids rels = get_relids_in_jointree(unconstify(Node *, other[i]), true, true);

				if (!bms_overlap(qvars, rels))
					mat_barrier_from_walk(q, stack, sides[i], owner, name, qvars, keep_flags, rt_flags, nrtable, barriers_out);
				bms_free(rels);
			}
	}
}

void
sift_cte_mat_barrier_props(const Query *q, const Query *f, const List *stack, const Query *owner,
						   const char *name, bool whole, uint8 *rt_flags, int nrtable, List **barriers_out)
{
	Node	   *quals = f->jointree != NULL ? f->jointree->quals : NULL;
	Relids		qvars;

	if (q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		f->havingQual != NULL || q->havingQual != NULL || q->setOperations != NULL ||
		q->rowMarks != NIL || q->hasTargetSRFs || quals == NULL ||
		agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
		sift_cte_planner_replaces(quals, NULL) || contain_volatile_functions(quals) ||
		agg_node_may_raise(quals) || !sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL))
		return;
	qvars = pull_varnos(NULL, quals);
	mat_barrier_from_walk(q, stack, (const Node *) f->jointree, owner, name, qvars,
						  RT_UNCOND | (whole ? RT_WHOLE : 0) |
						  (!sift_cte_planner_replaces((Node *) q->targetList, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0),
						  rt_flags, nrtable, barriers_out);
	bms_free(qvars);
}
