/*
 * agg/scope/window.c - time window predicates (including timezone-safe cast/date_trunc unwrapping)
 * and date_trunc('month'|'year'|'day', ...) group expressions for the scope aggregate planner.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/expr/pg.h"
#include "agg/scope/ext.h"
#include "core/catname.h"
#include "core/opclass.h"

static bool
time_type_ok(Oid typid)
{
	return typid == TIMESTAMPTZOID || typid == TIMESTAMPOID || typid == DATEOID;
}

static bool
parse_grain(const Node *unit, ScopeTimeGrain *out)
{
	const char *s;

	if (!IsA(unit, Const) || ((const Const *) unit)->constisnull)
		return false;
	s = TextDatumGetCString(((const Const *) unit)->constvalue);
	if (pg_strcasecmp(s, "month") == 0)
		*out = SCOPE_GRAIN_MONTH;
	else if (pg_strcasecmp(s, "quarter") == 0)
		*out = SCOPE_GRAIN_QUARTER;
	else if (pg_strcasecmp(s, "year") == 0)
		*out = SCOPE_GRAIN_YEAR;
	else if (pg_strcasecmp(s, "day") == 0)
		*out = SCOPE_GRAIN_DAY;
	else
		return false;
	return true;
}

ScopeTimeGrain
sift_agg_scope_expr_grain(const Node *e)
{
	const Node *inner = sift_agg_strip_relabel((Node *) e);
	ScopeTimeGrain grain = SCOPE_GRAIN_MONTH;

	if (IsA(inner, FuncExpr) && list_length(((const FuncExpr *) inner)->args) == 1 &&
		(((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMP || ((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMPTZ))
		inner = sift_agg_strip_relabel(linitial(((const FuncExpr *) inner)->args));
	if (IsA(inner, FuncExpr) && list_length(((const FuncExpr *) inner)->args) >= 2)
		(void) parse_grain(linitial(((const FuncExpr *) inner)->args), &grain);
	return grain;
}

/* Shift a constant DATE bound forward by 1 day (refuse non-Const, non-finite, or max DATE to avoid date_pli overflow / infinity mismatch) */
static Node *
date_plus_one(Node *r)
{
	const Const *c;
	DateADT		d;

	if (!IsA(r, Const))
		return NULL;
	c = (const Const *) r;
	if (c->constisnull)
		return r;
	d = DatumGetDateADT(c->constvalue);
	if (DATE_NOT_FINITE(d) || d >= PG_INT32_MAX - 1 || !IS_VALID_DATE(d + 1))
		return NULL;
	return (Node *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum(d + 1), false, true);
}

/* Compute floor and next-unit boundary for a finite UTC/plain timestamp constant */
static bool
ts_unit_bounds(Timestamp ts, ScopeTimeGrain grain, Timestamp *floor_out, Timestamp *next_out)
{
	if (TIMESTAMP_NOT_FINITE(ts))
		return false;
	if (grain == SCOPE_GRAIN_DAY)
	{
		const int64 q = ts / USECS_PER_DAY - (ts % USECS_PER_DAY < 0);

		*floor_out = q * USECS_PER_DAY;
		*next_out = (q + 1) * USECS_PER_DAY;
		return true;
	}
	{
		struct pg_tm tm;
		fsec_t		fsec = 0;

		if (timestamp2tm(ts, NULL, &tm, &fsec, NULL, NULL) != 0)
			return false;
		tm.tm_mday = 1;
		tm.tm_hour = 0;
		tm.tm_min = 0;
		tm.tm_sec = 0;
		if (grain == SCOPE_GRAIN_YEAR)
			tm.tm_mon = 1;
		else if (grain == SCOPE_GRAIN_QUARTER)
			tm.tm_mon = ((tm.tm_mon - 1) / 3) * 3 + 1;
		if (tm2timestamp(&tm, 0, NULL, floor_out) != 0)
			return false;
		if (grain == SCOPE_GRAIN_YEAR)
			tm.tm_year++;
		else if (grain == SCOPE_GRAIN_QUARTER)
		{
			tm.tm_mon += 3;
			if (tm.tm_mon > 12)
			{
				tm.tm_mon = 1;
				tm.tm_year++;
			}
		}
		else if (++tm.tm_mon > 12)
		{
			tm.tm_mon = 1;
			tm.tm_year++;
		}
		return tm2timestamp(&tm, 0, NULL, next_out) == 0;
	}
}

/*
 * Unwrap timezone-safe / immutable CAST or date_trunc on the time column into an equivalent
 * direct bound (or [lo, hi) pair for '=') on the column itself.
 * Updates *l_io, *r_io, *strat_io, and optionally sets *hi_r_out / *hi_strat_out for '='.
 */
