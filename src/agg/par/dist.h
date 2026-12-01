/*
 * agg/par/dist.h - COUNT(DISTINCT integer column) in the parallel Sift Aggregate, with the flat sets of the serial run (agg/distinct/u64.h) on both sides of the partitions: a participant folds the values of
 * its rows into the flat set of its own state (no per-row call, no hash of bytes), hands the values it holds to the partitions as records of AGGREC_DIST_INT routed by the hash of their group (of the
 * value, for a query of no keys), and the owner of a partition adds the records of each aggregate to a flat set of its own, which the group of the owner then finishes as a serial run does. Every
 * value of a group reaches the one partition that owns the group, so the count of each group is final there and no set of one participant is merged into another's.
 */
#ifndef SIFT_AGG_PAR_DIST_H
#define SIFT_AGG_PAR_DIST_H

#include "postgres.h"

#include "agg/group/int.h"
#include "agg/par/par.h"

/* every COUNT(DISTINCT) of the spec is of one integer column of a plain GROUP BY: the shapes this path carries */
extern bool sift_agg_par_dist_lean(const SiftAggSpec *spec);

/* ---- a participant that scans ---- */

typedef struct SiftAggParDistOut SiftAggParDistOut;

/*
 * The state of a participant takes its COUNT(DISTINCT) rows as this: a query of no keys keeps the flat set of the serial run (the values repeat, and the set is small and in the cache), a GROUP BY makes
 * a record of each row at once (a set of pairs is as large as the rows and the owner of a partition, which holds a share of it, counts them in its cache). It is bounded by the share the caller hands it over at.
 */
/* share: the bytes the participant holds before it hands them over (sift_agg_par_share); the flat sets of a query of no keys have room for that and the values of one more morsel */
extern SiftAggParDistOut *sift_agg_par_dist_out_new(SiftAggGroup *g, uint64 share, SiftAggRecPut put, void *put_arg);
/* The bytes it holds, and those of the next table a flat set grows into while it takes one more batch: the caller hands the values over before that table passes its share */
extern uint64 sift_agg_par_dist_load(const SiftAggParDistOut *o);
/* Everything it holds as records, which are then gone from it */
extern void sift_agg_par_dist_export(SiftAggParDistOut *o, SiftAggRecPut put, void *arg);

/* ---- the owner of a partition ---- */

typedef struct SiftAggParDist SiftAggParDist;

extern SiftAggParDist *sift_agg_par_dist_new(SiftAggGroup *g);
/* Takes the record rec (AGGREC_DIST_INT) */
extern void sift_agg_par_dist_add(SiftAggParDist *d, const uint8 *rec);
/* The records taken so far are in the sets of the state (the group's finish takes the counts from there) */
extern void sift_agg_par_dist_flush(SiftAggParDist *d);
/* The distinct values of aggregate slot of the set of no keys, final */
extern uint64 sift_agg_par_dist_count(SiftAggParDist *d, uint32 slot);
/* The sets are empty for the records of the next partition */
extern void sift_agg_par_dist_reset(SiftAggParDist *d);

/* a record that does not fit a chunk of the partitions is an error that names the way out */
extern void sift_agg_par_check_record_size(Size rlen);

#endif							/* SIFT_AGG_PAR_DIST_H */
