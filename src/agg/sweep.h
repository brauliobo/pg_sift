/*
 * agg/sweep.h - the scan of a source in the order of the zones of one column (the lead): the units of its parallel plan (SiftStoreParOps) are read one at a time from the lowest zone up, and
 * every row goes to the band of its lead value. Band b holds the values below the zone of unit b + 1, so no unit after b holds a row of it: once unit b is read the band is final.
 * A band is a group table of its own, and since the value a row is routed by is a key of its groups (or the one value its COUNT(DISTINCT) counts), no group and no distinct value is
 * in two bands. Each band leaves, in order, as soon as it is final: agg/group/order.c gives its groups sorted (the lead is the first key the parent sorts by), agg/sweep_dist.c folds
 * them into the groups of the node.
 */
#ifndef SIFT_AGG_SWEEP_H
#define SIFT_AGG_SWEEP_H

#include "postgres.h"

#include "commands/explain.h"

#include "agg/engine.h"
#include "agg/scan_src.h"

/* the bytes a group takes in a table, for the groups the planner expects and those a band of a unit holds */
#define SWEEP_GROUP_BYTES	256

typedef struct SiftAggSweepLead
{
	int			key;			/* the key of the groups a row is routed by; -1: the argument of aggregate agg */
	int			agg;
	AttrNumber	attno;			/* the column of the index the key or argument is (or the bin of) */
	const SiftAggBin *bin;		/* the key bins the column: the zones are binned too; NULL: the column itself */
	bool		desc;
	bool		nulls_first;
	double		value_rows;		/* the rows of the most common value of the lead (0: not known): the groups of a value are final once every unit that holds it is read, so a value of more rows than a unit holds keeps the groups of several units in one band */
} SiftAggSweepLead;

typedef struct SiftAggSweep SiftAggSweep;

/* The sweep of the one source of the node, NULL when the source keeps no zone of the column or the zones overlap too much for the bands to stay few */
extern SiftAggSweep *sift_agg_sweep_begin(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead);
/* The groups of the next band that holds any, finished, in the order of the lead; NULL after the last. The caller hands them back with sift_agg_sweep_done */
extern SiftAggGroup *sift_agg_sweep_next(SiftAggSweep *w);
extern void sift_agg_sweep_done(SiftAggSweep *w, SiftAggGroup *g);
/* The rows of the units, the units read and the spills of the group tables of the bands so far */
extern double sift_agg_sweep_rows(const SiftAggSweep *w);
extern uint32 sift_agg_sweep_units(const SiftAggSweep *w);
extern uint64 sift_agg_sweep_spills(const SiftAggSweep *w);
extern void sift_agg_sweep_end(SiftAggSweep *w);

/* The lead of a column of the index of format integer: a column, or a bin of one, of int2, int4, int8, date, timestamp or timestamptz */
extern bool sift_agg_sweep_lead_col(const SiftAggSpec *spec, const SiftAggCol *c, int key, SiftAggSweepLead *lead);

/*
 * agg/sweep_dist.c: the groups of a statement of one COUNT(DISTINCT) of an integer column into *g by a sweep in the order of the zones of the column; false when it is not to be had, or when
 * the groups outgrew hash memory and it was given up (*g is then a new table, for the plain scan)
 */
extern bool sift_agg_dist_sweep(SiftAggGroup **g, MemoryContext gcx, const SiftAggSpec *spec, const SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc);
/* Distinct: the units of the sweep and whether it was given up */
extern void sift_agg_explain_dist_sweep(const SiftAggScanStats *stats, ExplainState *es);

#endif							/* SIFT_AGG_SWEEP_H */
