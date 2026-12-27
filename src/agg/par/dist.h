/*
 * agg/par/dist.h - COUNT(DISTINCT integer column) in the parallel Sift Aggregate, with the flat sets of the serial run (agg/distinct/u64.h) on both sides of the partitions: a participant folds the values of
 * its rows into the flat set of its own state, hands the values it holds to the partitions as records of AGGREC_DIST_INT routed by the hash of their group (of the
 * value, for a query of no keys), and the owner of a partition adds the records of each aggregate to a flat set of its own, which the group of the owner then finishes as a serial run does. Every
 * value of a group reaches the one partition that owns the group, so the count of each group is final there and no set of one participant is merged into another's.
 */
#ifndef SIFT_AGG_PAR_DIST_H
#define SIFT_AGG_PAR_DIST_H

#include "postgres.h"

#include "agg/group/int.h"
#include "agg/par/par.h"

typedef struct SiftAggParDistOut SiftAggParDistOut;

/*
 * The state of a participant takes its COUNT(DISTINCT) rows as this: a query of no keys keeps the flat set of the serial run (the values repeat, and the set is small and in the cache), a GROUP BY makes
 * a record of each row at once (a set of pairs is as large as the rows and the owner of a partition, which holds a share of it, counts them in its cache). It is bounded by the share the caller hands it over at.
 */
/* share: the bytes the participant holds before it hands them over (sift_agg_par_share) */
extern SiftAggParDistOut *sift_agg_par_dist_out_new(SiftAggGroup *g, uint64 share, SiftAggRecPut put, void *put_arg);
/* Everything it holds as records, which are then gone from it */
extern void sift_agg_par_dist_export(SiftAggParDistOut *o, SiftAggRecPut put, void *arg);

typedef struct SiftAggParDist SiftAggParDist;

#endif							/* SIFT_AGG_PAR_DIST_H */
