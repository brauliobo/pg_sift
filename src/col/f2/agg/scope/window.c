/*
 * col/f2/agg/scope/window.c - runtime time-window evaluation for the scope aggregate executor (col/f2/agg/scope/run.c):
 * exact floor_day/ceil_day conversion across DATE/TIMESTAMP/TIMESTAMPTZ, DT_NOBEGIN/DT_NOEND, NULL, multiple-bound intersection, and DST.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type.h"
#include "common/int.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/timestamp.h"

#include "agg/scope/ext.h"
#include "col/f2/agg/scope/int.h"
#include "core/compat.h"
#include "core/zoneoff.h"

#define MONTH_WINDOW_MAX	600

typedef enum BoundVerdict
{
	BOUND_OK,
	BOUND_EMPTY,
	BOUND_FALLBACK
} BoundVerdict;

static int64
date_to_ts_ovf(DateADT d, int *ovf)
{
	return sift_date_to_ts(d, ovf);
}

static int64
date_to_tz_ovf(DateADT d, int *ovf)
{
	return sift_date_to_tz(d, ovf);
}

static int64
ts_to_tz_ovf(Timestamp ts, int *ovf)
{
	return sift_ts_to_tz(ts, ovf);
}

static BoundVerdict
apply_ts_bound(int64 t, int strat, bool upper, int64 *out, bool *hi_max)
{
	const bool	plus1 = (!upper && strat == BTGreaterStrategyNumber) || (upper && strat == BTLessEqualStrategyNumber);

	*out = t + plus1;
	if (upper)
		*hi_max = false;
	return BOUND_OK;
}

static BoundVerdict
apply_ovf_bound(int ovf, bool upper, int64 *out, bool *hi_max)
{
	*out = ovf < 0 ? PG_INT64_MIN + 1 : PG_INT64_MAX;
	if (upper)
		*hi_max = false;
	return BOUND_OK;
}

static BoundVerdict
tz_to_ts_bound(int64 tz_b, int strat, bool upper, int64 *out, bool *hi_max)
{
	ZoneOff    *z;
	int64		t;

	if (zone_is_utc(session_timezone))
		return apply_ts_bound(tz_b, strat, upper, out, hi_max);
	if (tz_b <= MIN_TIMESTAMP + 2 * USECS_PER_DAY || tz_b >= END_TIMESTAMP - 2 * USECS_PER_DAY)
		return BOUND_FALLBACK;
	z = zone_open(CurrentMemoryContext, session_timezone);
	zone_cover(z, tz_b - 2 * USECS_PER_DAY, tz_b + 2 * USECS_PER_DAY);
	if (tz_b >= z->reach || z->n > 2)
		return BOUND_FALLBACK;
	if (z->n == 1 || z->off[0] == z->off[1])
		t = tz_b + z->off[0];
	else
	{
		const int64 from = z->from[1],
					ob = z->off[0],
					oa = z->off[1];

		if (oa > ob)
		{
			if (tz_b < from)
				t = tz_b + ob;
			else if (tz_b > from + (oa - ob))
				t = tz_b + oa;
			else
				return BOUND_FALLBACK;
		}
		else if (tz_b < from - (ob - oa))
			t = tz_b + ob;
		else if (tz_b >= from)
			t = tz_b + oa;
		else
		{
			*out = from + oa;
			if (upper)
				*hi_max = false;
			return BOUND_OK;
		}
	}
	return apply_ts_bound(t, strat, upper, out, hi_max);
}

static BoundVerdict
eval_bound(ExprContext *ec, Oid coltype, ExprState *e, Oid btype, int strat, bool upper, int64 *out, bool *hi_max)
{
	bool		isnull;
	Datum		d;
	bool		neg_inf,
				pos_inf;

	if (strat & SCOPE_BOUND_UTC_ONLY)
	{
		if (!zone_is_utc(session_timezone))
			return BOUND_FALLBACK;
		strat &= ~SCOPE_BOUND_UTC_ONLY;
	}
	d = ExecEvalExprSwitchContext(e, ec, &isnull);

	if (isnull)
		return BOUND_EMPTY;
	neg_inf = btype == DATEOID ? DatumGetDateADT(d) == DATEVAL_NOBEGIN : DatumGetInt64(d) == DT_NOBEGIN;
	pos_inf = btype == DATEOID ? DatumGetDateADT(d) == DATEVAL_NOEND : DatumGetInt64(d) == DT_NOEND;
	if (neg_inf)
	{
		if (strat == BTLessStrategyNumber)
			return BOUND_EMPTY;
		*out = strat == BTGreaterEqualStrategyNumber ? PG_INT64_MIN : PG_INT64_MIN + 1;
		if (upper)
			*hi_max = false;
		return BOUND_OK;
	}
	if (pos_inf)
	{
		if (strat == BTGreaterStrategyNumber)
			return BOUND_EMPTY;
		/* the times of a date leaf saturate from 294277-01-10 on: +infinity is told apart from those dates only by a bound that takes both */
		if (coltype == DATEOID && strat != BTLessEqualStrategyNumber)
			return BOUND_FALLBACK;
		*out = PG_INT64_MAX;
		if (upper)
			*hi_max = (strat == BTLessEqualStrategyNumber);
		return BOUND_OK;
	}
	if (coltype == DATEOID)
	{
		int64		day_bound;

		if (btype == DATEOID)
			day_bound = (int64) DatumGetDateADT(d) + (strat == BTGreaterStrategyNumber || strat == BTLessEqualStrategyNumber);
		else if (btype == TIMESTAMPOID)
		{
			const int64 t = DatumGetTimestamp(d);
			const int64 fd = t / USECS_PER_DAY - (t % USECS_PER_DAY < 0);
			const bool	exact = t == fd * USECS_PER_DAY;

			day_bound = (strat == BTGreaterStrategyNumber || strat == BTLessEqualStrategyNumber) ? fd + 1 : exact ? fd : fd + 1;
		}
		else
		{
			const TimestampTz t = DatumGetTimestampTz(d);
			DateADT		day;
			int			ovf = 0;

			if (t <= MIN_TIMESTAMP + 2 * USECS_PER_DAY || t >= END_TIMESTAMP - 2 * USECS_PER_DAY)
				return BOUND_FALLBACK;
			day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, d));
			while (IS_VALID_DATE(day - 1) && date_to_tz_ovf(day, &ovf) > t)
				day--;
			while (IS_VALID_DATE(day + 1) && date_to_tz_ovf(day + 1, &ovf) <= t)
				day++;
			day_bound = (strat == BTGreaterStrategyNumber || strat == BTLessEqualStrategyNumber) ? (int64) day + 1 :
				date_to_tz_ovf(day, &ovf) == t ? (int64) day : (int64) day + 1;
		}
		if (pg_mul_s64_overflow(day_bound, USECS_PER_DAY, out))
			return BOUND_FALLBACK;
		if (upper)
			*hi_max = false;
		return BOUND_OK;
	}
	if (coltype == TIMESTAMPOID)
	{
		int			ovf = 0;
		int64		t;

		if (btype == TIMESTAMPOID)
			return apply_ts_bound(DatumGetTimestamp(d), strat, upper, out, hi_max);
		if (btype == TIMESTAMPTZOID)
			return tz_to_ts_bound(DatumGetTimestampTz(d), strat, upper, out, hi_max);
		t = date_to_ts_ovf(DatumGetDateADT(d), &ovf);
		return ovf != 0 ? apply_ovf_bound(ovf, upper, out, hi_max) : apply_ts_bound(t, strat, upper, out, hi_max);
	}
	else
	{
		int			ovf = 0;
		int64		t;

		if (btype == TIMESTAMPTZOID)
			return apply_ts_bound(DatumGetTimestampTz(d), strat, upper, out, hi_max);
		t = btype == DATEOID ? date_to_tz_ovf(DatumGetDateADT(d), &ovf) : ts_to_tz_ovf(DatumGetTimestamp(d), &ovf);
		return ovf != 0 ? apply_ovf_bound(ovf, upper, out, hi_max) : apply_ts_bound(t, strat, upper, out, hi_max);
	}
}