static bool
unwrap_time_expr(const ScopePlan *p, Node **l_io, Node **r_io, int *strat_io, Node **hi_r_out, int *hi_strat_out)
{
	const FuncExpr *fe;
	const Node *arg;
	int			nargs;

	*hi_r_out = NULL;
	*hi_strat_out = 0;
	if (!IsA(*l_io, FuncExpr))
		return false;
	fe = (const FuncExpr *) *l_io;
	nargs = list_length(fe->args);
	if (nargs == 1)
	{
		arg = sift_agg_strip_relabel(linitial(fe->args));
		if (!IsA(arg, Var) || sift_agg_scope_index_col(p, (const Var *) arg) != p->layout.time_col)
			return false;
		/* date::timestamp -> direct comparison against the date column */
		if (fe->funcid == F_TIMESTAMP_DATE && ((const Var *) arg)->vartype == DATEOID)
		{
			if (*strat_io == BTEqualStrategyNumber)
				return false;
			*l_io = (Node *) arg;
			return true;
		}
		/* timestamp::date or timestamptz::date compared to a DATE bound:
		 * >= d <=> col >= d; < d <=> col < d; <= d <=> col < d+1; > d <=> col >= d+1; = d <=> col >= d AND col < d+1 */
		if ((fe->funcid == F_DATE_TIMESTAMP || fe->funcid == F_DATE_TIMESTAMPTZ) && exprType(*r_io) == DATEOID)
		{
			if (*strat_io == BTEqualStrategyNumber)
			{
				Node	   *next = date_plus_one(*r_io);

				if (next == NULL || ((const Const *) *r_io)->constisnull)
					return false;
				*strat_io = BTGreaterEqualStrategyNumber;
				*hi_r_out = next;
				*hi_strat_out = BTLessStrategyNumber;
				*l_io = (Node *) arg;
				return true;
			}
			if (*strat_io == BTLessEqualStrategyNumber || *strat_io == BTGreaterStrategyNumber)
			{
				Node	   *next = date_plus_one(*r_io);

				if (next == NULL)
					return false;
				*r_io = next;
				*strat_io = (*strat_io == BTLessEqualStrategyNumber) ? BTLessStrategyNumber : BTGreaterEqualStrategyNumber;
			}
			*l_io = (Node *) arg;
			return true;
		}
		return false;
	}
	/* date_trunc('day'|'month'|'year', ts|tstz) or date_trunc(..., tstz, 'UTC') vs constant timestamp */
	if ((nargs == 2 || nargs == 3) && get_func_namespace(fe->funcid) == PG_CATALOG_NAMESPACE &&
		strcmp(sift_func_name(fe->funcid), "date_trunc") == 0 && IsA(*r_io, Const))
	{
		ScopeTimeGrain grain;
		const Const *rc = (const Const *) *r_io;
		Timestamp	ts,
					t_floor,
					t_next,
					bound;
		int			tz_flag = 0;

		if (rc->constisnull || (rc->consttype != TIMESTAMPOID && rc->consttype != TIMESTAMPTZOID))
			return false;
		if (!parse_grain(linitial(fe->args), &grain))
			return false;
		arg = sift_agg_strip_relabel(lsecond(fe->args));
		if (!IsA(arg, Var) || sift_agg_scope_index_col(p, (const Var *) arg) != p->layout.time_col)
			return false;
		if (nargs == 2)
		{
			if (((const Var *) arg)->vartype == TIMESTAMPOID && rc->consttype == TIMESTAMPOID)
				tz_flag = 0;
			else if (((const Var *) arg)->vartype == TIMESTAMPTZOID && rc->consttype == TIMESTAMPTZOID)
				tz_flag = SCOPE_BOUND_UTC_ONLY;
			else
				return false;
		}
		else
		{
			const Node *z = lthird(fe->args);

			if (((const Var *) arg)->vartype != TIMESTAMPTZOID || rc->consttype != TIMESTAMPTZOID ||
				!IsA(z, Const) || ((const Const *) z)->constisnull ||
				pg_strcasecmp(TextDatumGetCString(((const Const *) z)->constvalue), "UTC") != 0)
				return false;
		}
		ts = DatumGetTimestamp(rc->constvalue);
		if (!ts_unit_bounds(ts, grain, &t_floor, &t_next))
			return false;
		if (*strat_io == BTEqualStrategyNumber)
		{
			const Timestamp lo_ts = (ts == t_floor) ? t_floor : t_next;
			const Timestamp hi_ts = (ts == t_floor) ? t_next : t_floor;

			*l_io = (Node *) arg;
			*r_io = (Node *) makeConst(rc->consttype, -1, InvalidOid, sizeof(int64), Int64GetDatum(lo_ts), false, true);
			*strat_io = BTGreaterEqualStrategyNumber | tz_flag;
			*hi_r_out = (Node *) makeConst(rc->consttype, -1, InvalidOid, sizeof(int64), Int64GetDatum(hi_ts), false, true);
			*hi_strat_out = BTLessStrategyNumber | tz_flag;
			return true;
		}
		if (*strat_io == BTGreaterEqualStrategyNumber)
			bound = (ts == t_floor) ? t_floor : t_next;
		else if (*strat_io == BTGreaterStrategyNumber)
		{
			bound = t_next;
			*strat_io = BTGreaterEqualStrategyNumber;
		}
		else if (*strat_io == BTLessStrategyNumber)
			bound = (ts == t_floor) ? t_floor : t_next;
		else
		{
			bound = t_next;
			*strat_io = BTLessStrategyNumber;
		}
		*strat_io |= tz_flag;
		*l_io = (Node *) arg;
		*r_io = (Node *) makeConst(rc->consttype, -1, InvalidOid, sizeof(int64), Int64GetDatum(bound), false, true);
		return true;
	}
	return false;
}

