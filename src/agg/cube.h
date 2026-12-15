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

/* The argument of a is a line of its column (a->arg.attno): a cube answers it as mul * sum(x) + add * count(x) where it shows the line keeps every x in its type */
extern bool sift_agg_agg_linear(const SiftAggSpec *spec, const SiftAggCall *a, SiftAggLinear *lin);
/* mul * x + add stays in the type for every x of [lo, hi]: PostgreSQL's operator raises no error on a row of them */
extern bool sift_agg_linear_fits(const SiftAggLinear *lin, int64 lo, int64 hi);
/* mul * sum + add * n, the sum of the line over n values whose sum is sum: false when it leaves 128 bits */
extern bool sift_agg_linear_sum(const SiftAggLinear *lin, SiftI128 sum, int64 n, SiftI128 *out);

/* No derived value (but a line of a column a sum or an average reads), extension, text query, document, generated expression, constant group, lock or row output, and no grouping set, GROUPING(..)
 * or binned key but with sets (a format that feeds the keys of its cells to every set and bins them as the scan bins a row's); keys that are columns of an integer, boolean or text class
 * (not numeric), aggregates of a column that count, sum, average, take the least or the greatest of an integer, a float or a text, or count the distinct values of one, under a FILTER or not,
 * and with sketches the estimates of sift.approx_count_distinct a format answers from the sketches it keeps (sift_agg_agg_sketch); the format decides which FILTER and which quals no scan key says (vqual) its cubes test */
extern bool sift_agg_spec_cubeable(const SiftAggSpec *spec, bool sketches, bool paths, bool sets);
/* Per-granule cube eligibility when a snapshot-qualified granule selection covers scope, predicates, and text postings (SIFT_GSEL_EMPTY or SIFT_GSEL_ALL). */
extern bool sift_agg_cube_granule_eligible(const SiftAggSpec *spec, const SiftGranuleSel *sel, bool sketches, bool paths, bool sets);
extern bool sift_agg_preagg_star_ok(const SiftAggSpec *spec);
/* The same but for its keys, which a format may compute from what its cubes hold (the calendar cells of Format 1) */
extern bool sift_agg_spec_cube_aggs(const SiftAggSpec *spec, bool sketches);
/* Key i of spec is one a cube holds as it is: a column of an integer, boolean or text class (not numeric), not binned */
extern bool sift_agg_key_cubeable(const SiftAggSpec *spec, int i);

/* sift.approx_count_distinct of a column alone, under no FILTER, DISTINCT or nondeterministic collation: the HyperLogLog sketch a unit keeps of the column stands for its rows (agg/approx.c) */
extern bool sift_agg_agg_sketch(const SiftAggSpec *spec, const SiftAggCall *a);
/* The partial state of that aggregate a stored sketch (sift_hll_check passed) is, in cx: it joins the state of a group through the aggregate's combine function, as a worker's would */
extern void sift_agg_sketch_acc(const uint8 *blob, MemoryContext cx, AggAcc *out);

#endif							/* SIFT_AGG_CUBE_H */
