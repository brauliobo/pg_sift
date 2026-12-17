/*
 * agg/date_bounds.c - date, timestamp, and interval bounds under row conditions (agg/int_bounds.h)
 */
#include "postgres.h"
#include "access/nbtree.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/int_bounds.h"

List *
agg_append_and_quals(List *q, Node *n)
{
	if (n == NULL)
		return q;
	if (IsA(n, List))
	{
		foreach_ptr(Node, c, (List *) n)
			q = agg_append_and_quals(q, c);
		return q;
	}
	if (is_andclause(n))
	{
		foreach_ptr(Node, c, ((BoolExpr *) n)->args)
			q = agg_append_and_quals(q, c);
		return q;
	}
	return lappend(q, n);
}

static bool
same_date_var(const Node *n, const Var *v)
{
	const Var  *a = (const Var *) n;
	return IsA(n, Var) && a->varno == v->varno && a->varattno == v->varattno &&
		a->varlevelsup == v->varlevelsup && a->vartype == v->vartype && bms_is_subset(a->varnullingrels, v->varnullingrels);
}
static bool
cmp_bound_other(const Node *c, const Var *v, Oid typid, int *strategy, const Node **other_out)
{
	const OpExpr *o = (const OpExpr *) c;
	bool		right;
	Oid			opf;
	if (!IsA(c, OpExpr) || list_length(o->args) != 2 || o->opno >= FirstNormalObjectId)
		return false;
	right = same_date_var(lsecond(o->args), v);
	if (!right && !same_date_var(linitial(o->args), v))
		return false;
	*other_out = right ? linitial(o->args) : lsecond(o->args);
	opf = lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	*strategy = OidIsValid(opf) ? get_op_opfamily_strategy(o->opno, opf) : 0;
	if (right && *strategy != 0)
		*strategy = BTCommuteStrategyNumber(*strategy);
	return *strategy >= BTLessStrategyNumber && *strategy <= BTGreaterStrategyNumber;
}
static bool
time_cmp_bound(const Node *c, const Var *v, Oid typid, int *strategy, Const **k)
{
	const Node *other;
	if (!cmp_bound_other(c, v, typid, strategy, &other) || !IsA(other, Const) || ((const Const *) other)->constisnull || ((const Const *) other)->consttype != typid)
		return false;
	*k = (Const *) other;
	return true;
}
static bool
date_operand_bounds(const Node *other, List *rtable, int32 *lo_out, int32 *hi_out, bool *has_nobegin, bool *has_noend)
{
	*has_nobegin = *has_noend = false;
	if (IsA(other, Const))
	{
		const Const *c = (const Const *) other;
		DateADT		d;
		if (c->constisnull || c->consttype != DATEOID)
			return false;
		d = DatumGetDateADT(c->constvalue);
		if (DATE_NOT_FINITE(d))
		{
			*has_nobegin = DATE_IS_NOBEGIN(d);
			*has_noend = DATE_IS_NOEND(d);
			*lo_out = *hi_out = DATE_IS_NOBEGIN(d) ? PG_INT32_MIN : PG_INT32_MAX;
			return true;
		}
		*lo_out = *hi_out = d;
		return true;
	}
	if (IsA(other, Var) && rtable != NIL)
	{
		const Var  *v = (const Var *) other;
		const RangeTblEntry *rte = v->varlevelsup == 0 && v->varno >= 1 && v->varno <= list_length(rtable) ?
			rt_fetch(v->varno, rtable) : NULL;
		int32		dlo = PG_INT32_MAX,
					dhi = PG_INT32_MIN;
		bool		any = false;

		if (rte == NULL || rte->rtekind != RTE_VALUES || rte->values_lists == NIL || v->varattno < 1)
			return false;
		foreach_node(List, row, rte->values_lists)
		{
			const Const *c = v->varattno <= list_length(row) ? list_nth(row, v->varattno - 1) : NULL;
			DateADT		d;

			if (c == NULL || !IsA(c, Const) || c->consttype != DATEOID)
				return false;
			if (c->constisnull)
				continue;
			d = DatumGetDateADT(c->constvalue);
			if (DATE_NOT_FINITE(d))
			{
				*has_nobegin |= DATE_IS_NOBEGIN(d);
				*has_noend |= DATE_IS_NOEND(d);
				continue;
			}
			dlo = Min(dlo, d);
			dhi = Max(dhi, d);
			any = true;
		}
		*lo_out = *has_nobegin ? PG_INT32_MIN : dlo;
		*hi_out = *has_noend ? PG_INT32_MAX : dhi;
		return any || *has_nobegin || *has_noend;
	}
	return false;
}

static bool
date_cmp_bound(const Node *c, const Var *v, List *rtable, int *strategy, int32 *blo, int32 *bhi, bool *has_nobegin, bool *has_noend)
{
	const Node *other;

	return cmp_bound_other(c, v, DATEOID, strategy, &other) &&
		date_operand_bounds(other, rtable, blo, bhi, has_nobegin, has_noend);
}

