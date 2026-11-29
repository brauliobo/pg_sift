/*
 * agg/par/tseries_run.h - the time-bucket aggregation of agg/par/tseries.h as a run of agg/par/pinrun.h: the shape of the statement it takes, and its scan.
 */
#ifndef SIFT_AGG_PAR_TSERIES_RUN_H
#define SIFT_AGG_PAR_TSERIES_RUN_H

#include "postgres.h"

#include "agg/par/pinrun.h"

/* Whether the statement is one this operator takes (its shape; the backend's threads are the caller's to ask) */
extern bool sift_agg_tseries_wanted(const SiftAggSpec *spec);
/* NULL for any other statement */
extern SiftAggPinRun *sift_agg_tseries_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg);

#endif							/* SIFT_AGG_PAR_TSERIES_RUN_H */
