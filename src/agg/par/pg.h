/*
 * agg/par/pg.h - the parallel Sift Aggregate as a node of the executor: what the node keeps (SiftAggParNode), the five callbacks of a parallel custom scan it implements (agg/par/node.c), the engine
 * over the groups (agg/par/group_fold.c) and the paths the planner adds (agg/par/path.c).
 */
#ifndef SIFT_AGG_PAR_PG_H
#define SIFT_AGG_PAR_PG_H

#include "postgres.h"

#include "access/parallel.h"
#include "nodes/pathnodes.h"

#include "core/memtrack.h"
#include "agg/engine.h"
#include "agg/par/node.h"
#include "agg/par/par.h"

struct SiftAggAggPrice;

typedef struct SiftAggParReader SiftAggParReader;

extern uint64 sift_agg_par_stream_units(SiftAggParNode *pn, Size budget);
extern SiftAggParReader *sift_agg_par_reader(SiftAggParDsmHdr *h);
extern void sift_agg_par_begin_unit(SiftAggParDsmHdr *h, SiftAggParReader *r, const SiftStoreParOps *ops, SiftAggScan *scan, uint32 child);

typedef struct SiftAggParOwner
{
	SiftMemGrant grant;
	ParallelContext *launch;
} SiftAggParOwner;

struct SiftAggParNode
{
	SiftAggParOwner owner;
	MemoryContextCallback cleanup;
	const SiftAggSpec *spec;
	TupleDesc	desc;
	const SiftAggScanSrc *base;	/* the relations of the scan: one, or a partition each */
	SiftAggScanSrc *sources;		/* the same, with the keys the lookup tables of the joins add */
	int			nsources;
	struct SiftAggStarRun *star;	/* the lookup tables of the joins (NULL: none): read by the leader, mapped from the shared block by a worker */
	bool		alone;			/* the leader runs the scan by itself (SiftAggParDsmHdr.alone) */
	bool		force_alone;	/* the leader runs serially before launching work (e.g. unsafe float8 path avg bounds) */
	bool		lookup_valid;	/* immutable shared lookup tables in hdr are valid for unchanged rescans */
	uint64		lookup_rows;	/* the rows of the lookup tables the leader put in the shared block */
	Snapshot	snap;
	MemoryContext mcx;			/* of the query */
	MemoryContext tuple_cx;		/* of the tuple the node returns */

	SiftAggParDsmHdr *hdr;		/* NULL: the node runs in one process with no shared memory, as a serial node */
	SiftAggParShape shape;
	Size		plan_window;
	SiftParPlan plan;			/* the units of every source, each tagged with its source (child_idx); staged_dead is the deletes of every source one after the other */
	uint64	   *staged_start;	/* [nsources + 1]: where the deletes of each source start in staged_dead */
	SiftAggParEngine eng;
	SiftAggParRun *run;
	MemoryContext run_cx;
	struct SiftAggParTopK *topk;		/* ORDER BY .. LIMIT of the groups: the participant gives its best K only */

	/* what the participants did, read from the shared block when the node shuts down */
	SiftAggParWorkerStats total;
	uint64		ring_recs;
	uint64		ring_bytes;
	uint32		radix_parts;
	bool		escalated;
	bool		have_total;
};

extern SiftAggGroup *sift_agg_par_local_group(void *local);

/* Prices the serial path by the compute threads of the backend that run its scan, when the spec is one they take (agg/par/run.h, agg/par/pinrun.h) */
/* the rows of the granules the scan of the spec reads: those the zone maps leave to its quals */
extern double sift_agg_granule_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);

#endif							/* SIFT_AGG_PAR_PG_H */