static int
trunc_unit_back_days(const Const *u)
{
	static const struct
	{
		const char *name;
		int			days;
	} map[] = {
		{"microsecond", 1}, {"microseconds", 1}, {"millisecond", 1}, {"milliseconds", 1}, {"second", 1}, {"seconds", 1}, {"minute", 1}, {"minutes", 1}, {"hour", 1}, {"hours", 1}, {"day", 1}, {"days", 1},
		{"week", 7}, {"weeks", 7}, {"month", 31}, {"months", 31}, {"quarter", 92}, {"quarters", 92}, {"year", 366}, {"years", 366},
		{"decade", 366002}, {"decades", 366002}, {"century", 366002}, {"centuries", 366002}, {"millennium", 366002}, {"millennia", 366002},
	};
	char	   *s;
	int			days = -1;

	if (u == NULL || !IsA(u, Const) || u->constisnull || u->consttype != TEXTOID)
		return -1;
	s = TextDatumGetCString(u->constvalue);
	for (int i = 0; i < lengthof(map) && days < 0; i++)
		if (pg_strcasecmp(s, map[i].name) == 0)
			days = map[i].days;
	pfree(s);
	return days;
}

static const RangeTblEntry *
cte_values_rte(const Var *rv, const List *rtable, const List *queries, int *att_out)
{
	const RangeTblEntry *rte;

	if (rv->varlevelsup != 0 || rv->varno < 1 || rv->varno > (Index) list_length(rtable))
		return NULL;
	rte = rt_fetch(rv->varno, rtable);
	if (rte->rtekind == RTE_CTE && !rte->self_reference && queries != NIL && (int) rte->ctelevelsup < list_length(queries))
	{
		const Query *owner = list_nth_node(Query, queries, list_length(queries) - 1 - (int) rte->ctelevelsup);

		foreach_node(CommonTableExpr, cte, owner->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
			{
				const Query *q = castNode(Query, cte->ctequery);

				while (q != NULL && q->commandType == CMD_SELECT && q->setOperations == NULL && list_length(q->rtable) == 1)
				{
					const RangeTblEntry *inner = linitial_node(RangeTblEntry, q->rtable);
					const TargetEntry *te;

					if ((inner->rtekind != RTE_SUBQUERY && inner->rtekind != RTE_VALUES) ||
						(te = get_tle_by_resno(q->targetList, rv->varattno)) == NULL ||
						!IsA(te->expr, Var) || ((const Var *) te->expr)->varlevelsup != 0)
						return NULL;
					*att_out = ((const Var *) te->expr)->varattno;
					if (inner->rtekind == RTE_VALUES)
						return inner;
					q = inner->subquery;
					rv = (const Var *) te->expr;
				}
				return NULL;
			}
	}
	if (rte->rtekind == RTE_VALUES)
	{
		*att_out = rv->varattno;
		return rte;
	}
	return NULL;
}

bool
agg_interval_day_bounds(Node *n, List *rtable, List *queries, int64 *min_days, int64 *max_days)
{
	int64		mlo = PG_INT64_MAX,
				mhi = PG_INT64_MIN;
	bool		any = false;

	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;
		const Interval *iv;
		int64		td;

		if (c->consttype != INTERVALOID)
			return false;
		if (c->constisnull)
			return (*min_days = 0, *max_days = 0, true);
		iv = DatumGetIntervalP(c->constvalue);
		if (INTERVAL_NOT_FINITE(iv) || iv->month < -1000000 || iv->month > 1000000 ||
			iv->day < -30000000 || iv->day > 30000000 ||
			(td = iv->time / USECS_PER_DAY) < -30000000 || td > 30000000)
			return false;
		{
			const int64 m_lo = iv->month >= 0 ? (int64) iv->month * 28 : (int64) iv->month * 31;
			const int64 m_hi = iv->month >= 0 ? (int64) iv->month * 31 : (int64) iv->month * 28;
			const int64 md_lo = m_lo + (int64) iv->day;
			const int64 md_hi = m_hi + (int64) iv->day;
			const int64 mdt_lo = md_lo + td - (iv->time % USECS_PER_DAY < 0 ? 1 : 0);
			const int64 mdt_hi = md_hi + td + (iv->time % USECS_PER_DAY > 0 ? 1 : 0);
			int64		lo = Min(0, m_lo);
			int64		hi = Max(0, m_hi);

			lo = Min(lo, md_lo);
			*min_days = Min(lo, mdt_lo);
			hi = Max(hi, md_hi);
			*max_days = Max(hi, mdt_hi);
		}
		return true;
	}
	if (IsA(n, Var) && rtable != NIL)
	{
		int			att = 0;
		const RangeTblEntry *vrte = cte_values_rte((const Var *) n, rtable, queries, &att);

		if (vrte == NULL || vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL || att < 1)
			return false;
		foreach_node(List, row, vrte->values_lists)
		{
			Node	   *cell = att <= list_length(row) ? list_nth(row, att - 1) : NULL;
			int64		clo,
						chi;

			if (cell == NULL || !IsA(cell, Const) || ((Const *) cell)->consttype != INTERVALOID)
				return false;
			if (((Const *) cell)->constisnull)
				continue;
			if (!agg_interval_day_bounds(cell, NIL, NIL, &clo, &chi))
				return false;
			mlo = Min(mlo, clo);
			mhi = Max(mhi, chi);
			any = true;
		}
		*min_days = any ? mlo : 0;
		*max_days = any ? mhi : 0;
		return true;
	}
	return false;
}