static bool
expr_has_time_var(const ScopePlan *p, const Node *n)
{
	if (IsA(n, Var))
		return sift_agg_scope_index_col(p, (const Var *) n) == p->layout.time_col;
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *fe = (const FuncExpr *) n;
		int			nargs = list_length(fe->args);

		if (nargs == 1)
			return expr_has_time_var(p, sift_agg_strip_relabel(linitial(fe->args)));
		if (nargs == 2 || nargs == 3)
			return expr_has_time_var(p, sift_agg_strip_relabel(lsecond(fe->args)));
	}
	return false;
}

static bool
append_range_bound(ScopePlan *p, Node *l, Node *lo_node, int lo_strat, Node *hi_node, int hi_strat)
{
	Node	   *l_lo = l,
			   *l_hi = l,
			   *extra_hi = NULL;
	int			extra_hi_strat = 0;

	if (!IsA(l_lo, Var))
	{
		if (!unwrap_time_expr(p, &l_lo, &lo_node, &lo_strat, &extra_hi, &extra_hi_strat) || extra_hi != NULL ||
			!unwrap_time_expr(p, &l_hi, &hi_node, &hi_strat, &extra_hi, &extra_hi_strat) || extra_hi != NULL ||
			!equal(l_lo, l_hi))
			return false;
	}
	if (!IsA(l_lo, Var) || !time_type_ok(((Var *) l_lo)->vartype) ||
		sift_agg_scope_index_col(p, (Var *) l_lo) != p->layout.time_col ||
		!time_type_ok(exprType(lo_node)) || !time_type_ok(exprType(hi_node)))
		return false;
	p->spec.time_type = ((Var *) l_lo)->vartype;
	p->lo_exprs = lappend(p->lo_exprs, lo_node);
	p->lo_strats = lappend_int(p->lo_strats, lo_strat);
	p->hi_exprs = lappend(p->hi_exprs, hi_node);
	p->hi_strats = lappend_int(p->hi_strats, hi_strat);
	return true;
}