int32
sift_scope_quarter_of(int32 month_id)
{
	int32		q = month_id / 3;

	return (month_id % 3 != 0 && month_id < 0) ? q - 1 : q;
}

static int64
sift_scope_quarter_start(int32 quarter_id)
{
	return sift_scope_month_start(quarter_id * 3);
}

int64
sift_scope_quarter_end(int32 quarter_id)
{
	return sift_scope_month_end(quarter_id * 3 + 2);
}

static int64
bucket_start(ScopeTimeGrain grain, int32 bucket)
{
	if (grain == SCOPE_GRAIN_YEAR)
		return sift_scope_year_start(bucket);
	if (grain == SCOPE_GRAIN_QUARTER)
		return sift_scope_quarter_start(bucket);
	if (grain == SCOPE_GRAIN_DAY || grain == SCOPE_GRAIN_WEEK)
		return sift_scope_day_start(bucket);
	return sift_scope_month_start(bucket);
}

static bool
shift_ts_safe(const ScopeSpec *sp, int64 start)
{
	struct pg_tm tm;
	fsec_t		fsec = 0;
	int64		ts,
				du;

	if (start == DT_NOBEGIN || start == DT_NOEND)
		return true;
	if (start < MIN_TIMESTAMP || start >= END_TIMESTAMP || timestamp2tm(start, NULL, &tm, &fsec, NULL, NULL) != 0)
		return false;
	if (sp->shift_months != 0)
	{
		static const int mdays[2][12] = {
			{31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31},
			{31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31}
		};
		const int64 total_mon = (int64) tm.tm_mon - 1 + sp->shift_months;
		const int64 yr_delta = total_mon >= 0 ? total_mon / 12 : -((-total_mon + 11) / 12);

		if (tm.tm_year + yr_delta < -4713 || tm.tm_year + yr_delta > 294277)
			return false;
		tm.tm_mon = (int) (total_mon - yr_delta * 12) + 1;
		tm.tm_year += (int) yr_delta;
		if (tm.tm_mday > 28)
		{
			const int	leap = (tm.tm_year % 4 == 0 && (tm.tm_year % 100 != 0 || tm.tm_year % 400 == 0));
			const int	maxd = mdays[leap][tm.tm_mon - 1];

			if (tm.tm_mday > maxd)
				tm.tm_mday = maxd;
		}
	}
	if (tm2timestamp(&tm, fsec, NULL, &ts) != 0)
		return false;
	if (pg_mul_s64_overflow(sp->shift_days, USECS_PER_DAY, &du) ||
		pg_add_s64_overflow(ts, du, &ts) ||
		pg_add_s64_overflow(ts, sp->shift_time, &ts) ||
		ts < MIN_TIMESTAMP || ts >= END_TIMESTAMP)
		return false;
	if (sp->month_zoned && (ts < MIN_TIMESTAMP + 2 * USECS_PER_DAY || ts >= END_TIMESTAMP - 2 * USECS_PER_DAY))
		return false;
	return true;
}

