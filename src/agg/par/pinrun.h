/*
 * agg/par/pinrun.h - a grouped aggregation of Sift Aggregate whose every group the compute threads of the backend (core/par/pool.h) deliver, run over the granules the scan hands over (core/par/pin.h):
 * the one driver that the time-bucket (par/tseries.h), star-join (par/star.h) and unnest (par/unnest.h) operators plug into.
 *
 * An operator says what a thread does with a granule (fill: pure C, a batch of key and argument words for agg/par/group.h) and what the leader does with each group the threads
 * deliver (fold: the server may be called). The groups the threads deliver go to a stream of each thread (core/par/radix.h) and reach fold on the leader, in the end; a granule that a thread leaves to
 * the leader (SIFT_ERR_SERIAL: a NULL it does not fold, a bin that overflows) goes through the scan and folds into the same groups as the serial path does, so that
 * the rows of the scan and the rows of the threads add up in any mix. When the streams of the threads fill, or the arenas do not fit work_mem, every granule goes through the scan.
 */
#ifndef SIFT_AGG_PAR_PINRUN_H
#define SIFT_AGG_PAR_PINRUN_H

#include "postgres.h"

#include "agg/gpu/scan.h"
#include "agg/par/group.h"
#include "agg/par/wordsink.h"
#include "agg/engine.h"
#include "agg/pipe.h"
#include "core/par/pin.h"

typedef struct SiftAggPinRun SiftAggPinRun;

/* A column of the batch of a scan: its leaf, and whether it is an integer without a scale that a thread decodes as the scan does */
typedef struct SiftAggPinCol
{
	int			leaf;
	bool		plain_int;
} SiftAggPinCol;

typedef struct SiftAggPinDesc
{
	const char *name;
	SiftParGroupSpec gs;
	const int  *leaf;			/* the leaves a thread decodes, the leader reads them with the columns of the predicates */
	int			nleaves;
	size_t		scratch_bytes;	/* the decode of one granule by one thread */
	/* The leader, before the threads run: what each of nthreads threads takes, made in cx (NULL: nothing) */
	void		(*prepare) (void *arg, MemoryContext cx, int nthreads);
	/* Thread `worker`: the batch of the rows of granule slot sl (memory of scratch); false with err filled: SIFT_ERR_SERIAL, SIFT_ERR_ARENA_FULL leave the granule to the scan */
	bool		(*fill) (void *arg, int worker, const SiftPinSlot *sl, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err);
	/* The leader: a group, or a partial aggregate of one, to add to the groups of the statement */
	void		(*fold) (void *arg, const SiftParGroupRow *row);
	void	   *arg;
	SiftAggGroup *bulk;			/* the groups of the statement when fold adds each group to them once and no two groups have a key alike: they are kept as they come (sift_agg_group_bulk_begin); NULL: folded */
} SiftAggPinDesc;

extern SiftPinWin *sift_agg_pinrun_window(SiftAggPinRun *r);
/* The scan has read every part: the threads fold the granules handed over (or the scan does), and every group is in the groups of the statement. Before the scan ends */
extern void sift_agg_pinrun_end(SiftAggPinRun *r);

extern SiftAggPinRun *sift_agg_pin_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg,
									   const SiftAggPipe *pipe, const SiftAggPinCol *cols, int ncols);

#endif							/* SIFT_AGG_PAR_PINRUN_H */