/* time <@ range_const (or range_const @> time), across daterange/tsrange/tstzrange */
static bool
compile_range_qual(ScopePlan *p, const OpExpr *op, Node *l, Node *r)
{
	const Oid	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	const Const *rc;
	Oid			rtype,
				elem_type;
	TypeCacheEntry *rt;
	Node	   *lo_node,
			   *hi_node;
	int			lo_strat = BTGreaterEqualStrategyNumber,
				hi_strat = BTLessStrategyNumber;

	if (fn != F_ELEM_CONTAINED_BY_RANGE && fn != F_RANGE_CONTAINS_ELEM)
		return false;
	if (fn == F_RANGE_CONTAINS_ELEM)
	{
		Node	   *t = l;

		l = r;
		r = t;
	}
	if (!expr_has_time_var(p, l) || !IsA(r, Const))
		return false;
	rc = (const Const *) r;
	rtype = rc->consttype;
	if (rtype != DATERANGEOID && rtype != TSRANGEOID && rtype != TSTZRANGEOID)
		return false;
	rt = lookup_type_cache(rtype, TYPECACHE_RANGE_INFO);
	if (rt == NULL || rt->rngelemtype == NULL || !time_type_ok(rt->rngelemtype->type_id))
		return false;
	elem_type = rt->rngelemtype->type_id;
	if (exprType(l) != elem_type)
		return false;
	if (rc->constisnull)
	{
		lo_node = (Node *) makeNullConst(elem_type, -1, InvalidOid);
		hi_node = (Node *) makeNullConst(elem_type, -1, InvalidOid);
		return append_range_bound(p, l, lo_node, lo_strat, hi_node, hi_strat);
	}
	{
		RangeBound	lower,
					upper;
		bool		empty = false;

		range_deserialize(rt, DatumGetRangeTypeP(rc->constvalue), &lower, &upper, &empty);
		if (empty)
		{
			lo_node = (Node *) makeNullConst(elem_type, -1, InvalidOid);
			hi_node = (Node *) makeNullConst(elem_type, -1, InvalidOid);
			return append_range_bound(p, l, lo_node, lo_strat, hi_node, hi_strat);
		}
		if (elem_type == DATEOID)
		{
			DateADT		lo_d,
						hi_d;

			if (lower.infinite)
				lo_d = DATEVAL_NOBEGIN;
			else
			{
				lo_d = DatumGetDateADT(lower.val);
				if (DATE_NOT_FINITE(lo_d))
					return false;
				if (!lower.inclusive)
				{
					if (lo_d >= PG_INT32_MAX - 1 || !IS_VALID_DATE(lo_d + 1))
						return false;
					lo_d++;
				}
			}
			if (upper.infinite)
			{
				hi_d = DATEVAL_NOEND;
				hi_strat = BTLessEqualStrategyNumber;
			}
			else
			{
				hi_d = DatumGetDateADT(upper.val);
				if (DATE_NOT_FINITE(hi_d))
					return false;
				if (upper.inclusive)
				{
					if (hi_d >= PG_INT32_MAX - 1 || !IS_VALID_DATE(hi_d + 1))
						return false;
					hi_d++;
				}
			}
			lo_node = (Node *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum(lo_d), false, true);
			hi_node = (Node *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum(hi_d), false, true);
		}
		else
		{
			int64		lo_t,
						hi_t;

			if (lower.infinite)
				lo_t = DT_NOBEGIN;
			else
			{
				lo_t = DatumGetInt64(lower.val);
				if (TIMESTAMP_NOT_FINITE(lo_t))
					return false;
				if (!lower.inclusive)
				{
					if (lo_t >= END_TIMESTAMP)
						return false;
					lo_t++;
				}
			}
			if (upper.infinite)
			{
				hi_t = DT_NOEND;
				hi_strat = BTLessEqualStrategyNumber;
			}
			else
			{
				hi_t = DatumGetInt64(upper.val);
				if (TIMESTAMP_NOT_FINITE(hi_t))
					return false;
				if (upper.inclusive)
				{
					if (hi_t >= END_TIMESTAMP)
						return false;
					hi_t++;
				}
			}
			lo_node = (Node *) makeConst(elem_type, -1, InvalidOid, sizeof(int64), Int64GetDatum(lo_t), false, true);
			hi_node = (Node *) makeConst(elem_type, -1, InvalidOid, sizeof(int64), Int64GetDatum(hi_t), false, true);
		}
		return append_range_bound(p, l, lo_node, lo_strat, hi_node, hi_strat);
	}
}

/*
 * time >= lo / time > lo and time < hi / time <= hi (and commuted expr OP time, plus safe cast/date_trunc
 * including '='), or time <@ range_const, across date/timestamp/timestamptz, with any runtime-stable bound expression
 */
