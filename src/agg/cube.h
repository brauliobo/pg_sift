/*
 * agg/cube.h - the statements a pre-aggregated cube can answer, whatever the format that keeps the cubes: plain keys of an integer, boolean or text column, and aggregates of a plain column.
 */
#ifndef SIFT_AGG_CUBE_H
#define SIFT_AGG_CUBE_H

#include "agg/acc_type.h"
#include "agg/engine.h"
#include "agg/hybrid/sel.h"

/* An argument of a sum or an average that is mul * x + add of an integer column x, computed as PostgreSQL does in type (x + k, x - k, k - x, x * k, k * x of int2, int4 or int8 operators) */
typedef struct SiftAggLinear
{
	int64		mul;
	int64		add;
	Oid			type;
} SiftAggLinear;

/* mul * x + add stays in the type for every x of [lo, hi]: PostgreSQL's operator raises no error on a row of them */
extern bool sift_agg_linear_fits(const SiftAggLinear *lin, int64 lo, int64 hi);
/* mul * sum + add * n, the sum of the line over n values whose sum is sum: false when it leaves 128 bits */
extern bool sift_agg_linear_sum(const SiftAggLinear *lin, SiftI128 sum, int64 n, SiftI128 *out);

/* Per-granule cube eligibility when a snapshot-qualified granule selection covers scope, predicates, and text postings (SIFT_GSEL_EMPTY or SIFT_GSEL_ALL). */
extern bool sift_agg_preagg_star_ok(const SiftAggSpec *spec);

/* The partial state of that aggregate a stored sketch (sift_hll_check passed) is, in cx: it joins the state of a group through the aggregate's combine function, as a worker's would */
extern void sift_agg_sketch_acc(const uint8 *blob, MemoryContext cx, AggAcc *out);

#endif							/* SIFT_AGG_CUBE_H */
