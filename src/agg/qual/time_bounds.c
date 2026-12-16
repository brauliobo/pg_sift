/*
 * agg/qual/time_bounds.c - safe inverse half-open time-expression bounds [lo, hi) for zone pruning and stored preagg binding (agg/qual/time_bounds.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/qual/step.h"
#include "agg/qual/time_bounds.h"
#include "agg/vexpr.h"
#include "agg/win/datebin.h"
#include "col/am/preds.h"
#include "core/compat.h"
#include "core/float4.h"

#define SIFT_TB_DATE_MIN		(DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE)
#define SIFT_TB_DATE_MAX		(DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1)
#define SIFT_TB_DATE_TS_MAX		(TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1)
#define SIFT_TB_MAX_DEPTH		6

typedef struct TimeInterval
{
	Oid			typ;
	bool		empty;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	bool		exact;
	bool		tz_dependent;
	bool		may_raise;
	bool		safe_allow_inf;
	int64		safe_lo;
	int64		safe_hi;
} TimeInterval;

static const Node *
strip_relabel_const(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
is_time_type(Oid t)
{
	return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

static bool
time_not_finite(Oid t, int64 v)
{
	return t == DATEOID ? (v == PG_INT32_MIN || v == PG_INT32_MAX) : TIMESTAMP_NOT_FINITE(v);
}

static bool
eval_const_or_param(const Node *n, ParamListInfo params, Oid *typid, Datum *val)
{
	bool		isnull = false;

	n = strip_relabel_const(n);
	if (n == NULL)
		return false;
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;

		if (c->constisnull)
			return false;
		*typid = c->consttype;
		*val = c->constvalue;
		return true;
	}
	if (IsA(n, Param) && sift_agg_param_value(params, (const Param *) n, val, &isnull))
	{
		if (isnull)
			return false;
		*typid = ((const Param *) n)->paramtype;
		return true;
	}
	return false;
}

static int64
ceil_div_i64(int64 a, int64 b)
{
	int64		q = a / b;
	int64		r = a % b;

	return r > 0 ? q + 1 : q;
}

static int64
floor_div_i64(int64 a, int64 b)
{
	int64		q = a / b;
	int64		r = a % b;

	return r < 0 ? q - 1 : q;
}

static void
safe_intersect(TimeInterval *ti, int64 slo, int64 shi, bool allow_inf)
{
	if (!ti->may_raise)
	{
		ti->may_raise = true;
		ti->safe_lo = slo;
		ti->safe_hi = shi;
		ti->safe_allow_inf = allow_inf;
		return;
	}
	ti->safe_lo = Max(ti->safe_lo, slo);
	ti->safe_hi = Min(ti->safe_hi, shi);
	ti->safe_allow_inf &= allow_inf;
}

static bool
parse_year_const(Oid typid, Datum val, int64 *year_out, bool *has_frac_out)
{
	*has_frac_out = false;
	if (typid == INT2OID)
	{
		*year_out = DatumGetInt16(val);
		return true;
	}
	if (typid == INT4OID)
	{
		*year_out = DatumGetInt32(val);
		return true;
	}
	if (typid == INT8OID)
	{
		*year_out = DatumGetInt64(val);
		return true;
	}
	if (typid == FLOAT4OID || typid == FLOAT8OID)
	{
		const double d = typid == FLOAT4OID ? sift_f4_datum_wide(val) : DatumGetFloat8(val);
		double		fl;

		if (isnan(d) || isinf(d) || d < -1e9 || d > 1e9)
			return false;
		fl = floor(d);
		*has_frac_out = (fl != d);
		*year_out = (int64) fl;
		return true;
	}
	if (typid == NUMERICOID)
	{
		char	   *s = DatumGetCString(DirectFunctionCall1(numeric_out, val));
		const char *p = s;
		bool		neg = false;
		int64		acc = 0;
		bool		frac = false;
		bool		ok = true;

		if (strcmp(s, "NaN") == 0 || strstr(s, "Infinity") != NULL)
		{
			pfree(s);
			return false;
		}
		if (*p == '-')
		{
			neg = true;
			p++;
		}
		else if (*p == '+')
			p++;
		if (*p < '0' || *p > '9')
			ok = false;
		while (ok && *p >= '0' && *p <= '9')
		{
			if (acc < 100000000)
				acc = acc * 10 + (*p - '0');
			p++;
		}
		if (ok && *p == '.')
		{
			p++;
			while (*p >= '0' && *p <= '9')
			{
				if (*p != '0')
					frac = true;
				p++;
			}
		}
		if (*p != '\0')
			ok = false;
		pfree(s);
		if (!ok)
			return false;
		if (neg)
		{
			acc = -acc;
			if (frac)
				acc--;
		}
		*year_out = acc;
		*has_frac_out = frac;
		return true;
	}
	return false;
}

static bool
date_to_tz_exact(DateADT d, int64 *tz_out)
{
	int			ovf = 0;
	const int64 tz = sift_date_to_tz(d, &ovf);

	if (ovf != 0 || TIMESTAMP_NOT_FINITE(tz) || tz <= MIN_TIMESTAMP + USECS_PER_DAY ||
		DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz))) != d ||
		DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz - 1))) >= d)
		return false;
	*tz_out = tz;
	return true;
}

static bool
year_to_bound(Oid typ, int64 year, int64 *out, bool *tz_dep)
{
	const int64 max_year = typ == DATEOID ? 5874897 : 294276;
	int32		day;

	if (year < 1 || year > max_year)
		return false;
	day = date2j((int) year, 1, 1) - POSTGRES_EPOCH_JDATE;
	if (typ == DATEOID)
	{
		*out = day;
		return true;
	}
	if (typ == TIMESTAMPOID)
	{
		int			ovf = 0;

		*out = sift_date_to_ts(day, &ovf);
		return ovf == 0;
	}
	if (typ == TIMESTAMPTZOID)
	{
		int64		tz = 0;

		if (!date_to_tz_exact(day, &tz))
			return false;
		*out = tz;
		*tz_dep = true;
		return true;
	}
	return false;
}

static bool
extract_year_init(const FuncExpr *f, int strat, Oid rhs_type, Datum rhs_val, const Node **inner_out, TimeInterval *ti)
{
	const Const *u;
	char	   *uname;
	bool		is_year;
	Oid			arg_type;
	int64		y = 0,
				ylo = 0,
				yhi = 0;
	bool		has_frac = false;
	int64		max_y;

	if (list_length(f->args) != 2)
		return false;
	switch (f->funcid)
	{
		case F_EXTRACT_TEXT_DATE:
		case F_DATE_PART_TEXT_DATE:
			arg_type = DATEOID;
			break;
		case F_EXTRACT_TEXT_TIMESTAMP:
		case F_DATE_PART_TEXT_TIMESTAMP:
			arg_type = TIMESTAMPOID;
			break;
		case F_EXTRACT_TEXT_TIMESTAMPTZ:
		case F_DATE_PART_TEXT_TIMESTAMPTZ:
			arg_type = TIMESTAMPTZOID;
			break;
		default:
			return false;
	}
	u = (const Const *) strip_relabel_const(linitial(f->args));
	if (u == NULL || !IsA(u, Const) || u->constisnull || u->consttype != TEXTOID)
		return false;
	uname = TextDatumGetCString(u->constvalue);
	is_year = pg_strcasecmp(uname, "year") == 0 || pg_strcasecmp(uname, "years") == 0;
	pfree(uname);
	if (!is_year || !parse_year_const(rhs_type, rhs_val, &y, &has_frac))
		return false;
	*ti = (TimeInterval) {.typ = arg_type, .exact = true};
	*inner_out = lsecond(f->args);
	max_y = arg_type == DATEOID ? 5874897 : 294276;
	switch (strat)
	{
		case BTEqualStrategyNumber:
			if (has_frac || y == 0 || y > max_y)
			{
				ti->empty = true;
				return true;
			}
			if (y < 1 || y >= max_y)
				return false;
			ti->has_lo = ti->has_hi = true;
			ylo = y;
			yhi = y + 1;
			break;
		case BTGreaterEqualStrategyNumber:
		case BTGreaterStrategyNumber:
			ylo = (strat == BTGreaterStrategyNumber || has_frac) ? y + 1 : y;
			if (ylo < 1 || ylo > max_y)
				return false;
			ti->has_lo = true;
			break;
		case BTLessStrategyNumber:
		case BTLessEqualStrategyNumber:
			yhi = (strat == BTLessEqualStrategyNumber || has_frac) ? y + 1 : y;
			if (yhi < 1 || yhi > max_y)
				return false;
			ti->has_hi = true;
			break;
		default:
			return false;
	}
	if (ti->has_lo && !year_to_bound(arg_type, ylo, &ti->lo, &ti->tz_dependent))
		return false;
	if (ti->has_hi && !year_to_bound(arg_type, yhi, &ti->hi, &ti->tz_dependent))
		return false;
	return true;
}

static bool
trunc_unit_step(const Const *u, Interval *step_out, int64 *margin_lo_out)
{
	static const struct { const char *name; int32 month; int32 day; int64 time; int64 margin_days; } map[] = {
		{"microsecond", 0, 0, 1, 2}, {"microseconds", 0, 0, 1, 2},
		{"millisecond", 0, 0, 1000, 2}, {"milliseconds", 0, 0, 1000, 2},
		{"second", 0, 0, USECS_PER_SEC, 2}, {"seconds", 0, 0, USECS_PER_SEC, 2},
		{"minute", 0, 0, USECS_PER_MINUTE, 2}, {"minutes", 0, 0, USECS_PER_MINUTE, 2},
		{"hour", 0, 0, USECS_PER_HOUR, 2}, {"hours", 0, 0, USECS_PER_HOUR, 2},
		{"day", 0, 1, 0, 2}, {"days", 0, 1, 0, 2},
		{"week", 0, 7, 0, 14}, {"weeks", 0, 7, 0, 14},
		{"month", 1, 0, 0, 40}, {"months", 1, 0, 0, 40},
		{"quarter", 3, 0, 0, 100}, {"quarters", 3, 0, 0, 100},
		{"year", 12, 0, 0, 400}, {"years", 12, 0, 0, 400},
		{"decade", 120, 0, 0, 4000}, {"decades", 120, 0, 0, 4000},
		{"century", 1200, 0, 0, 40000}, {"centuries", 1200, 0, 0, 40000},
		{"millennium", 12000, 0, 0, 400000}, {"millennia", 12000, 0, 0, 400000},
	};
	char	   *s;
	bool		found = false;

	if (u == NULL || !IsA(u, Const) || u->constisnull || u->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(u->constvalue);
	for (int i = 0; i < lengthof(map); i++)
		if (pg_strcasecmp(s, map[i].name) == 0)
		{
			*step_out = (Interval) {.time = map[i].time, .day = map[i].day, .month = map[i].month};
			*margin_lo_out = map[i].margin_days * USECS_PER_DAY;
			found = true;
			break;
		}
	pfree(s);
	return found;
}

static int64
call_trunc(Oid funcid, Datum unit_d, Datum tz_d, int64 v)
{
	if (funcid == F_DATE_TRUNC_TEXT_TIMESTAMP)
		return DatumGetTimestamp(DirectFunctionCall2(timestamp_trunc, unit_d, TimestampGetDatum(v)));
	if (funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
		return DatumGetTimestampTz(DirectFunctionCall2(timestamptz_trunc, unit_d, TimestampTzGetDatum(v)));
	return DatumGetTimestampTz(DirectFunctionCall3(timestamptz_trunc_zone, unit_d, TimestampTzGetDatum(v), tz_d));
}

static bool
trunc_bucket(Oid funcid, Datum unit_d, Datum tz_d, const Interval *step, int64 margin_lo, int64 margin_hi,
			 int64 val, int64 *fl_out, int64 *nxt_out)
{
	int64		fl,
				nxt;

	if (val < MIN_TIMESTAMP + margin_lo || val > END_TIMESTAMP - 1 - margin_hi)
		return false;
	fl = call_trunc(funcid, unit_d, tz_d, val);
	if (TIMESTAMP_NOT_FINITE(fl) || fl < MIN_TIMESTAMP + USECS_PER_DAY || fl > END_TIMESTAMP - 1 - margin_hi)
		return false;
	if (funcid == F_DATE_TRUNC_TEXT_TIMESTAMP)
		nxt = DatumGetTimestamp(DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(fl), IntervalPGetDatum(step)));
	else if (funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
		nxt = DatumGetTimestampTz(DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(fl), IntervalPGetDatum(step)));
	else
		nxt = DatumGetTimestampTz(DirectFunctionCall3(timestamptz_pl_interval_at_zone, TimestampTzGetDatum(fl), IntervalPGetDatum(step), tz_d));
	if (TIMESTAMP_NOT_FINITE(nxt) || nxt <= fl || nxt > END_TIMESTAMP - 1 - USECS_PER_DAY)
		return false;
	if (call_trunc(funcid, unit_d, tz_d, fl) != fl ||
		call_trunc(funcid, unit_d, tz_d, fl - 1) == fl ||
		call_trunc(funcid, unit_d, tz_d, nxt - 1) != fl ||
		call_trunc(funcid, unit_d, tz_d, nxt) == fl)
		return false;
	*fl_out = fl;
	*nxt_out = nxt;
	return true;
}

static bool
peel_date_trunc(const FuncExpr *f, TimeInterval *ti, const Node **next_out)
{
	const Const *u;
	Datum		tz_d = (Datum) 0;
	Interval	step;
	int64		margin_lo = 0,
				margin_hi;
	int64		fl,
				nxt;

	if (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP)
	{
		if (ti->typ != TIMESTAMPOID || list_length(f->args) != 2)
			return false;
		*next_out = lsecond(f->args);
	}
	else if (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
	{
		if (ti->typ != TIMESTAMPTZOID || list_length(f->args) != 2)
			return false;
		*next_out = lsecond(f->args);
		ti->tz_dependent = true;
	}
	else if (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT)
	{
		const Const *tzc;

		if (ti->typ != TIMESTAMPTZOID || list_length(f->args) != 3)
			return false;
		tzc = (const Const *) strip_relabel_const(lthird(f->args));
		if (tzc == NULL || !IsA(tzc, Const) || tzc->constisnull || tzc->consttype != TEXTOID ||
			!sift_agg_utc_zone((const Node *) tzc))
			return false;
		tz_d = tzc->constvalue;
		*next_out = lsecond(f->args);
	}
	else
		return false;
	u = (const Const *) strip_relabel_const(linitial(f->args));
	if (!trunc_unit_step(u, &step, &margin_lo))
		return false;
	margin_hi = (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? 2 : 1) * USECS_PER_DAY;
	if (step.month > 0)
		margin_hi += (int64) step.month * 32 * USECS_PER_DAY;
	else
		margin_hi += (int64) step.day * USECS_PER_DAY + step.time;
	safe_intersect(ti, MIN_TIMESTAMP + margin_lo, END_TIMESTAMP - 1 - (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? USECS_PER_DAY : 0), true);
	if (ti->empty)
		return true;
	if (ti->has_lo)
	{
		if (!trunc_bucket(f->funcid, u->constvalue, tz_d, &step, margin_lo, margin_hi, ti->lo, &fl, &nxt))
			return false;
		ti->lo = (fl == ti->lo) ? fl : nxt;
	}
	if (ti->has_hi)
	{
		if (!trunc_bucket(f->funcid, u->constvalue, tz_d, &step, margin_lo, margin_hi, ti->hi, &fl, &nxt))
			return false;
		ti->hi = (fl == ti->hi) ? fl : nxt;
	}
	if (ti->has_lo && ti->has_hi && ti->lo >= ti->hi)
		ti->empty = true;
	return true;
}

static bool
ceil_datebin_bound(const SiftDateBin *db, int64 *bound)
{
	int64		fl,
				nxt;

	if (sift_datebin_one(db, *bound, &fl) != SDB_OK ||
		__builtin_add_overflow(fl, db->stride_us, &nxt) || nxt > END_TIMESTAMP)
		return false;
	*bound = (fl == *bound) ? fl : nxt;
	return true;
}

static bool
peel_date_bin(const FuncExpr *f, ParamListInfo params, TimeInterval *ti, const Node **next_out)
{
	Oid			st_type,
				or_type;
	Datum		st_val,
				or_val;
	const Interval *iv;
	SiftInterval16 siv;
	SiftDateBin db;
	int64		slo,
				shi;

	if (list_length(f->args) != 3)
		return false;
	if (f->funcid == F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP)
	{
		if (ti->typ != TIMESTAMPOID)
			return false;
	}
	else if (f->funcid == F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ)
	{
		if (ti->typ != TIMESTAMPTZOID)
			return false;
	}
	else
		return false;
	if (!eval_const_or_param(linitial(f->args), params, &st_type, &st_val) || st_type != INTERVALOID ||
		!eval_const_or_param(lthird(f->args), params, &or_type, &or_val) || or_type != ti->typ)
		return false;
	iv = DatumGetIntervalP(st_val);
	if (INTERVAL_NOT_FINITE(iv))
		return false;
	siv = (SiftInterval16) {.time = iv->time, .day = iv->day, .month = iv->month};
	sift_datebin_init(&db, &siv, DatumGetInt64(or_val));
	if (db.stride_status != SDB_OK)
		return false;
	if (__builtin_add_overflow(MIN_TIMESTAMP, db.stride_us, &slo) ||
		__builtin_sub_overflow(END_TIMESTAMP - 1, db.stride_us, &shi) || slo > shi)
		return false;
	safe_intersect(ti, slo, shi, true);
	*next_out = lsecond(f->args);
	if (ti->empty)
		return true;
	if (ti->has_lo && !ceil_datebin_bound(&db, &ti->lo))
		return false;
	if (ti->has_hi && !ceil_datebin_bound(&db, &ti->hi))
		return false;
	if (ti->has_lo && ti->has_hi && ti->lo >= ti->hi)
		ti->empty = true;
	return true;
}

static bool
peel_cast(const FuncExpr *f, TimeInterval *ti, const Node **next_out)
{
	if (list_length(f->args) != 1)
		return false;
	*next_out = linitial(f->args);
	if (f->funcid == F_DATE_TIMESTAMP && ti->typ == DATEOID)
	{
		if (ti->may_raise)
		{
			int			o1 = 0,
						o2 = 0;
			int64		slo = sift_date_to_ts((DateADT) Max(ti->safe_lo, SIFT_TB_DATE_MIN), &o1);
			int64		shi = sift_date_to_ts((DateADT) Min(ti->safe_hi + 1, SIFT_TB_DATE_TS_MAX), &o2);

			if (o1 != 0 || o2 != 0)
				return false;
			ti->safe_lo = slo;
			ti->safe_hi = shi - 1;
		}
		if (!ti->empty)
		{
			int			o1 = 0,
						o2 = 0;

			if (ti->has_lo && ((ti->lo = sift_date_to_ts((DateADT) ti->lo, &o1)), o1 != 0))
				return false;
			if (ti->has_hi && ((ti->hi = sift_date_to_ts((DateADT) ti->hi, &o2)), o2 != 0))
				return false;
		}
		ti->typ = TIMESTAMPOID;
		return true;
	}
	if (f->funcid == F_DATE_TIMESTAMPTZ && ti->typ == DATEOID)
	{
		ti->tz_dependent = true;
		if (ti->may_raise)
		{
			int			o1 = 0,
						o2 = 0;
			int64		slo = sift_date_to_tz((DateADT) Max(ti->safe_lo + 1, SIFT_TB_DATE_MIN + 1), &o1);
			int64		shi = sift_date_to_tz((DateADT) Min(ti->safe_hi, SIFT_TB_DATE_TS_MAX - 1), &o2);

			if (o1 != 0 || o2 != 0)
				return false;
			ti->safe_lo = slo;
			ti->safe_hi = shi - 1;
		}
		if (!ti->empty)
		{
			if ((ti->has_lo && !date_to_tz_exact((DateADT) ti->lo, &ti->lo)) ||
				(ti->has_hi && !date_to_tz_exact((DateADT) ti->hi, &ti->hi)))
				return false;
			if (ti->has_lo && ti->has_hi && ti->lo >= ti->hi)
				ti->empty = true;
		}
		ti->typ = TIMESTAMPTZOID;
		return true;
	}
	if (f->funcid == F_TIMESTAMP_DATE && ti->typ == TIMESTAMPOID)
	{
		if (ti->may_raise)
		{
			ti->safe_lo = Max((int64) SIFT_TB_DATE_MIN, ceil_div_i64(ti->safe_lo, USECS_PER_DAY));
			ti->safe_hi = Min((int64) SIFT_TB_DATE_TS_MAX, floor_div_i64(ti->safe_hi, USECS_PER_DAY));
		}
		else
			safe_intersect(ti, SIFT_TB_DATE_MIN, SIFT_TB_DATE_TS_MAX, true);
		if (!ti->empty)
		{
			if (ti->has_lo)
				ti->lo = ceil_div_i64(ti->lo, USECS_PER_DAY);
			if (ti->has_hi)
				ti->hi = ceil_div_i64(ti->hi, USECS_PER_DAY);
			if (ti->has_lo && ti->has_hi && ti->lo >= ti->hi)
				ti->empty = true;
		}
		ti->typ = DATEOID;
		return true;
	}
	return false;
}

static bool
shift_date_bound(int64 *v, int64 delta)
{
	*v -= delta;
	return *v >= SIFT_TB_DATE_MIN && *v <= SIFT_TB_DATE_MAX + 1;
}

static bool
shift_ts_bound(int64 *v, int64 delta)
{
	return !__builtin_sub_overflow(*v, delta, v) && *v >= MIN_TIMESTAMP && *v <= END_TIMESTAMP;
}

static bool
peel_shift(const OpExpr *op, ParamListInfo params, TimeInterval *ti, const Node **next_out)
{
	Oid			fn,
				delta_type;
	const Node *base,
			   *delta_node;
	Datum		delta_val;
	bool		sub = false;

	if (list_length(op->args) != 2)
		return false;
	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	if (ti->typ == DATEOID && (fn == F_DATE_PLI || fn == F_DATE_MII || fn == F_INTEGER_PL_DATE))
	{
		int64		delta,
					slo,
					shi;

		base = (fn == F_INTEGER_PL_DATE) ? lsecond(op->args) : linitial(op->args);
		delta_node = (fn == F_INTEGER_PL_DATE) ? linitial(op->args) : lsecond(op->args);
		if (!eval_const_or_param(delta_node, params, &delta_type, &delta_val) || delta_type != INT4OID)
			return false;
		delta = (int64) DatumGetInt32(delta_val) * (fn == F_DATE_MII ? -1 : 1);
		slo = Max((int64) SIFT_TB_DATE_MIN, (int64) SIFT_TB_DATE_MIN - delta);
		shi = Min((int64) SIFT_TB_DATE_MAX, (int64) SIFT_TB_DATE_MAX - delta);
		if (slo > shi)
			return false;
		if (ti->may_raise)
		{
			ti->safe_lo -= delta;
			ti->safe_hi -= delta;
		}
		safe_intersect(ti, slo, shi, true);
		if (!ti->empty && ((ti->has_lo && !shift_date_bound(&ti->lo, delta)) ||
						   (ti->has_hi && !shift_date_bound(&ti->hi, delta))))
			return false;
		*next_out = base;
		return true;
	}
	if ((ti->typ == TIMESTAMPOID && (fn == F_TIMESTAMP_PL_INTERVAL || fn == F_TIMESTAMP_MI_INTERVAL || fn == F_INTERVAL_PL_TIMESTAMP)) ||
		(ti->typ == TIMESTAMPTZOID && (fn == F_TIMESTAMPTZ_PL_INTERVAL || fn == F_TIMESTAMPTZ_MI_INTERVAL || fn == F_INTERVAL_PL_TIMESTAMPTZ)))
	{
		const bool	iv_first = (fn == F_INTERVAL_PL_TIMESTAMP || fn == F_INTERVAL_PL_TIMESTAMPTZ);
		const Interval *iv;
		int64		delta,
					slo = MIN_TIMESTAMP,
					shi = END_TIMESTAMP - 1,
					tmp;

		sub = (fn == F_TIMESTAMP_MI_INTERVAL || fn == F_TIMESTAMPTZ_MI_INTERVAL);
		base = iv_first ? lsecond(op->args) : linitial(op->args);
		delta_node = iv_first ? linitial(op->args) : lsecond(op->args);
		if (!eval_const_or_param(delta_node, params, &delta_type, &delta_val) || delta_type != INTERVALOID)
			return false;
		iv = DatumGetIntervalP(delta_val);
		if (INTERVAL_NOT_FINITE(iv) || iv->month != 0 || (ti->typ == TIMESTAMPTZOID && iv->day != 0) ||
			__builtin_mul_overflow((int64) iv->day, USECS_PER_DAY, &delta) ||
			__builtin_add_overflow(delta, iv->time, &delta) || (sub && delta == PG_INT64_MIN))
			return false;
		if (sub)
			delta = -delta;
		if (!__builtin_sub_overflow(MIN_TIMESTAMP, delta, &tmp))
			slo = Max(slo, tmp);
		else if (delta < 0)
			return false;
		if (!__builtin_sub_overflow(END_TIMESTAMP - 1, delta, &tmp))
			shi = Min(shi, tmp);
		else if (delta > 0)
			return false;
		if (slo > shi || (ti->may_raise && (__builtin_sub_overflow(ti->safe_lo, delta, &ti->safe_lo) ||
											__builtin_sub_overflow(ti->safe_hi, delta, &ti->safe_hi))))
			return false;
		safe_intersect(ti, slo, shi, true);
		if (!ti->empty && ((ti->has_lo && !shift_ts_bound(&ti->lo, delta)) ||
						   (ti->has_hi && !shift_ts_bound(&ti->hi, delta))))
			return false;
		*next_out = base;
		return true;
	}
	return false;
}

static bool
peel_expr_to_var(const Node *expr, Index relid, ParamListInfo params, TimeInterval *ti, SiftTimeBound *out)
{
	int			depth = 0;

	while (depth++ < SIFT_TB_MAX_DEPTH)
	{
		const Node *next = NULL;

		expr = strip_relabel_const(expr);
		if (expr == NULL)
			return false;
		if (IsA(expr, Var))
		{
			const Var  *v = (const Var *) expr;

			if (v->varno != relid || v->varlevelsup != 0 || v->varattno <= 0 || v->vartype != ti->typ)
				return false;
			if (ti->may_raise && ti->safe_lo > ti->safe_hi)
				return false;
			*out = (SiftTimeBound) {
				.attno = v->varattno,
				.vartype = v->vartype,
				.empty = ti->empty,
				.has_lo = !ti->empty && ti->has_lo,
				.has_hi = !ti->empty && ti->has_hi,
				.lo = ti->lo,
				.hi = ti->hi,
				.exact = ti->exact,
				.tz_dependent = ti->tz_dependent,
				.may_raise = ti->may_raise,
				.safe_allow_inf = ti->safe_allow_inf,
				.safe_lo = ti->safe_lo,
				.safe_hi = ti->safe_hi
			};
			return true;
		}
		if (IsA(expr, FuncExpr))
		{
			const FuncExpr *f = (const FuncExpr *) expr;

			if (!peel_date_trunc(f, ti, &next) && !peel_date_bin(f, params, ti, &next) && !peel_cast(f, ti, &next))
				return false;
		}
		else if (IsA(expr, OpExpr))
		{
			if (!peel_shift((const OpExpr *) expr, params, ti, &next))
				return false;
		}
		else
			return false;
		expr = next;
	}
	return false;
}

static bool
op_time_bound(const OpExpr *op, Index relid, ParamListInfo params, SiftTimeBound *out)
{
	const Node *l,
			   *r,
			   *lhs;
	Oid			opno = op->opno,
				lhs_type,
				rhs_type,
				opf;
	Datum		rhs_val;
	int			strat;
	TimeInterval ti;

	if (list_length(op->args) != 2)
		return false;
	l = strip_relabel_const(linitial(op->args));
	r = strip_relabel_const(lsecond(op->args));
	if (eval_const_or_param(r, params, &rhs_type, &rhs_val))
		lhs = l;
	else if (eval_const_or_param(l, params, &rhs_type, &rhs_val))
	{
		lhs = r;
		opno = get_commutator(opno);
		if (!OidIsValid(opno))
			return false;
	}
	else
		return false;
	if (lhs == NULL || IsA(lhs, Var))
		return false;
	lhs_type = exprType(lhs);
	opf = lookup_type_cache(lhs_type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	if (!OidIsValid(opf))
		return false;
	strat = get_op_opfamily_strategy(opno, opf);
	if (strat < BTLessStrategyNumber || strat > BTGreaterStrategyNumber)
		return false;
	if (IsA(lhs, FuncExpr))
	{
		const Node *inner = NULL;

		if (extract_year_init((const FuncExpr *) lhs, strat, rhs_type, rhs_val, &inner, &ti))
			return peel_expr_to_var(inner, relid, params, &ti, out);
	}
	if (!is_time_type(lhs_type))
		return false;
	ti = (TimeInterval) {.typ = lhs_type, .exact = true};
	{
		int64		k = 0;

		if (rhs_type == lhs_type)
		{
			k = lhs_type == DATEOID ? (int64) DatumGetDateADT(rhs_val) : DatumGetInt64(rhs_val);
			if (time_not_finite(lhs_type, k))
				return false;
		}
		else if (xtime_pair(lhs_type, rhs_type))
		{
			int			rc = xtime_bound(lhs_type, rhs_type, rhs_val, &strat, &k);

			if (lhs_type == TIMESTAMPTZOID || rhs_type == TIMESTAMPTZOID)
				ti.tz_dependent = true;
			if (rc == 3)
			{
				ti.empty = true;
				return peel_expr_to_var(lhs, relid, params, &ti, out);
			}
			if (rc != 1 || time_not_finite(lhs_type, k))
				return false;
		}
		else
			return false;
		switch (strat)
		{
			case BTEqualStrategyNumber:
				ti.has_lo = ti.has_hi = true;
				ti.lo = k;
				ti.hi = k + 1;
				break;
			case BTGreaterEqualStrategyNumber:
				ti.has_lo = true;
				ti.lo = k;
				break;
			case BTGreaterStrategyNumber:
				ti.has_lo = true;
				ti.lo = k + 1;
				break;
			case BTLessStrategyNumber:
				ti.has_hi = true;
				ti.hi = k;
				break;
			case BTLessEqualStrategyNumber:
				ti.has_hi = true;
				ti.hi = k + 1;
				break;
			default:
				return false;
		}
	}
	return peel_expr_to_var(lhs, relid, params, &ti, out);
}

bool
sift_agg_time_bound_of(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out)
{
	if (clause == NULL)
		return false;
	if (IsA(clause, RestrictInfo))
		clause = (const Node *) ((const RestrictInfo *) clause)->clause;
	return IsA(clause, OpExpr) && op_time_bound((const OpExpr *) clause, relid, params, out);
}

bool
sift_agg_time_bound_zone_safe(const SiftTimeBound *tb, int64 zmin, int64 zmax)
{
	if (!tb->may_raise)
		return true;
	if (zmin == zmax && tb->safe_allow_inf && time_not_finite(tb->vartype, zmin))
		return true;
	return zmin >= tb->safe_lo && zmax <= tb->safe_hi;
}