static bool
date_in_range_depth(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable, int depth)
{
	int32		dlo = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
				dhi = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
	bool		no_lo_inf = false,
				no_hi_inf = false;
	List	   *qlist;

	if (depth > 4)
		return false;
	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *ce = (const CaseExpr *) n;

		foreach_node(CaseWhen, w, ce->args)
			if (!date_in_range_depth((Node *) w->result, lo, hi, allow_inf, quals, rtable, depth + 1))
				return false;
		return ce->defresult == NULL ||
			date_in_range_depth((Node *) ce->defresult, lo, hi, allow_inf, quals, rtable, depth + 1);
	}
	if (IsA(n, CoerceViaIO))
	{
		DateADT		clo,
					chi;
		bool		has_d = false;

		return depth < 4 && agg_iso_date_cast_bounds((const CoerceViaIO *) n, &clo, &chi, &has_d) &&
			(!has_d || (clo >= lo && chi <= hi));
	}
	if (IsA(n, FuncExpr) && list_length(((FuncExpr *) n)->args) == 1 &&
		(((FuncExpr *) n)->funcid == F_DATE_TIMESTAMPTZ || ((FuncExpr *) n)->funcid == F_DATE_TIMESTAMP))
	{
		const FuncExpr *tr = (const FuncExpr *) linitial(((FuncExpr *) n)->args);

		if (IsA(tr, FuncExpr) && list_length(tr->args) == 2 &&
			(tr->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ || tr->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP))
		{
			const int	back = trunc_unit_back_days(linitial(tr->args));
			Node	   *ts_arg = lsecond(tr->args);

			while (ts_arg != NULL && IsA(ts_arg, RelabelType))
				ts_arg = (Node *) ((RelabelType *) ts_arg)->arg;
			if (back >= 0 && ts_arg != NULL && IsA(ts_arg, FuncExpr) && list_length(((FuncExpr *) ts_arg)->args) == 1 &&
				(((FuncExpr *) ts_arg)->funcid == F_TIMESTAMPTZ_DATE || ((FuncExpr *) ts_arg)->funcid == F_TIMESTAMP_DATE))
			{
				const int32 margin = ((FuncExpr *) ts_arg)->funcid == F_TIMESTAMPTZ_DATE ? 1 : 0;
				const int64 nlo = Max((int64) lo + back, (int64) (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin),
							nhi = Min((int64) hi, (int64) (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin);

				return nlo <= nhi && date_in_range_depth(linitial(((FuncExpr *) ts_arg)->args), (int32) nlo, (int32) nhi, allow_inf, quals, rtable, depth + 1);
			}
		}
	}
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;
		DateADT		d;

		if (c->constisnull)
			return true;
		if (c->consttype != DATEOID)
			return false;
		d = DatumGetDateADT(c->constvalue);
		return DATE_NOT_FINITE(d) ? allow_inf : d >= lo && d <= hi;
	}
	if (IsA(n, SQLValueFunction) && ((const SQLValueFunction *) n)->op == SVFOP_CURRENT_DATE && IsTransactionState())
	{
		const DateADT today = GetSQLCurrentDate();

		return !DATE_NOT_FINITE(today) && (int64) today - 3650 >= lo && (int64) today + 3650 <= hi;
	}
	if (!IsA(n, Var) || exprType(n) != DATEOID)
		return false;
	if (rtable != NIL)
	{
		int32		vlo,
					vhi;
		bool		has_nb,
					has_ne;

		if (date_operand_bounds(n, rtable, &vlo, &vhi, &has_nb, &has_ne))
		{
			if (!allow_inf && (has_nb || has_ne))
				return false;
			if (!has_nb && !has_ne && vlo >= lo && vhi <= hi)
				return true;
			if (!has_nb && !has_ne)
			{
				dlo = Max(dlo, vlo);
				dhi = Min(dhi, vhi);
				no_lo_inf = no_hi_inf = true;
			}
		}
	}
	if (quals == NULL && !(no_lo_inf && no_hi_inf))
		return false;
	qlist = agg_append_and_quals(NIL, quals);
	foreach_ptr(Node, c, qlist)
	{
		int			strat;
		int32		blo,
					bhi;
		bool		has_nb,
					has_ne;

		if (depth < 4 && is_orclause(c) && ((BoolExpr *) c)->args != NIL)
		{
			bool		all_in = true;

			foreach_ptr(Node, arm, ((BoolExpr *) c)->args)
				if (!date_in_range_depth(n, lo, hi, allow_inf, arm, rtable, depth + 1))
				{
					all_in = false;
					break;
				}
			if (all_in)
			{
				list_free(qlist);
				return true;
			}
			continue;
		}
		if (!date_cmp_bound(c, (const Var *) n, rtable, &strat, &blo, &bhi, &has_nb, &has_ne))
			continue;
		if (strat == BTEqualStrategyNumber)
		{
			if (!has_nb)
			{
				no_lo_inf = true;
				dlo = Max(dlo, blo);
			}
			if (!has_ne)
			{
				no_hi_inf = true;
				dhi = Min(dhi, bhi);
			}
		}
		if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			if (!has_nb)
			{
				no_lo_inf = true;
				if (strat != BTGreaterStrategyNumber || blo < PG_INT32_MAX)
					dlo = Max(dlo, blo + (strat == BTGreaterStrategyNumber));
			}
			else if (strat == BTGreaterStrategyNumber && !has_ne)
				no_lo_inf = true;
		}
		if (strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
		{
			if (!has_ne)
			{
				no_hi_inf = true;
				if (strat != BTLessStrategyNumber || bhi > PG_INT32_MIN)
					dhi = Min(dhi, bhi - (strat == BTLessStrategyNumber));
			}
			else if (strat == BTLessStrategyNumber && !has_nb)
				no_hi_inf = true;
		}
	}
	list_free(qlist);
	return (allow_inf || (no_lo_inf && no_hi_inf)) && dlo <= dhi && dlo >= lo && dhi <= hi;
}

