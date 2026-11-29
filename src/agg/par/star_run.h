/*
 * agg/par/star_run.h - the star and snowflake joins of agg/par/star.h as a run of agg/par/pinrun.h: the statements it takes, and its scan.
 */
#ifndef SIFT_AGG_PAR_STAR_RUN_H
#define SIFT_AGG_PAR_STAR_RUN_H

#include "postgres.h"

#include "agg/par/pinrun.h"

/* NULL for any other statement, or when a column of the scan is not an integer the threads decode as it is */
extern SiftAggPinRun *sift_agg_star_pin_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg, const SiftAggPipe *pipe,
										const SiftAggPinCol *cols, int ncols);

#endif							/* SIFT_AGG_PAR_STAR_RUN_H */