bool
sift_f2_scope_bucket_ok(const ScopeSpec *sp, ScopeTimeGrain grain, int32 bucket)
{
	const int64 start = bucket_start(grain, bucket);

	if (sp->time_type == DATEOID && start >= END_TIMESTAMP)
		return false;
	return !sp->month_shifted || shift_ts_safe(sp, start);
}

Datum
sift_f2_scope_bucket_datum(const ScopeSpec *sp, ScopeTimeGrain grain, int32 bucket)
{
	const int64 start = bucket_start(grain, bucket);

	if (sp->month_shifted)
	{
		Interval	iv = {.time = sp->shift_time,.day = sp->shift_days,.month = sp->shift_months};

		if (start == DT_NOBEGIN || start == DT_NOEND)
			return sp->month_type == DATEOID ?
				DateADTGetDatum(start == DT_NOBEGIN ? DATEVAL_NOBEGIN : DATEVAL_NOEND) :
				TimestampTzGetDatum(start);
		if (sp->month_type == DATEOID)
		{
			if (sp->month_zoned)
			{
				const Datum tz = DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(start), IntervalPGetDatum(&iv));

				return DirectFunctionCall1(timestamptz_date, tz);
			}
			else
			{
				const DateADT d = (DateADT) (start / USECS_PER_DAY);
				const Datum ts = DirectFunctionCall2(date_pl_interval, DateADTGetDatum(d), IntervalPGetDatum(&iv));

				return DirectFunctionCall1(timestamp_date, ts);
			}
		}
		if (sp->month_type == TIMESTAMPTZOID)
		{
			const Datum base = (sp->time_type == DATEOID && !sp->month_utc) ?
				DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) (start / USECS_PER_DAY))) :
				TimestampTzGetDatum(start);

			return DirectFunctionCall2(timestamptz_pl_interval, base, IntervalPGetDatum(&iv));
		}
		return DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(start), IntervalPGetDatum(&iv));
	}
	if (sp->month_type == DATEOID)
		return DateADTGetDatum(start == DT_NOBEGIN ? DATEVAL_NOBEGIN : start == DT_NOEND ? DATEVAL_NOEND : (DateADT) (start / USECS_PER_DAY));
	if (sp->month_type == TIMESTAMPTZOID && sp->time_type == DATEOID && !sp->month_utc)
	{
		const DateADT d = start == DT_NOBEGIN ? DATEVAL_NOBEGIN : start == DT_NOEND ? DATEVAL_NOEND : (DateADT) (start / USECS_PER_DAY);

		return DirectFunctionCall1(date_timestamptz, DateADTGetDatum(d));
	}
	return TimestampTzGetDatum(start);
}

