#ifndef SIFT_AGG_PAR_FOLD_H
#define SIFT_AGG_PAR_FOLD_H

#include "agg/distinct/cache.h"
#include "agg/par/dist.h"
#include "agg/par/pg.h"

typedef struct ParEnv
{
	const SiftAggSpec *spec;
	SiftAggSpec	part_spec;		/* spec for the states of a partition: presized for its share of the groups of the query */
	SiftAggSpec	scan_spec;		/* spec for the states a participant folds its rows into: presized for the groups that fit its share of the memory */
	MemoryContext cx;
	MemoryContext scan_cx;		/* scan state allocations, tracked under owner */
	TupleDesc	desc;
	MemoryContext tuple_cx;		/* what a finished group is made in: the per-tuple memory of the node */
	SiftAggParDsmHdr *hdr;
	SiftMemTracker owner;
	SiftMemTracker scan_mt;
	Size		scan_bytes;		/* cached MemoryContextMemAllocated(scan_cx, true), refreshed outside hot batch loop */
	Size		direct_bytes;	/* cached MemoryContextMemAllocated(cx, false), refreshed outside hot batch loop */
	const SiftAggScanSrc *sources;
	struct SiftAggStarRun *star;	/* the lookup tables of the joins (NULL: none) */
	uint32		nsources;
	Snapshot	snap;
	SiftAggScan **scan;			/* of each source, begun by the first morsel of it */
	SiftAggParReader *reader;
	SiftAggScanStats stats;
	SiftAggScanStats seen;
	AggAccOp    *op;
	struct ParLocal *cur;
	void		(*relief) (void *arg);	/* what the scan runs after a batch: the participant hands over what it holds over its share */
	SiftAggRecPut dist_put;
	void	   *relief_arg;
	bool		lean;			/* the COUNT(DISTINCT) aggregates are those of agg/par/dist.h */
	bool		has_tail;		/* a record of a group may have bytes after its accumulators (tail_build) */
} ParEnv;

typedef struct ParLocal
{
	ParEnv	   *env;
	MemoryContext cx;
	SiftAggGroup *g;
	bool		scanning;
	uint64		growth;
	SiftDistCache *seen;
	uint8	   *rec;
	Size		rec_cap;
	SiftAggParDistOut *dist_out;	/* a participant that scans: its COUNT(DISTINCT) rows (agg/par/dist.h) */
	SiftAggParDist *dist;		/* the owner of a partition: the values of its COUNT(DISTINCT) aggregates (agg/par/dist.h) */
	SiftHugeBytes keys;
	SiftHugeBytes tail;			/* the bytes after the accumulators of the record in hand */
} ParLocal;

#endif