bool
agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable)
{
	return date_in_range_depth(n, lo, hi, allow_inf, quals, rtable, 0);
}

bool
agg_time_in_range(Node *n, int64 lo_us, int64 hi_us, bool allow_inf, Node *quals, List *rtable)
{
	Oid			t;
	int64		vlo = MIN_TIMESTAMP,
				vhi = END_TIMESTAMP - 1;
	bool		no_lo_inf = false,
				no_hi_inf = false;
	List	   *qlist;

	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	t = exprType(n);
	if (t == DATEOID)
	{
		const int32 min_d = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
					max_d = TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		const int64 dlo = lo_us / USECS_PER_DAY + (lo_us % USECS_PER_DAY > 0),
					dhi = hi_us / USECS_PER_DAY - (hi_us % USECS_PER_DAY < 0);

		return dlo <= dhi && agg_date_in_range(n, (int32) Max(dlo, min_d), (int32) Min(dhi, max_d), allow_inf, quals, rtable);
	}
	if (IsA(n, FuncExpr) && list_length(((FuncExpr *) n)->args) == 1 &&
		(((FuncExpr *) n)->funcid == F_TIMESTAMP_DATE || ((FuncExpr *) n)->funcid == F_TIMESTAMPTZ_DATE))
	{
		const int32 margin = ((FuncExpr *) n)->funcid == F_TIMESTAMPTZ_DATE ? 1 : 0;
		const int32 min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin,
					max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin;
		const int64 dlo = lo_us / USECS_PER_DAY + (lo_us % USECS_PER_DAY > 0),
					dhi = hi_us / USECS_PER_DAY - (hi_us % USECS_PER_DAY < 0);

		return dlo <= dhi &&
			agg_date_in_range(linitial(((FuncExpr *) n)->args), (int32) Max(dlo, min_d), (int32) Min(dhi, max_d), allow_inf, quals, rtable);
	}
	if (IsA(n, FuncExpr) && list_length(((FuncExpr *) n)->args) == 1 &&
		(((FuncExpr *) n)->funcid == F_DATE_TIMESTAMP || ((FuncExpr *) n)->funcid == F_DATE_TIMESTAMPTZ))
	{
		const int64 margin = ((FuncExpr *) n)->funcid == F_DATE_TIMESTAMPTZ ? USECS_PER_DAY : 0;
		const int64 nlo = Max(lo_us, MIN_TIMESTAMP) + margin,
					nhi = Min(hi_us, END_TIMESTAMP - 1) - margin;

		return nlo <= nhi && agg_time_in_range(linitial(((FuncExpr *) n)->args), nlo, nhi, allow_inf, quals, rtable);
	}
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;
		Timestamp	ts;

		if (c->constisnull)
			return true;
		if (c->consttype != TIMESTAMPOID && c->consttype != TIMESTAMPTZOID)
			return false;
		ts = DatumGetTimestamp(c->constvalue);
		return TIMESTAMP_NOT_FINITE(ts) ? allow_inf : ts >= lo_us && ts <= hi_us;
	}
	if (!IsA(n, Var) || (t != TIMESTAMPOID && t != TIMESTAMPTZOID) || quals == NULL)
		return false;
	qlist = agg_append_and_quals(NIL, quals);
	foreach_ptr(Node, c, qlist)
	{
		int			strat;
		Const	   *k;
		Timestamp	ts;

		if (!time_cmp_bound(c, (const Var *) n, t, &strat, &k))
			continue;
		ts = DatumGetTimestamp(k->constvalue);
		if (TIMESTAMP_NOT_FINITE(ts))
		{
			if ((strat == BTGreaterStrategyNumber && TIMESTAMP_IS_NOBEGIN(ts)) || (strat == BTGreaterEqualStrategyNumber && !TIMESTAMP_IS_NOBEGIN(ts)))
				no_lo_inf = true;
			if ((strat == BTLessStrategyNumber && TIMESTAMP_IS_NOEND(ts)) || (strat == BTLessEqualStrategyNumber && !TIMESTAMP_IS_NOEND(ts)))
				no_hi_inf = true;
			continue;
		}
		if (strat == BTEqualStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			no_lo_inf = true;
			if (strat != BTGreaterStrategyNumber || ts < PG_INT64_MAX)
				vlo = Max(vlo, ts + (strat == BTGreaterStrategyNumber));
		}
		if (strat == BTEqualStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
		{
			no_hi_inf = true;
			if (strat != BTLessStrategyNumber || ts > PG_INT64_MIN)
				vhi = Min(vhi, ts - (strat == BTLessStrategyNumber));
		}
	}
	list_free(qlist);
	return (allow_inf || (no_lo_inf && no_hi_inf)) && vlo <= vhi && vlo >= lo_us && vhi <= hi_us;
}

