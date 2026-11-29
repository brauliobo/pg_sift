/*
 * agg/par/run.h - Sift Aggregate on the compute threads of the backend (core/par/pool.h): the grouped aggregation ORDER BY count or sum LIMIT K of integer or text keys, which the scan hands over
 * granule by granule (core/par/pin.h) and the threads filter, decode and fold (agg/par/group.h), each keeping its K best groups.
 *
 * The K best of the threads are the answer only when every row of the statement went through them: the scan folds on the backend thread what it could not hand over, and a thread says
 * SIFT_ERR_SERIAL for a granule whose rows it does not fold (a NULL in a column the statement reads). When any row was left to the serial path, the groups of the threads are dropped and every
 * handed-over granule runs through the scan, as it would have without the threads.
 */
#ifndef SIFT_AGG_PAR_RUN_H
#define SIFT_AGG_PAR_RUN_H

#include "postgres.h"

#include "agg/engine.h"
#include "core/par/pin.h"

typedef struct SiftAggParScan SiftAggParScan;

/* Fewer granules than this are not worth the start of the threads (a granule is a few hundred microseconds of work, the start about a millisecond): the scan replays them itself */
#define SIFT_PAR_ITEMS_MIN	16

/* Whether the threads of the backend run the statement (its shape, and the backend has threads): the planner then leaves the statement to the serial node, which starts them */
extern bool sift_agg_par_wanted(const SiftAggSpec *spec);

/*
 * The scan of the index (first: the leaf of each attribute) hands its granules over: NULL when the statement is not of the shape the threads run, the backend has no threads for it, or the memory
 * the threads need is more than work_mem allows. The answer goes to g, or to rows for the Top-N of rows (exactly one of them).
 */
extern SiftAggParScan *sift_agg_par_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok,
										void *part_arg);
extern SiftPinWin *sift_agg_par_window(SiftAggParScan *p);

/* The scan has read every part: the threads fold the granules handed over (or the scan does), and the groups are in g. Before the scan ends */
extern void sift_agg_par_end(SiftAggParScan *p);

#endif							/* SIFT_AGG_PAR_RUN_H */