bool
sift_agg_scope_compile_window_qual(ScopePlan *p, OpExpr *op)
{
	Node	   *l = list_length(op->args) == 2 ? sift_agg_strip_relabel(linitial(op->args)) : NULL;
	Node	   *r = l ? sift_agg_strip_relabel(lsecond(op->args)) : NULL;
	Node	   *hi_r = NULL;
	Oid			opno = op->opno;
	int			strat,
				base_strat,
				hi_strat = 0;

	if (l == NULL || p->layout.time_col == 0)
		return false;
	if (compile_range_qual(p, op, l, r))
		return true;
	if (!expr_has_time_var(p, l) && expr_has_time_var(p, r))
	{
		Node	   *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !time_type_ok(exprType(r)) || !sift_agg_scope_runtime_stable_expr(r))
		return false;
	strat = get_op_opfamily_strategy(opno, sift_default_btree_opfamily(exprType(l)));
	if (strat == 0 && IsA(l, Var))
		strat = get_op_opfamily_strategy(opno, sift_agg_scope_opfamily(p, p->layout.time_col));
	if (strat != BTGreaterEqualStrategyNumber && strat != BTGreaterStrategyNumber &&
		strat != BTLessStrategyNumber && strat != BTLessEqualStrategyNumber &&
		!(strat == BTEqualStrategyNumber && !IsA(l, Var)))
		return false;
	if (!IsA(l, Var) && !unwrap_time_expr(p, &l, &r, &strat, &hi_r, &hi_strat))
		return false;
	if (!IsA(l, Var) || !time_type_ok(((Var *) l)->vartype) ||
		sift_agg_scope_index_col(p, (Var *) l) != p->layout.time_col ||
		!time_type_ok(exprType(r)))
		return false;
	p->spec.time_type = ((Var *) l)->vartype;
	base_strat = strat & ~SCOPE_BOUND_UTC_ONLY;
	if (base_strat == BTGreaterEqualStrategyNumber || base_strat == BTGreaterStrategyNumber)
	{
		p->lo_exprs = lappend(p->lo_exprs, r);
		p->lo_strats = lappend_int(p->lo_strats, strat);
	}
	else
	{
		p->hi_exprs = lappend(p->hi_exprs, r);
		p->hi_strats = lappend_int(p->hi_strats, strat);
	}
	if (hi_r != NULL)
	{
		p->hi_exprs = lappend(p->hi_exprs, hi_r);
		p->hi_strats = lappend_int(p->hi_strats, hi_strat);
	}
	return true;
}

/* date_trunc('month'|'year'|'day', time leaf)[::date]: the leaf a timestamp or a timestamptz, or a date cast to one */
bool
sift_agg_scope_month_group(ScopePlan *p, Node *g)
{
	const Node *inner = g;
	Oid			outer_type = InvalidOid;
	const FuncExpr *fe;
	const Node *arg;
	const Const *zone;
	ScopeTimeGrain grain;
	int			nargs;
	bool		cast_tz = false;

	if (p->layout.time_col == 0 || p->month_expr != NULL)
		return false;
	inner = sift_agg_strip_zero_interval(inner);
	if (IsA(inner, FuncExpr) && list_length(((const FuncExpr *) inner)->args) == 1 &&
		(((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMP || ((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMPTZ))
	{
		outer_type = DATEOID;
		inner = linitial(((const FuncExpr *) inner)->args);
	}
	fe = IsA(inner, FuncExpr) ? (const FuncExpr *) inner : NULL;
	nargs = fe == NULL ? 0 : list_length(fe->args);
	if (fe == NULL || get_func_namespace(fe->funcid) != PG_CATALOG_NAMESPACE || strcmp(sift_func_name(fe->funcid), "date_trunc") != 0 ||
		(nargs != 2 && nargs != 3) || (fe->funcresulttype != TIMESTAMPTZOID && fe->funcresulttype != TIMESTAMPOID))
		return false;
	if (!parse_grain(linitial(fe->args), &grain))
		return false;
	arg = lsecond(fe->args);
	zone = nargs == 3 ? lthird(fe->args) : NULL;
	if (nargs == 3 && (!IsA(zone, Const) || zone->constisnull || pg_strcasecmp(TextDatumGetCString(zone->constvalue), "UTC") != 0))
		return false;
	if (IsA(arg, FuncExpr) && list_length(((const FuncExpr *) arg)->args) == 1 &&
		(((const FuncExpr *) arg)->funcid == F_TIMESTAMP_DATE || ((const FuncExpr *) arg)->funcid == F_TIMESTAMPTZ_DATE))
	{
		cast_tz = ((const FuncExpr *) arg)->funcid == F_TIMESTAMPTZ_DATE;
		arg = linitial(((const FuncExpr *) arg)->args);
	}
	if (!IsA(arg, Var) || sift_agg_scope_index_col(p, (const Var *) arg) != p->layout.time_col || !time_type_ok(((const Var *) arg)->vartype))
		return false;
	p->month_expr = (Expr *) g;
	p->spec.by_month = true;
	p->spec.time_type = ((const Var *) arg)->vartype;
	p->spec.month_type = outer_type != InvalidOid ? outer_type : fe->funcresulttype;
	p->spec.month_utc = nargs == 3 && outer_type == InvalidOid;
	p->spec.month_zoned = (p->spec.time_type == DATEOID) ? (nargs == 3 && outer_type == DATEOID) : ((fe->funcresulttype == TIMESTAMPTZOID) || cast_tz);
	return true;
}