static bool
const_range_bounds(const Const *c, Oid elem_type, RangeBound *lo, RangeBound *hi, bool *empty)
{
	RangeType  *r;
	TypeCacheEntry *tc;

	if (c->constisnull)
		return false;
	r = DatumGetRangeTypeP(c->constvalue);
	tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
	if (tc == NULL || tc->rngelemtype == NULL || tc->rngelemtype->type_id != elem_type)
		return false;
	range_deserialize(tc, r, lo, hi, empty);
	return true;
}

static bool
range_date_bounds(const Node *e, int32 *lo_out, int32 *hi_out, bool *has_hi)
{
	if (e == NULL)
		return false;
	if (IsA(e, Const))
	{
		RangeBound	lo,
					hi;
		bool		empty;

		if (!const_range_bounds((const Const *) e, DATEOID, &lo, &hi, &empty))
			return false;
		if (empty)
			return (*lo_out = 1, *hi_out = 0, *has_hi = true, true);
		if (lo.infinite || DATE_NOT_FINITE(DatumGetDateADT(lo.val)))
			return false;
		*lo_out = DatumGetDateADT(lo.val);
		if (!lo.inclusive && *lo_out < PG_INT32_MAX)
			(*lo_out)++;
		*has_hi = !hi.infinite && !DATE_NOT_FINITE(DatumGetDateADT(hi.val));
		if (*has_hi)
		{
			*hi_out = DatumGetDateADT(hi.val);
			if (!hi.inclusive && *hi_out > PG_INT32_MIN)
				(*hi_out)--;
		}
		return true;
	}
	if (IsA(e, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) e;

		if ((f->funcid == F_DATERANGE_DATE_DATE || f->funcid == F_DATERANGE_DATE_DATE_TEXT) &&
			list_length(f->args) >= 2 && IsA(linitial(f->args), Const) && IsA(lsecond(f->args), Const))
		{
			const Const *lo = linitial_node(Const, f->args);
			const Const *hi = lsecond_node(Const, f->args);

			if (lo->constisnull || hi->constisnull ||
				DATE_NOT_FINITE(DatumGetDateADT(lo->constvalue)) || DATE_NOT_FINITE(DatumGetDateADT(hi->constvalue)))
				return false;
			*lo_out = DatumGetDateADT(lo->constvalue);
			*hi_out = DatumGetDateADT(hi->constvalue);
			*has_hi = true;
			return true;
		}
	}
	return false;
}