bool
sift_f2_scope_date_utc_bucket_safe(ScopeTimeGrain grain, int32 bucket)
{
	int64		start,
				end;
	DateADT		d0,
				d1;
	int			ovf0 = 0,
				ovf1 = 0;
	TimestampTz t0,
				t1;

	if (zone_is_utc(session_timezone))
		return true;
	if (grain == SCOPE_GRAIN_DAY)
	{
		if (bucket <= sift_scope_day_of(PG_INT64_MIN) || bucket >= sift_scope_day_of(PG_INT64_MAX))
			return true;
		t0 = date_to_tz_ovf((DateADT) bucket, &ovf0);
		return ovf0 == 0 && sift_scope_day_of(t0) == bucket;
	}
	if (grain == SCOPE_GRAIN_WEEK)
	{
		if (bucket <= sift_scope_day_of(PG_INT64_MIN) || bucket > sift_scope_day_of(PG_INT64_MAX) - 7)
			return true;
		d0 = (DateADT) bucket;
		d1 = (DateADT) (bucket + 6);
		t0 = date_to_tz_ovf(d0, &ovf0);
		t1 = date_to_tz_ovf(d1, &ovf1);
		return ovf0 == 0 && ovf1 == 0 &&
			sift_scope_week_day(sift_scope_day_of(t0)) == bucket &&
			sift_scope_week_day(sift_scope_day_of(t1)) == bucket;
	}
	start = bucket_start(grain, bucket);
	end = grain == SCOPE_GRAIN_YEAR ? sift_scope_year_end(bucket) :
		grain == SCOPE_GRAIN_QUARTER ? sift_scope_quarter_end(bucket) : sift_scope_month_end(bucket);
	if (start <= PG_INT64_MIN || start >= END_TIMESTAMP || end > END_TIMESTAMP)
		return start <= PG_INT64_MIN || start >= END_TIMESTAMP;
	d0 = (DateADT) (start / USECS_PER_DAY);
	d1 = (DateADT) (end / USECS_PER_DAY - 1);
	t0 = date_to_tz_ovf(d0, &ovf0);
	t1 = date_to_tz_ovf(d1, &ovf1);
	if (ovf0 != 0 || ovf1 != 0)
		return false;
	if (grain == SCOPE_GRAIN_YEAR)
		return sift_scope_year_of(sift_scope_month_of(t0)) == bucket && sift_scope_year_of(sift_scope_month_of(t1)) == bucket;
	if (grain == SCOPE_GRAIN_QUARTER)
		return sift_scope_quarter_of(sift_scope_month_of(t0)) == bucket && sift_scope_quarter_of(sift_scope_month_of(t1)) == bucket;
	return sift_scope_month_of(t0) == bucket && sift_scope_month_of(t1) == bucket;
}

bool
sift_f2_scope_month_window(ExprContext *ec, const ScopeSpec *spec, ExprState *const *lo, const Oid *lo_type,
						   ExprState *const *hi, const Oid *hi_type, SiftScopeMonthWindow *w)
{
	*w = (SiftScopeMonthWindow) {.lo = PG_INT64_MIN,.hi = PG_INT64_MAX,.hi_max = true,.first = PG_INT32_MIN,.last = PG_INT32_MAX};
	if (!spec->ranged)
		return true;
	w->ranged = true;
	for (int i = 0; i < spec->nlo; i++)
	{
		int64		v;
		BoundVerdict bv = eval_bound(ec, spec->time_type, lo[i], lo_type[i], spec->bound_strat[i], false, &v, NULL);

		if (bv == BOUND_FALLBACK)
			return false;
		if (bv == BOUND_EMPTY)
			w->empty = true;
		else
			w->lo = Max(w->lo, v);
	}
	for (int i = 0; i < spec->nhi; i++)
	{
		int64		v;
		bool		hm = false;
		BoundVerdict bv = eval_bound(ec, spec->time_type, hi[i], hi_type[i], spec->bound_strat[spec->nlo + i], true, &v, &hm);

		if (bv == BOUND_FALLBACK)
			return false;
		if (bv == BOUND_EMPTY)
			w->empty = true;
		else if (!hm)
		{
			w->hi = w->hi_max ? v : Min(w->hi, v);
			w->hi_max = false;
		}
	}
	if (w->empty || (!w->hi_max && w->lo >= w->hi))
	{
		w->empty = true;
		return true;
	}
	w->has_lo = w->lo > PG_INT64_MIN;
	if (w->has_lo)
		w->first = sift_scope_month_of(w->lo);
	if (!w->hi_max)
		w->last = sift_scope_month_of(w->hi - 1);
	return spec->by_month || !w->has_lo || w->hi_max || (int64) w->last - w->first < MONTH_WINDOW_MAX;
}

void
sift_f2_scope_apply_period_shift(List *scopes, ScopeSpec *spec0, int period)
{
	if (!spec0->has_period_shift || period < 0 || period >= spec0->nperiods)
		return;
	spec0->month_shifted = true;
	spec0->shift_months = spec0->period_shift_months[period];
	spec0->shift_days = spec0->period_shift_days[period];
	spec0->shift_time = spec0->period_shift_time[period];
	foreach_ptr(ScopeSpec, sp, scopes)
	{
		sp->month_shifted = true;
		sp->shift_months = sp->period_shift_months[period];
		sp->shift_days = sp->period_shift_days[period];
		sp->shift_time = sp->period_shift_time[period];
	}
}
