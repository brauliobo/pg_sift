/*
 * agg/qual/time_bounds.h - safe inverse half-open time-expression bounds [lo, hi) for zone pruning and stored preagg binding (agg/qual/time_bounds.c).
 */
#ifndef SIFT_AGG_QUAL_TIME_BOUNDS_H
#define SIFT_AGG_QUAL_TIME_BOUNDS_H

#include "postgres.h"

#include "nodes/primnodes.h"
#include "nodes/params.h"

/*
 * Inverse half-open bound [lo, hi) (or closed [lo, hi] when converted by callers) on a DATE, TIMESTAMP, or TIMESTAMPTZ Var.
 *
 * When empty is true, no finite or infinite non-null value of the column satisfies the clause (given domain safety).
 * When may_raise is true, the original expression can raise (e.g. 22008 overflow on extreme dates/timestamps) for some
 * values in the column's full type domain:
 *   - Zone pruning / preagg binding MUST verify that every value in the granule/part lies in [safe_lo, safe_hi]
 *     (the non-raising domain of the expression), or otherwise skip pruning/preagg for that granule/part so the
 *     executor evaluates the original clause and raises identically to PostgreSQL.
 *   - When safe_allow_inf is true, -infinity/+infinity values of the column do not raise.
 * When exact is true, the half-open interval [lo, hi) (or empty) is semantically equivalent to the clause on all
 * non-null values in [safe_lo, safe_hi], so stored preagg can answer directly without a residual check.
 * When tz_dependent is true, the derived [lo, hi) depends on the current session_timezone.
 */
typedef struct SiftTimeBound
{
	int			attno;			/* attribute number of Var (on SIFT_AGG_BQ_RELID) */
	Oid			vartype;		/* DATEOID, TIMESTAMPOID, or TIMESTAMPTZOID */
	bool		empty;			/* true: unsatisfiable (0 matching rows) */
	bool		has_lo;			/* true: col >= lo (inclusive) */
	bool		has_hi;			/* true: col < hi (exclusive) */
	int64		lo;				/* inclusive lower bound in column's int64 representation */
	int64		hi;				/* exclusive upper bound in column's int64 representation */
	bool		exact;			/* true: exact equivalence on non-raising domain */
	bool		tz_dependent;	/* true: depends on session_timezone */
	bool		may_raise;		/* true: requires domain proof [safe_lo, safe_hi] before pruning/preagg */
	bool		safe_allow_inf; /* true: +/-infinity does not raise */
	int64		safe_lo;		/* minimum finite column value that cannot raise */
	int64		safe_hi;		/* maximum finite column value that cannot raise */
} SiftTimeBound;

/*
 * Derive a safe inverse half-open bound [lo, hi) from a WHERE clause over relid (typically SIFT_AGG_BQ_RELID).
 * Supports date_trunc, ::date, ::timestamp, ::timestamptz, BETWEEN (AND of two comparisons),
 * EXTRACT(YEAR ...), date_bin(stride, col, origin), and simple constant date/timestamp shifts.
 * Returns true if a usable bound (or empty proof) was derived.
 */
extern bool sift_agg_time_bound_of(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out);

/*
 * Check whether a granule/part zone [zmin, zmax] (with finite/infinite values) is guaranteed not to raise
 * for a SiftTimeBound with may_raise == true.
 */
extern bool sift_agg_time_bound_zone_safe(const SiftTimeBound *tb, int64 zmin, int64 zmax);

#endif							/* SIFT_AGG_QUAL_TIME_BOUNDS_H */