static bool
date_or_ts_safe(Oid typid, Datum val, bool check_hi)
{
	if (typid == DATEOID)
	{
		const DateADT d = DatumGetDateADT(val);

		return !DATE_NOT_FINITE(d) && d >= -2451545 + 366002 &&
			(!check_hi || d <= (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 366002);
	}
	if (typid == TIMESTAMPOID || typid == TIMESTAMPTZOID)
	{
		const Timestamp ts = DatumGetTimestamp(val);

		return !TIMESTAMP_NOT_FINITE(ts) && ts >= MIN_TIMESTAMP + INT64CONST(366002) * USECS_PER_DAY &&
			(!check_hi || ts <= (END_TIMESTAMP - 1) - INT64CONST(366002) * USECS_PER_DAY);
	}
	return false;
}

static bool
range_expr_lower_safe(const Node *e, Oid elem_type, bool check_hi)
{
	if (e == NULL)
		return false;
	if (elem_type == DATEOID)
	{
		int32		dlo,
					dhi;
		bool		rhas_hi = false;

		if (range_date_bounds(e, &dlo, &dhi, &rhas_hi))
			return (rhas_hi && dlo > dhi) ||
				(dlo >= -2451545 + 366002 && (!check_hi || (rhas_hi && dhi <= (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 366002)));
		return false;
	}
	if (IsA(e, Const))
	{
		RangeBound	lo,
					hi;
		bool		empty;

		if (!const_range_bounds((const Const *) e, elem_type, &lo, &hi, &empty))
			return false;
		return empty || (!lo.infinite && date_or_ts_safe(elem_type, lo.val, check_hi) &&
						 (!check_hi || (!hi.infinite && date_or_ts_safe(elem_type, hi.val, true))));
	}
	return false;
}

static bool
values_col_ranges_safe(const RangeTblEntry *vrte, int attno, Oid elem_type, bool check_hi)
{
	if (vrte == NULL || vrte->rtekind != RTE_VALUES || attno < 1)
		return false;
	foreach_ptr(List, row, vrte->values_lists)
		if (attno > list_length(row) || !range_expr_lower_safe((const Node *) list_nth(row, attno - 1), elem_type, check_hi))
			return false;
	return vrte->values_lists != NIL;
}

static bool
values_date_range_bounds(const Var *rv, List *rtable, List *queries, int32 *lo_out, int32 *hi_out)
{
	int			att = 0;
	const RangeTblEntry *vrte = cte_values_rte(rv, rtable, queries, &att);
	int32		lo = PG_INT32_MAX,
				hi = PG_INT32_MIN;

	if (vrte == NULL || vrte->rtekind != RTE_VALUES || att < 1 || vrte->values_lists == NIL)
		return false;
	foreach_ptr(List, row, vrte->values_lists)
	{
		int32		rlo,
					rhi;
		bool		has_hi = false;

		if (att > list_length(row) || !range_date_bounds((const Node *) list_nth(row, att - 1), &rlo, &rhi, &has_hi) || !has_hi)
			return false;
		if (rlo <= rhi)
			lo = Min(lo, rlo), hi = Max(hi, rhi);
	}
	*lo_out = lo;
	*hi_out = hi;
	return true;
}

static bool
date_arg_bounds(const Node *e, Node *quals, List *rtable, List *queries, int32 *lo_out, int32 *hi_out)
{
	const Var  *v;
	List	   *qlist;
	int32		dlo = PG_INT32_MIN,
				dhi = PG_INT32_MAX;
	bool		has_lo = false,
				has_hi = false;

	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL)
		return false;
	if (IsA(e, Const))
	{
		const Const *c = (const Const *) e;

		if (c->constisnull)
			return (*lo_out = 0, *hi_out = 0, true);
		if (c->consttype != DATEOID || DATE_NOT_FINITE(DatumGetDateADT(c->constvalue)))
			return false;
		*lo_out = *hi_out = DatumGetDateADT(c->constvalue);
		return true;
	}
	if (IsA(e, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) e;
		const Node *arg = list_length(f->args) == 1 ? linitial(f->args) : NULL;
		int64		lo_pad = 1;

		if (arg == NULL || (f->funcid != F_DATE_TIMESTAMPTZ && f->funcid != F_DATE_TIMESTAMP &&
							f->funcid != F_TIMESTAMPTZ_DATE && f->funcid != F_TIMESTAMP_DATE))
			return false;
		if (IsA(arg, FuncExpr))
		{
			const FuncExpr *tr = (const FuncExpr *) arg;

			if ((tr->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ || tr->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP ||
				 tr->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT) && list_length(tr->args) >= 2)
				arg = lsecond(tr->args), lo_pad = 366002;
		}
		if (!date_arg_bounds(arg, quals, rtable, queries, lo_out, hi_out))
			return false;
		*lo_out = (int32) Max((int64) *lo_out - lo_pad, (int64) PG_INT32_MIN);
		*hi_out = (int32) Min((int64) *hi_out + 1, (int64) PG_INT32_MAX);
		return true;
	}
	if (!IsA(e, Var) || exprType(e) != DATEOID || ((const Var *) e)->varlevelsup != 0 || quals == NULL)
		return false;
	v = (const Var *) e;
	qlist = agg_append_and_quals(NIL, quals);
	for (int qi = 0; qi < list_length(qlist); qi++)
	{
		Node *c = (Node *) list_nth(qlist, qi);
		if (IsA(c, OpExpr) && list_length(((const OpExpr *) c)->args) == 2 &&
			get_opcode(((const OpExpr *) c)->opno) == F_ELEM_CONTAINED_BY_RANGE &&
			same_date_var(linitial(((const OpExpr *) c)->args), v))
		{
			const Node *r = lsecond(((const OpExpr *) c)->args);
			int32		rlo, rhi;
			bool		rhas_hi = false;

			if ((range_date_bounds(r, &rlo, &rhi, &rhas_hi) && rhas_hi) ||
				(IsA(r, Var) && values_date_range_bounds((const Var *) r, rtable, queries, &rlo, &rhi)))
			{
				dlo = has_lo ? Max(dlo, rlo) : rlo;
				dhi = has_hi ? Min(dhi, rhi) : rhi;
				has_lo = has_hi = true;
				continue;
			}
		}
		{
			int			strat;
			int32		blo,
						bhi;
			bool		has_nb,
						has_ne;

			if (!date_cmp_bound(c, v, rtable, &strat, &blo, &bhi, &has_nb, &has_ne) || has_nb || has_ne)
				continue;
			if (strat == BTEqualStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
			{
				const int32 lo = blo + (strat == BTGreaterStrategyNumber && blo < PG_INT32_MAX ? 1 : 0);

				dlo = has_lo ? Max(dlo, lo) : lo;
				has_lo = true;
			}
			if (strat == BTEqualStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
			{
				const int32 hi = bhi - (strat == BTLessStrategyNumber && bhi > PG_INT32_MIN ? 1 : 0);

				dhi = has_hi ? Min(dhi, hi) : hi;
				has_hi = true;
			}
		}
	}
	list_free(qlist);
	*lo_out = dlo;
	*hi_out = dhi;
	return has_lo && has_hi && dlo <= dhi;
}

static bool
ts_arg_safe_in_quals_depth(const Node *ts_arg, Node *quals, List *rtable, List *queries, bool check_hi, int depth)
{
	const Var  *v;
	List	   *qlist;
	bool		have_lo = false, have_hi = false, safe = false;

	while (ts_arg != NULL)
	{
		if (IsA(ts_arg, RelabelType))
			ts_arg = (const Node *) ((const RelabelType *) ts_arg)->arg;
		else if (IsA(ts_arg, FuncExpr) &&
				 (((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMPTZ_DATE || ((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMP_DATE ||
				  ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMPTZ || ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMP) &&
				 list_length(((const FuncExpr *) ts_arg)->args) == 1)
		{
			if (((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMPTZ || ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMP)
				check_hi = true;
			ts_arg = (const Node *) linitial(((const FuncExpr *) ts_arg)->args);
		}
		else if (IsA(ts_arg, FuncExpr) &&
				 (((const FuncExpr *) ts_arg)->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP ||
				  ((const FuncExpr *) ts_arg)->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ||
				  ((const FuncExpr *) ts_arg)->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT) &&
				 list_length(((const FuncExpr *) ts_arg)->args) >= 2 && IsA(linitial(((const FuncExpr *) ts_arg)->args), Const))
		{
			check_hi = true;
			ts_arg = (const Node *) lsecond(((const FuncExpr *) ts_arg)->args);
		}
		else
			break;
	}
	if (ts_arg == NULL || !IsA(ts_arg, Var) || quals == NULL)
		return false;
	v = (const Var *) ts_arg;
	if (v->varlevelsup != 0)
		return false;
	qlist = agg_append_and_quals(NIL, quals);
	for (int qi = 0; qi < list_length(qlist); qi++)
	{
		Node *c = (Node *) list_nth(qlist, qi);
		int			strat;
		bool		has_nb, has_ne;
		int32		dlo, dhi;
		Const	   *k;
		Datum		lo, hi;

		if (depth < 4 && is_orclause(c) && ((BoolExpr *) c)->args != NIL)
		{
			bool		all_safe = true;

			foreach_ptr(Node, arm, ((BoolExpr *) c)->args)
				if (!ts_arg_safe_in_quals_depth((const Node *) v, arm, rtable, queries, check_hi, depth + 1))
				{
					all_safe = false;
					break;
				}
			if (all_safe)
			{
				safe = true;
				break;
			}
			continue;
		}
		if (IsA(c, OpExpr) && list_length(((const OpExpr *) c)->args) == 2 &&
			get_opcode(((const OpExpr *) c)->opno) == F_ELEM_CONTAINED_BY_RANGE &&
			same_date_var(linitial(((const OpExpr *) c)->args), v))
		{
			const Node *r = lsecond(((const OpExpr *) c)->args);
			int			att = 0;
			const RangeTblEntry *vrte = IsA(r, Var) ? cte_values_rte((const Var *) r, rtable, queries, &att) : NULL;

			if (range_expr_lower_safe(r, v->vartype, check_hi) ||
				values_col_ranges_safe(vrte, att, v->vartype, check_hi))
				{ safe = true; break; }
		}
		if (v->vartype == DATEOID)
		{
			if (!date_cmp_bound(c, v, rtable, &strat, &dlo, &dhi, &has_nb, &has_ne))
				continue;
			lo = DateADTGetDatum(dlo), hi = DateADTGetDatum(dhi);
		}
		else if (time_cmp_bound(c, v, v->vartype, &strat, &k))
			lo = hi = k->constvalue;
		else
			continue;
		have_lo |= strat >= BTEqualStrategyNumber && date_or_ts_safe(v->vartype, lo, false);
		have_hi |= strat <= BTEqualStrategyNumber && date_or_ts_safe(v->vartype, hi, true);
		if (have_lo && (!check_hi || have_hi))
		{
			safe = true;
			break;
		}
	}
	list_free(qlist);
	return safe;
}

bool
agg_ts_arg_safe_in_quals(const Node *ts_arg, Node *quals, List *rtable, List *queries, bool check_hi)
{
	return ts_arg_safe_in_quals_depth(ts_arg, quals, rtable, queries, check_hi, 0);
}

bool
agg_extract_date_range(List *args, Node *quals, List *rtable, int64 *lo, int64 *hi)
{
	static const struct
	{
		const char *name;
		int64		lo;
		int64		hi;
		bool		null_on_inf;
	} fields[] = {
		{"month", 1, 12, true}, {"day", 1, 31, true}, {"doy", 1, 366, true}, {"dow", 0, 6, true},
		{"isodow", 1, 7, true}, {"quarter", 1, 4, true}, {"week", 1, 53, true},
		{"year", -4713, 5874897, false}, {"isoyear", -4713, 5874897, false},
		{"decade", -472, 587489, false}, {"century", -48, 58749, false}, {"millennium", -5, 5875, false},
	};
	const Node *arg = list_length(args) == 1 ? linitial(args) : NULL;
	const FuncExpr *f;
	const Const *u;
	char	   *s;
	bool		ok = false;

	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, FuncExpr))
		return false;
	f = (const FuncExpr *) arg;
	if (f->funcid != F_EXTRACT_TEXT_DATE || list_length(f->args) != 2)
		return false;
	u = linitial(f->args);
	if (!IsA(u, Const) || u->constisnull || u->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(u->constvalue);
	for (int i = 0; i < lengthof(fields) && !ok; i++)
		if (pg_strcasecmp(s, fields[i].name) == 0)
		{
			if (!fields[i].null_on_inf &&
				!agg_date_in_range(lsecond(f->args), DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
								   DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1, false, quals, rtable))
				break;
			if (lo != NULL)
				*lo = fields[i].lo;
			if (hi != NULL)
				*hi = fields[i].hi;
			ok = true;
		}
	pfree(s);
	return ok;
}

bool
agg_date_op_safe(const char *name, List *args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	if ((strcmp(name, "date_timestamp") == 0 || strcmp(name, "date_timestamptz") == 0) && list_length(args) == 1)
	{
		const int32 margin = strcmp(name, "date_timestamptz") == 0 ? 1 : 0;
		const int32 min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin;
		const int32 max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin;
		int32		dlo,
					dhi;

		return ignore_bc_trunc ||
			agg_date_in_range(linitial(args), min_d, max_d, true, quals, rtable) ||
			(date_arg_bounds(linitial(args), quals, rtable, queries, &dlo, &dhi) && dlo >= min_d && dhi <= max_d) ||
			agg_ts_arg_safe_in_quals(linitial(args), quals, rtable, queries, true);
	}
	if ((strcmp(name, "date_pli") == 0 || strcmp(name, "date_mii") == 0 || strcmp(name, "integer_pl_date") == 0) && list_length(args) == 2)
	{
		const bool	int_first = strcmp(name, "integer_pl_date") == 0;
		const Const *k = int_first ? linitial(args) : lsecond(args);
		Node	   *d = int_first ? lsecond(args) : linitial(args);
		int64		delta;
		const int32 min_d = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
					max_d = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		int64		lo,
					hi;

		if (!IsA(k, Const))
			return exprType((const Node *) k) == INT4OID && agg_int_expr_in((Node *) k, 0, 0, NULL, rtable);
		if (k->consttype != INT4OID) return false;
		if (k->constisnull) return true;
		delta = strcmp(name, "date_mii") == 0 ? -(int64) DatumGetInt32(k->constvalue) : (int64) DatumGetInt32(k->constvalue);
		lo = Max((int64) min_d, (int64) min_d - delta);
		hi = Min((int64) max_d, (int64) max_d - delta);
		return lo <= hi && agg_date_in_range(d, (int32) lo, (int32) hi, true, quals, rtable);
	}
	if ((strcmp(name, "date_pl_interval") == 0 || strcmp(name, "date_mi_interval") == 0 || strcmp(name, "interval_pl_date") == 0) &&
		list_length(args) == 2)
	{
		const bool	iv_first = strcmp(name, "interval_pl_date") == 0;
		Node	   *iv = iv_first ? linitial(args) : lsecond(args);
		Node	   *d = iv_first ? lsecond(args) : linitial(args);
		const int32 min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + 2,
					max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 2;
		int64		iv_lo,
					iv_hi,
					dlo,
					dhi;
		int32		alo,
					ahi;

		if (!agg_interval_day_bounds(iv, rtable, queries, &iv_lo, &iv_hi))
			return false;
		if (strcmp(name, "date_mi_interval") == 0)
		{
			const int64 t = -iv_hi;

			iv_hi = -iv_lo;
			iv_lo = t;
		}
		if (date_arg_bounds(d, quals, rtable, queries, &alo, &ahi))
		{
			const int64 slo = (int64) alo + iv_lo,
						shi = (int64) ahi + iv_hi;

			if (slo >= min_d && shi <= max_d)
				return true;
		}
		dlo = Max((int64) min_d, (int64) min_d - iv_lo);
		dhi = Min((int64) max_d, (int64) max_d - iv_hi);
		return (dlo <= dhi && agg_date_in_range(d, (int32) dlo, (int32) dhi, true, quals, rtable)) ||
			(iv_lo >= -200000 && iv_hi <= 200000 && agg_ts_arg_safe_in_quals(d, quals, rtable, queries, true));
	}
	return false;
}
