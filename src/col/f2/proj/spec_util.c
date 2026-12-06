/*
 * col/f2/proj/spec_util.c - the calendar of the text of a projection (its date and timestamp literals) and date_trunc over the dates and timestamps its keys may hold; an infinity is its
 * own bucket.
 */
#include "core/host.h"

#include "col/f2/proj/proj.h"
#include "core/civil.h"
#include "core/par/arena.h"

#define USECS_PER_DAY	INT64CONST(86400000000)
#define DAYS_1970_TO_2000	10957
#define USECS_PER_MIN	INT64CONST(60000000)
#define USECS_PER_HOUR	INT64CONST(3600000000)

static int64
sift_proj_trunc_date(int64 days, SiftProjUnit unit)
{
	int64		y;
	int			m, d;

	if (days == PG_INT32_MIN || days == PG_INT32_MAX)
		return days;
	if (days < PG_INT32_MIN || days > PG_INT32_MAX)
		SIFT_FAIL_CORRUPT("sift: a date of %lld days is past the dates of 32 bits", (long long) days);
	switch (unit)
	{
		case SPU_DAY:
			return days;
		case SPU_WEEK:
			return days - ((days % 7 + 7 + 5) % 7);
		default:
			break;
	}
	sift_civil_from_days(days + DAYS_1970_TO_2000, &y, &m, &d);
	if (unit == SPU_QUARTER)
		m = (m - 1) / 3 * 3 + 1;
	else if (unit == SPU_YEAR)
		m = 1;
	return sift_days_from_civil(y, m, 1) - DAYS_1970_TO_2000;
}

static int64
sift_proj_trunc(int64 ts, SiftProjUnit unit)
{
	int64		step = unit == SPU_MINUTE ? USECS_PER_MIN : unit == SPU_HOUR ? USECS_PER_HOUR : USECS_PER_DAY,
				at = sift_floor_div(ts, step),
				out;

	if (ts == PG_INT64_MIN || ts == PG_INT64_MAX)
		return ts;
	if (step == USECS_PER_DAY)
		at = sift_proj_trunc_date(at, unit);
	if (pg_mul_s64_overflow(at, step, &out))
		SIFT_FAIL_CORRUPT("sift: a timestamp of %lld microseconds truncates past 64 bits", (long long) ts);
	return out;
}

int64
sift_proj_trunc_cell(SiftProjTime time, int64 v, SiftProjUnit unit)
{
	return time == SPT_DATE ? sift_proj_trunc_date(v, unit) : sift_proj_trunc(v, unit);
}

/* A value truncated to fine is truncated to coarse by truncating it again: every boundary of coarse is a boundary of fine (a week is not made of months, nor a month of weeks) */
bool
sift_proj_unit_refines(SiftProjUnit fine, SiftProjUnit coarse)
{
	static const uint8 rank[] = {0, 1, 2, 3, 0, 4, 5, 6};

	if (fine == coarse)
		return true;
	if (fine == SPU_WEEK || coarse == SPU_WEEK)
		return fine != SPU_WEEK && coarse == SPU_WEEK ? fine <= SPU_DAY : false;
	return rank[fine] != 0 && rank[coarse] != 0 && rank[fine] < rank[coarse];
}

static bool
spec_preds_tagged(const SiftProjSpecPred *p, int n, const SiftCell *row)
{
	for (int i = 0; i < n; i++)
		if (row[p[i].leaf].tag != 0)
			return true;
	return false;
}

bool
sift_proj_spec_row_decidable(const SiftProjSpec *s, const SiftCell *row)
{
	for (int i = 0; i < s->nkeys; i++)
		if (row[s->key[i].leaf].tag != 0)
			return false;
	for (int m = 0; m < s->nmeas; m++)
		if ((s->meas[m].leaf >= 0 && row[s->meas[m].leaf].tag != 0) || spec_preds_tagged(s->meas[m].filter, s->meas[m].nfilter, row))
			return false;
	return !spec_preds_tagged(s->where, s->nwhere, row);
}
