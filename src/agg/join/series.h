/*
 * agg/join/series.h - CROSS JOIN LATERAL generate_series(lo, hi[, step]) of the fact row (or LEFT JOIN LATERAL ... ON true) as the pairs of (row, value) the pipe makes from the bounds each
 * row has (SiftV6Ext.series): the values of the series of a row are no column of any store, so every format joins them the same way. The planner's side is agg/join/series_plan.h.
 *
 * The values are those of PostgreSQL's generate_series of the type: lo, lo + step .. while within hi, the last one before the next would leave the type; a NULL bound gives none, and so does an
 * empty range (lo past hi in the direction of step).
 */
#ifndef SIFT_AGG_V6_JOIN_SERIES_H
#define SIFT_AGG_V6_JOIN_SERIES_H

#include "postgres.h"

#include "agg/vec.h"

typedef struct SiftSeriesIn
{
	const SiftVec *lo;			/* the bounds of each row, SVEC_I64 or SVEC_I32 */
	const SiftVec *hi;
	const uint64 *active;		/* the rows of the batch (n bits) */
	uint16		n;
	int64		step;			/* not 0 */
	int64		min;			/* the range of the type of the values */
	int64		max;
	bool		left;			/* a row with no value is one pair, with a NULL value */
} SiftSeriesIn;

typedef struct SiftSeriesCursor
{
	uint32		row;
	int64		next;			/* the next value of the row, once open, and its bound */
	int64		hi;
	bool		open;
} SiftSeriesCursor;

/* The input of the series of the type (int4, int8): the range of its values */
extern SiftSeriesIn sift_series_in(Oid type, int64 step, bool left);

/*
 * The pairs, at most cap of them, resumed from the cursor: row[k] is the row of the batch of pair k, val[k] its value, NULL where valid bit k is clear (the pair a left join keeps of a row with
 * none). Returns how many; 0 once every row is done.
 */
extern uint32 sift_series_expand(const SiftSeriesIn *in, SiftSeriesCursor *cur, uint32 *row, int64 *val, uint64 *valid, uint32 cap);

#endif							/* SIFT_AGG_V6_JOIN_SERIES_H */
