/*
 * agg/join/series.c - the pairs of a LATERAL generate_series of the fact row (agg/join/series.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "common/int.h"

#include "agg/join/series.h"

SiftSeriesIn
sift_series_in(Oid type, int64 step, bool left)
{
	const bool	int4 = type == INT4OID;

	return (SiftSeriesIn) {.step = step,.min = int4 ? PG_INT32_MIN : PG_INT64_MIN,.max = int4 ? PG_INT32_MAX : PG_INT64_MAX,.left = left};
}

static bool
value_at(const SiftVec *v, uint32 r, int64 *out)
{
	if (!v->all_valid && !((v->valid[r >> 6] >> (r & 63)) & 1))
		return false;
	*out = v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : ((const int64 *) v->data)[r];
	return true;
}

static bool
within(const SiftSeriesIn *in, int64 value, int64 hi)
{
	return in->step > 0 ? value <= hi : value >= hi;
}

/* the value after cur, false when it would leave the type (the series ends at cur) */
static bool
advance(const SiftSeriesIn *in, int64 cur, int64 *next)
{
	return !pg_add_s64_overflow(cur, in->step, next) && *next >= in->min && *next <= in->max;
}

static void
put(uint32 *row, int64 *val, uint64 *valid, uint32 k, uint32 r, int64 v, bool isvalid)
{
	row[k] = r;
	val[k] = v;
	if (isvalid)
		valid[k >> 6] |= UINT64CONST(1) << (k & 63);
	else
		valid[k >> 6] &= ~(UINT64CONST(1) << (k & 63));
}

/* the first value of row r and its bound, false for a row with none: a NULL bound or an empty range */
static bool
row_open(const SiftSeriesIn *in, uint32 r, SiftSeriesCursor *cur)
{
	return value_at(in->lo, r, &cur->next) && value_at(in->hi, r, &cur->hi) && within(in, cur->next, cur->hi);
}

uint32
sift_series_expand(const SiftSeriesIn *in, SiftSeriesCursor *cur, uint32 *row, int64 *val, uint64 *valid, uint32 cap)
{
	uint32		k = 0;

	while (k < cap && cur->row < in->n)
	{
		const uint32 r = cur->row;
		const bool	active = (in->active[r >> 6] >> (r & 63)) & 1;

		if (!cur->open && (!active || !(cur->open = row_open(in, r, cur))))
		{
			if (active && in->left)
				put(row, val, valid, k++, r, 0, false);
			cur->row++;
			continue;
		}
		put(row, val, valid, k++, r, cur->next, true);
		if (!advance(in, cur->next, &cur->next) || !within(in, cur->next, cur->hi))
		{
			cur->open = false;
			cur->row++;
		}
	}
	return k;
}
